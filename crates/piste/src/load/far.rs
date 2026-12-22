//! Farandole Composer `.far` files.
//!
//! Sixteen channels, patterns of any length with a break row in their
//! header, and effects of the format's own. The player goes by those as the
//! file has them (see `player/farandole.rs`); the patterns on show have them
//! translated the way libopenmpt does, into Scream Tracker's letters.

use crate::load::common::{Cmd, Grid, MAX_PADDING, Retry, Rules, no_pattern, orders, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, FarCell, FarPattern, Farandole, Format, Loop, LoopKind, Module, Pattern, Sample};

const CHANNELS: usize = 16;
const HEADER_LENGTH: usize = 98;
/// The most rows it has room for in a pattern, and how many one that is not
/// in the file has.
const MOST_ROWS: usize = 256;
const BLANK_ROWS: usize = 64;
/// The message is a screen of lines this wide, without line ends.
const MESSAGE_WIDTH: usize = 132;

/// The effects, by the high nibble of the effect byte.
const EFFECTS: [Cmd; 16] = [
    Cmd::None,
    Cmd::PortaUp,
    Cmd::PortaDown,
    Cmd::TonePorta,
    Cmd::Retrig,
    // Vibrato depth, then speed.
    Cmd::Vibrato,
    Cmd::Vibrato,
    // Volume slide up, then down.
    Cmd::VolumeSlide,
    Cmd::VolumeSlide,
    // Sustained vibrato.
    Cmd::Vibrato,
    // Slide to a volume: becomes that volume.
    Cmd::None,
    // Panning.
    Cmd::S3mEx,
    // Note offset.
    Cmd::S3mEx,
    // Fine tempo down and up.
    Cmd::None,
    Cmd::None,
    Cmd::Speed,
];

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    if data.get(..4) != Some(b"FAR\xFE") || data.get(44..47) != Some(b"\r\n\x1A") {
        return Err(LoadError::NotThisFormat);
    }
    reader.skip(4)?;
    let title = reader.bytes(40)?;
    reader.skip(3)?;
    let header_length = reader.u16le()? as usize;
    let _version = reader.u8()?;
    let on_off = reader.bytes(CHANNELS)?;
    reader.skip(9)?;
    let speed = reader.u8()?;
    let panning = reader.bytes(CHANNELS)?;
    reader.skip(4)?;
    let message_length = reader.u16le()? as usize;
    if header_length < HEADER_LENGTH {
        return Err(LoadError::NotThisFormat);
    }
    if data.len() < header_length {
        return Err(LoadError::Truncated);
    }

    let rules = Rules::new(Format::It);
    let mut module = Module::new(rules.family);
    module.type_name = "far".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.format_name = "Farandole Composer".to_string();
    module.title = decode_text(title);
    module.channels = CHANNELS;
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = 80;
    module.mix_volume = 32;
    module.linear_slides = true;
    module.old_effects = true;
    module.compatible_gxx = true;
    // A tone portamento goes on until the next note.
    module.glide_carry = crate::module::GlideCarry::UntilNote;
    // Slides and vibrato add hertz, the same number whatever the pitch;
    // the vibrato is libopenmpt's own.
    module.slide_hertz = Some((36318, 1024));
    module.vibrato = crate::module::Vibrato::Plain { shift: 6, rests: false };
    module.channel_settings = (0..CHANNELS)
        .map(|channel| ChannelSetting {
            pan: ((panning[channel] & 0x0F) << 4) + 8,
            muted: on_off[channel] == 0,
            ..ChannelSetting::default()
        })
        .collect();

    let message = reader.bytes_lenient(message_length);
    let lines: Vec<String> = message
        .chunks(MESSAGE_WIDTH)
        .map(|line| {
            // A NUL is a blank here, not the end of the line.
            let line: Vec<u8> = line.iter().map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
            decode_text(&line)
        })
        .collect();
    module.message = lines.join("\n").trim_end().to_string();

    let order_bytes = reader.bytes(256)?;
    let _pattern_count = reader.u8()?;
    // (It goes by the end marker alone.)
    let _order_count = reader.u8()?;
    let restart = reader.u8()? as usize;
    let mut pattern_sizes = [0usize; 256];
    for size in pattern_sizes.iter_mut() {
        *size = reader.u16le()? as usize;
    }
    let order_count = order_bytes.iter().position(|order| *order == 0xFF).unwrap_or(order_bytes.len());
    module.orders = orders(&order_bytes[..order_count], None, None);
    module.restart = if restart < order_count { restart } else { 0 };
    let mut far = Farandole::default();

    reader.seek(header_length)?;
    for (index, size) in pattern_sizes.iter().enumerate() {
        if *size == 0 {
            continue;
        }
        let chunk = reader.bytes_lenient(*size);
        // Two bytes of header, then four bytes per channel per row.
        let mut chunk = Reader::new(chunk);
        let break_row = chunk.u8().unwrap_or(0) as usize;
        // It plays the row after the one named, too, whether or not the file
        // has it.
        let last = (break_row + 1).min(MOST_ROWS - 1);
        let rows = (size.saturating_sub(2) / (CHANNELS * 4)).clamp(last + 1, MOST_ROWS);
        let mut cells = vec![FarCell::default(); rows * CHANNELS];
        // What used to be the pattern's tempo.
        let _ = chunk.u8();
        let mut grid = Grid::new(rows, CHANNELS);
        for (event, cell) in grid.events.iter_mut().zip(&mut cells) {
            let Ok(bytes) = chunk.bytes(4) else { break };
            let (note, instrument, volume, effect) = (bytes[0], bytes[1], bytes[2], bytes[3]);
            *cell = FarCell { note, sample: instrument, volume, effect };
            if (1..=72).contains(&note) {
                event.note = note + 36;
                event.instrument = instrument.saturating_add(1);
            }
            if (1..=16).contains(&volume) {
                event.set_volume(((volume as u32 - 1) * 64 / 15) as u8);
            }
            let mut param = effect & 0x0F;
            match effect >> 4 {
                // Slides are fine ones.
                1 | 2 => param |= 0xF0,
                // The number of rows the slide is to take.
                3 if param != 0 => param = 60 / param,
                4 => param = 6 / (1 + param) + 1,
                6 | 7 => param *= 8,
                0x0A => event.set_volume((param << 2) + 4),
                0x0B => param |= 0x80,
                0x0C => param = (6 / (1 + param) + 1) | 0x0D,
                _ => {}
            }
            event.cmd = EFFECTS[(effect >> 4) as usize];
            event.param = if event.cmd == Cmd::None { 0 } else { param };
        }
        // The row the pattern ends at, if it is not the last.
        if last + 1 < rows {
            grid.write_effect(last, Cmd::Break, 0, Retry::NextRow);
        }
        if module.patterns.len() <= index {
            module.patterns.resize_with(index + 1, no_pattern);
            far.patterns.resize_with(index + 1, FarPattern::default);
        }
        module.patterns[index] = grid.pattern(&rules);
        far.patterns[index] = FarPattern { last, cells };
    }
    // One the file lacks is blank.
    for order in &module.orders {
        let index = *order as usize;
        if module.patterns.len() <= index {
            module.patterns.resize_with(index + 1, no_pattern);
            far.patterns.resize_with(index + 1, FarPattern::default);
        }
        if module.patterns[index].rows == 0 {
            module.patterns[index] = Pattern { rows: BLANK_ROWS, cells: vec![Default::default(); BLANK_ROWS * CHANNELS] };
            far.patterns[index].last = BLANK_ROWS - 1;
        }
    }
    module.farandole = Some(Box::new(far));

    // Samples: a bit per slot says which are there.
    let Ok(map) = reader.bytes(8) else { return Ok(module) };
    let mut padding = MAX_PADDING;
    for slot in 0..64 {
        if map[slot >> 3] & 1 << (slot & 7) == 0 {
            continue;
        }
        let Ok(header) = reader.bytes(48) else { break };
        let mut header = Reader::new(header);
        let name = header.string(32)?;
        let mut length = header.u32le()?;
        let _finetune = header.u8()?;
        let volume = header.u8()?;
        let mut loop_start = header.u32le()?;
        let mut loop_end = header.u32le()?;
        let kind = header.u8()?;
        // It loops whatever has somewhere to loop from, not what this says.
        let _loop_flags = header.u8()?;
        let looped = loop_end >= 5;
        let pcm = Pcm { bits16: kind & 1 != 0, ..Pcm::default() };
        if pcm.bits16 {
            length /= 2;
            loop_start /= 2;
            loop_end /= 2;
        }

        module.samples.resize_with(slot + 1, || Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() });
        let sample = &mut module.samples[slot];
        sample.name = name;
        sample.c5_speed = 8363 * 2;
        sample.volume = (volume as u32 * 4).min(64) as u8;
        (sample.data, _) = read_sample(&mut reader, pcm, length as usize, &mut padding);
        let end = loop_end.min(sample.data.len() as u32);
        if looped && end > loop_start {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end };
        }
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{NOTE_NONE, VolCmd};

    /// A file with one four-row pattern (number 1; slot 0 is empty) and
    /// one sample in slot 1.
    fn demo() -> Vec<u8> {
        let mut file = b"FAR\xFE".to_vec();
        let mut title = b"demo song".to_vec();
        title.resize(40, 0);
        file.extend(title);
        file.extend(b"\r\n\x1A");
        let message = b"hello";
        file.extend(((HEADER_LENGTH + message.len() + 771) as u16).to_le_bytes());
        file.push(0x10);
        file.extend([1; 16]);
        file.extend([0; 9]);
        file.push(4);
        file.extend((0..16).collect::<Vec<u8>>());
        file.extend([0; 4]);
        file.extend((message.len() as u16).to_le_bytes());
        file.extend(message);
        let mut orders = [0xFFu8; 256];
        orders[..3].copy_from_slice(&[1, 0xFE, 1]);
        // (Past the end.)
        orders[4] = 1;
        file.extend(orders);
        file.extend([2, 3, 0]);
        let rows = 4;
        let mut sizes = [0u16; 256];
        sizes[1] = (2 + rows * CHANNELS * 4) as u16;
        for size in sizes {
            file.extend(size.to_le_bytes());
        }
        // The pattern: break after row 1 (so the break lands on row 2)...
        file.extend([1, 0]);
        let mut cells = vec![0u8; rows * CHANNELS * 4];
        cells[..4].copy_from_slice(&[13, 1, 16, 0x12]);
        cells[4..8].copy_from_slice(&[0, 0, 0, 0xA3]);
        cells[8..12].copy_from_slice(&[99, 0, 0, 0xF5]);
        cells[12..16].copy_from_slice(&[0, 0, 0, 0xC1]);
        file.extend(cells);
        // Sample map: slot 1 only.
        file.extend([2, 0, 0, 0, 0, 0, 0, 0]);
        let mut name = b"sample".to_vec();
        name.resize(32, 0);
        file.extend(name);
        file.extend(8u32.to_le_bytes());
        file.extend([0, 15]);
        file.extend(2u32.to_le_bytes());
        file.extend(8u32.to_le_bytes());
        file.extend([1, 8]);
        file.extend([0, 1, 0, 2, 0, 3, 0, 4]);
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!(module.type_name, "far");
        assert_eq!(module.title, "demo song");
        assert_eq!(module.message, "hello");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (16, 4, 80));
        assert_eq!(module.glide_carry, crate::module::GlideCarry::UntilNote);
        assert_eq!(module.slide_hertz, Some((36318, 1024)));
        assert!(module.one_loop_at_a_time);
        assert_eq!(module.vibrato, crate::module::Vibrato::Plain { shift: 6, rests: false });
        assert_eq!(module.orders, vec![1, 0xFE, 1]);
        assert_eq!(module.channel_settings[3].pan, 0x38);
        assert_eq!(module.patterns.len(), 255);
        assert_eq!(module.patterns[0].rows, 0);
        let pattern = &module.patterns[1];
        assert_eq!((pattern.rows, pattern.cells.len()), (4, 64));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 2, VolCmd::Volume, 64));
        // The player has it as it was, and pattern 254, which the file lacks,
        // as 64 blank rows.
        let far = module.farandole.as_ref().unwrap();
        assert_eq!((far.patterns[1].last, far.patterns[254].last), (2, 63));
        assert_eq!(far.patterns[1].cells[0], FarCell { note: 13, sample: 1, volume: 16, effect: 0x12 });
        assert_eq!(module.patterns[254].rows, 64);
        // Slide up 2: a fine slide.
        assert_eq!((cell.effect, cell.param), (6, 0xF2));
        // Slide to volume 3.
        let cell = pattern.cells[1];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::Volume, 16, 0, 0));
        // An out-of-range note is dropped; speed 5.
        let cell = pattern.cells[2];
        assert_eq!((cell.note, cell.effect, cell.param), (NOTE_NONE, 1, 5));
        // Note offset.
        assert_eq!((pattern.cells[3].effect, pattern.cells[3].param), (19, 0x0D));
        // The break goes on the row after the one named, in the first
        // channel without an effect.
        assert_eq!((pattern.cells[2 * 16].effect, pattern.cells[2 * 16].param), (3, 0));
        assert!(pattern.cells[16..32].iter().chain(&pattern.cells[33..]).all(|cell| cell.is_empty()));

        assert_eq!(module.samples.len(), 2);
        assert!(module.samples[0].data.is_empty());
        let sample = &module.samples[1];
        assert_eq!(sample.name, "sample");
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, 0x400]);
        assert_eq!((sample.volume, sample.c5_speed), (60, 16726));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 4 });
    }

    #[test]
    fn a_break_near_the_end_is_dropped() {
        let mut file = demo();
        let pattern = HEADER_LENGTH + 5 + 771;
        file[pattern] = 2;
        let module = load(&file).unwrap();
        assert!(module.patterns[1].cells[16..].iter().all(|cell| cell.is_empty()));
        // One past the rows the file has adds what is missing.
        file[pattern] = 9;
        let module = load(&file).unwrap();
        assert_eq!((module.patterns[1].rows, module.farandole.unwrap().patterns[1].last), (11, 10));
    }

    #[test]
    fn whatever_has_a_loop_end_loops() {
        let mut file = demo();
        let sample = file.len() - 8 - 2;
        // Its flag says no, its end is far enough.
        file[sample + 1] = 0;
        assert_eq!(load(&file).unwrap().samples[1].loop_.kind, LoopKind::Forward);
        file[sample + 1] = 8;
        file[sample - 4] = 4;
        assert_eq!(load(&file).unwrap().samples[1].loop_, Loop::default());
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(b"FAR").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert!(load(&file[..200]).is_err());
        // Cut inside the sample data: silence for the rest.
        let module = load(&file[..file.len() - 4]).unwrap();
        assert_eq!(module.samples[1].data, vec![0x100, 0x200, 0, 0]);
        // Cut inside the pattern: no samples, the pattern as far as it goes.
        let module = load(&file[..HEADER_LENGTH + 5 + 771 + 10]).unwrap();
        assert_eq!(module.patterns[1].rows, 4);
        assert!(module.samples.is_empty());
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
