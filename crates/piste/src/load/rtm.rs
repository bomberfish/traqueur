//! Real Tracker modules (`.rtm`).
//!
//! The file is a chain of objects, each with a 42-byte header (a four
//! letter kind, the object's name, a version and the size of the
//! kind-specific header that follows): `RTMM` the song, then one `RTND`
//! per pattern with its packed data, then one `RTIN` per instrument, each
//! followed by its `RTSM` samples and their data.
//!
//! The song plays by Impulse Tracker's rules with "old effects" and
//! "compatible Gxx", as in libopenmpt. Real Tracker's effects are
//! FastTracker's with a few of its own; each cell has two, which are
//! translated to Impulse Tracker's and fitted into the effect and volume
//! columns (see [`fxconv`](crate::load::fxconv)). Notes are stored 13
//! higher than in the file, so that the file's note 48 is C-5.
//!
//! All samples go to `Module::samples` in file order and the instruments'
//! keymaps hold the resulting numbers. Auto-vibrato belongs to the
//! instrument in the file and is copied to each of its samples.
//!
//! Differences from libopenmpt:
//!
//! - A sample with loop type 2 gets the ping-pong loop the format means;
//!   libopenmpt 0.8 plays it as a forward loop.
//! - A file that ends inside its patterns or instruments loads as far as
//!   it goes; libopenmpt rejects it.
//!
//! Not kept: track and pattern names, the composer (appended to the
//! message) and the MIDI settings of instruments.

use crate::load::chunk::{self, Data, PadBudget};
use crate::load::fxconv::{Cmd, Fx, pattern_from};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{
    AutoVibrato, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Module, NOTE_OFF, Pattern, Sample,
};

const OBJECT_HEADER_SIZE: usize = 42;
const SONG_HEADER_SIZE: usize = 130;
const PATTERN_HEADER_SIZE: usize = 9;
const INSTRUMENT_HEADER_SIZE: usize = 341;
const SAMPLE_HEADER_SIZE: usize = 26;
const ENVELOPE_SIZE: usize = 102;
const MAX_ROWS: usize = 4096;
/// Keymaps hold the sample number in a byte.
const MAX_SAMPLES: usize = 255;
/// Cells over all patterns; beyond it further patterns are left out.
const MAX_TOTAL_CELLS: usize = 8 << 20;

const SONG_LINEAR_SLIDES: u16 = 0x01;
const INSTRUMENT_DEFAULT_PANNING: u16 = 0x01;
const INSTRUMENT_MUTE: u16 = 0x02;
const SAMPLE_16BIT: u16 = 0x02;
const SAMPLE_DELTA: u16 = 0x04;

/// An object's common header.
struct Object<'a> {
    name: &'a [u8],
    version: u16,
    size: usize,
}

fn read_object<'a>(file: &mut Data<'a>) -> Option<(&'a [u8], Object<'a>)> {
    let header = file.exact(OBJECT_HEADER_SIZE)?;
    let object = Object {
        name: &header[5..37],
        version: u16::from_le_bytes([header[38], header[39]]),
        size: u16::from_le_bytes([header[40], header[41]]) as usize,
    };
    Some((header, object))
}

/// Reads a kind-specific header of `stored` bytes into `N` bytes: what is
/// not stored reads as zero, what is stored beyond `N` is skipped.
fn read_partial<const N: usize>(file: &mut Data, stored: usize) -> [u8; N] {
    let mut header = [0u8; N];
    let mut body = file.sub(stored);
    let present = body.take(N);
    header[..present.len()].copy_from_slice(present);
    header
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Loads a Real Tracker module.
pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Data::new(data);
    let Some((raw, object)) = read_object(&mut file) else { return Err(LoadError::NotThisFormat) };
    if &raw[..4] != b"RTMM"
        || raw[4] != 0x20
        || raw[37] != 0x1A
        || !(0x100..=0x112).contains(&object.version)
        || !(98..=SONG_HEADER_SIZE).contains(&object.size)
    {
        return Err(LoadError::NotThisFormat);
    }
    if !file.can_read(object.size) {
        return Err(LoadError::Truncated);
    }
    let song: [u8; SONG_HEADER_SIZE] = read_partial(&mut file, object.size);
    let flags = u16_at(&song, 52);
    let channels = song[54] as usize;
    let instrument_count = song[55] as usize;
    let order_count = u16_at(&song, 56) as usize;
    let pattern_count = u16_at(&song, 58) as usize;
    let (speed, tempo) = (song[60], song[61]);
    let extra_size = u32_at(&song, 94) as usize;
    if !(1..=32).contains(&channels) || order_count > 999 || pattern_count > 999 || speed == 0 || extra_size >= 0x10000 {
        return Err(LoadError::Invalid("RTM song header out of range"));
    }
    if !file.can_read(extra_size) {
        return Err(LoadError::Truncated);
    }

    let mut module = Module::new(Format::It);
    module.type_name = "rtm".to_string();
    module.format_name = format!("Real Tracker {}.{:02x}", object.version >> 8, object.version & 0xFF);
    module.tracker = Data::new(&song[..20]).text(20);
    module.title = Data::new(object.name).text(32);
    if object.version >= 0x112 {
        let original = Data::new(&song[98..130]).text(32);
        if module.title.is_empty() {
            module.title = original;
        } else {
            module.message = original;
        }
    }
    let composer = Data::new(&song[20..52]).text(32);
    if !composer.is_empty() {
        if !module.message.is_empty() {
            module.message.push('\n');
        }
        module.message.push_str(&composer);
    }
    module.channels = channels;
    module.use_instruments = instrument_count > 0;
    module.compatible_gxx = true;
    module.old_effects = true;
    module.linear_slides = flags & SONG_LINEAR_SLIDES != 0;
    module.initial_speed = speed as u32;
    module.initial_tempo = if tempo == 0 { 125 } else { tempo as u32 };
    module.channel_settings = song[62..62 + channels]
        .iter()
        .map(|pan| ChannelSetting { pan: ((*pan as i8 as i32 + 64) * 2).clamp(0, 255) as u8, ..ChannelSetting::default() })
        .collect();

    // The order list; track names, if the header flags any, follow it.
    let mut extra = file.sub(extra_size);
    if let Some(orders) = extra.exact(order_count * 2) {
        module.orders = orders.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    }

    let mut slots: Vec<Option<Pattern>> = vec![None; pattern_count];
    let mut total_cells = 0usize;
    let mut complete = true;
    for slot in slots.iter_mut() {
        let Some((_, object)) = read_object(&mut file) else {
            complete = false;
            break;
        };
        let header: [u8; PATTERN_HEADER_SIZE] = read_partial(&mut file, object.size);
        let rows = u16_at(&header, 3) as usize;
        let packed = file.sub(u32_at(&header, 5) as usize);
        if rows == 0 || rows > MAX_ROWS {
            continue;
        }
        total_cells += rows * channels;
        if total_cells > MAX_TOTAL_CELLS {
            module.warnings.push("Too much pattern data; some patterns were left out.".to_string());
            continue;
        }
        let mut cmds = vec![Cmd::default(); rows * channels];
        unpack_pattern(packed, rows, channels, &mut cmds)?;
        *slot = Some(pattern_from(&cmds, rows, Format::It));
    }
    chunk::store_patterns(&mut module, slots, pattern_count);

    let mut budget = PadBudget::new();
    for _ in 0..instrument_count {
        if !complete {
            break;
        }
        let Some((_, object)) = read_object(&mut file) else {
            complete = false;
            break;
        };
        let header: [u8; INSTRUMENT_HEADER_SIZE] = read_partial(&mut file, object.size);
        let sample_count = header[0] as usize;
        let flags = u16_at(&header, 1);
        let base = module.samples.len();

        let mut instrument = Instrument { name: Data::new(object.name).text(32), ..Instrument::default() };
        instrument.volume_envelope = read_envelope(&header[123..123 + ENVELOPE_SIZE], 0);
        instrument.panning_envelope = read_envelope(&header[225..225 + ENVELOPE_SIZE], 32);
        // libopenmpt halves it into its own unit, which counts double.
        instrument.fadeout = (u16_at(&header, 331) as u32 / 2) * 2;
        if flags & INSTRUMENT_MUTE != 0 {
            instrument.global_volume = 0;
        }
        for (entry, sample) in instrument.keymap.iter_mut().zip(&header[3..123]) {
            let number = base + 1 + *sample as usize;
            entry.1 = if number <= MAX_SAMPLES { number as u8 } else { 0 };
        }
        module.instruments.push(instrument);

        // The instrument's vibrato, in Impulse Tracker's terms.
        let depth = header[329].wrapping_mul(2);
        let sweep = match header[328] {
            0 => 255,
            sweep => ((depth as u32 * 256 + sweep as u32 / 2) / sweep as u32).min(255) as u8,
        };
        // Sine, square, ramp up, ramp down, random; Impulse Tracker has no
        // ramp up, so that plays as a ramp down.
        let waveform = match header[327] {
            0 => 0,
            1 => 2,
            2 | 3 => 1,
            _ => 3,
        };
        let vibrato = AutoVibrato { waveform, sweep, depth, rate: header[330] / 2 };

        for _ in 0..sample_count {
            let Some((_, object)) = read_object(&mut file) else {
                complete = false;
                break;
            };
            let header: [u8; SAMPLE_HEADER_SIZE] = read_partial(&mut file, object.size);
            let stored = u32_at(&header, 4) as usize;
            let mut body = file.sub(stored);
            if module.samples.len() >= MAX_SAMPLES {
                continue;
            }
            let sample_flags = u16_at(&header, 0);
            let bits16 = sample_flags & SAMPLE_16BIT != 0;
            let scale = if bits16 { 2 } else { 1 };
            let frames = stored / scale;
            let loop_type = header[8];
            let (loop_start, loop_end) = (u32_at(&header, 12) / scale as u32, u32_at(&header, 16) / scale as u32);
            let base_note = header[24] as f64;

            let mut sample = Sample { name: Data::new(object.name).text(32), ..Sample::default() };
            sample.volume = header[3].min(64);
            sample.global_volume = header[2].min(64);
            sample.c5_speed = (u32_at(&header, 20) as f64 * 2f64.powf((48.0 - base_note) / 12.0)).round().min(u32::MAX as f64) as u32;
            if flags & INSTRUMENT_DEFAULT_PANNING != 0 {
                sample.panning = Some(((header[25] as i8 as i32 + 64) * 2).clamp(0, 255) as u8);
            }
            sample.vibrato = vibrato;
            let pcm = Pcm { bits16, delta: sample_flags & SAMPLE_DELTA != 0, ..Pcm::default() };
            sample.data = chunk::read_pcm(&mut body, pcm, frames, &mut budget).0;
            sample.loop_ = chunk::sample_loop(loop_type != 0, loop_type == 2, loop_start, loop_end, sample.data.len());
            module.samples.push(sample);
        }
    }
    // A keymap may name samples of later instruments, but not ones that
    // never came.
    chunk::drop_missing_samples(&mut module);
    if !complete {
        module.warnings.push("The file is cut short.".to_string());
        // Instruments the file promises but lacks play nothing.
        module.instruments.resize(instrument_count, Instrument::default());
    }
    Ok(module)
}

/// Reads an envelope. `offset` is added to each value: panning is stored
/// around zero.
fn read_envelope(stored: &[u8], offset: i32) -> Envelope {
    let count = (stored[0] as usize).min(12);
    let flags = u16_at(stored, 100);
    let mut envelope = Envelope::default();
    let mut previous = 0u16;
    for (index, point) in stored[1..97].chunks_exact(8).take(count).enumerate() {
        let mut tick = u32_at(point, 0).min(u16::MAX as u32) as u16;
        let value = (u32_at(point, 4) as i32).saturating_add(offset).clamp(0, 64) as u8;
        // As libopenmpt tidies it: from zero, never going back.
        tick = if index == 0 { 0 } else { tick.max(previous) };
        previous = tick;
        envelope.points.push(EnvelopePoint { tick, value });
    }
    if let Some(last) = count.checked_sub(1) {
        let last = last as u8;
        envelope.enabled = flags & 0x01 != 0;
        if flags & 0x02 != 0 {
            let point = stored[97].min(last);
            envelope.sustain = Some((point, point));
        }
        if flags & 0x04 != 0 {
            let end = stored[99].min(last);
            envelope.loop_ = Some((stored[98].min(end), end));
        }
    }
    envelope
}

/// Translates one of a cell's two effects into the cell.
fn convert_effect(cmd: &mut Cmd, command: u8, param: u8) {
    const S: u8 = b'S' - 55;
    const X: u8 = b'X' - 55;
    match command {
        8 => cmd.set_fx(Fx::Panning8, param.saturating_mul(2)),
        // Real Tracker's own extended effect: the sample's play direction.
        S if param & 0xF0 == 0xA0 => cmd.set_fx(Fx::S3mCmdEx, param),
        0..=X => {
            cmd.set_mod_command(command, param);
            cmd.xm_to_it();
        }
        // Effects that take their parameter the way Impulse Tracker does.
        36 => cmd.set_fx(Fx::VolumeSlide, param),
        37 => cmd.set_fx(Fx::PortaUp, param),
        38 => cmd.set_fx(Fx::PortaDown, param),
        39 => cmd.set_fx(Fx::VibratoVol, param),
        40 => cmd.set_fx(Fx::Speed, param),
        _ => {}
    }
}

fn unpack_pattern(mut data: Data, rows: usize, channels: usize, cmds: &mut [Cmd]) -> Result<()> {
    let (mut row, mut channel) = (0, 0);
    while row < rows && data.can_read(1) {
        let flags = data.u8();
        if flags == 0 {
            row += 1;
            channel = 0;
            continue;
        }
        if flags & 0x01 != 0 {
            channel = data.u8() as usize;
        }
        if channel >= channels {
            return Err(LoadError::Invalid("RTM pattern names a channel the song lacks"));
        }
        let cmd = &mut cmds[row * channels + channel];
        if flags & 0x02 != 0 {
            match data.u8() {
                0xFE => cmd.note = NOTE_OFF,
                // The file's 48 is C-5; what lies above B-9 is dropped.
                note @ 0..=107 => cmd.note = note + 13,
                _ => {}
            }
        }
        if flags & 0x04 != 0 {
            cmd.instrument = data.u8();
        }
        let command1 = if flags & 0x08 != 0 { data.u8() } else { 0 };
        let param1 = if flags & 0x10 != 0 { data.u8() } else { 0 };
        let command2 = if flags & 0x20 != 0 { data.u8() } else { 0 };
        let param2 = if flags & 0x40 != 0 { data.u8() } else { 0 };
        if command1 != 0 || param1 != 0 {
            convert_effect(cmd, command1, param1);
        }
        if command2 != 0 || param2 != 0 {
            let mut second = Cmd::default();
            convert_effect(&mut second, command2, param2);
            cmd.fill_in_two(cmd.fx, cmd.param, second.fx, second.param, false);
        }
        channel += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind, VolCmd};

    fn object(kind: &[u8; 4], name: &[u8], header: &[u8]) -> Vec<u8> {
        let mut out = kind.to_vec();
        out.push(0x20);
        let mut padded = name.to_vec();
        padded.resize(32, 0);
        out.extend(padded);
        out.push(0x1A);
        out.extend_from_slice(&0x112u16.to_le_bytes());
        out.extend_from_slice(&(header.len() as u16).to_le_bytes());
        out.extend_from_slice(header);
        out
    }

    fn envelope(points: &[(u32, i32)], sustain: u8, flags: u16) -> Vec<u8> {
        let mut out = vec![points.len() as u8];
        for (x, y) in points {
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        out.resize(97, 0);
        out.extend_from_slice(&[sustain, 0, 1]);
        out.extend_from_slice(&flags.to_le_bytes());
        out
    }

    /// Two channels, one pattern of three rows, one instrument with one
    /// 16-bit delta sample.
    fn tiny() -> Vec<u8> {
        let mut song = vec![0u8; SONG_HEADER_SIZE];
        song[..4].copy_from_slice(b"Test");
        song[20..23].copy_from_slice(b"Bob");
        song[52] = SONG_LINEAR_SLIDES as u8;
        song[54] = 2;
        song[55] = 1;
        song[56] = 2;
        song[58] = 1;
        song[60] = 4;
        song[61] = 140;
        song[62] = (-64i8) as u8;
        song[63] = 64;
        song[94] = 4;
        song[98..106].copy_from_slice(b"original");
        let mut file = object(b"RTMM", b"Tiny", &song);
        file.extend_from_slice(&[0, 0, 0, 0]);

        // Row 0: channel 1 gets a note, an instrument and two effects
        // (volume slide A02 and tempo F90); row 1: channel 0 gets a key-off
        // and a panning; row 2 is empty.
        let packed = [0x7F, 1, 48, 1, 0x0A, 0x02, 0x0F, 0x90, 0x00, 0x1A, 0xFE, 0x08, 0x20, 0x00, 0x00];
        let mut header = 1u16.to_le_bytes().to_vec();
        header.push(2);
        header.extend_from_slice(&3u16.to_le_bytes());
        header.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        file.extend(object(b"RTND", b"pattern", &header));
        file.extend_from_slice(&packed);

        let mut header = vec![1u8];
        header.extend_from_slice(&INSTRUMENT_DEFAULT_PANNING.to_le_bytes());
        header.extend_from_slice(&[0; 120]);
        header.extend(envelope(&[(0, 64), (10, 32), (20, 0)], 1, 0x03));
        header.extend(envelope(&[(0, -32), (8, 32)], 0, 0x05));
        header.extend_from_slice(&[1, 16, 4, 6]);
        header.extend_from_slice(&1001u16.to_le_bytes());
        header.resize(INSTRUMENT_HEADER_SIZE, 0);
        file.extend(object(b"RTIN", b"Lead", &header));

        let mut header = (SAMPLE_16BIT | SAMPLE_DELTA).to_le_bytes().to_vec();
        header.extend_from_slice(&[48, 40]);
        header.extend_from_slice(&8u32.to_le_bytes());
        header.extend_from_slice(&[2, 0, 0, 0]);
        header.extend_from_slice(&2u32.to_le_bytes());
        header.extend_from_slice(&8u32.to_le_bytes());
        header.extend_from_slice(&22050u32.to_le_bytes());
        header.extend_from_slice(&[60, 32]);
        file.extend(object(b"RTSM", b"Wave", &header));
        file.extend_from_slice(&[0x00, 0x01, 0x00, 0x01, 0x00, 0xFE, 0x00, 0x00]);
        file
    }

    #[test]
    fn loads_a_tiny_module() {
        let module = load(&tiny()).unwrap();
        assert_eq!(module.format, Format::It);
        assert_eq!(module.type_name, "rtm");
        assert_eq!(module.format_name, "Real Tracker 1.12");
        assert_eq!(module.tracker, "Test");
        assert_eq!(module.title, "Tiny");
        assert_eq!(module.message, "original\nBob");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![0, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo), (4, 140));
        assert!(module.linear_slides && module.old_effects && module.compatible_gxx && module.use_instruments);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 255));

        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (3, 6));
        // The slide moves to the volume column, the tempo stays.
        let cell = pattern.cells[1];
        assert_eq!((cell.note, cell.instrument), (61, 1));
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::SlideDown, 2, 20, 0x90));
        let cell = pattern.cells[2];
        assert_eq!((cell.note, cell.effect, cell.param), (NOTE_OFF, 24, 0x40));
        assert!(pattern.cells[4].is_empty());

        let lead = &module.instruments[0];
        assert_eq!(lead.name, "Lead");
        assert_eq!(lead.keymap[60], (61, 1));
        assert_eq!(lead.fadeout, 1000);
        let points = |envelope: &Envelope| envelope.points.iter().map(|p| (p.tick, p.value)).collect::<Vec<_>>();
        assert_eq!(points(&lead.volume_envelope), vec![(0, 64), (10, 32), (20, 0)]);
        assert!(lead.volume_envelope.enabled);
        assert_eq!((lead.volume_envelope.sustain, lead.volume_envelope.loop_), (Some((1, 1)), None));
        assert_eq!(points(&lead.panning_envelope), vec![(0, 0), (8, 64)]);
        assert_eq!((lead.panning_envelope.sustain, lead.panning_envelope.loop_), (None, Some((0, 1))));

        let wave = &module.samples[0];
        assert_eq!(wave.name, "Wave");
        assert_eq!(wave.data, vec![0x100, 0x200, 0, 0]);
        assert_eq!(wave.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 4 });
        assert_eq!((wave.volume, wave.global_volume, wave.panning), (40, 48, Some(192)));
        // An octave below, for a base note twelve above the middle.
        assert_eq!(wave.c5_speed, 11025);
        assert_eq!(wave.vibrato, AutoVibrato { waveform: 2, sweep: 128, depth: 8, rate: 3 });
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x33; 300]).unwrap_err(), LoadError::NotThisFormat);
        let mut file = tiny();
        file[38] = 0x13;
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // No channels.
        let mut file = tiny();
        file[OBJECT_HEADER_SIZE + 54] = 0;
        assert!(matches!(load(&file), Err(LoadError::Invalid(_))));
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        let file = tiny();
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
        // Without the sample data the sample is silent.
        let module = load(&file[..file.len() - 8]).unwrap();
        assert_eq!(module.samples[0].data, vec![0; 4]);
        // Without the instrument the patterns still load.
        let module = load(&file[..file.len() - 100]).unwrap();
        assert_eq!((module.patterns.len(), module.instruments.len(), module.samples.len()), (1, 1, 0));
        assert_eq!(module.warnings.len(), 1);
    }

    #[test]
    fn a_pattern_cannot_name_a_missing_channel() {
        let mut cmds = vec![Cmd::default(); 2];
        assert!(unpack_pattern(Data::new(&[0x01, 5]), 1, 2, &mut cmds).is_err());
    }
}
