//! UltraTracker `.ult` files.
//!
//! Patterns are stored a channel at a time, run-length packed, with two
//! effects per cell. They are kept whole for the player (see
//! `player/ultratracker.rs`); the patterns on show, as in libopenmpt, move
//! one of them to the volume column where they can, else keep the more
//! important. Effect `5xC` leaves a sample's loop, so they load as sustain
//! loops.

use crate::load::common::{
    Cmd, Event, Grid, MAX_PADDING, Retry, Rules, combine, is_global, orders, padded_text, read_sample,
};
use crate::load::reader::{LoadError, Pcm, Reader, Result};
use crate::module::{
    ChannelSetting, Format, Loop, LoopKind, Module, Sample, UltraCell, UltraSample, UltraTracker, VolCmd,
};

const SIGNATURE: &[u8] = b"MAS_UTrack_V00";
const ROWS: usize = 64;
const MAX_CHANNELS: usize = 192;
/// Where a song has no balances, all is in the middle.
const MIDDLE: u8 = 7;

/// What a volume of the first version's comes to in the later ones', which
/// are steps along a logarithmic scale. (From UltraTracker's own loader.)
const FIRST_VOLUMES: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3, 3,
    3, 3, 3, 4, 4, 4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 6, 7, 7, 7, 8, 8,
    8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 12, 9, 9, 10, 10, 10, 12, 12, 13, 13, 14, 14, 15, 15,
    16, 16, 17, 18, 19, 20, 21, 22, 22, 23, 24, 25, 26, 27, 29, 30, 30, 31, 32, 33, 34, 35, 37, 39,
    40, 41, 43, 44, 46, 47, 48, 50, 54, 58, 62, 68, 73, 78, 83, 89, 94, 97, 101, 105, 109, 117, 121, 125,
    131, 138, 147, 154, 164, 172, 180, 188, 197, 205, 212, 220, 229, 235, 245, 255,
];

/// One of a cell's two effects.
fn effect(command: u8, mut param: u8, version: u8) -> (Cmd, u8) {
    const TABLE: [Cmd; 16] = [
        Cmd::Arpeggio,
        Cmd::PortaUp,
        Cmd::PortaDown,
        Cmd::TonePorta,
        Cmd::Vibrato,
        Cmd::None,
        Cmd::None,
        Cmd::Tremolo,
        Cmd::None,
        Cmd::Offset,
        Cmd::VolumeSlide,
        Cmd::Panning,
        Cmd::Volume8,
        Cmd::Break,
        Cmd::None,
        Cmd::Speed,
    ];
    let mut cmd = TABLE[(command & 0x0F) as usize];
    let (high, low) = (param >> 4, param & 0x0F);
    match command & 0x0F {
        0x00 if param == 0 || version < b'3' => cmd = Cmd::None,
        0x05 => {
            // Play backwards; release the loop.
            if low == 0x02 || high == 0x02 {
                (cmd, param) = (Cmd::S3mEx, 0x9F);
            }
            if (param & 0x0F == 0x0C || param & 0xF0 == 0xC0) && version >= b'3' {
                (cmd, param) = (Cmd::KeyOff, 0);
            }
        }
        0x07 if version < b'4' => cmd = Cmd::None,
        0x0A if high != 0 => param &= 0xF0,
        0x0B => param = low * 0x11,
        0x0D => param = 10 * high + low,
        0x0E => match high {
            0x01 => (cmd, param) = (Cmd::PortaUp, 0xF0 | low),
            0x02 => (cmd, param) = (Cmd::PortaDown, 0xF0 | low),
            0x08 if version >= b'4' => (cmd, param) = (Cmd::S3mEx, 0x60 | low),
            0x09 => (cmd, param) = (Cmd::Retrig, low),
            0x0A => (cmd, param) = (Cmd::VolumeSlide, low << 4 | 0x0F),
            0x0B => (cmd, param) = (Cmd::VolumeSlide, 0xF0 | low),
            0x0C | 0x0D => cmd = Cmd::S3mEx,
            _ => {}
        },
        0x0F if param > 0x2F => cmd = Cmd::Tempo,
        _ => {}
    }
    (cmd, param)
}

/// A cell as UltraTracker's loader leaves it.
fn cell(note: u8, rest: &[u8], version: u8) -> UltraCell {
    let mut cell = UltraCell { note, instrument: rest[0], effects: rest[1], low: rest[2], high: rest[3] };
    for (effect, parameter) in [(cell.effects & 15, &mut cell.low), (cell.effects >> 4, &mut cell.high)] {
        match effect {
            // The first version's volumes were even steps.
            0x0C if version == b'1' => *parameter = FIRST_VOLUMES[*parameter as usize],
            // There were no arpeggios before the third.
            0 if version < b'3' => *parameter = 0,
            _ => {}
        }
    }
    cell
}

/// Reads one packed event into `event` (which keeps what the new event
/// does not set). Returns how many rows it fills, the effect that found no
/// room in the cell, and the cell whole.
fn read_event(event: &mut Event, source: &mut Reader, version: u8) -> (usize, (Cmd, u8), UltraCell) {
    let mut repeat = 1;
    let mut note = source.u8().unwrap_or(0);
    if note == 0xFC {
        repeat = source.u8().unwrap_or(0) as usize;
        note = source.u8().unwrap_or(0);
    }
    event.note = if (1..97).contains(&note) { note + 24 } else { 0 };
    let rest = source.bytes(4).unwrap_or(&[0; 4]);
    event.instrument = rest[0];
    let cell = cell(note, rest, version);
    let (mut first, mut second) = (effect(cell.effects & 0x0F, cell.low, version), effect(cell.effects >> 4, cell.high, version));
    let none = (Cmd::None, 0);

    // Offsets are in units of four bytes, or finer with both effects.
    let wide_offset = |event: &mut Event, offset: u32| {
        (event.cmd, event.param) = (Cmd::Offset, offset as u8);
        if offset > 0xFF {
            // The high part goes in the volume column.
            (event.vol_cmd, event.vol) = (VolCmd::Offset, (offset >> 8) as u8);
        }
    };
    if first.0 == Cmd::Offset && second.0 == Cmd::Offset {
        wide_offset(event, ((second.1 as u32) << 8 | first.1 as u32) >> 6);
        return (repeat, none, cell);
    } else if first.0 == Cmd::Offset {
        let offset = first.1 as u32 * 4;
        first.1 = offset.min(255) as u8;
        if offset > 0xFF && second.0 != Cmd::Offset && weight_below_offset(second.0) {
            wide_offset(event, offset);
            return (repeat, none, cell);
        }
    } else if second.0 == Cmd::Offset {
        let offset = second.1 as u32 * 4;
        second.1 = offset.min(255) as u8;
        if offset > 0xFF && weight_below_offset(first.0) {
            wide_offset(event, offset);
            return (repeat, none, cell);
        }
    } else if first.0 == second.0 {
        second.0 = Cmd::None;
    }
    if second.0 == Cmd::Volume || (second.0 == Cmd::None && first.0 != Cmd::Volume) {
        core::mem::swap(&mut first, &mut second);
    }
    (second, first) = combine(second, first);
    let lost = event.fill_two(first, second);
    (repeat, lost, cell)
}

/// Whether an effect gives way to a sample offset.
fn weight_below_offset(cmd: Cmd) -> bool {
    !matches!(
        cmd,
        Cmd::Offset
            | Cmd::Tremor
            | Cmd::Retrig
            | Cmd::Arpeggio
            | Cmd::TonePorta
            | Cmd::TonePortaVol
            | Cmd::ChannelVolSlide
            | Cmd::ChannelVolume
            | Cmd::GlobalVolSlide
            | Cmd::GlobalVolume
            | Cmd::Tempo
            | Cmd::Speed
            | Cmd::Jump
            | Cmd::Break
    )
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    if data.get(..14) != Some(SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    reader.skip(14)?;
    let version = reader.u8()?;
    if !(b'1'..=b'4').contains(&version) {
        return Err(LoadError::NotThisFormat);
    }
    let title = reader.bytes(32)?;
    let message_lines = reader.u8()? as usize;
    if reader.remaining() < message_lines * 32 + 3 + 256 {
        return Err(LoadError::Truncated);
    }

    let rules = Rules::new(Format::It);
    let mut module = Module::new(rules.family);
    module.type_name = "ult".to_string();
    module.format_name = "UltraTracker".to_string();
    module.tracker = format!("UltraTracker {}", ["<1.4", "1.4", "1.5", "1.6"][(version - b'1') as usize]);
    module.title = padded_text(title);
    module.old_effects = true;
    module.compatible_gxx = true;
    module.pan_law = crate::module::PanLaw::EqualPower;
    let mut ultra = UltraTracker { version: version - b'0', ..UltraTracker::default() };
    // A tone portamento goes on until the next note.
    module.glide_carry = crate::module::GlideCarry::UntilNote;
    let lines: Vec<String> = reader.bytes(message_lines * 32)?.chunks(32).map(padded_text).collect();
    module.message = lines.join("\n").trim_end().to_string();

    // Sample headers; the data comes after the patterns.
    let sample_count = reader.u8()? as usize;
    let mut lengths = Vec::with_capacity(sample_count);
    let mut bits16 = Vec::with_capacity(sample_count);
    let mut places = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        // Version 1.6 added the speed, before the finetune. Headers the
        // file ends in read as zeros.
        let size = if version >= b'4' { 66 } else { 64 };
        let mut header = [0u8; 66];
        let present = reader.bytes_lenient(size);
        if present.len() == size {
            header[..size].copy_from_slice(present);
        }
        let mut header = Reader::new(&header);
        sample.name = padded_text(header.bytes(32)?);
        sample.filename = padded_text(header.bytes(12)?);
        let mut loop_start = header.u32le()?;
        let mut loop_end = header.u32le()?;
        let size_start = header.u32le()?;
        let size_end = header.u32le()?;
        let volume = match (header.u8()?, version) {
            (volume, b'1') => FIRST_VOLUMES[volume as usize],
            (volume, _) => volume,
        };
        let flags = header.u8()?;
        let speed = if version >= b'4' { header.u16le()? as u32 } else { 8363 };
        let finetune = header.u16le()? as i16;
        ultra.samples.push(UltraSample { volume, speed: speed as u16, finetune });
        places.push((size_start, flags & 4 != 0));
        let mut length = 0;
        if size_end > size_start {
            length = size_end - size_start;
            sample.volume = ((volume as u32 + 2) / 4).min(64) as u8;
            // Doubled to fit the note range.
            sample.c5_speed = speed * 2;
            // (The finetune is hertz, whatever the note: at its middle C.)
            sample.c5_speed = (sample.c5_speed as i32 + finetune as i32 * 2).max(1) as u32;
            if flags & 4 != 0 {
                loop_start /= 2;
                loop_end /= 2;
            }
            if flags & 8 != 0 {
                let kind = if flags & 16 != 0 { LoopKind::PingPong } else { LoopKind::Forward };
                sample.sustain = Loop { kind, start: loop_start, end: loop_end };
            }
        }
        lengths.push(length as usize);
        sample.bits16 = flags & 4 != 0 && length != 0;
        bits16.push(sample.bits16);
        module.samples.push(sample);
    }

    module.orders = orders(reader.bytes(256)?, Some(0xFF), Some(0xFE));
    let channels = reader.u8()? as usize + 1;
    if channels > MAX_CHANNELS {
        return Err(LoadError::Invalid("too many channels"));
    }
    let pattern_count = reader.u8()? as usize + 1;
    module.channels = channels;
    for _ in 0..channels {
        let pan = if version >= b'3' {
            reader.u8().unwrap_or(0) & 0x0F
        } else {
            MIDDLE
        } * 17;
        module.channel_settings.push(ChannelSetting { pan, ..ChannelSetting::default() });
    }

    let mut grids: Vec<Grid> = (0..pattern_count).map(|_| Grid::new(ROWS, channels)).collect();
    ultra.patterns = vec![vec![UltraCell::default(); ROWS * channels]; pattern_count];
    let mut fix_speeds = false;
    for channel in 0..channels {
        let mut event = Event::default();
        for (grid, cells) in grids.iter_mut().zip(&mut ultra.patterns) {
            if reader.remaining() < 5 {
                break;
            }
            let mut row = 0;
            while row < ROWS {
                let (repeat, lost, whole) = read_event(&mut event, &mut reader, version);
                if lost.0 != Cmd::None && is_global(lost.0, lost.1) {
                    grid.write_effect(row, lost.0, lost.1, Retry::NextRow);
                }
                let repeat = repeat.min(ROWS - row);
                if repeat == 0 {
                    break;
                }
                fix_speeds |= event.cmd == Cmd::Speed && event.param == 0;
                for _ in 0..repeat {
                    if let Some(cell) = grid.get_mut(row, channel) {
                        *cell = event;
                    }
                    cells[row * channels + channel] = whole;
                    row += 1;
                }
            }
        }
    }
    if fix_speeds {
        // Speed 0 restores the default speed and tempo.
        for grid in grids.iter_mut() {
            for row in 0..ROWS {
                for channel in 0..channels {
                    let Some(event) = grid.get_mut(row, channel) else { continue };
                    if event.cmd == Cmd::Speed && event.param == 0 {
                        event.param = 6;
                        grid.write_effect(row, Cmd::Tempo, 125, Retry::NextRow);
                    }
                }
            }
        }
    }
    module.patterns = grids.iter().map(|grid| grid.pattern(&rules)).collect();

    let mut padding = MAX_PADDING;
    for ((sample, length), bits16) in module.samples.iter_mut().zip(lengths).zip(bits16) {
        let pcm = Pcm { bits16, ..Pcm::default() };
        (sample.data, _) = read_sample(&mut reader, pcm, length, &mut padding);
    }
    run_on(&mut module.samples, &places);
    for sample in &mut module.samples {
        sample.sustain.end = sample.sustain.end.min(sample.data.len() as u32);
        if sample.sustain.start >= sample.sustain.end {
            sample.sustain = Loop::default();
        }
    }
    module.ultratracker = Some(Box::new(ultra));
    Ok(module)
}

/// A loop may end a little past its sample: the card then plays what lies
/// there in its memory, which is the sample put after it. (The file says
/// where each is.)
fn run_on(samples: &mut [Sample], places: &[(u32, bool)]) {
    const FURTHEST: usize = 256;
    for index in 0..samples.len() {
        let (place, wide) = places[index];
        let length = samples[index].data.len();
        let missing = (samples[index].sustain.end as usize).saturating_sub(length);
        if wide || length == 0 || missing == 0 || missing > FURTHEST {
            continue;
        }
        let beyond: Vec<i16> = (0..missing)
            .map(|frame| {
                let at = place as usize + length + frame;
                let found = samples.iter().zip(places).find_map(|(other, &(start, wide))| {
                    other.data.get(at.checked_sub(start as usize)?).filter(|_| !wide)
                });
                found.copied().unwrap_or(0)
            })
            .collect();
        samples[index].data.extend(beyond);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::ORDER_SKIP;

    /// One channel, one pattern, one looped 8-bit sample, version 1.6.
    fn demo() -> Vec<u8> {
        let mut file = SIGNATURE.to_vec();
        file.push(b'4');
        let mut title = b"demo".to_vec();
        title.resize(32, b' ');
        file.extend(title);
        file.push(1);
        let mut line = b"a line".to_vec();
        line.resize(32, b' ');
        file.extend(line);
        // One sample.
        file.push(1);
        let mut name = b"bass".to_vec();
        name.resize(32, b' ');
        file.extend(name);
        file.extend([b' '; 12]);
        file.extend(2u32.to_le_bytes());
        file.extend(6u32.to_le_bytes());
        file.extend(100u32.to_le_bytes());
        file.extend(108u32.to_le_bytes());
        file.extend([128, 8]);
        file.extend(8363u16.to_le_bytes());
        file.extend(0i16.to_le_bytes());
        // Orders, channels - 1, patterns - 1, one pan byte.
        let mut orders = [0xFFu8; 256];
        orders[..3].copy_from_slice(&[0, 0xFE, 0]);
        file.extend(orders);
        file.extend([0, 0, 0x0C]);
        // Events: a note with a volume and a slide; a key-off repeated
        // twice; a speed; then 60 empty rows.
        file.extend([37, 1, 0xC1, 0x10, 0x80]);
        file.extend([0xFC, 2, 0, 0, 0x05, 0xC0, 0]);
        file.extend([0, 0, 0xFD, 0x40, 0x12]);
        file.extend([0xFC, 60, 0, 0, 0, 0, 0]);
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        file
    }

    #[test]
    fn a_16_bit_sample_is_marked_as_one() {
        // (Offsets into one with a loop count bytes.)
        let mut file = demo();
        let flags = SIGNATURE.len() + 1 + 32 + 1 + 32 + 1 + 32 + 12 + 16 + 1;
        assert_eq!(file[flags], 8);
        assert!(!load(&file).unwrap().samples[0].bits16);
        file[flags] = 8 | 4;
        file.extend([0; 8]);
        let sample = &load(&file).unwrap().samples[0];
        assert!(sample.bits16);
        assert_eq!((sample.sustain.start, sample.sustain.end, sample.data.len()), (1, 3, 8));
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!(module.type_name, "ult");
        assert_eq!(module.glide_carry, crate::module::GlideCarry::UntilNote);
        assert_eq!(module.tracker, "UltraTracker 1.6");
        assert_eq!(module.title, "demo");
        assert_eq!(module.message, "a line");
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 0]);
        assert_eq!(module.channels, 1);
        assert_eq!(module.channel_settings[0].pan, 0xCC);
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 64);
        // Volume 0x80 ends up in the volume column, the slide as the effect.
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 32));
        assert_eq!((cell.effect, cell.param), (6, 0x10));
        // "Release the loop" is a key-off on the first tick.
        let key_off = (crate::module::NOTE_NONE, crate::module::EFFECT_KEY_OFF);
        assert_eq!([(cells[1].note, cells[1].effect), (cells[2].note, cells[2].effect)], [key_off, key_off]);
        // A break to row 40 and a speed: the break is the weightier, and
        // the speed finds no other channel to go to.
        assert_eq!((cells[3].effect, cells[3].param), (3, 40));
        assert!(cells[4..].iter().all(|cell| cell.is_empty()));

        let sample = &module.samples[0];
        assert_eq!(sample.name, "bass");
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        assert_eq!((sample.volume, sample.c5_speed), (32, 16726));
        assert_eq!(sample.sustain, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!(sample.loop_, Loop::default());
    }

    #[test]
    fn two_effects() {
        let event = |bytes: [u8; 5]| {
            let mut event = Event::default();
            let lost = read_event(&mut event, &mut Reader::new(&bytes), b'4').1;
            (event, lost)
        };
        // Two offsets make one fine offset.
        let (cell, _) = event([0, 0, 0x99, 0x80, 0x10]);
        assert_eq!((cell.cmd, cell.param), (Cmd::Offset, 0x42));
        // An offset past 0xFF00 frames keeps its high part in the volume
        // column.
        let (cell, _) = event([0, 0, 0x09, 0x80, 0x00]);
        assert_eq!((cell.cmd, cell.param, cell.vol_cmd, cell.vol), (Cmd::Offset, 0x00, VolCmd::Offset, 2));
        // Vibrato continuing with a volume slide: one effect.
        let (cell, _) = event([0, 0, 0xA4, 0x00, 0x20]);
        assert_eq!((cell.cmd, cell.param, cell.vol_cmd), (Cmd::VibratoVol, 0x20, VolCmd::None));
        // Speed and break: the break stays, the speed is handed back.
        let (cell, lost) = event([0, 0, 0xDF, 0x05, 0x10]);
        assert_eq!((cell.cmd, cell.param, lost), (Cmd::Break, 10, (Cmd::Speed, 5)));
        // Panning moves to the volume column.
        let (cell, _) = event([0, 0, 0x1B, 0x0F, 0x08]);
        assert_eq!((cell.vol_cmd, cell.vol, cell.cmd, cell.param), (VolCmd::Panning, 64, Cmd::PortaUp, 8));
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(b"MAS_UTrack").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        let mut wrong = file.clone();
        wrong[14] = b'7';
        assert_eq!(load(&wrong).err(), Some(LoadError::NotThisFormat));
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[0].data, vec![0x100, 0x200, 0x300, 0x400, 0x500, 0, 0, 0]);
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
