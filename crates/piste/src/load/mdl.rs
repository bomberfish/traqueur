//! Digitrakker modules (`.mdl`).
//!
//! The file is `DMDL`, a version byte, then chunks with a two-letter name
//! and a 32-bit length: `IN` song info, `ME` message, `PA` patterns (lists
//! of track numbers), `TR` the packed tracks, `II` instruments, `VE` `PE`
//! `FE` volume, panning and pitch envelopes, `IS` sample headers and `SA`
//! sample data, optionally packed with Digitrakker's own delta/Huffman
//! scheme. Only the first chunk of each name is used.
//!
//! The song plays by Impulse Tracker's rules, as in libopenmpt, and the
//! conversion follows libopenmpt's loader:
//!
//! - Notes are stored as they are (1..=120); anything higher is a key-off.
//!   A sample's `c5_speed` is twice the file's C-4 rate.
//! - Each cell has a volume (1..=255, stored as `(v + 2) / 4`) and two
//!   effects. They are translated to Impulse Tracker's effects and fitted
//!   into the one effect column and the volume column; see
//!   [`fxconv`](crate::load::fxconv). When neither fits the other column,
//!   the less important one is lost.
//! - An instrument is a list of samples, each covering the notes up to its
//!   "last note". The envelopes, fade-out and vibrato belong to those
//!   samples in the file; the instrument takes the envelopes of its last
//!   sample, and the vibrato, volume and panning go to the samples
//!   themselves.
//!
//! What the data model cannot hold and is therefore dropped:
//!
//! - the high byte of a sample offset above 0xFF00 (libopenmpt keeps it in
//!   a volume-column command the model lacks; the offset's low byte stays);
//! - "set finetune" (`E5x`), which Impulse Tracker has no letter for;
//! - a sample "without default volume" (it plays at the volume in the
//!   file's sample header, or full volume);
//! - channel and pattern names, and the composer (appended to the message
//!   as a line instead).
//!
//! Three things Digitrakker does differently from Impulse Tracker are
//! approximated in the data, since the player has no rules of its own for
//! this format:
//!
//! - Pitch envelopes are 3/8 as deep as Impulse Tracker's, so their values
//!   are scaled towards the centre on load.
//! - A volume envelope that reaches its end holds its last value; only a
//!   key-off starts the fade-out. Envelopes without a loop therefore get one
//!   on their last point, which makes Impulse Tracker's rules do the same.
//! - Pitch slides and vibrato work on periods that do not depend on the
//!   sample's rate: C-5 is always period 856. Impulse Tracker's Amiga
//!   slides give exactly that for a sample whose `c5_speed` is 16726 Hz
//!   (Digitrakker's default, 8363 Hz at C-4) and are off by the ratio for
//!   any other rate, while its linear slides are independent of the rate
//!   but follow a different curve. `linear_slides` stays off when at least
//!   half the samples are within a factor of [`NEAR`] of that rate and none
//!   is further off than a factor of [`FAR`]; otherwise it is switched on.
//! - A tempo below 32 would be a tempo slide to Impulse Tracker, so the
//!   "set tempo" effect is raised to 32 (as OpenMPT does when editing).

use crate::load::chunk::{self, Data, PadBudget};
use crate::load::fxconv::{Cmd, Fx, VOL_OFFSET, combine_effects, pattern_from};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{
    AutoVibrato, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_OFF, Sample, VolCmd,
};

const SIGNATURE: &[u8] = b"DMDL";
const MAX_CHANNELS: usize = 32;
const INFO_SIZE: usize = 91;
const SAMPLE_HEADER_SIZE: usize = 14;
const ENVELOPE_SIZE: usize = 33;
/// The sample rate at C-5 for which Impulse Tracker's Amiga slides equal
/// Digitrakker's.
const NATURAL_C5_SPEED: f64 = 16726.0;
/// Within this factor of it a sample's slides are about right.
const NEAR: f64 = 1.5;
/// Beyond this factor they are badly wrong.
const FAR: f64 = 4.0;

/// The first chunk named `id`, as libopenmpt picks it.
fn find_chunk<'a>(chunks: &[([u8; 2], &'a [u8])], id: &[u8; 2]) -> Option<Data<'a>> {
    chunks.iter().find(|(name, _)| name == id).map(|(_, data)| Data::new(data))
}

/// Loads a Digitrakker module.
pub fn load(data: &[u8]) -> Result<Module> {
    if data.len() < 5 || &data[..4] != SIGNATURE || data[4] >= 0x20 {
        return Err(LoadError::NotThisFormat);
    }
    let version = data[4];

    let mut file = Data::new(&data[5..]);
    let mut chunks: Vec<([u8; 2], &[u8])> = Vec::new();
    while file.can_read(6) {
        let id = [file.u8(), file.u8()];
        let length = file.u32le() as usize;
        chunks.push((id, file.take(length)));
    }

    let mut info = find_chunk(&chunks, b"IN").ok_or(LoadError::Invalid("MDL file without song info"))?;
    let header = info.exact(INFO_SIZE).ok_or(LoadError::Truncated)?;
    let order_count = u16::from_le_bytes([header[52], header[53]]) as usize;
    let restart = u16::from_le_bytes([header[54], header[55]]) as usize;
    let setup = &header[59..91];

    // Channels in use, plus any muted ones that patterns put tracks on.
    let mut channels = setup.iter().rposition(|byte| byte & 0x80 == 0).map_or(0, |last| last + 1);
    if let Some(patterns) = find_chunk(&chunks, b"PA") {
        channels = pattern_channels(patterns, channels, version);
    }
    let channels = channels.clamp(1, MAX_CHANNELS);

    let mut module = Module::new(Format::It);
    module.type_name = "mdl".to_string();
    module.format_name = "Digitrakker".to_string();
    module.tracker = match version {
        0x11 => "Digitrakker 3",
        0x10 => "Digitrakker 2.3",
        0x00 => "Digitrakker 2.0 - 2.2b",
        _ => "Digitrakker",
    }
    .to_string();
    module.title = chunk::padded_text(&header[..32]);
    let composer = chunk::padded_text(&header[32..52]);
    module.channels = channels;
    module.compatible_gxx = true;
    module.global_volume = ((header[56] as u16 + 1) / 2) as u8;
    module.initial_speed = header[57].max(1) as u32;
    module.initial_tempo = header[58].max(4) as u32;
    module.channel_settings = setup[..channels]
        .iter()
        .map(|byte| ChannelSetting {
            pan: ((byte & 0x7F) as u16 * 2).min(255) as u8,
            muted: byte & 0x80 != 0,
            ..ChannelSetting::default()
        })
        .collect();
    if let Some(orders) = info.exact(order_count) {
        module.orders = orders.iter().map(|order| *order as u16).collect();
    }
    module.restart = restart;

    if let Some(text) = find_chunk(&chunks, b"ME") {
        module.message = chunk::message(text.rest(), b'\r');
    }
    if !composer.is_empty() {
        if !module.message.is_empty() {
            module.message.push('\n');
        }
        module.message.push_str(&composer);
    }

    read_samples(&chunks, version, &mut module);
    read_instruments(&chunks, &mut module);
    read_patterns(&chunks, version, &mut module);
    module.linear_slides = !amiga_slides_fit(&module.samples);
    Ok(module)
}

/// Whether Impulse Tracker's Amiga slides are a fair stand-in for
/// Digitrakker's, given the samples' rates (see the module documentation).
fn amiga_slides_fit(samples: &[Sample]) -> bool {
    let within = |sample: &&Sample, factor: f64| {
        let ratio = sample.c5_speed as f64 / NATURAL_C5_SPEED;
        (1.0 / factor..=factor).contains(&ratio)
    };
    let used: Vec<&Sample> = samples.iter().filter(|sample| !sample.data.is_empty()).collect();
    let near = used.iter().filter(|sample| within(sample, NEAR)).count();
    near * 2 >= used.len() && used.iter().all(|sample| within(sample, FAR))
}

/// Widens the channel count to cover every channel a pattern has a track on.
fn pattern_channels(mut patterns: Data, mut channels: usize, version: u8) -> usize {
    let count = patterns.u8();
    for _ in 0..count {
        if channels >= MAX_CHANNELS {
            break;
        }
        let mut pattern_channels = MAX_CHANNELS;
        if version >= 0x10 {
            // Short headers read as zero, as in libopenmpt.
            pattern_channels = patterns.exact(18).map_or(0, |head| head[0] as usize);
        }
        for channel in 0..pattern_channels {
            if patterns.u16le() > 0 && channel >= channels && channel < MAX_CHANNELS {
                channels = channel + 1;
            }
        }
    }
    channels
}

fn read_samples(chunks: &[([u8; 2], &[u8])], version: u8, module: &mut Module) {
    let Some(mut info) = find_chunk(chunks, b"IS") else { return };
    // Without sample data the samples are silent.
    let mut data = find_chunk(chunks, b"SA").unwrap_or_default();
    let mut budget = PadBudget::new();

    let count = info.u8();
    for _ in 0..count {
        let index = info.u8() as usize;
        if index == 0 || !info.can_read(32 + 8 + 2 + 12 + 2) {
            break;
        }
        if module.samples.len() < index {
            module.samples.resize(index, blank_sample());
        }
        let mut sample = blank_sample();
        sample.name = info.padded_text(32);
        sample.filename = info.padded_text(8);
        let c4_speed = if version < 0x10 { info.u16le() as u32 } else { info.u32le() };
        sample.c5_speed = c4_speed.saturating_mul(2);
        let mut length = info.u32le();
        let mut loop_start = info.u32le();
        let loop_length = info.u32le();
        let looped = loop_length != 0;
        let mut loop_end = loop_start.saturating_add(loop_length);
        let volume = info.u8();
        if version < 0x10 {
            sample.volume = scale_volume(volume);
        }
        let flags = info.u8();
        let bits16 = flags & 0x01 != 0;
        if bits16 {
            length /= 2;
            loop_start /= 2;
            loop_end /= 2;
        }
        let length = (length as usize).min(chunk::MAX_SAMPLE_FRAMES);

        if length > 0 {
            if flags & 0x0C != 0 {
                sample.data = unpack_sample(&mut data, length, bits16, &mut budget);
            } else {
                let pcm = Pcm { bits16, ..Pcm::default() };
                sample.data = chunk::read_pcm(&mut data, pcm, length, &mut budget).0;
            }
        }

        let frames = sample.data.len() as u32;
        loop_end = loop_end.min(frames);
        if looped && loop_start < loop_end {
            let kind = if flags & 0x02 != 0 { LoopKind::PingPong } else { LoopKind::Forward };
            sample.loop_ = Loop { kind, start: loop_start, end: loop_end };
        }
        module.samples[index - 1] = sample;
    }
}

fn blank_sample() -> Sample {
    Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() }
}

/// A 0..=255 volume on the model's 0..=64 scale.
fn scale_volume(volume: u8) -> u8 {
    ((volume as u16 + 2) / 4).min(64) as u8
}

/// Unpacks one sample of Digitrakker's compression: a 32-bit size, then a
/// bit stream (lowest bit first) holding, per frame, the low byte as it is
/// (16-bit samples only) and a Huffman-coded delta of the high byte.
///
/// Returns up to `frames` frames. If the stream ends early the rest is
/// silence, within the padding budget.
fn unpack_sample(source: &mut Data, frames: usize, bits16: bool, budget: &mut PadBudget) -> Vec<i16> {
    // As libopenmpt: no sample can be longer than a bit per frame allows.
    let frames = frames.min(source.remaining().saturating_mul(8));
    if !source.can_read(8) {
        return Vec::new();
    }
    let size = source.u32le() as usize;
    if size < 4 {
        // libopenmpt rewinds over the size field in this case.
        source.seek(source.pos() - 4);
        return Vec::new();
    }
    let mut bits = Bits::new(source.take(size));
    // Every frame takes at least five bits.
    let mut out = Vec::with_capacity(frames.min(bits.data.len().saturating_mul(8) / 5 + 1));
    let mut high: u8 = 0;
    while out.len() < frames {
        let Some(frame) = unpack_frame(&mut bits, bits16, &mut high) else { break };
        out.push(frame);
    }
    let length = budget.grant(frames, out.len());
    out.resize(length, 0);
    out
}

fn unpack_frame(bits: &mut Bits, bits16: bool, high: &mut u8) -> Option<i16> {
    let low = if bits16 { bits.read(8)? as u8 } else { 0 };
    let negative = bits.read(1)? != 0;
    let mut delta: u8 = if bits.read(1)? != 0 {
        bits.read(3)? as u8
    } else {
        let mut value: u8 = 8;
        while bits.read(1)? == 0 {
            value = value.wrapping_add(0x10);
        }
        value.wrapping_add(bits.read(4)? as u8)
    };
    if negative {
        delta = !delta;
    }
    *high = high.wrapping_add(delta);
    Some(i16::from_le_bytes([low, *high]))
}

/// A bit stream read from the lowest bit of each byte up.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, pos: 0, buffer: 0, count: 0 }
    }

    /// The next `width` bits (at most 16), or `None` at the end.
    fn read(&mut self, width: u32) -> Option<u32> {
        while self.count < width {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buffer |= (byte as u32) << self.count;
            self.count += 8;
        }
        let value = self.buffer & ((1 << width) - 1);
        self.buffer >>= width;
        self.count -= width;
        Some(value)
    }
}

/// The 64 envelope slots of a `VE`, `PE` or `FE` chunk; empty if the chunk
/// is missing.
fn read_envelopes<'a>(chunks: &[([u8; 2], &'a [u8])], id: &[u8; 2]) -> Vec<Option<&'a [u8]>> {
    let Some(mut chunk) = find_chunk(chunks, id) else { return Vec::new() };
    if !chunk.can_read(1) {
        return Vec::new();
    }
    let mut envelopes = vec![None; 64];
    let count = chunk.u8();
    for _ in 0..count {
        let Some(envelope) = chunk.exact(ENVELOPE_SIZE) else { break };
        if envelope[0] < 64 {
            envelopes[envelope[0] as usize] = Some(envelope);
        }
    }
    envelopes
}

/// Applies a sample header's envelope reference to an instrument envelope.
/// `scale` maps each stored value.
fn copy_envelope(target: &mut Envelope, flags: u8, envelopes: &[Option<&[u8]>], scale: fn(u8) -> u8) {
    if let Some(slot) = envelopes.get((flags & 0x3F) as usize) {
        *target = Envelope::default();
        // An unused slot is an envelope without points.
        if let Some(stored) = slot {
            let nodes = &stored[1..31];
            let (env_flags, loop_points) = (stored[31], stored[32]);
            let mut tick: u16 = 0;
            for (index, node) in nodes.chunks_exact(2).enumerate() {
                if node[0] == 0 {
                    break;
                }
                if index > 0 {
                    tick += node[0] as u16;
                }
                target.points.push(EnvelopePoint { tick, value: scale(node[1].min(64)) });
            }
            if let Some(last) = target.points.len().checked_sub(1) {
                let last = last as u8;
                if env_flags & 0x10 != 0 {
                    let point = (env_flags & 0x0F).min(last);
                    target.sustain = Some((point, point));
                }
                if env_flags & 0x20 != 0 {
                    let end = (loop_points >> 4).min(last);
                    target.loop_ = Some(((loop_points & 0x0F).min(end), end));
                }
            }
        }
    }
    target.enabled = flags & 0x80 != 0 && !target.points.is_empty();
}

/// Digitrakker's pitch envelope spans 3/8 of Impulse Tracker's range.
fn scale_pitch(value: u8) -> u8 {
    let offset = (value as i32 - 32) * 3;
    (32 + (offset + if offset >= 0 { 4 } else { -4 }) / 8) as u8
}

fn read_instruments(chunks: &[([u8; 2], &[u8])], module: &mut Module) {
    let Some(mut chunk) = find_chunk(chunks, b"II") else { return };
    let volume_envelopes = read_envelopes(chunks, b"VE");
    let panning_envelopes = read_envelopes(chunks, b"PE");
    let pitch_envelopes = read_envelopes(chunks, b"FE");

    let count = chunk.u8();
    for _ in 0..count {
        let (Some(number), sample_count) = (chunk.exact(1).map(|b| b[0] as usize), chunk.u8() as usize) else { break };
        let size = 32 + SAMPLE_HEADER_SIZE * sample_count;
        if number == 0 || !chunk.can_read(size) {
            chunk.skip(size);
            continue;
        }
        if module.instruments.len() < number {
            module.instruments.resize(number, Instrument::default());
        }
        let mut instrument = Instrument { name: chunk.padded_text(32), ..Instrument::default() };
        let mut first_note = 0usize;
        for _ in 0..sample_count {
            let Some(header) = chunk.exact(SAMPLE_HEADER_SIZE) else { break };
            let sample_number = header[0] as usize;
            if sample_number == 0 || sample_number > module.samples.len() {
                continue;
            }
            let last_note = header[1].min(127) as usize;
            for entry in instrument.keymap.iter_mut().take(last_note + 1).skip(first_note) {
                entry.1 = sample_number as u8;
            }
            first_note = last_note + 1;

            copy_envelope(&mut instrument.volume_envelope, header[3], &volume_envelopes, |value| value);
            let envelope = &mut instrument.volume_envelope;
            if envelope.enabled && envelope.loop_.is_none() {
                // Hold the last value instead of fading at the end.
                let last = (envelope.points.len() - 1) as u8;
                envelope.loop_ = Some((last, last));
            }
            copy_envelope(&mut instrument.panning_envelope, header[5], &panning_envelopes, |value| value);
            copy_envelope(&mut instrument.pitch_envelope, header[13], &pitch_envelopes, scale_pitch);
            let fadeout = u16::from_le_bytes([header[6], header[7]]) as u32;
            // libopenmpt halves it into its own unit, which counts double.
            instrument.fadeout = fadeout.div_ceil(2) * 2;

            let sample = &mut module.samples[sample_number - 1];
            if header[3] & 0x40 != 0 {
                sample.volume = scale_volume(header[2]);
            }
            if header[5] & 0x40 != 0 {
                sample.panning = Some((header[4] as u16 * 2).min(254) as u8);
            }
            let depth = ((header[9] as u16 + 3) / 4) as u8;
            let sweep = match header[10] {
                0 => 255,
                // Converted to Impulse Tracker's "rate of increase".
                sweep => ((depth as u32 * 256 + sweep as u32 / 2) / sweep as u32).min(255) as u8,
            };
            // Sine, ramp down, square, sine.
            let waveform = [0, 1, 2, 0][(header[11] & 3) as usize];
            sample.vibrato = AutoVibrato { waveform, sweep, depth, rate: header[8] };
        }
        module.instruments[number - 1] = instrument;
    }
    module.use_instruments = !module.instruments.is_empty();
}

fn read_patterns(chunks: &[([u8; 2], &[u8])], version: u8, module: &mut Module) {
    let mut tracks: Vec<&[u8]> = vec![&[]];
    if let Some(mut chunk) = find_chunk(chunks, b"TR") {
        let count = chunk.u16le();
        for _ in 0..count {
            let length = chunk.u16le() as usize;
            tracks.push(chunk.take(length));
        }
    }

    let Some(mut chunk) = find_chunk(chunks, b"PA") else { return };
    let channels = module.channels;
    let count = chunk.u8();
    for _ in 0..count {
        let (mut pattern_channels, mut rows) = (MAX_CHANNELS, 64);
        if version >= 0x10 {
            match chunk.exact(18) {
                Some(head) => (pattern_channels, rows) = (head[0] as usize, head[1] as usize + 1),
                None => (pattern_channels, rows) = (0, 1),
            }
        }
        let mut cmds = vec![Cmd::default(); rows * channels];
        for channel in 0..pattern_channels {
            let track = chunk.u16le() as usize;
            if track == 0 || track >= tracks.len() || channel >= channels {
                continue;
            }
            unpack_track(tracks[track], rows, |row| row * channels + channel, &mut cmds);
        }
        module.patterns.push(pattern_from(&cmds, rows, Format::It));
    }
}

/// Unpacks one track into the cells `at(row)` of a pattern.
fn unpack_track(track: &[u8], rows: usize, at: impl Fn(usize) -> usize, cmds: &mut [Cmd]) {
    let mut track = Data::new(track);
    let mut row = 0;
    while row < rows && track.can_read(1) {
        let byte = track.u8();
        let x = (byte >> 2) as usize;
        match byte & 3 {
            // Empty rows.
            0 => row += x + 1,
            // The previous row again, x + 1 times.
            1 => {
                if row > 0 {
                    let previous = cmds[at(row - 1)];
                    for _ in 0..=x {
                        if row >= rows {
                            break;
                        }
                        cmds[at(row)] = previous;
                        row += 1;
                    }
                }
            }
            // A copy of row x.
            2 => {
                if row > x {
                    cmds[at(row)] = cmds[at(x)];
                }
                row += 1;
            }
            _ => {
                let cmd = &mut cmds[at(row)];
                if x & 0x01 != 0 {
                    let note = track.u8();
                    cmd.note = if note > 120 { NOTE_OFF } else { note };
                }
                if x & 0x02 != 0 {
                    cmd.instrument = track.u8();
                }
                let volume = if x & 0x04 != 0 { track.u8() } else { 0 };
                let effects = if x & 0x08 != 0 { track.u8() } else { 0 };
                let param1 = if x & 0x10 != 0 { track.u8() } else { 0 };
                let param2 = if x & 0x20 != 0 { track.u8() } else { 0 };
                import_commands(cmd, volume, effects & 0x0F, effects >> 4, param1, param2);
                row += 1;
            }
        }
    }
}

/// Translates one Digitrakker effect. `command` is 0..=15 for the effects
/// either column can hold (1..=6 being the first column's own) and 16..=21
/// for the second column's `G`..`L`.
fn convert_command(command: u8, mut param: u8) -> (Fx, u8) {
    let mut fx = match command {
        0x01 => Fx::PortaUp,
        0x02 => Fx::PortaDown,
        0x03 => Fx::TonePorta,
        0x04 => Fx::Vibrato,
        0x05 => Fx::Arpeggio,
        0x07 => Fx::Tempo,
        0x08 => Fx::Panning8,
        0x09 | 0x0E => Fx::S3mCmdEx,
        0x0B => Fx::PositionJump,
        0x0C => Fx::GlobalVolume,
        0x0D => Fx::PatternBreak,
        0x0F => Fx::Speed,
        0x10 | 0x11 => Fx::VolumeSlide,
        0x12 => Fx::Retrig,
        0x13 => Fx::Tremolo,
        0x14 => Fx::Tremor,
        _ => Fx::None,
    };
    match command {
        // Below 32 Impulse Tracker would slide the tempo instead.
        0x07 => param = param.max(0x20),
        0x08 => param = (param & 0x7F) * 2,
        // Set envelope: there is one of each kind, so switch that on.
        0x09 => match param {
            0x00..=0x3F => param = 0x78,
            0x40..=0x7F => param = 0x7A,
            0x80..=0xBF => param = 0x7C,
            _ => fx = Fx::None,
        },
        0x0C => param = ((param as u16 + 1) / 2) as u8,
        // Binary-coded decimal.
        0x0D => param = 10 * (param >> 4) + (param & 0x0F),
        0x0E => {
            let low = param & 0x0F;
            match param >> 4 {
                // Unused, unused, and the sample's loop type.
                0x0 | 0x3 | 0x8 => fx = Fx::None,
                0x1 => (fx, param) = (Fx::PanningSlide, (low.min(0x0E) << 4) | 0x0F),
                0x2 => (fx, param) = (Fx::PanningSlide, 0xF0 | low.min(0x0E)),
                0x4 => param = 0x30 | low,
                0x5 => (fx, param) = (Fx::Finetune, (low << 4) ^ 0x80),
                0x6 => param = 0xB0 | low,
                0x7 => param = 0x40 | low,
                0x9 => (fx, param) = (Fx::Retrig, low),
                0xA => (fx, param) = (Fx::GlobalVolSlide, 0xF0 & ((low + 1) << 3)),
                0xB => (fx, param) = (Fx::GlobalVolSlide, (low + 1) >> 1),
                // The offset is finished by `import_commands`.
                0xF => fx = Fx::Offset,
                // Note cut, note delay and pattern delay are the same.
                _ => {}
            }
        }
        // Slide up: plain slides are four times finer than elsewhere, E0..EF
        // is an extra-fine slide and F0..FF a fine one.
        0x10 => {
            param = match param {
                0x00..=0xDF => (param >> 2).min(0x0F) << 4,
                0xE0..=0xEF => ((param & 0x0F) << 2) | 0x0F,
                _ => (param << 4) | 0x0F,
            }
        }
        0x11 => {
            param = match param {
                0x00..=0xDF => (param >> 2).min(0x0F),
                0xE0..=0xEF => ((param & 0x0F) >> 2) | 0xF0,
                _ => param,
            }
        }
        _ => {}
    }
    (fx, param)
}

/// Fits a cell's volume and two effects into the volume and effect columns.
fn import_commands(cmd: &mut Cmd, volume: u8, command1: u8, mut command2: u8, param1: u8, param2: u8) {
    // The second column's 1..=6 are its own effects G..L.
    if (1..=6).contains(&command2) {
        command2 += 15;
    }
    let (mut e1, mut p1) = convert_command(command1, param1);
    let (mut e2, mut p2) = convert_command(command2, param2);

    // `EFy -xx` starts the sample at yxx00: the offset takes its low byte
    // from the other column's parameter, which that column's own effect, if
    // any, uses as well.
    let mut offset = None;
    let mut other = Fx::None;
    if e1 == Fx::Offset {
        offset = Some(((p1 as u32 & 0x0F) << 8) | p2 as u32);
        p1 = if p1 & 0x0F != 0 { 0xFF } else { p2 };
        if e2 == Fx::Offset {
            e2 = Fx::None;
        } else {
            other = e2;
        }
    } else if e2 == Fx::Offset {
        offset = Some((p2 as u32 & 0x0F) << 8);
        p2 = if p2 & 0x0F != 0 { 0xFF } else { 0 };
        other = e1;
    }
    if let Some(offset) = offset
        && offset > 0xFF
        && other.weight() < Fx::Offset.weight()
    {
        cmd.set_fx(Fx::Offset, offset as u8);
        cmd.vol_cmd = VOL_OFFSET;
        cmd.vol = (offset >> 8) as u8;
        return;
    }

    if volume != 0 {
        cmd.set_vol(VolCmd::Volume, ((volume as u16 + 2) / 4) as u8);
    }
    combine_effects(&mut e1, &mut p1, &mut e2, &mut p2);

    if e1 == Fx::None || (e1 == e2 && e1 != Fx::S3mCmdEx) {
        // Digitrakker runs the columns left to right, so of two identical
        // effects the second wins.
        cmd.set_fx(e2, p2);
    } else if e2 == Fx::None {
        cmd.set_fx(e1, p1);
    } else if volume == 0 {
        cmd.fill_in_two(e1, p1, e2, p2, false);
    } else if e1.weight() > e2.weight() {
        cmd.set_fx(e1, p1);
    } else {
        cmd.set_fx(e2, p2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::LoopKind;

    fn chunk(id: &[u8; 2], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    fn info(orders: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; INFO_SIZE];
        body[..4].copy_from_slice(b"Song");
        body[32..36].copy_from_slice(b"Anne");
        body[52] = orders.len() as u8;
        body[56] = 255;
        body[57] = 5;
        body[58] = 140;
        for (channel, setup) in body[59..91].iter_mut().enumerate() {
            *setup = if channel < 2 { 0x20 + channel as u8 * 0x40 } else { 0x80 };
        }
        body.extend_from_slice(orders);
        body.extend_from_slice(&[b' '; 16]);
        chunk(b"IN", &body)
    }

    /// A version 1.1 module: one instrument over two samples (the second
    /// packed), one pattern of four rows on two channels.
    fn tiny() -> Vec<u8> {
        let mut file = b"DMDL\x11".to_vec();
        file.extend(info(&[0, 0]));
        file.extend(chunk(b"ME", b"line one\rline two\0"));

        // Track 1: note, instrument, volume and one effect, then two empty
        // rows. Track 2: an empty row, then a cell with two effects and both
        // parameters (panning in the first column, tempo in the second).
        let track1 = [0x03 | (0x1F << 2), 61, 1, 128, 0x0F, 3, 1 << 2];
        let track2 = [0x00, 0x03 | (0x38 << 2), 0x78, 0x18, 0x90];
        let mut tracks = 2u16.to_le_bytes().to_vec();
        for track in [&track1[..], &track2[..]] {
            tracks.extend_from_slice(&(track.len() as u16).to_le_bytes());
            tracks.extend_from_slice(track);
        }
        file.extend(chunk(b"TR", &tracks));

        let mut patterns = vec![1u8, 2, 3];
        patterns.extend_from_slice(b"pattern name\0\0\0\0");
        patterns.extend_from_slice(&[1, 0, 2, 0]);
        file.extend(chunk(b"PA", &patterns));

        let mut instruments = vec![1u8, 1, 2];
        instruments.extend_from_slice(&[b' '; 32]);
        instruments[3..7].copy_from_slice(b"Lead");
        // Sample 1 up to note 59 with volume and envelope 2; sample 2 above.
        instruments.extend_from_slice(&[1, 59, 200, 0xC2, 0x40, 0x40, 0x10, 0, 3, 8, 16, 1, 0, 0]);
        instruments.extend_from_slice(&[2, 119, 0, 0x82, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        file.extend(chunk(b"II", &instruments));

        let mut envelope = vec![2u8];
        envelope.extend_from_slice(&[1, 0, 4, 63, 8, 20]);
        envelope.resize(31, 0);
        envelope.extend_from_slice(&[0x11, 0x00]);
        let mut envelopes = vec![1u8];
        envelopes.extend(envelope);
        file.extend(chunk(b"VE", &envelopes));

        let mut samples = vec![2u8];
        for (number, length, loop_start, loop_length, flags) in [(1u8, 4u32, 1u32, 2u32, 2u8), (2, 3, 0, 0, 4)] {
            samples.push(number);
            samples.extend_from_slice(&[b' '; 40]);
            samples.extend_from_slice(&11025u32.to_le_bytes());
            samples.extend_from_slice(&length.to_le_bytes());
            samples.extend_from_slice(&loop_start.to_le_bytes());
            samples.extend_from_slice(&loop_length.to_le_bytes());
            samples.extend_from_slice(&[0, flags]);
        }
        file.extend(chunk(b"IS", &samples));

        let mut data = vec![1u8, 2, 0xFF, 0x80];
        // Packed, lowest bit first: +1 as sign 0, short 1, value 1; -2 as
        // sign 1, short 1, value 1 (complemented); +8 as sign 0, short 0,
        // stop bit 1, value 0.
        data.extend_from_slice(&4u32.to_le_bytes());
        data.extend_from_slice(&[0b1110_0110, 0b0001_0000, 0, 0]);
        file.extend(chunk(b"SA", &data));
        file
    }

    #[test]
    fn loads_a_tiny_module() {
        let module = load(&tiny()).unwrap();
        assert_eq!(module.format, Format::It);
        assert_eq!(module.type_name, "mdl");
        assert_eq!(module.tracker, "Digitrakker 3");
        assert_eq!(module.title, "Song");
        assert_eq!(module.message, "line one\nline two\nAnne");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![0, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (5, 140, 128));
        assert_eq!(module.channel_settings[0].pan, 0x40);
        assert_eq!(module.channel_settings[1].pan, 0xC0);

        assert_eq!(module.samples.len(), 2);
        let first = &module.samples[0];
        assert_eq!(first.data, vec![0x100, 0x200, -0x100, -0x8000]);
        assert_eq!(first.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 3 });
        assert_eq!((first.c5_speed, first.volume, first.panning), (22050, 50, Some(0x80)));
        assert_eq!(first.vibrato, AutoVibrato { waveform: 1, sweep: 32, depth: 2, rate: 3 });
        let second = &module.samples[1];
        assert_eq!(second.data, vec![0x100, -0x100, 0x700]);
        assert_eq!((second.volume, second.panning), (64, None));

        assert!(module.use_instruments);
        let lead = &module.instruments[0];
        assert_eq!(lead.name, "Lead");
        assert_eq!((lead.keymap[59], lead.keymap[60], lead.keymap[119]), ((60, 1), (61, 2), (120, 2)));
        assert_eq!(lead.fadeout, 16);
        assert!(lead.volume_envelope.enabled);
        let points: Vec<(u16, u8)> = lead.volume_envelope.points.iter().map(|p| (p.tick, p.value)).collect();
        assert_eq!(points, vec![(0, 0), (4, 63), (12, 20)]);
        assert_eq!(lead.volume_envelope.sustain, Some((1, 1)));
        // The end of the envelope holds.
        assert_eq!(lead.volume_envelope.loop_, Some((2, 2)));
        // 22050 Hz at C-5 is close enough to Digitrakker's own rate.
        assert!(!module.linear_slides);

        assert_eq!(module.patterns.len(), 1);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (4, 8));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 32));
        assert_eq!((cell.effect, cell.param), (1, 3));
        // Tempo in the effect column, panning moved to the volume column.
        let cell = pattern.cells[3];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::Panning, 12, 20, 0x90));
        assert!(pattern.cells[2].is_empty());
    }

    #[test]
    fn effect_translation() {
        assert_eq!(convert_command(0x0D, 0x32), (Fx::PatternBreak, 32));
        assert_eq!(convert_command(0x0E, 0x1F), (Fx::PanningSlide, 0xEF));
        assert_eq!(convert_command(0x0E, 0xC3), (Fx::S3mCmdEx, 0xC3));
        assert_eq!(convert_command(0x0E, 0x65), (Fx::S3mCmdEx, 0xB5));
        assert_eq!(convert_command(0x09, 0x45), (Fx::S3mCmdEx, 0x7A));
        assert_eq!(convert_command(0x10, 0x20), (Fx::VolumeSlide, 0x80));
        assert_eq!(convert_command(0x10, 0xF3), (Fx::VolumeSlide, 0x3F));
        assert_eq!(convert_command(0x11, 0xE8), (Fx::VolumeSlide, 0xF2));
        assert_eq!(convert_command(0x16, 1), (Fx::None, 1));
        assert_eq!(convert_command(0x07, 4), (Fx::Tempo, 0x20));

        // Vibrato and a volume slide without parameter merge.
        let mut cmd = Cmd::default();
        import_commands(&mut cmd, 0, 4, 1, 0, 0x10);
        assert_eq!((cmd.fx, cmd.param), (Fx::VibratoVol, 0x40));
        // An offset with a high part takes both columns.
        let mut cmd = Cmd::default();
        import_commands(&mut cmd, 0, 0x0E, 0, 0xF1, 0x23);
        assert_eq!((cmd.fx, cmd.param, cmd.vol_cmd, cmd.vol), (Fx::Offset, 0x23, VOL_OFFSET, 1));
        // With a volume, only the weightier effect stays.
        let mut cmd = Cmd::default();
        import_commands(&mut cmd, 255, 1, 0x0F, 0x10, 6);
        assert_eq!((cmd.vol_cmd, cmd.vol, cmd.fx, cmd.param), (1, 64, Fx::Speed, 6));
    }

    #[test]
    fn slide_mode_follows_the_sample_rates() {
        let sample = |c5_speed| Sample { data: vec![0; 4], c5_speed, ..Sample::default() };
        assert!(amiga_slides_fit(&[]));
        assert!(amiga_slides_fit(&[sample(16726), sample(22050)]));
        // One sample somewhat off among natural ones is tolerated.
        assert!(amiga_slides_fit(&[sample(16726), sample(16726), sample(44100)]));
        assert!(!amiga_slides_fit(&[sample(16726), sample(44100), sample(48000)]));
        assert!(!amiga_slides_fit(&[sample(16726), sample(16726), sample(88200)]));
        // Samples without data do not count.
        assert!(amiga_slides_fit(&[sample(16726), Sample { c5_speed: 200_000, ..Sample::default() }]));
    }

    #[test]
    fn pitch_envelope_scaling() {
        assert_eq!(scale_pitch(32), 32);
        assert_eq!(scale_pitch(64), 44);
        assert_eq!(scale_pitch(0), 20);
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"DMDL").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"DMDL\x20rest").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 64]).unwrap_err(), LoadError::NotThisFormat);
        // The signature alone is not a song.
        assert!(load(b"DMDL\x11").is_err());
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        let file = tiny();
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
        // Without its sample data the samples are silent, not missing.
        let cut = file.len() - 14;
        let module = load(&file[..cut]).unwrap();
        assert_eq!(module.samples.len(), 2);
        assert_eq!(module.samples[0].data, vec![0; 4]);
    }

    #[test]
    fn packed_samples_cannot_balloon() {
        let mut budget = PadBudget::new();
        // A stream of zero bits never finishes its first frame.
        let mut stream = 16u32.to_le_bytes().to_vec();
        stream.extend_from_slice(&[0; 16]);
        let mut source = Data::new(&stream);
        let out = unpack_sample(&mut source, usize::MAX, false, &mut budget);
        assert_eq!(out.len(), stream.len() * 8);
        assert!(out.iter().all(|frame| *frame == 0));
    }
}
