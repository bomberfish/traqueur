//! Composer 669 and UNIS 669 `.669` files.
//!
//! Eight channels, 64-row patterns, and a handful of effects that work in
//! hertz rather than in periods or semitones. Their numbers are kept as they
//! are, for [`crate::player`] to play as each program does.

use crate::load::common::{Cmd, Grid, MAX_PADDING, Rules, orders, padded_text, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_MIN, Sample};

/// Bytes at each end of a sample that UNIS 669 leaves out.
const UNHEARD: usize = 32;
const HEADER_LENGTH: usize = 497;
const SAMPLE_HEADER_LENGTH: usize = 25;
const CHANNELS: usize = 8;
const ROWS: usize = 64;
const PATTERN_LENGTH: usize = ROWS * CHANNELS * 3;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    let extended = match data.get(..2) {
        Some(b"if") => false,
        Some(b"JN") => true,
        _ => return Err(LoadError::NotThisFormat),
    };
    let Ok(header) = reader.bytes(HEADER_LENGTH) else { return Err(LoadError::NotThisFormat) };
    let message = &header[2..110];
    let (sample_count, pattern_count, restart) = (header[110] as usize, header[111] as usize, header[112] as usize);
    let (order_bytes, speeds, breaks) = (&header[113..241], &header[241..369], &header[369..497]);
    if sample_count > 64
        || restart >= 128
        || pattern_count > 128
        || message.iter().filter(|byte| (1..=31).contains(*byte)).count() > 40
    {
        return Err(LoadError::NotThisFormat);
    }
    for index in 0..128 {
        let order = order_bytes[index];
        if (128..0xFE).contains(&order) || (order < 128 && speeds[index] == 0) || speeds[index] > 15 || breaks[index] >= 64
        {
            return Err(LoadError::NotThisFormat);
        }
    }
    if reader.remaining() < sample_count * SAMPLE_HEADER_LENGTH + pattern_count * PATTERN_LENGTH {
        return Err(LoadError::NotThisFormat);
    }

    let rules = Rules::new(Format::It);
    let mut module = Module::new(rules.family);
    module.type_name = "669".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.format_name = "Composer 669".to_string();
    module.tracker = if extended { "UNIS 669" } else { "Composer 669" }.to_string();
    // The message's first line serves as the title.
    module.title = padded_text(&message[..36]);
    let lines: Vec<String> = message.chunks(36).map(padded_text).collect();
    module.message = lines.join("\n").trim_end().to_string();
    module.channels = CHANNELS;
    module.channel_settings = (0..CHANNELS)
        .map(|channel| {
            // On a Sound Blaster Pro, all the way to the sides; on UNIS
            // 669's Ultrasound, not.
            let pan = match (channel & 1 != 0, extended) {
                (false, true) => 4 * 17,
                (true, true) => 11 * 17,
                (false, false) => 0,
                (true, false) => 0xFF,
            };
            ChannelSetting { pan, ..ChannelSetting::default() }
        })
        .collect();
    module.initial_speed = 4;
    module.pattern_speeds = speeds[..pattern_count].to_vec();
    module.initial_tempo = 78;
    module.linear_slides = true;
    module.old_effects = true;
    module.compatible_gxx = true;
    // A slide goes on until the next note or effect.
    module.glide_carry = crate::module::GlideCarry::UntilNoteOrEffect;
    // Slides add hertz, the same number whatever the pitch, on every tick
    // of a row; the vibrato is a jump up and back every other tick.
    module.slide_hertz = Some((5, 1));
    module.fast_portamentos = true;
    module.vibrato = crate::module::Vibrato::Alternating { hertz: 167 };
    // Markers are kept inside the list, which is always this long.
    module.orders = orders(order_bytes, Some(0xFF), Some(0xFE));
    if order_bytes[restart] < pattern_count as u8 {
        module.restart = restart;
    }

    let mut lengths = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let mut header = Reader::new(reader.bytes(SAMPLE_HEADER_LENGTH)?);
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        sample.name = decode_text(header.bytes(13)?);
        sample.filename = sample.name.clone();
        let length = header.u32le()?;
        let loop_start = header.u32le()?;
        let loop_end = header.u32le()?;
        if length >= 0x400_0000 {
            return Err(LoadError::NotThisFormat);
        }
        // (Composer 669 plays to the end of a sample whose loop ends past it.)
        if !(loop_end > length && (loop_start == 0 || !extended)) && loop_end != 0 {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end: loop_end.min(length) };
        }
        lengths.push(length as usize);
        module.samples.push(sample);
    }

    for pattern in 0..pattern_count {
        // The break is after its row, so the pattern may as well end there.
        let rows = breaks[pattern] as usize + 1;
        let mut grid = Grid::new(rows, CHANNELS);
        let bytes = reader.bytes(PATTERN_LENGTH)?;
        for (event, bytes) in grid.events.iter_mut().zip(bytes.chunks_exact(3)) {
            let (note_instrument, instrument_volume, effect_param) = (bytes[0], bytes[1], bytes[2]);
            if note_instrument < 0xFE {
                event.note = (note_instrument >> 2) + 36 + NOTE_MIN;
                event.instrument = ((note_instrument & 0x03) << 4 | instrument_volume >> 4) + 1;
            }
            if note_instrument <= 0xFE {
                event.set_volume((((instrument_volume & 0x0F) as u32 * 64 + 8) / 15) as u8);
            }
            if effect_param == 0xFF {
                continue;
            }
            // (Numbers kept as they are: the player knows what they are of.)
            let (command, param) = (effect_param >> 4, effect_param & 0x0F);
            (event.cmd, event.param) = match command {
                0 => (Cmd::PortaUp, param),
                1 => (Cmd::PortaDown, param),
                2 => (Cmd::TonePorta, param),
                3 => (Cmd::S3mEx, 0x20 | param),
                4 => (Cmd::Vibrato, param | param << 4),
                5 => (Cmd::Speed, param),
                // UNIS 669's own: a step of pan left or right (others end
                // what effect there is), and notes repeated.
                6 if extended => (Cmd::PanSlide, [0x4F, 0xF4].get(param as usize).copied().unwrap_or(0)),
                7 if extended => (Cmd::Retrig, param),
                _ => (Cmd::None, 0),
            };
        }
        module.patterns.push(grid.pattern(&rules));
    }

    let pcm = Pcm { unsigned: true, ..Pcm::default() };
    let mut padding = MAX_PADDING;
    for (sample, length) in module.samples.iter_mut().zip(lengths) {
        (sample.data, _) = read_sample(&mut reader, pcm, length, &mut padding);
        if extended {
            // UNIS 669 plays each sample from 32 bytes into it to 32 short of
            // its end, and passes over one of under 64.
            sample.data.truncate(sample.data.len().saturating_sub(UNHEARD));
            sample.data.drain(..UNHEARD.min(sample.data.len()));
            sample.loop_.end = sample.loop_.end.saturating_sub(2 * UNHEARD as u32);
        }
        sample.loop_.end = sample.loop_.end.min(sample.data.len() as u32);
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        }
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ORDER_END, VolCmd};

    fn demo(magic: &[u8; 2]) -> Vec<u8> {
        let mut file = magic.to_vec();
        let mut message = b"a title".to_vec();
        message.resize(36, b' ');
        message.extend(b"second line");
        message.resize(108, b' ');
        file.extend(message);
        // Samples, patterns, restart.
        file.extend([1, 1, 0]);
        let mut orders = [0xFFu8; 128];
        orders[0] = 0;
        file.extend(orders);
        file.extend([5; 128]);
        let mut breaks = [0u8; 128];
        breaks[0] = 2;
        file.extend(breaks);
        let mut name = b"bass.smp".to_vec();
        name.resize(13, 0);
        file.extend(name);
        file.extend(6u32.to_le_bytes());
        file.extend(1u32.to_le_bytes());
        file.extend(5u32.to_le_bytes());
        let mut pattern = vec![0xFFu8; PATTERN_LENGTH];
        // Row 0: a note (C-4, instrument 2, volume 15) with a retrigger; a
        // slide up; a pan slide, which carries on in the next row.
        pattern[..3].copy_from_slice(&[12 << 2, 0x1F, 0x73]);
        pattern[3..6].copy_from_slice(&[0xFF, 0xFF, 0x02]);
        pattern[6..9].copy_from_slice(&[0xFF, 0xFF, 0x61]);
        // Row 1: a volume alone.
        pattern[24..27].copy_from_slice(&[0xFE, 0x08, 0xFF]);
        file.extend(pattern);
        file.extend([0x80, 0x90, 0xA0, 0xB0, 0x70, 0x60]);
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo(b"JN")).unwrap();
        assert_eq!(module.type_name, "669");
        assert_eq!(module.tracker, "UNIS 669");
        assert_eq!(module.title, "a title");
        assert_eq!(module.message, "a title\nsecond line");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (8, 4, 78));
        assert_eq!(module.glide_carry, crate::module::GlideCarry::UntilNoteOrEffect);
        assert_eq!(module.orders, vec![0]);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (4 * 17, 11 * 17));
        let cells = &module.patterns[0].cells;
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 2, VolCmd::Volume, 64));
        assert_eq!((cell.effect, cell.param), (17, 3));
        assert_eq!((cells[1].effect, cells[1].param), (6, 2));
        assert_eq!(module.slide_hertz, Some((5, 1)));
        assert!(module.one_loop_at_a_time);
        assert_eq!(module.vibrato, crate::module::Vibrato::Alternating { hertz: 167 });
        assert!(module.fast_portamentos);
        assert_eq!((cells[2].effect, cells[2].param), (16, 0xF4));
        // The pattern's speed is beside it.
        assert!(cells[3].is_empty());
        assert_eq!(module.pattern_speeds, vec![5]);
        assert_eq!((cells[8].vol_cmd, cells[8].vol), (VolCmd::Volume, 34));
        assert!(cells[10].is_empty());
        // It ends at its break.
        assert_eq!(module.patterns[0].rows, 3);

        // (Its sample is too short for UNIS 669.)
        assert_eq!(module.samples[0].name, "bass.smp");
        assert!(module.samples[0].data.is_empty());
        // Composer 669 itself has no retrigger.
        let module = load(&demo(b"if")).unwrap();
        let sample = &module.samples[0];
        assert_eq!(sample.data, vec![0, 0x1000, 0x2000, 0x3000, -0x1000, -0x2000]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 5 });
        assert_eq!(module.tracker, "Composer 669");
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 0xFF));
        // Its effects keep their numbers, and nothing is added to the cells:
        // the pattern ends at its break, and its speed is beside it.
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, module.pattern_speeds), (3, vec![5]));
        assert_eq!((pattern.cells[0].effect, pattern.cells[0].param), (0, 0));
        assert_eq!((pattern.cells[1].effect, pattern.cells[1].param), (6, 2));
        assert!(pattern.cells[2..8].iter().all(|cell| cell.is_empty()));
    }

    #[test]
    fn unis_669_leaves_out_the_ends_of_samples() {
        let mut file = demo(b"JN");
        file.truncate(file.len() - 6);
        for (at, value) in [(13, 100u32), (17, 10), (21, 90)] {
            file[HEADER_LENGTH + at..HEADER_LENGTH + at + 4].copy_from_slice(&value.to_le_bytes());
        }
        file.extend((0..100).map(|at| at + 0x80));
        let sample = load(&file).unwrap().samples.remove(0);
        assert_eq!((sample.data.len(), sample.data[0], sample.data[35]), (36, 32 << 8, 67 << 8));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 10, end: 26 });
    }

    #[test]
    fn a_loop_that_ends_past_its_sample_is_none() {
        let mut file = demo(b"if");
        file[HEADER_LENGTH + 21] = 7;
        assert_eq!(load(&file).unwrap().samples[0].loop_, Loop::default());
    }

    #[test]
    fn order_markers_and_validation() {
        let mut file = demo(b"if");
        file[113..117].copy_from_slice(&[0, 0xFF, 0, 0xFF]);
        assert_eq!(load(&file).unwrap().orders, vec![0, ORDER_END, 0]);
        // A pattern number out of range, a speed of 0, a break row past the end.
        for (at, value) in [(113, 0x90), (241, 0), (369, 64)] {
            let mut file = demo(b"if");
            file[at] = value;
            assert_eq!(load(&file).err(), Some(LoadError::NotThisFormat));
        }
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo(b"if");
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"if").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..600]).err(), Some(LoadError::NotThisFormat));
        let module = load(&file[..file.len() - 4]).unwrap();
        assert_eq!(module.samples[0].data, vec![0, 0x1000, 0, 0, 0, 0]);
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
