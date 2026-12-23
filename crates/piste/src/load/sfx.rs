//! SoundFX 1.x (`.sfx`, 15 samples, signature `SONG`) and SoundFX 2.0 /
//! MultiMedia Sound (`.sfx2`, 31 samples, signature `SO31`): an early
//! Amiga tracker with four channels and its own small effect set.
//!
//! The file starts with the samples' lengths; the signature follows them.
//! SoundFX's effects are rewritten into ProTracker's, by whose rules the
//! song plays: its "slide by so many semitones at such a speed" becomes a
//! portamento on the first row and a tone portamento to the target note
//! on the rows after, and its relative volume effects become set-volume
//! effects, as in libopenmpt.

use crate::load::amigakit::{
    Cursor, Event, FINETUNE_HZ, Fx, amiga_panning, clip_loop, finetune, mod_entry, note_period, padded_text, vol,
};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{Format, Loop, LoopKind, Module, ORDER_END, Pattern, Sample};

const ROWS: usize = 64;
const MAX_SAMPLE_BYTES: u32 = 131072;

/// A 30-byte sample header.
struct Header {
    name: [u8; 22],
    /// For unlooped samples, in words.
    oneshot_length: u16,
    finetune: u8,
    volume: u8,
    /// In bytes, unlike the loop's length.
    loop_start: u16,
    loop_length: u16,
}

/// The fastest a slide between two notes may go without overshooting in
/// the five ticks a row slides for; 0 if the notes are out of range.
fn clamp_slide(rate: u8, low_note: u8, high_note: u8) -> u8 {
    match (note_period(low_note), note_period(high_note)) {
        (Some(low), Some(high)) if low_note < high_note => rate.min(((low - high) / 5) as u8),
        _ => 0,
    }
}

/// Where the signature is, and how many samples the file has.
fn detect(data: &[u8]) -> Option<(usize, u16)> {
    for (samples, magic) in [(15usize, b"SONG"), (31, b"SO31")] {
        let offset = samples * 4;
        if let Some(header) = data.get(offset..offset + 20) {
            let speed = u16::from_be_bytes([header[4], header[5]]);
            if &header[..4] == magic && speed >= 178 {
                return Some((samples, speed));
            }
        }
    }
    None
}

pub fn load(data: &[u8]) -> Result<Module> {
    let (sample_count, speed) = detect(data).ok_or(LoadError::NotThisFormat)?;
    let mut file = Cursor::new(data);
    let mut lengths = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let length = file.u32be();
        if length > MAX_SAMPLE_BYTES {
            return Err(LoadError::NotThisFormat);
        }
        lengths.push(length);
    }
    file.skip(20);

    let mut headers = Vec::with_capacity(sample_count);
    let mut invalid_chars = 0;
    for _ in 0..sample_count {
        let raw = file.array::<30>();
        let word = |at: usize| u16::from_be_bytes([raw[at], raw[at + 1]]);
        let mut name = [0u8; 22];
        name.copy_from_slice(&raw[..22]);
        invalid_chars += name.iter().filter(|byte| (1..32).contains(*byte)).count();
        // Binary garbage where names should be: not a SoundFX file.
        if invalid_chars >= 128 {
            return Err(LoadError::NotThisFormat);
        }
        headers.push(Header {
            name,
            oneshot_length: word(22),
            finetune: raw[24],
            volume: raw[25].min(64),
            loop_start: word(26),
            loop_length: word(28),
        });
    }
    // Conversions of the "Operation Stealth" music shifted every note
    // value left by a bit, the "stop" marker included, which turned it
    // into a pattern break.
    let fix_breaks = headers.first().is_some_and(|header| matches!(padded_text(&header.name).as_str(), "BASSE2.AMI" | "PRA1.AMI"));

    let Some(order_header) = file.take(130) else { return Err(LoadError::NotThisFormat) };
    let order_count = order_header[0] as usize;
    if order_count > 128 {
        return Err(LoadError::NotThisFormat);
    }
    let restart = order_header[1] as usize;
    let mut orders: Vec<u16> = order_header[2..2 + order_count].iter().map(|entry| *entry as u16).collect();
    let pattern_count = orders.iter().map(|entry| *entry as usize + 1).max().unwrap_or(0);
    if orders.is_empty() {
        orders.push(ORDER_END);
    }
    // The newer format has four more bytes here.
    if sample_count == 31 {
        file.skip(4);
    }

    // A sample's default volume, for the relative volume effects.
    let default_volume = |instrument: u8| (instrument as usize).checked_sub(1).and_then(|index| headers.get(index)).map_or(64, |header| header.volume);
    // Per channel: the last note played, and the semitone slide under way.
    let (mut last_note, mut slide_to, mut slide_rate) = ([0u8; 4], [0u8; 4], [0u8; 4]);
    let mut version = 0;
    let mut patterns = Vec::with_capacity(pattern_count);
    for _ in 0..pattern_count {
        let mut events = vec![Event::default(); ROWS * 4];
        for (index, slot) in events.iter_mut().enumerate() {
            let channel = index % 4;
            let mut raw = file.array::<4>();
            let mut m = Event::default();
            if raw[0] == 0xFF {
                last_note[channel] = 0;
                slide_rate[channel] = 0;
                if fix_breaks && raw[1] == 0xFC {
                    raw[1] = 0xFE;
                }
                match raw[1] {
                    // Stop the note.
                    0xFE => {
                        m.set_fx(Fx::Volume, 0);
                        *slot = m;
                        continue;
                    }
                    // Nothing.
                    0xFD => continue,
                    // Pattern break.
                    0xFC => {
                        m.set_fx(Fx::Break, 0);
                        version = 9;
                        *slot = m;
                        continue;
                    }
                    _ => {}
                }
            }

            let (entry, command, param) = mod_entry(raw);
            m = entry;
            if m.note != 0 {
                last_note[channel] = m.note;
                slide_rate[channel] = 0;
                if m.note < 49 {
                    version = version.max(8);
                }
            }
            if command != 0 || param != 0 {
                m.param = param;
                let sliding = slide_rate[channel] != 0;
                match command {
                    0x1 if !sliding => m.fx = Fx::Arpeggio,
                    // Portamento, as in Ultimate Soundtracker.
                    0x2 if !sliding && param & 0xF0 != 0 => m.set_fx(Fx::PortaDown, param >> 4),
                    0x2 if !sliding && param & 0x0F != 0 => m.set_fx(Fx::PortaUp, param & 0x0F),
                    // The filter on and off; a slide under way comes first.
                    0x3 if !sliding => m.set_fx(Fx::ModEx, 0x00),
                    0x4 if !sliding => m.set_fx(Fx::ModEx, 0x01),
                    // Louder or quieter than the sample's own volume. Beside
                    // a slide under way, the volume column takes it.
                    0x5 | 0x6 if m.instrument != 0 => {
                        let volume = default_volume(m.instrument);
                        let volume = if command == 0x5 { volume.wrapping_add(param).min(0x3F) } else { volume.saturating_sub(param) };
                        if sliding {
                            m.set_volume_column(vol::VOLUME, volume);
                        } else {
                            m.set_fx(Fx::Volume, volume);
                        }
                    }
                    // Slide down or up x semitones at speed y.
                    0x7 => {
                        slide_to[channel] = last_note[channel].wrapping_sub(param >> 4);
                        slide_rate[channel] = param & 0x0F;
                        m.set_fx(Fx::PortaDown, clamp_slide(slide_rate[channel], slide_to[channel], last_note[channel]));
                    }
                    0x8 => {
                        slide_to[channel] = last_note[channel].wrapping_add(param >> 4);
                        slide_rate[channel] = param & 0x0F;
                        m.set_fx(Fx::PortaUp, clamp_slide(slide_rate[channel], last_note[channel], slide_to[channel]));
                    }
                    // 9 is an automatic slide, known from version 1.8 on.
                    0x9 => version = version.max(8),
                    _ => {}
                }
            }

            // A slide under way carries on as a glide to its target note.
            if m.fx == Fx::None && slide_rate[channel] != 0 {
                if slide_to[channel] != 0 {
                    last_note[channel] = slide_to[channel];
                    m.note = if slide_to[channel] <= 120 { slide_to[channel] } else { 0 };
                    m.param = slide_rate[channel];
                    slide_to[channel] = 0;
                } else {
                    // The speed stays, whatever the row's own command says.
                    m.param = 0;
                }
                m.fx = Fx::TonePorta;
            }
            *slot = m;
        }
        patterns.push(Pattern { rows: ROWS, cells: events.into_iter().map(Event::to_mod).collect() });
    }

    let mut samples = Vec::with_capacity(sample_count);
    for (header, length) in headers.iter().zip(&lengths) {
        let stored = *length as usize;
        let body = file.take_lenient(stored);
        // Unlooped samples say how much of the data to play: often two
        // bytes less than there is, to avoid a click.
        let length = match stored {
            0 => 0,
            _ if header.loop_length > 1 => stored,
            _ => header.oneshot_length as usize * 2,
        };
        let tuning = finetune(header.finetune);
        let mut sample = Sample {
            name: padded_text(&header.name),
            data: Pcm::default().decode(body, length).0,
            c5_speed: FINETUNE_HZ[(tuning & 0x0F) as usize],
            finetune: tuning,
            volume: header.volume,
            global_volume: 64,
            ..Sample::default()
        };
        if length != 0 {
            let start = (header.loop_start as u32).min(length as u32 - 1);
            let end = (header.loop_start as u32 + header.loop_length as u32 * 2).min(length as u32);
            if start <= end && end >= 4 && end - start >= 4 {
                if let Some((start, end)) = clip_loop(start, end, length) {
                    sample.loop_ = Loop { kind: LoopKind::Forward, start, end };
                }
            }
        }
        samples.push(sample);
    }

    let mut module = Module::new(Format::Mod);
    if sample_count == 15 {
        module.type_name = "sfx".to_string();
        module.format_name = format!("SoundFX 1.{version}");
    } else {
        module.type_name = "sfx2".to_string();
        module.format_name = "SoundFX 2.0 / MultiMedia Sound".to_string();
    }
    // An arpeggio plays its notes outright, in an order of its own.
    module.arpeggio = crate::module::Arpeggio::HeldSoundFx;
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.channels = 4;
    module.channel_settings = amiga_panning(4);
    module.restart = if restart < order_count { restart } else { 0 };
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    module.initial_speed = 6;
    // The file's speed is a timer period, which seldom makes a whole tempo.
    module.set_initial_tempo((14565.0 * 122.0) / speed as f64);
    // No mixing level in the file: as with MOD, fewer channels play louder.
    module.mix_volume = (256 / module.channels.max(1)).clamp(32, 128) as u8;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::VolCmd;

    /// A file with one pattern and one looped sample in slot 1.
    fn tiny(sample_count: usize) -> Vec<u8> {
        let mut file = Vec::new();
        file.extend(8u32.to_be_bytes());
        file.extend(vec![0u8; (sample_count - 1) * 4]);
        file.extend(if sample_count == 15 { b"SONG" } else { b"SO31" });
        file.extend(14565u16.to_be_bytes());
        file.extend([0u8; 14]);
        let mut header = [0u8; 30];
        header[..4].copy_from_slice(b"lead");
        header[22..24].copy_from_slice(&3u16.to_be_bytes());
        header[25] = 40;
        header[26..28].copy_from_slice(&2u16.to_be_bytes()); // loop from byte 2
        header[28..30].copy_from_slice(&3u16.to_be_bytes()); // for 6 bytes
        file.extend(header);
        file.extend(vec![0u8; (sample_count - 1) * 30]);
        let mut orders = [0u8; 130];
        (orders[0], orders[1]) = (2, 1);
        file.extend(orders);
        if sample_count == 31 {
            file.extend([0u8; 4]);
        }
        let mut cells = [[0u8; 4]; 256];
        cells[0] = [0x01, 0xAC, 0x18, 0x32]; // C-5, slide up 3 semitones at speed 2
        cells[1] = [0x01, 0xAC, 0x15, 0x10]; // C-5, 16 louder than the sample
        cells[2] = [0xFF, 0xFE, 0x00, 0x00]; // stop
        cells[3] = [0x00, 0x00, 0x02, 0x30]; // portamento down 3
        cells[4] = [0x00, 0x00, 0x00, 0x00]; // the slide carries on
        cells[8] = [0x00, 0x00, 0x00, 0x00];
        cells[9] = [0xFF, 0xFC, 0x00, 0x00]; // break
        file.extend(cells.concat());
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        file
    }

    #[test]
    fn a_volume_command_leaves_the_slide_at_its_speed() {
        let mut file = tiny(15);
        // A note sliding up two semitones at speed 1, then two rows on a
        // quieter volume.
        let patterns = 530 + 130;
        for (row, event) in [[0x01, 0xAC, 0x18, 0x21], [0; 4], [0, 0, 0x16, 0x0A]].into_iter().enumerate() {
            file[patterns + row * 16..][..4].copy_from_slice(&event);
        }
        let module = load(&file).unwrap();
        let cell = |row: usize| module.patterns[0].cells[row * 4];
        assert_eq!((cell(1).effect, cell(1).param), (3, 1));
        assert_eq!((cell(2).effect, cell(2).param), (3, 0));
    }

    #[test]
    fn loads_both_kinds() {
        let module = load(&tiny(15)).unwrap();
        assert_eq!((module.format, module.type_name.as_str(), module.format_name.as_str()), (Format::Mod, "sfx", "SoundFX 1.9"));
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (4, 6, 122));
        assert_eq!((module.orders.as_slice(), module.restart), (&[0u16, 0][..], 1));
        assert_eq!(module.samples.len(), 15);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (64, 256));
        // The semitone slide: a portamento now, a glide to D#5 next row,
        // and the glide continuing after that.
        assert_eq!((pattern.cells[0].note, pattern.cells[0].effect, pattern.cells[0].param), (61, 1, 2));
        assert_eq!((pattern.cells[4].note, pattern.cells[4].effect, pattern.cells[4].param), (64, 3, 2));
        assert_eq!((pattern.cells[8].note, pattern.cells[8].effect, pattern.cells[8].param), (0, 3, 0));
        assert_eq!((pattern.cells[1].effect, pattern.cells[1].param), (12, 56));
        assert_eq!((pattern.cells[2].effect, pattern.cells[2].param, pattern.cells[2].vol_cmd), (12, 0, VolCmd::None));
        assert_eq!((pattern.cells[3].effect, pattern.cells[3].param), (2, 3));
        assert_eq!((pattern.cells[9].effect, pattern.cells[9].param), (13, 0));

        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.volume), ("lead", 40));
        assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 8 });

        let module = load(&tiny(31)).unwrap();
        assert_eq!((module.type_name.as_str(), module.samples.len()), ("sfx2", 31));
        assert_eq!(module.arpeggio, crate::module::Arpeggio::HeldSoundFx);
        assert_eq!(module.patterns[0].cells[0].note, 61);
        assert_eq!(module.samples[0].data.len(), 8);
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny(15);
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0, 0, 0]);
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == 256));
                assert!(module.samples.iter().all(|sample| sample.loop_.end as usize <= sample.data.len()));
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        // A sample longer than the format allows.
        let mut file = tiny(15);
        file[..4].copy_from_slice(&200_000u32.to_be_bytes());
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // A speed below the slowest timer value.
        let mut file = tiny(15);
        file[64..66].copy_from_slice(&100u16.to_be_bytes());
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
    }
}
