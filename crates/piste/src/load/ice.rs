//! Ice Tracker 1.0 / 1.1 (`.ice`, signature `IT10`) and SoundTracker 2.6
//! (`.st26`, signature `MTN\0`): ProTracker's samples and effects, with
//! each pattern assembled from four separately stored tracks.
//!
//! The header is a MOD's (title, 31 samples), then the order count, the
//! track count, four track numbers per order and the signature at offset
//! 1464. Every order gets a pattern of its own. It plays by ProTracker's
//! rules.

use crate::load::amigakit::{
    Cursor, Event, FINETUNE_HZ, Fx, amiga_panning, clip_loop, finetune, mod_effect, mod_entry, mod_sample_shape,
    padded_text, write_effect,
};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{Format, Loop, LoopKind, Module, Pattern, Sample};

const SIGNATURE_OFFSET: usize = 1464;
const TRACKS_OFFSET: usize = 1468;
const ROWS: usize = 64;
/// Bytes in one track: 64 four-byte cells.
const TRACK_BYTES: usize = ROWS * 4;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    let (type_name, format_name, tracker) = match data.get(SIGNATURE_OFFSET..SIGNATURE_OFFSET + 4) {
        Some(b"MTN\0") => ("st26", "MnemoTroN SoundTracker", "SoundTracker 2.6"),
        Some(b"IT10") => ("ice", "Ice Tracker", "Ice Tracker 1.0 / 1.1"),
        _ => return Err(LoadError::NotThisFormat),
    };

    let title = padded_text(&file.array::<20>());
    let mut samples = Vec::with_capacity(31);
    let mut shapes = Vec::with_capacity(31);
    // Too much nonsense in the sample headers: some other file that
    // happens to have the signature.
    let mut invalid = 0;
    for _ in 0..31 {
        let raw = file.array::<30>();
        let word = |at: usize| u16::from_be_bytes([raw[at], raw[at + 1]]);
        let (length, loop_start, loop_length) = (word(22), word(26), word(28));
        let (tuning, volume) = (raw[24], raw[25]);
        invalid += (volume > 64) as u32 + (tuning > 15) as u32 + (loop_start as u32 > length as u32 * 2) as u32;
        if invalid > 40 {
            return Err(LoadError::NotThisFormat);
        }
        shapes.push(mod_sample_shape(length, loop_start, loop_length, true));
        let tuning = finetune(tuning);
        samples.push(Sample {
            name: padded_text(&raw[..22]),
            c5_speed: FINETUNE_HZ[(tuning & 0x0F) as usize],
            finetune: tuning,
            volume: volume.min(64),
            global_volume: 64,
            ..Sample::default()
        });
    }
    let order_count = file.u8() as usize;
    let track_count = file.u8() as usize;
    let tracks = file.array::<512>();
    if order_count > 128 || tracks.iter().any(|track| *track as usize > track_count) {
        return Err(LoadError::NotThisFormat);
    }

    // A speed with two different digits makes the song swing between
    // them from then on, row by row.
    let mut swing: u8 = 0;
    let mut patterns = Vec::with_capacity(order_count);
    for order in 0..order_count {
        let mut events = vec![Event::default(); ROWS * 4];
        for channel in 0..4 {
            // A track beyond the end of the file reads on from wherever
            // the last one stopped.
            file.seek(TRACKS_OFFSET + tracks[order * 4 + channel] as usize * TRACK_BYTES);
            for row in 0..ROWS {
                let (mut event, command, param) = mod_entry(file.array::<4>());
                // E1x and up only set the filter here, and 5 to 9 do not
                // exist.
                if !(command == 0x0E && param >= 0x10) && !(0x05..=0x09).contains(&command) {
                    (event.fx, event.param) = mod_effect(command, param);
                }
                events[row * 4 + channel] = event;
            }
        }
        for cells in events.chunks_mut(4) {
            for event in cells.iter_mut() {
                if matches!(event.fx, Fx::Speed | Fx::Tempo) {
                    event.fx = Fx::Speed;
                    if event.param & 0xF0 != 0 {
                        if event.param >> 4 != event.param & 0x0F && event.param & 0x0F != 0 {
                            swing = event.param;
                        }
                        event.param >>= 4;
                    }
                }
            }
            if swing != 0 {
                swing = swing.rotate_right(4);
                write_effect(cells, Fx::Speed, swing & 0x0F, false);
            }
        }
        patterns.push(Pattern { rows: ROWS, cells: events.into_iter().map(Event::to_mod).collect() });
    }

    file.seek(TRACKS_OFFSET + track_count * TRACK_BYTES);
    for (sample, (length, loop_)) in samples.iter_mut().zip(shapes) {
        let length = length as usize;
        sample.data = Pcm::default().decode(file.take_lenient(length), length).0;
        if let Some((start, end)) = loop_.and_then(|(start, end)| clip_loop(start, end, length)) {
            sample.loop_ = Loop { kind: LoopKind::Forward, start, end };
        }
    }

    let mut module = Module::new(Format::Mod);
    module.type_name = type_name.to_string();
    module.format_name = format_name.to_string();
    module.tracker = tracker.to_string();
    module.title = title;
    module.channels = 4;
    module.channel_settings = amiga_panning(4);
    module.orders = (0..order_count as u16).collect();
    if module.orders.is_empty() {
        // Nothing to play.
        module.orders.push(crate::module::ORDER_END);
    }
    module.patterns = patterns;
    module.samples = samples;
    // Slides stop at the lowest and highest notes, as in every Soundtracker.
    module.amiga_limits = true;
    // No mixing level in the file: as with MOD, fewer channels play louder.
    module.mix_volume = (256 / module.channels.max(1)).clamp(32, 128) as u8;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two orders sharing tracks, one looped sample.
    fn tiny(signature: &[u8; 4]) -> Vec<u8> {
        let mut file = b"an icy tune         ".to_vec();
        let mut header = [0u8; 30];
        header[..4].copy_from_slice(b"bell");
        header[22..24].copy_from_slice(&4u16.to_be_bytes()); // 8 bytes
        header[24] = 1;
        header[25] = 50;
        header[26..28].copy_from_slice(&1u16.to_be_bytes()); // loop from 2
        header[28..30].copy_from_slice(&3u16.to_be_bytes()); // for 6
        file.extend(header);
        file.extend([0u8; 30 * 30]);
        file.extend([2, 3]); // orders, tracks
        let mut tracks = [0u8; 512];
        tracks[..8].copy_from_slice(&[1, 0, 0, 0, 0, 1, 2, 0]);
        file.extend(tracks);
        file.extend(signature);
        assert_eq!(file.len(), TRACKS_OFFSET);
        // Track 0 is empty; track 1 has a note with a swinging speed and,
        // later, an effect that does not exist here; track 2 a jump.
        let mut track = [0u8; TRACK_BYTES];
        track[..4].copy_from_slice(&[0x01, 0xAC, 0x1F, 0x35]);
        track[8..12].copy_from_slice(&[0x00, 0x00, 0x09, 0x10]);
        file.extend([0u8; TRACK_BYTES]);
        file.extend(track);
        let mut track = [0u8; TRACK_BYTES];
        track[..4].copy_from_slice(&[0x00, 0x00, 0x0B, 0x01]);
        file.extend(track);
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        file
    }

    #[test]
    fn loads_both_signatures() {
        let module = load(&tiny(b"IT10")).unwrap();
        assert_eq!((module.format, module.type_name.as_str(), module.tracker.as_str()), (Format::Mod, "ice", "Ice Tracker 1.0 / 1.1"));
        let module = load(&tiny(b"MTN\0")).unwrap();
        assert_eq!((module.type_name.as_str(), module.format_name.as_str()), ("st26", "MnemoTroN SoundTracker"));
        assert_eq!((module.title.as_str(), module.channels), ("an icy tune", 4));
        assert_eq!(module.channel_settings.iter().map(|setting| setting.pan).collect::<Vec<_>>(), [64, 192, 192, 64]);
        // One pattern per order, built from the order's four tracks.
        assert_eq!(module.orders, [0, 1]);
        assert_eq!(module.patterns.len(), 2);
        let first = &module.patterns[0];
        assert_eq!((first.rows, first.cells.len()), (64, 256));
        // Speed 35 is speed 3 now, 5 on the next row, 3 on the one after.
        let cell = first.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (61, 1, 15, 3));
        assert_eq!((first.cells[4].effect, first.cells[4].param), (15, 5));
        assert_eq!((first.cells[8].effect, first.cells[8].param), (15, 3));
        // Effect 9 does not exist: the swing takes its place.
        assert_eq!((first.cells[8 + 1].effect, first.cells[8 + 1].param), (0, 0));
        let second = &module.patterns[1];
        assert_eq!((second.cells[1].note, second.cells[1].effect, second.cells[1].param), (61, 15, 3));
        assert_eq!((second.cells[2].effect, second.cells[2].param), (11, 1));

        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.volume, sample.finetune), ("bell", 50, 1));
        assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 8 });
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny(b"IT10");
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0, 0, 0]);
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert_eq!(module.patterns.len(), 2);
                assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == 256));
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        // A track number beyond the track count.
        let mut file = tiny(b"IT10");
        file[952] = 9;
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // Sample headers full of nonsense.
        let mut file = tiny(b"IT10");
        file[20..950].fill(0xFF);
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
    }
}
