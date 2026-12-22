//! Composer 669 and UNIS 669 `.669` files.
//!
//! Eight channels, 64-row patterns, and a handful of effects that work in
//! hertz rather than in periods or semitones. Composer 669's own songs keep
//! its effects' numbers as they are, for [`crate::player`] to play its way;
//! UNIS 669's are turned into slides in hertz.

use crate::load::common::{Cmd, Grid, MAX_PADDING, Retry, Rules, orders, padded_text, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_MIN, Sample};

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
            // On a Sound Blaster Pro, all the way to the sides.
            let pan = match (channel & 1 != 0, extended) {
                (false, true) => 0x30,
                (true, true) => 0xD0,
                (false, false) => 0,
                (true, false) => 0xFF,
            };
            ChannelSetting { pan, ..ChannelSetting::default() }
        })
        .collect();
    module.initial_speed = 4;
    if !extended {
        module.pattern_speeds = speeds[..pattern_count].to_vec();
    }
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
        let rows = if extended { ROWS } else { breaks[pattern] as usize + 1 };
        let mut grid = Grid::new(rows, CHANNELS);
        let bytes = reader.bytes(PATTERN_LENGTH)?;
        // A panning slide goes on until the channel's next note or effect.
        let mut effect = [0xFFu8; CHANNELS];
        for (index, (event, bytes)) in grid.events.iter_mut().zip(bytes.chunks_exact(3)).enumerate() {
            let channel = index % CHANNELS;
            let (note_instrument, instrument_volume, effect_param) = (bytes[0], bytes[1], bytes[2]);
            if note_instrument < 0xFE {
                event.note = (note_instrument >> 2) + 36 + NOTE_MIN;
                event.instrument = ((note_instrument & 0x03) << 4 | instrument_volume >> 4) + 1;
                effect[channel] = 0xFF;
            }
            if note_instrument <= 0xFE {
                event.set_volume((((instrument_volume & 0x0F) as u32 * 64 + 8) / 15) as u8);
            }
            if effect_param != 0xFF {
                effect[channel] = effect_param;
            }
            if effect[channel] == 0xFF {
                continue;
            }
            let (command, param) = (effect[channel] >> 4, effect[channel] & 0x0F);
            if !extended {
                effect[channel] = 0xFF;
                (event.cmd, event.param) = match command {
                    0 => (Cmd::PortaUp, param),
                    1 => (Cmd::PortaDown, param),
                    2 => (Cmd::TonePorta, param),
                    3 => (Cmd::S3mEx, 0x20 | param),
                    4 => (Cmd::Vibrato, param | param << 4),
                    5 => (Cmd::Speed, param),
                    _ => (Cmd::None, 0),
                };
                continue;
            }
            if command != 6 {
                effect[channel] = 0xFF;
            }
            (event.cmd, event.param) = match command {
                // Slides of 80 Hz a tick; towards a note, of 40 Hz (a
                // unit of slide being 5 Hz here).
                0 => (Cmd::PortaUp, param * 4),
                1 => (Cmd::PortaDown, param * 4),
                2 => (Cmd::TonePorta, param * 2),
                // Raises the sample's rate by 80 Hz a step: not reproduced.
                3 => (Cmd::S3mEx, 0x20 | param),
                4 => (Cmd::Vibrato, param | param << 4),
                5 => (Cmd::Speed, param),
                // UNIS 669's own: pan slides left and right, and retrigger.
                6 if param == 0 => (Cmd::PanSlide, 0x4F),
                6 if param == 1 => (Cmd::PanSlide, 0xF4),
                7 if extended && note_instrument < 0xFE => (Cmd::Retrig, param),
                _ => (Cmd::None, 0),
            };
            if matches!(event.cmd, Cmd::PortaUp | Cmd::PortaDown | Cmd::TonePorta) && param == 0 {
                (event.cmd, event.param) = (Cmd::None, 0);
            }
        }
        if extended {
            if breaks[pattern] < 63 {
                grid.write_effect(breaks[pattern] as usize, Cmd::Break, 0, Retry::NextRow);
            }
            grid.write_effect(0, Cmd::Speed, speeds[pattern], Retry::NextRow);
        }
        module.patterns.push(grid.pattern(&rules));
    }

    let pcm = Pcm { unsigned: true, ..Pcm::default() };
    let mut padding = MAX_PADDING;
    for (sample, length) in module.samples.iter_mut().zip(lengths) {
        (sample.data, _) = read_sample(&mut reader, pcm, length, &mut padding);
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
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0x30, 0xD0));
        let cells = &module.patterns[0].cells;
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 2, VolCmd::Volume, 64));
        assert_eq!((cell.effect, cell.param), (17, 3));
        // 160 Hz a tick: 32 units of 5 Hz.
        assert_eq!((cells[1].effect, cells[1].param), (6, 8));
        assert_eq!(module.slide_hertz, Some((5, 1)));
        assert!(module.one_loop_at_a_time);
        assert_eq!(module.vibrato, crate::module::Vibrato::Alternating { hertz: 167 });
        assert!(module.fast_portamentos);
        assert_eq!((cells[2].effect, cells[2].param), (16, 0xF4));
        // The pattern's speed, in the first channel without an effect.
        assert_eq!((cells[3].effect, cells[3].param), (1, 5));
        assert_eq!((cells[8].vol_cmd, cells[8].vol), (VolCmd::Volume, 34));
        assert_eq!((cells[10].effect, cells[10].param), (16, 0xF4));
        // The break.
        assert_eq!((cells[16].effect, cells[16].param), (3, 0));

        let sample = &module.samples[0];
        assert_eq!(sample.name, "bass.smp");
        assert_eq!(sample.data, vec![0, 0x1000, 0x2000, 0x3000, -0x1000, -0x2000]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 5 });
        // Composer 669 itself has no retrigger.
        let module = load(&demo(b"if")).unwrap();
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
