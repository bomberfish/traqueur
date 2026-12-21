//! Galaxy Sound System modules: Jazz Jackrabbit 2's `.j2b` and the RIFF
//! files inside.
//!
//! A `.j2b` file is a 24-byte `MUSE` header (magic number, sizes, CRC-32)
//! around a zlib stream. Inside is a RIFF file of form `AMFF` (the old
//! version) or `AM  ` (the new one), which also occur bare. Their chunks:
//! `MAIN` (old) or `INIT` (new) for the song header and channel panning,
//! `ORDR` the order list, one `PATT` per pattern, and the instruments with
//! their samples inside: `INST` chunks in the old version, nested `RIFF`
//! chunks of form `AI  ` holding `RIFF` chunks of form `AS  ` in the new.
//!
//! The song plays by Impulse Tracker's rules with "old effects" and
//! "compatible Gxx", as in libopenmpt. Effects are a superset of
//! FastTracker's, translated as libopenmpt does. Impulse Tracker has no
//! letter for two of them: "key off at tick" becomes a delayed note-off
//! when the cell has no note of its own and is dropped otherwise, and "set
//! envelope position" is dropped.
//!
//! All samples go to `Module::samples` in file order and the instruments'
//! keymaps hold the resulting numbers. Auto-vibrato is the instrument's in
//! the file and is copied to each of its samples.
//!
//! libopenmpt rejects a `.j2b` whose sizes or checksum are wrong or whose
//! stream is incomplete. Here such a file loads as far as its contents can
//! be decompressed, with a warning.

use crate::load::chunk::{self, Data, PadBudget};
use crate::load::fxconv::{Cmd, Fx, pattern_from};
use crate::load::inflate;
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{
    AutoVibrato, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Module, NOTE_FADE, NOTE_NONE, NOTE_OFF,
    ORDER_END, ORDER_SKIP, Pattern, Sample, VolCmd,
};

const MUSE_HEADER_SIZE: usize = 24;
/// The most a `.j2b` may decompress to, whatever its header says.
const MAX_UNPACKED: usize = 64 << 20;
/// DEFLATE cannot expand by more than this factor.
const MAX_RATIO: usize = 1032;
const MAIN_SIZE: usize = 73;
const MAX_CHANNELS: usize = 192;
const MAX_INSTRUMENTS: usize = 255;
/// Keymaps hold the sample number in a byte.
const MAX_SAMPLES: usize = 255;
const MAX_ROWS: usize = 256;
/// Cells over all patterns; beyond it further patterns are left out.
const MAX_TOTAL_CELLS: usize = 2 << 20;

const SAMPLE_16BIT: u16 = 0x04;
const SAMPLE_LOOP: u16 = 0x08;
const SAMPLE_PING_PONG: u16 = 0x10;
const SAMPLE_PANNING: u16 = 0x20;

/// Loads a `.j2b` file or a bare Galaxy Sound System RIFF file.
pub fn load(data: &[u8]) -> Result<Module> {
    if data.len() >= 8 && &data[..4] == b"MUSE" && (&data[4..8] == b"\xDE\xAD\xBE\xAF" || &data[4..8] == b"\xDE\xAD\xBA\xBE") {
        return load_muse(data);
    }
    load_riff(data)
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn load_muse(data: &[u8]) -> Result<Module> {
    let Some(header) = data.get(..MUSE_HEADER_SIZE) else { return Err(LoadError::Truncated) };
    let file_length = u32_at(header, 8) as usize;
    let checksum = u32_at(header, 12);
    let packed_length = u32_at(header, 16) as usize;
    let unpacked_length = u32_at(header, 20) as usize;
    let packed = &data[MUSE_HEADER_SIZE..];
    let packed = &packed[..packed.len().min(packed_length)];
    if packed.is_empty() {
        return Err(LoadError::Truncated);
    }
    let limit = unpacked_length.min(packed.len().saturating_mul(MAX_RATIO)).min(MAX_UNPACKED);
    let Some(unpacked) = inflate::zlib(packed, limit) else { return Err(LoadError::Invalid("J2B data is not a zlib stream")) };
    let intact = unpacked.complete
        && unpacked.data.len() == unpacked_length
        && packed.len() == packed_length
        && file_length == data.len()
        && inflate::crc32(packed) == checksum;
    let mut module = match load_riff(&unpacked.data) {
        Err(LoadError::NotThisFormat) => return Err(LoadError::Invalid("J2B file without a module inside")),
        result => result?,
    };
    if !intact {
        module.warnings.push("The file is damaged or cut short.".to_string());
    }
    Ok(module)
}

type Chunks<'a> = Vec<([u8; 4], &'a [u8])>;

/// Splits a chunk list. With `aligned`, chunks start at even offsets.
fn read_chunks<'a>(mut data: Data<'a>, aligned: bool) -> Chunks<'a> {
    let mut chunks = Vec::new();
    while data.can_read(8) {
        let id = [data.u8(), data.u8(), data.u8(), data.u8()];
        let length = data.u32le() as usize;
        chunks.push((id, data.take(length)));
        if aligned && length % 2 != 0 {
            data.skip(1);
        }
    }
    chunks
}

fn load_riff(data: &[u8]) -> Result<Module> {
    if data.len() < 12 || &data[..4] != b"RIFF" || (u32_at(data, 4) as usize) < 8 + MAIN_SIZE {
        return Err(LoadError::NotThisFormat);
    }
    let new = match &data[8..12] {
        b"AMFF" => false,
        b"AM  " => true,
        _ => return Err(LoadError::NotThisFormat),
    };
    let chunks = read_chunks(Data::new(&data[12..]), new);
    let find = |id: &[u8; 4]| chunks.iter().find(|(name, _)| name == id).map(|(_, body)| Data::new(body));

    let Some(mut main) = find(if new { b"INIT" } else { b"MAIN" }) else {
        return Err(LoadError::Invalid("Galaxy module without a song header"));
    };
    let header = main.exact(MAIN_SIZE).ok_or(LoadError::Truncated)?;
    let channels = header[65] as usize;
    if channels < 1 {
        return Err(LoadError::Invalid("Galaxy module without channels"));
    }
    if !main.can_read(channels) {
        return Err(LoadError::Truncated);
    }
    let channels = channels.min(MAX_CHANNELS);

    let mut module = Module::new(Format::It);
    module.type_name = "j2b".to_string();
    module.format_name =
        if new { "Galaxy Sound System (new version)" } else { "Galaxy Sound System (old version)" }.to_string();
    module.title = Data::new(&header[..64]).text(64);
    module.channels = channels;
    module.old_effects = true;
    module.compatible_gxx = true;
    module.linear_slides = header[64] & 0x01 == 0;
    module.initial_speed = if header[66] == 0 { 6 } else { header[66] as u32 };
    module.initial_tempo = if header[67] == 0 { 125 } else { header[67] as u32 };
    module.global_volume = header[72].min(128);
    module.channel_settings = (0..channels)
        .map(|_| {
            let pan = main.u8() as u32;
            // A panning beyond the range mutes the channel.
            let (limit, scale) = if new { (128, 2) } else { (127, 4) };
            if pan > limit {
                ChannelSetting { muted: true, ..ChannelSetting::default() }
            } else {
                ChannelSetting { pan: (pan * scale).min(255) as u8, ..ChannelSetting::default() }
            }
        })
        .collect();

    if let Some(mut orders) = find(b"ORDR") {
        // The count is stored less one, in a byte that wraps.
        let count = orders.u8().wrapping_add(1) as usize;
        if let Some(orders) = orders.exact(count) {
            module.orders = orders
                .iter()
                .map(|order| match order {
                    0xFF => ORDER_END,
                    0xFE => ORDER_SKIP,
                    pattern => *pattern as u16,
                })
                .collect();
        }
    }

    read_patterns(&chunks, new, &mut module);
    if new {
        read_new_instruments(&chunks, &mut module);
    } else {
        read_old_instruments(&chunks, &mut module);
    }
    module.use_instruments = !module.instruments.is_empty();
    chunk::drop_missing_samples(&mut module);
    Ok(module)
}

fn read_patterns(chunks: &Chunks, new: bool, module: &mut Module) {
    let channels = module.channels;
    let pattern_chunks: Vec<&[u8]> = chunks.iter().filter(|(name, _)| name == b"PATT").map(|(_, body)| *body).collect();
    let keep = pattern_chunks.len();
    let mut slots: Vec<Option<Pattern>> = vec![None; keep];
    let mut highest = 0;
    let mut total_cells = 0usize;
    for body in pattern_chunks {
        let mut body = Data::new(body);
        let index = body.u8() as usize;
        let size = body.u32le() as usize;
        let mut packed = body.sub(size);
        highest = highest.max(index);
        if packed.remaining() == 0 || matches!(slots.get(index), Some(Some(_))) {
            continue;
        }
        let rows = (packed.u8() as usize + 1).min(MAX_ROWS);
        total_cells += rows * channels;
        if total_cells > MAX_TOTAL_CELLS {
            module.warnings.push("Too much pattern data; some patterns were left out.".to_string());
            break;
        }
        let mut cmds = vec![Cmd::default(); rows * channels];
        unpack_pattern(packed, rows, channels, new, &mut cmds);
        if slots.len() <= index {
            slots.resize(index + 1, None);
        }
        slots[index] = Some(pattern_from(&cmds, rows, Format::It));
    }
    // Gaps below the highest pattern play as 64 empty rows.
    for slot in slots.iter_mut().take(highest) {
        if slot.is_none() && total_cells + 64 * channels <= MAX_TOTAL_CELLS {
            total_cells += 64 * channels;
            *slot = Some(Pattern { rows: 64, cells: vec![Default::default(); 64 * channels] });
        }
    }
    chunk::store_patterns(module, slots, keep);
}

fn unpack_pattern(mut data: Data, rows: usize, channels: usize, new: bool, cmds: &mut [Cmd]) {
    const EFFECTS: [Fx; 26] = [
        Fx::Arpeggio,
        Fx::PortaUp,
        Fx::PortaDown,
        Fx::TonePorta,
        Fx::Vibrato,
        Fx::TonePortaVol,
        Fx::VibratoVol,
        Fx::Tremolo,
        Fx::Panning8,
        Fx::Offset,
        Fx::VolumeSlide,
        Fx::PositionJump,
        Fx::Volume,
        Fx::PatternBreak,
        Fx::ModCmdEx,
        Fx::Tempo,
        Fx::GlobalVolume,
        Fx::GlobalVolSlide,
        Fx::KeyOff,
        Fx::SetEnvPosition,
        Fx::ChannelVolume,
        Fx::ChannelVolSlide,
        Fx::PanningSlide,
        Fx::Retrig,
        Fx::Tremor,
        Fx::XFinePorta,
    ];
    let mut row = 0;
    while row < rows && data.can_read(1) {
        let flags = data.u8();
        if flags == 0 {
            row += 1;
            continue;
        }
        if flags & 0xE0 == 0 {
            continue;
        }
        let cmd = &mut cmds[row * channels + ((flags & 0x1F) as usize).min(channels - 1)];
        let mut key_off = None;
        if flags & 0x80 != 0 {
            let pair = data.exact(2).unwrap_or(&[0, 0]);
            let (param, command) = (pair[0], pair[1]);
            cmd.set_fx(EFFECTS.get(command as usize).copied().unwrap_or(Fx::None), param);
            match cmd.fx {
                Fx::Arpeggio if param == 0 => cmd.fx = Fx::None,
                Fx::Volume => {
                    if cmd.vol_cmd == 0 && flags & 0x20 == 0 {
                        cmd.set_vol(VolCmd::Volume, param.min(64));
                        cmd.set_fx(Fx::None, param);
                    }
                }
                // Up wins over down.
                Fx::TonePortaVol | Fx::VibratoVol | Fx::VolumeSlide | Fx::GlobalVolSlide | Fx::PanningSlide => {
                    if param & 0xF0 != 0 {
                        cmd.param &= 0xF0;
                    }
                }
                Fx::Panning8 => {
                    if param <= 0x80 {
                        cmd.param = param.saturating_mul(2);
                    } else if param == 0xA4 {
                        cmd.set_fx(Fx::S3mCmdEx, 0x91);
                    }
                }
                Fx::PatternBreak => cmd.param = (param >> 4) * 10 + (param & 0x0F),
                Fx::ModCmdEx => {
                    // As FastTracker's extended effects; a note cut may
                    // come out, which a note in this cell then replaces.
                    let mut scratch = Cmd { fx: Fx::ModCmdEx, param, ..Cmd::default() };
                    scratch.xm_to_it();
                    cmd.set_fx(scratch.fx, scratch.param);
                    if scratch.note != NOTE_NONE {
                        cmd.note = scratch.note;
                    }
                }
                Fx::Tempo if param <= 0x1F => cmd.fx = Fx::Speed,
                Fx::XFinePorta => {
                    match param & 0xF0 {
                        0x10 => cmd.fx = Fx::PortaUp,
                        0x20 => cmd.fx = Fx::PortaDown,
                        _ => {}
                    }
                    cmd.param = (param & 0x0F) | 0xE0;
                }
                Fx::KeyOff => key_off = Some(param),
                _ => {}
            }
        }
        if flags & 0x40 != 0 {
            let pair = data.exact(2).unwrap_or(&[0, 0]);
            cmd.instrument = pair[0];
            cmd.note = match pair[1] {
                0x80 => NOTE_OFF,
                0x81..=0xFF => NOTE_FADE,
                note @ 0..=120 => note,
                _ => NOTE_NONE,
            };
        }
        if flags & 0x20 != 0 {
            let volume = data.u8();
            let volume = if new { (volume as u32 * 64 / 127) as u8 } else { volume };
            cmd.set_vol(VolCmd::Volume, volume.min(64));
        }
        // Impulse Tracker has no "key off at tick": without a note of its
        // own the cell gets a delayed note-off instead.
        if let Some(tick) = key_off
            && cmd.fx == Fx::KeyOff
            && cmd.note == NOTE_NONE
        {
            cmd.note = NOTE_OFF;
            cmd.set_fx(Fx::S3mCmdEx, 0xD0 | tick.min(0x0F));
        }
    }
}

/// The auto-vibrato of an instrument, in Impulse Tracker's terms.
fn vibrato(kind: u8, sweep: u16, depth: u16, rate: u16) -> AutoVibrato {
    // Sine, square, ramp up, ramp down, random; Impulse Tracker has no
    // ramp up, so that plays as a ramp down.
    let waveform = match kind {
        1 => 2,
        2 | 3 => 1,
        4 => 3,
        _ => 0,
    };
    let (rate, depth) = ((rate / 16) as u8, (depth / 4) as u8);
    let sweep = sweep as u8;
    AutoVibrato { waveform, sweep: if rate | depth != 0 { 255 - sweep } else { sweep }, depth, rate }
}

/// Finishes an envelope read from a file: flags, and loop points within
/// the points there are.
fn finish_envelope(envelope: &mut Envelope, flags: u8, sustain: u8, loop_start: u8, loop_end: u8) {
    let count = envelope.points.len();
    let Some(last) = count.checked_sub(1) else { return };
    let last = last as u8;
    envelope.enabled = flags & 0x01 != 0;
    if flags & 0x02 != 0 && sustain as usize <= count {
        let point = sustain.min(last);
        envelope.sustain = Some((point, point));
    }
    if flags & 0x04 != 0 && loop_start <= loop_end && loop_start as usize <= count {
        let end = loop_end.min(last);
        envelope.loop_ = Some((loop_start.min(end), end));
    }
}

/// Appends an envelope point whose tick is stored times sixteen.
fn push_point(envelope: &mut Envelope, raw_tick: u16, value: u8) {
    let tick = match envelope.points.last() {
        None => 0,
        Some(previous) if raw_tick >> 4 < previous.tick => previous.tick + 1,
        Some(_) => raw_tick >> 4,
    };
    envelope.points.push(EnvelopePoint { tick, value });
}

/// Makes room for instrument `number` (one-based) and returns it reset.
fn instrument_slot(module: &mut Module, number: usize) -> &mut Instrument {
    if module.instruments.len() < number {
        module.instruments.resize(number, Instrument::default());
    }
    module.instruments[number - 1] = Instrument::default();
    &mut module.instruments[number - 1]
}

fn read_old_instruments(chunks: &Chunks, module: &mut Module) {
    let mut budget = PadBudget::new();
    for (_, body) in chunks.iter().filter(|(name, _)| name == b"INST") {
        let mut body = Data::new(body);
        let Some(header) = body.exact(225) else { continue };
        let number = header[1] as usize + 1;
        if number > MAX_INSTRUMENTS {
            continue;
        }
        let base = module.samples.len();
        let instrument = instrument_slot(module, number);
        instrument.name = Data::new(&header[2..30]).text(28);
        for (entry, sample) in instrument.keymap.iter_mut().zip(&header[31..151]) {
            let sample = base + 1 + *sample as usize;
            entry.1 = if sample <= MAX_SAMPLES { sample as u8 } else { 0 };
        }
        // libopenmpt shifts it into its own unit, which counts double.
        instrument.fadeout = (u16_at(header, 223) as u32) << 6;
        // Volume in the low nibbles, panning in the high ones.
        let envelopes = &header[158..223];
        for (envelope, points, shift) in [
            (&mut instrument.volume_envelope, &envelopes[5..35], 0),
            (&mut instrument.panning_envelope, &envelopes[35..65], 4),
        ] {
            let nibble = |byte: u8| (byte >> shift) & 0x0F;
            for point in points.chunks_exact(3).take(nibble(envelopes[1]).min(10) as usize) {
                push_point(envelope, u16_at(point, 0), point[2].min(64));
            }
            finish_envelope(envelope, nibble(envelopes[0]), nibble(envelopes[2]), nibble(envelopes[3]), nibble(envelopes[4]));
        }
        let vibrato = vibrato(header[151], u16_at(header, 152), u16_at(header, 154), u16_at(header, 156));

        for _ in 0..header[30] {
            if module.samples.len() >= MAX_SAMPLES {
                break;
            }
            let Some(header) = body.exact(64) else { continue };
            module.samples.push(Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() });
            if &header[..4] != b"SAMP" {
                continue;
            }
            let flags = u16_at(header, 38);
            let mut sample = Sample { name: Data::new(&header[8..36]).text(28), global_volume: 64, ..Sample::default() };
            sample.volume = header[37].min(64);
            if flags & SAMPLE_PANNING != 0 {
                sample.panning = Some((header[36] as u32 * 4).min(255) as u8);
            }
            sample.c5_speed = u32_at(header, 52);
            sample.vibrato = vibrato;
            let pcm = Pcm { bits16: flags & SAMPLE_16BIT != 0, ..Pcm::default() };
            sample.data = chunk::read_pcm(&mut body, pcm, u32_at(header, 40) as usize, &mut budget).0;
            sample.loop_ = chunk::sample_loop(
                flags & SAMPLE_LOOP != 0,
                flags & SAMPLE_PING_PONG != 0,
                u32_at(header, 44),
                u32_at(header, 48),
                sample.data.len(),
            );
            if let Some(slot) = module.samples.last_mut() {
                *slot = sample;
            }
        }
    }
}

/// Reads one of the new version's envelopes. Values are stored on a scale
/// of their own: `scale` units per step, after adding `offset`.
fn read_new_envelope(stored: &[u8], scale: i32, offset: i32) -> Envelope {
    let mut envelope = Envelope::default();
    // The count is stored less one; 0xFF (and one point) means none.
    let count = stored[2];
    if count == 0xFF || count == 0 {
        return envelope;
    }
    for point in stored[6..46].chunks_exact(4).take((count as usize + 1).min(10)) {
        let value = i16::from_le_bytes([point[2], point[3]]) as i32 + offset;
        push_point(&mut envelope, u16_at(point, 0), ((value + scale / 2) / scale).clamp(0, 64) as u8);
    }
    finish_envelope(&mut envelope, stored[0], stored[3], stored[4], stored[5]);
    envelope
}

fn read_new_instruments(chunks: &Chunks, module: &mut Module) {
    let mut budget = PadBudget::new();
    for (_, body) in chunks.iter().filter(|(name, _)| name == b"RIFF") {
        let mut body = Data::new(body);
        if body.exact(4) != Some(b"AI  ") {
            continue;
        }
        match body.exact(8) {
            Some(head) if &head[..4] == b"INST" => {}
            _ => continue,
        }
        let Some(header) = body.exact(326) else { continue };
        let number = header[5] as usize + 1;
        if number > MAX_INSTRUMENTS {
            continue;
        }
        let mut sample_count = u16_at(header, 324);
        let base = module.samples.len();
        let instrument = instrument_slot(module, number);
        instrument.name = Data::new(&header[6..38]).text(32);
        if sample_count != 0 {
            for (entry, sample) in instrument.keymap.iter_mut().zip(&header[38..166]) {
                let sample = base + 1 + *sample as usize;
                entry.1 = if sample <= MAX_SAMPLES { sample as u8 } else { 0 };
            }
        }
        instrument.fadeout = (u16_at(header, 180 + 46) as u32) << 6;
        // Volume 0..=32767, pitch -4096..=4096, panning -32768..=32767.
        instrument.volume_envelope = read_new_envelope(&header[180..228], 32767 / 64, 0);
        instrument.pitch_envelope = read_new_envelope(&header[228..276], 8192 / 64, 4096);
        instrument.panning_envelope = read_new_envelope(&header[276..324], 65536 / 64, 32768);
        let vibrato = vibrato(header[166], u16_at(header, 167), u16_at(header, 169), u16_at(header, 171));

        // The samples follow the header as RIFF chunks of form "AS  ".
        for (id, sample_chunk) in read_chunks(body, true) {
            if &id != b"RIFF" {
                continue;
            }
            let mut sample_chunk = Data::new(sample_chunk);
            if sample_chunk.exact(4) != Some(b"AS  ") || module.samples.len() >= MAX_SAMPLES {
                continue;
            }
            if sample_count == 0 {
                break;
            }
            sample_count -= 1;
            module.samples.push(Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() });
            let length = match sample_chunk.exact(8) {
                Some(head) if &head[..4] == b"SAMP" => u32_at(head, 4) as usize,
                _ => break,
            };
            let mut stored = sample_chunk.sub(length);
            let Some(header) = stored.exact(60) else { break };
            let flags = u16_at(header, 40);
            let mut sample = Sample { name: Data::new(&header[4..36]).text(32), global_volume: 64, ..Sample::default() };
            sample.volume = (u16_at(header, 38).min(32767) as u32 * 256 / 32767 / 4) as u8;
            if flags & SAMPLE_PANNING != 0 {
                sample.panning = Some((u16_at(header, 36).min(32767) as u32 * 256 / 32767).min(255) as u8);
            }
            sample.c5_speed = u32_at(header, 56);
            sample.vibrato = vibrato;
            // The data starts where the header says its own end is.
            stored.seek((u32_at(header, 0) as usize).saturating_add(4));
            let pcm = Pcm { bits16: flags & SAMPLE_16BIT != 0, ..Pcm::default() };
            sample.data = chunk::read_pcm(&mut stored, pcm, u32_at(header, 44) as usize, &mut budget).0;
            sample.loop_ = chunk::sample_loop(
                flags & SAMPLE_LOOP != 0,
                flags & SAMPLE_PING_PONG != 0,
                u32_at(header, 48),
                u32_at(header, 52),
                sample.data.len(),
            );
            if let Some(slot) = module.samples.last_mut() {
                *slot = sample;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind};

    fn chunk(id: &[u8; 4], body: &[u8], aligned: bool) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if aligned && body.len() % 2 != 0 {
            out.push(0);
        }
        out
    }

    fn main_chunk(flags: u8) -> Vec<u8> {
        let mut main = vec![0u8; MAIN_SIZE];
        main[..4].copy_from_slice(b"Song");
        main[64] = flags;
        main[65] = 2;
        main[66] = 5;
        main[67] = 130;
        main[72] = 100;
        main
    }

    fn riff(form: &[u8; 4], chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut file = b"RIFF".to_vec();
        file.extend_from_slice(&(body.len() as u32 + 4).to_le_bytes());
        file.extend_from_slice(form);
        file.extend(body);
        file
    }

    fn pattern(index: u8, rows: u8, packed: &[u8]) -> Vec<u8> {
        let mut body = vec![index];
        body.extend_from_slice(&(packed.len() as u32 + 1).to_le_bytes());
        body.push(rows - 1);
        body.extend_from_slice(packed);
        body
    }

    /// An old-version file: two channels (the second muted), pattern 1 only
    /// (so pattern 0 is filled in), one instrument with one looped sample.
    fn old_file() -> Vec<u8> {
        let mut main = main_chunk(0x01);
        main.extend_from_slice(&[0x20, 0x80]);

        // Row 0, channel 0: effect (pattern break to row 12), note and
        // volume; row 1, channel 1: key off at tick 3 without a note.
        let packed = [0xE0, 0x12, 0x0D, 1, 61, 80, 0x00, 0x81, 3, 18, 0x00];

        let mut inst = vec![0u8; 225];
        inst[1] = 0;
        inst[2..6].copy_from_slice(b"Lead");
        inst[30] = 1;
        inst[151] = 1;
        inst[152] = 10;
        inst[154] = 16;
        inst[156] = 32;
        // Volume: enabled with loop over points 0..=1, two points; panning:
        // one point, not enabled.
        inst[158..163].copy_from_slice(&[0x05, 0x12, 0x00, 0x00, 0x01]);
        inst[163..169].copy_from_slice(&[0, 0, 64, 0x40, 0x01, 20]);
        inst[193..196].copy_from_slice(&[0, 0, 32]);
        inst[223..225].copy_from_slice(&10u16.to_le_bytes());
        let mut sample = vec![0u8; 64];
        sample[..4].copy_from_slice(b"SAMP");
        sample[8..12].copy_from_slice(b"Wave");
        sample[36] = 16;
        sample[37] = 48;
        sample[38..40].copy_from_slice(&(SAMPLE_LOOP | SAMPLE_PING_PONG | SAMPLE_PANNING).to_le_bytes());
        sample[40..44].copy_from_slice(&4u32.to_le_bytes());
        sample[44..48].copy_from_slice(&1u32.to_le_bytes());
        sample[48..52].copy_from_slice(&9u32.to_le_bytes());
        sample[52..56].copy_from_slice(&22050u32.to_le_bytes());
        inst.extend(sample);
        inst.extend_from_slice(&[1, 2, 0xFF, 0x80]);

        riff(
            b"AMFF",
            &[
                chunk(b"MAIN", &main, false),
                chunk(b"ORDR", &[2, 1, 0xFE, 0xFF], false),
                chunk(b"PATT", &pattern(1, 2, &packed), false),
                chunk(b"INST", &inst, false),
            ],
        )
    }

    #[test]
    fn loads_an_old_version_module() {
        let module = load(&old_file()).unwrap();
        assert_eq!(module.format, Format::It);
        assert_eq!(module.type_name, "j2b");
        assert_eq!(module.format_name, "Galaxy Sound System (old version)");
        assert_eq!(module.title, "Song");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![1, ORDER_SKIP, ORDER_END]);
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (5, 130, 100));
        assert!(!module.linear_slides && module.old_effects && module.compatible_gxx);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[0].muted), (0x80, false));
        assert!(module.channel_settings[1].muted);

        assert_eq!(module.patterns.len(), 2);
        assert_eq!(module.patterns[0].rows, 64);
        let pattern = &module.patterns[1];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 4));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 64));
        assert_eq!((cell.effect, cell.param), (3, 12));
        let cell = pattern.cells[3];
        assert_eq!((cell.note, cell.effect, cell.param), (NOTE_OFF, 19, 0xD3));

        assert!(module.use_instruments);
        let lead = &module.instruments[0];
        assert_eq!(lead.name, "Lead");
        assert_eq!(lead.keymap[60], (61, 1));
        assert_eq!(lead.fadeout, 640);
        let points: Vec<(u16, u8)> = lead.volume_envelope.points.iter().map(|p| (p.tick, p.value)).collect();
        assert_eq!(points, vec![(0, 64), (20, 20)]);
        assert!(lead.volume_envelope.enabled);
        assert_eq!((lead.volume_envelope.loop_, lead.volume_envelope.sustain), (Some((0, 1)), None));
        assert!(!lead.panning_envelope.enabled);
        assert_eq!(lead.panning_envelope.points.len(), 1);

        let wave = &module.samples[0];
        assert_eq!(wave.name, "Wave");
        assert_eq!(wave.data, vec![0x100, 0x200, -0x100, -0x8000]);
        assert_eq!(wave.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 4 });
        assert_eq!((wave.volume, wave.panning, wave.c5_speed), (48, Some(64), 22050));
        assert_eq!(wave.vibrato, AutoVibrato { waveform: 2, sweep: 245, depth: 4, rate: 2 });
    }

    /// A new-version file with one instrument and one 16-bit sample.
    fn new_file() -> Vec<u8> {
        let mut main = main_chunk(0x00);
        main.extend_from_slice(&[0x40, 0x81]);

        // A volume of 127 is full volume here; a fine portamento.
        let packed = [0xA1, 0x13, 25, 127, 0x00];

        let mut inst = vec![0u8; 326];
        inst[..4].copy_from_slice(&322u32.to_le_bytes());
        inst[5] = 1;
        inst[6..10].copy_from_slice(b"Pad ");
        // Volume envelope: enabled with sustain on point 1, three points.
        inst[180..186].copy_from_slice(&[0x03, 0x00, 2, 1, 0, 0]);
        for (index, (tick, value)) in [(0u16, 32767i16), (160, 16384), (320, 0)].iter().enumerate() {
            inst[186 + index * 4..188 + index * 4].copy_from_slice(&tick.to_le_bytes());
            inst[188 + index * 4..190 + index * 4].copy_from_slice(&value.to_le_bytes());
        }
        inst[226..228].copy_from_slice(&3u16.to_le_bytes());
        // No pitch envelope; a two-point panning envelope, far left to right.
        inst[230] = 0xFF;
        inst[276..282].copy_from_slice(&[0x01, 0x00, 1, 0, 0, 0]);
        inst[284..286].copy_from_slice(&(-32768i16).to_le_bytes());
        inst[286..288].copy_from_slice(&16u16.to_le_bytes());
        inst[288..290].copy_from_slice(&32767i16.to_le_bytes());
        inst[324..326].copy_from_slice(&1u16.to_le_bytes());

        let mut sample = vec![0u8; 60];
        sample[..4].copy_from_slice(&56u32.to_le_bytes());
        sample[4..8].copy_from_slice(b"Sine");
        sample[38..40].copy_from_slice(&32767u16.to_le_bytes());
        sample[40..42].copy_from_slice(&(SAMPLE_16BIT | SAMPLE_LOOP).to_le_bytes());
        sample[44..48].copy_from_slice(&3u32.to_le_bytes());
        sample[52..56].copy_from_slice(&3u32.to_le_bytes());
        sample[56..60].copy_from_slice(&44100u32.to_le_bytes());
        sample.extend_from_slice(&[0x34, 0x12, 0x00, 0x80, 0xFF, 0x7F]);
        let mut sample_riff = b"AS  ".to_vec();
        sample_riff.extend(chunk(b"SAMP", &sample, true));

        let mut inst_riff = b"AI  ".to_vec();
        inst_riff.extend_from_slice(b"INST");
        inst_riff.extend_from_slice(&(inst.len() as u32).to_le_bytes());
        inst_riff.extend(inst);
        inst_riff.extend(chunk(b"RIFF", &sample_riff, true));

        riff(
            b"AM  ",
            &[
                chunk(b"INIT", &main, true),
                chunk(b"ORDR", &[0, 0], true),
                chunk(b"PATT", &pattern(0, 1, &packed), true),
                chunk(b"RIFF", &inst_riff, true),
            ],
        )
    }

    #[test]
    fn loads_a_new_version_module() {
        let module = load(&new_file()).unwrap();
        assert_eq!(module.format_name, "Galaxy Sound System (new version)");
        assert!(module.linear_slides);
        assert_eq!(module.orders, vec![0]);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].muted), (0x80, true));

        let cell = module.patterns[0].cells[1];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::Volume, 64, 6, 0xE3));

        assert_eq!(module.instruments.len(), 2);
        let pad = &module.instruments[1];
        assert_eq!(pad.name, "Pad");
        assert_eq!(pad.keymap[0], (1, 1));
        assert_eq!(pad.fadeout, 192);
        let points = |envelope: &Envelope| envelope.points.iter().map(|p| (p.tick, p.value)).collect::<Vec<_>>();
        assert_eq!(points(&pad.volume_envelope), vec![(0, 64), (10, 32), (20, 0)]);
        assert_eq!((pad.volume_envelope.enabled, pad.volume_envelope.sustain), (true, Some((1, 1))));
        assert!(pad.pitch_envelope.points.is_empty());
        assert_eq!(points(&pad.panning_envelope), vec![(0, 0), (1, 64)]);

        let sine = &module.samples[0];
        assert_eq!(sine.name, "Sine");
        assert_eq!(sine.data, vec![0x1234, -0x8000, 0x7FFF]);
        assert_eq!(sine.loop_, Loop { kind: LoopKind::Forward, start: 0, end: 3 });
        assert_eq!((sine.volume, sine.panning, sine.c5_speed), (64, None, 44100));
    }

    /// Wraps a module as a `.j2b`, with its data in one stored block.
    fn muse(module: &[u8]) -> Vec<u8> {
        let mut packed = vec![0x78, 0x01, 0x01];
        packed.extend_from_slice(&(module.len() as u16).to_le_bytes());
        packed.extend_from_slice(&(!(module.len() as u16)).to_le_bytes());
        packed.extend_from_slice(module);
        let (mut a, mut b) = (1u32, 0u32);
        for byte in module {
            a = (a + *byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        packed.extend_from_slice(&((b << 16) | a).to_be_bytes());

        let mut file = b"MUSE\xDE\xAD\xBA\xBE".to_vec();
        file.extend_from_slice(&(packed.len() as u32 + 24).to_le_bytes());
        file.extend_from_slice(&inflate::crc32(&packed).to_le_bytes());
        file.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        file.extend_from_slice(&(module.len() as u32).to_le_bytes());
        file.extend(packed);
        file
    }

    #[test]
    fn loads_a_compressed_file() {
        let file = muse(&old_file());
        let module = load(&file).unwrap();
        assert_eq!(module.title, "Song");
        assert_eq!(module.samples.len(), 1);
        assert!(module.warnings.is_empty());

        // A wrong checksum is only worth a warning.
        let mut damaged = file.clone();
        damaged[12] ^= 0xFF;
        assert_eq!(load(&damaged).unwrap().warnings.len(), 1);
        // So is a missing tail: the sample is padded with silence.
        let module = load(&file[..file.len() - 7]).unwrap();
        assert_eq!(module.warnings.len(), 1);
        assert_eq!(module.samples[0].data, vec![0x100, 0, 0, 0]);
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x44; 128]).unwrap_err(), LoadError::NotThisFormat);
        // A RIFF file of another kind.
        let mut wave = old_file();
        wave[8..12].copy_from_slice(b"WAVE");
        assert_eq!(load(&wave).unwrap_err(), LoadError::NotThisFormat);
        // The container around something else.
        assert!(load(&muse(&[0x55; 100])).is_err());
        assert!(load(b"MUSE\xDE\xAD\xBE\xAF").is_err());
        let mut garbage = muse(&old_file());
        garbage[24] = 0xFF;
        assert!(load(&garbage).is_err());
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        for file in [old_file(), new_file(), muse(&new_file())] {
            for length in 0..file.len() {
                let _ = load(&file[..length]);
            }
        }
    }
}
