//! Digi Booster 1.x (`.digi`): ProTracker with up to eight channels,
//! optionally packed patterns and a few effects of its own.
//!
//! A fixed header (signature `DIGI Booster module`), names, patterns and
//! 8-bit samples. It plays by ProTracker's rules. Unlike a MOD's, its
//! channels all sit in the middle of the stereo field, as libopenmpt has
//! them.
//!
//! Not supported, there being no ProTracker effect for them: playing a
//! sample backwards (`E3x`), the high sample offset (`E8x`) and the
//! "robot" effect (`8xx`).

use crate::load::amigakit::{
    Cursor, Event, FINETUNE_HZ, Fx, PADDING, clip_loop, decode_sample, finetune, mod_effect, mod_entry, text,
};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{Format, Loop, LoopKind, Module, NOTE_CUT, Pattern, Sample};

const HEADER_BYTES: usize = 610;
const SAMPLES: usize = 31;
const ROWS: usize = 64;

/// One four-byte cell, with Digi Booster's own effects sorted out.
fn read_cell(raw: [u8; 4]) -> Event {
    let (mut event, command, param) = mod_entry(raw);
    (event.fx, event.param) = mod_effect(command, param);
    match event.fx {
        Fx::ModEx => match event.param & 0xF0 {
            // Play the sample backwards.
            0x30 => event.set_fx(Fx::Reverse, event.param & 0x0F),
            // Stop the sample.
            0x40 if event.param == 0x40 => {
                event.note = NOTE_CUT;
                event.set_fx(Fx::None, 0);
            }
            // High sample offset.
            0x80 => event.set_fx(Fx::Special, 0xA0 | (event.param & 0x0F)),
            _ => {}
        },
        // The "robot" effect.
        Fx::Panning => event.set_fx(Fx::None, 0),
        _ => {}
    }
    event
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    let header = file.take(HEADER_BYTES).ok_or(LoadError::NotThisFormat)?;
    let channels = header[25] as usize;
    let last_order = header[47] as usize;
    if &header[..20] != b"DIGI Booster module\0" || !(1..=8).contains(&channels) || last_order > 127 {
        return Err(LoadError::NotThisFormat);
    }
    let version = header[24];
    let packed = header[26] != 0;
    let last_pattern = header[46] as usize;
    let orders: Vec<u16> = header[48..48 + last_order + 1].iter().map(|entry| *entry as u16).collect();
    let field = |offset: usize, index: usize| {
        let at = offset + index * 4;
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };

    let title = text(&file.array::<32>());
    let mut samples = Vec::with_capacity(SAMPLES);
    for index in 0..SAMPLES {
        let tuning = finetune(header[579 + index]);
        samples.push(Sample {
            name: text(&file.array::<30>()),
            c5_speed: FINETUNE_HZ[(tuning & 0x0F) as usize],
            finetune: tuning,
            volume: header[548 + index].min(64),
            global_volume: 64,
            ..Sample::default()
        });
    }

    let mut patterns = Vec::with_capacity(last_pattern + 1);
    for _ in 0..=last_pattern {
        let mut events = vec![Event::default(); ROWS * channels];
        if packed {
            let length = file.u16be() as usize;
            let mut body = file.chunk(length);
            // A byte per row says which channels have a cell; the cells
            // follow row by row.
            let mask = body.array::<64>();
            for (row, mask) in mask.iter().enumerate() {
                for channel in 0..channels {
                    if mask & (0x80 >> channel) != 0 {
                        events[row * channels + channel] = read_cell(body.array::<4>());
                    }
                }
            }
        } else {
            // Unpacked patterns are stored channel by channel.
            let mut body = file.chunk(4 * ROWS * channels);
            for channel in 0..channels {
                for row in 0..ROWS {
                    events[row * channels + channel] = read_cell(body.array::<4>());
                }
            }
        }
        patterns.push(Pattern { rows: ROWS, cells: events.into_iter().map(Event::to_mod).collect() });
    }

    let mut padding = PADDING;
    for (index, sample) in samples.iter_mut().enumerate() {
        let length = field(176, index) as usize;
        let loop_start = field(300, index);
        let loop_length = field(424, index);
        sample.data = decode_sample(Pcm::default(), file.take_lenient(length), length, &mut padding).0;
        if loop_length != 0 {
            if let Some((start, end)) = clip_loop(loop_start, loop_start.saturating_add(loop_length), sample.data.len()) {
                sample.loop_ = Loop { kind: LoopKind::Forward, start, end };
            }
        }
    }

    let mut module = Module::new(Format::Mod);
    module.type_name = "digi".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    // An arpeggio plays its notes outright, starting on the second.
    module.arpeggio = crate::module::Arpeggio::HeldFromSecond;
    // Vibrato and tremolo on DigiBooster's own wave.
    module.oscillator = crate::module::Oscillator::DigiBooster;
    module.format_name = "DigiBooster".to_string();
    module.tracker = format!("Digi Booster {}.{}", version >> 4, version & 0x0F);
    module.title = title;
    module.channels = channels;
    module.channel_settings = vec![Default::default(); channels];
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    // No mixing level in the file: as with MOD, fewer channels play louder.
    module.mix_volume = (256 / module.channels.max(1)).clamp(32, 128) as u8;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A two-channel file with one pattern and one looped sample.
    fn tiny(packed: bool) -> Vec<u8> {
        let mut file = b"DIGI Booster module\0V1.6".to_vec();
        file.extend([0x16, 2, packed as u8]);
        file.extend([0; 19]);
        file.extend([0, 1]); // last pattern, last order
        let mut orders = [0u8; 128];
        orders[1] = 0;
        file.extend(orders);
        let mut lengths = [0u32; 31];
        let mut loop_starts = [0u32; 31];
        let mut loop_lengths = [0u32; 31];
        (lengths[0], loop_starts[0], loop_lengths[0]) = (6, 2, 4);
        for table in [lengths, loop_starts, loop_lengths] {
            file.extend(table.iter().flat_map(|value| value.to_be_bytes()));
        }
        let mut volumes = [0u8; 31];
        volumes[0] = 40;
        file.extend(volumes);
        let mut finetunes = [0u8; 31];
        finetunes[0] = 0x0F;
        file.extend(finetunes);
        assert_eq!(file.len(), HEADER_BYTES);
        file.extend(b"a tune\0".iter().chain([0u8; 25].iter()));
        file.extend(b"kick\0".iter().chain([0u8; 25].iter()));
        file.extend([0u8; 30 * 30]);

        // Row 0: C-5 with instrument 1 and a break to row 32 on channel 1,
        // "stop the sample" on channel 2. Row 1: backwards on channel 1.
        let cells = [[0x01, 0xAC, 0x1D, 0x32], [0x00, 0x00, 0x0E, 0x40], [0x00, 0x00, 0x0E, 0x31]];
        if packed {
            let mut body = [0u8; 64].to_vec();
            body[0] = 0xC0;
            body[1] = 0x80;
            body.extend(cells.concat());
            file.extend((body.len() as u16).to_be_bytes());
            file.extend(body);
        } else {
            let mut body = vec![0u8; 4 * 64 * 2];
            body[0..4].copy_from_slice(&cells[0]);
            body[4..8].copy_from_slice(&cells[2]);
            body[256..260].copy_from_slice(&cells[1]);
            file.extend(body);
        }
        file.extend([1, 2, 3, 4, 5, 6]);
        file
    }

    #[test]
    fn loads_both_pattern_layouts() {
        for packed in [false, true] {
            let module = load(&tiny(packed)).unwrap();
            assert_eq!((module.format, module.type_name.as_str()), (Format::Mod, "digi"));
            assert_eq!(module.arpeggio, crate::module::Arpeggio::HeldFromSecond);
            assert!(module.one_loop_at_a_time);
            assert_eq!((module.tracker.as_str(), module.title.as_str()), ("Digi Booster 1.6", "a tune"));
            assert_eq!((module.channels, module.orders.as_slice()), (2, &[0u16, 0][..]));
            assert_eq!(module.channel_settings[0].pan, 128);
            let pattern = &module.patterns[0];
            assert_eq!((pattern.rows, pattern.cells.len()), (64, 128));
            let cell = pattern.cells[0];
            assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (61, 1, 13, 0x32));
            let cell = pattern.cells[1];
            assert_eq!((cell.note, cell.effect, cell.param), (NOTE_CUT, 0, 0));
            // Backwards playback has an effect of its own.
            let cell = pattern.cells[2];
            assert_eq!((cell.effect, cell.param), (crate::module::EFFECT_REVERSE_SAMPLE, 1));

            assert_eq!(module.samples.len(), 31);
            let sample = &module.samples[0];
            assert_eq!((sample.name.as_str(), sample.volume, sample.finetune, sample.c5_speed), ("kick", 40, -1, 8303));
            assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600]);
            assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        }
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny(true);
        let module = load(&file[..file.len() - 2]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0, 0]);
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert_eq!(module.patterns.len(), 1);
                assert_eq!(module.patterns[0].cells.len(), 128);
                assert!(module.samples.iter().all(|sample| sample.loop_.end as usize <= sample.data.len()));
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        let mut file = tiny(false);
        file[25] = 9; // too many channels
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // An absurd sample length costs no more than the file holds.
        let mut file = tiny(false);
        file[176..180].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(load(&file).unwrap().samples[0].data.len() <= 6 + PADDING);
    }
}
