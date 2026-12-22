//! MultiTracker `.mtm` files.
//!
//! Patterns are lists of tracks, each one channel's 64 rows, with
//! ProTracker's effects; these are written in Scream Tracker's letters,
//! which is how libopenmpt shows them. [`crate::player`] has a way of its own
//! with them, MultiTracker's, and takes them back to what the file had.

use crate::load::common::{Cmd, Grid, MAX_PADDING, Rules, mod_effect, orders, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_MIN, Sample, VolCmd};
use crate::player::multitracker::middle_rate;

const HEADER_LENGTH: usize = 66;
const SAMPLE_HEADER_LENGTH: usize = 37;
/// A track: 64 rows of three bytes.
const TRACK_LENGTH: usize = 192;
const MESSAGE_WIDTH: usize = 40;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    let Ok(header) = reader.bytes(HEADER_LENGTH) else { return Err(LoadError::NotThisFormat) };
    let mut header = Reader::new(header);
    let magic = header.bytes(3)?;
    let version = header.u8()?;
    let title = header.bytes(20)?;
    let track_count = header.u16le()? as usize;
    let last_pattern = header.u8()? as usize;
    let last_order = header.u8()? as usize;
    let comment_size = header.u16le()? as usize;
    let sample_count = header.u8()? as usize;
    let _attribute = header.u8()?;
    let rows = header.u8()? as usize;
    let channels = header.u8()? as usize;
    let pans = header.bytes(32)?;
    if magic != b"MTM" || version >= 0x20 || last_order > 127 || rows > 64 || channels > 32 || channels == 0 {
        return Err(LoadError::NotThisFormat);
    }
    let needed =
        SAMPLE_HEADER_LENGTH * sample_count + 128 + TRACK_LENGTH * track_count + 64 * (last_pattern + 1) + comment_size;
    if reader.remaining() < needed {
        return Err(LoadError::Truncated);
    }

    let rules = Rules::new(Format::S3m);
    let mut module = Module::new(rules.family);
    module.type_name = "mtm".to_string();
    module.format_name = "MultiTracker".to_string();
    module.tracker = format!("MultiTracker {}.{}", version >> 4, version & 0x0F);
    module.title = decode_text(title);
    module.channels = channels;
    module.channel_settings = pans[..channels]
        .iter()
        .map(|pan| ChannelSetting { pan: (pan & 0x0F) * 17, ..ChannelSetting::default() })
        .collect();

    let mut formats = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let mut header = Reader::new(reader.bytes(SAMPLE_HEADER_LENGTH)?);
        let mut sample = Sample { global_volume: 64, ..Sample::default() };
        sample.name = header.string(22)?;
        let mut length = header.u32le()?;
        let mut loop_start = header.u32le()?;
        let loop_end = header.u32le()?;
        sample.finetune = header.i8()?;
        sample.volume = header.u8()?.min(64);
        let bits16 = header.u8()? & 1 != 0;
        if length > 2 {
            let mut loop_end = loop_end.max(1) - 1;
            loop_end = loop_end.min(length);
            // (It takes one of under eight frames for none.)
            if loop_start.saturating_add(7) > loop_end {
                (loop_start, loop_end) = (0, 0);
            }
            if bits16 {
                length /= 2;
                loop_start /= 2;
                loop_end /= 2;
            }
            if loop_end > 2 {
                sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end: loop_end };
            }
        } else {
            length = 0;
        }
        formats.push((Pcm { bits16: bits16 && length != 0, unsigned: true, ..Pcm::default() }, length as usize));
        module.samples.push(sample);
    }

    let order_bytes = reader.bytes(128)?;
    module.orders = orders(&order_bytes[..=last_order], Some(0xFF), Some(0xFE));

    let rows = if rows == 0 { 64 } else { rows };
    let tracks = reader.bytes_lenient(TRACK_LENGTH * track_count);
    let mut grids = Vec::with_capacity(last_pattern + 1);
    for _ in 0..=last_pattern {
        let mut grid = Grid::new(rows, channels);
        for channel in 0..32 {
            let track = reader.u16le().unwrap_or(0) as usize;
            if track == 0 || track > track_count || channel >= channels {
                continue;
            }
            let track = tracks.get(TRACK_LENGTH * (track - 1)..).unwrap_or(&[]);
            for (row, bytes) in track.chunks_exact(3).take(rows).enumerate() {
                let Some(event) = grid.get_mut(row, channel) else { break };
                let (note_instrument, instrument_command, mut param) = (bytes[0], bytes[1], bytes[2]);
                if note_instrument & 0xFC != 0 {
                    event.note = (note_instrument >> 2) + 36 + NOTE_MIN;
                }
                event.instrument = (note_instrument & 0x03) << 4 | instrument_command >> 4;
                let command = instrument_command & 0x0F;
                match command {
                    // A slide up has precedence.
                    0x0A => param &= if param & 0xF0 != 0 { 0xF0 } else { 0x0F },
                    // It takes a break's row as it is, and not as decimal.
                    0x0D if param >= 0x40 => param = 0,
                    _ => {}
                }
                let kind = param >> 4;
                match (command, kind) {
                    (0x08, _) | (0x0E, 0x0 | 0x3 | 0x4 | 0x6 | 0x7 | 0xF) => {}
                    (0x0C, _) if param > 64 => {}
                    (0x0D, _) => (event.cmd, event.param) = (Cmd::Break, param),
                    // Slides from 0xE0 up are Scream Tracker's fine ones.
                    (0x01, 0xE..) => {
                        (event.cmd, event.param) = (Cmd::PortaUp, param - 64);
                        (event.vol_cmd, event.vol) = (VolCmd::PortaUp, 16);
                    }
                    (0x02, 0xE..) => {
                        (event.cmd, event.param) = (Cmd::PortaDown, param - 64);
                        (event.vol_cmd, event.vol) = (VolCmd::PortaDown, 16);
                    }
                    (0x0E, 0xA) => (event.vol_cmd, event.vol) = (VolCmd::FineUp, param & 15),
                    (0x0E, 0xB) => (event.vol_cmd, event.vol) = (VolCmd::FineDown, param & 15),
                    // (On the row's first round, which for these is not nothing.)
                    (0x0E, 0xC | 0xD) => (event.cmd, event.param) = (Cmd::S3mEx, param),
                    _ if command != 0 || param != 0 => (event.cmd, event.param) = mod_effect(command, param),
                    _ => {}
                }
            }
        }
        grids.push(grid);
    }

    // It plays a pattern the file lacks as an empty one.
    let missing = module.orders.iter().filter(|order| **order < 100).max().map_or(0, |order| *order as usize + 1);
    while grids.len() < missing {
        grids.push(Grid::new(rows, channels));
    }
    module.patterns = grids.into_iter().map(|grid| grid.pattern(&rules)).collect();
    for index in 0..module.samples.len() {
        module.samples[index].c5_speed = middle_rate(&module, module.samples[index].finetune);
    }

    // The comment: lines of 39 characters and a terminator.
    let lines: Vec<String> = reader
        .bytes_lenient(comment_size)
        .chunks(MESSAGE_WIDTH)
        .map(|line| {
            let line: Vec<u8> =
                line.iter().take(MESSAGE_WIDTH - 1).map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
            decode_text(&line)
        })
        .collect();
    module.message = lines.join("\n").trim_end().to_string();

    let mut padding = MAX_PADDING;
    for (sample, (pcm, length)) in module.samples.iter_mut().zip(formats) {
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
    use crate::module::ORDER_SKIP;

    /// Two channels, one pattern of two tracks, one sample.
    fn demo() -> Vec<u8> {
        let mut file = b"MTM\x10".to_vec();
        let mut title = b"demo".to_vec();
        title.resize(20, 0);
        file.extend(title);
        file.extend(2u16.to_le_bytes());
        file.extend([0, 2]);
        file.extend(40u16.to_le_bytes());
        file.extend([1, 0, 0, 2]);
        let mut pans = [0u8; 32];
        pans[1] = 0x0F;
        file.extend(pans);
        // The sample: looped, finetune +1.
        let mut name = b"lead".to_vec();
        name.resize(22, 0);
        file.extend(name);
        file.extend(10u32.to_le_bytes());
        file.extend(1u32.to_le_bytes());
        file.extend(9u32.to_le_bytes());
        file.extend([1, 48, 0]);
        let mut orders = [0u8; 128];
        orders[..3].copy_from_slice(&[0, 0xFE, 0]);
        file.extend(orders);
        // Track 1: a note with a vibrato; a speed. Track 2: a fine slide
        // up; a filter effect, which is dropped.
        let mut track = vec![0u8; TRACK_LENGTH];
        track[..3].copy_from_slice(&[(13 << 2) | 0, (1 << 4) | 0x04, 0x43]);
        track[3..6].copy_from_slice(&[0, 0x0F, 0x04]);
        file.extend(track);
        let mut track = vec![0u8; TRACK_LENGTH];
        track[..3].copy_from_slice(&[0, 0x0E, 0xA2]);
        track[3..6].copy_from_slice(&[0, 0x0E, 0x01]);
        file.extend(track);
        // The pattern: tracks 1 and 2; a track for a channel not in use.
        let mut pattern = [0u8; 64];
        pattern[..6].copy_from_slice(&[1, 0, 2, 0, 1, 0]);
        file.extend(pattern);
        let mut comment = b"a comment".to_vec();
        comment.resize(40, 0);
        file.extend(comment);
        file.extend([0x80, 0x90, 0xA0, 0xB0, 0xC0, 0x70, 0x60, 0x50, 0x40, 0x30]);
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!(module.type_name, "mtm");
        assert_eq!(module.tracker, "MultiTracker 1.0");
        assert_eq!(module.title, "demo");
        assert_eq!(module.message, "a comment");
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 0]);
        assert_eq!((module.channels, module.channel_settings[0].pan, module.channel_settings[1].pan), (2, 0, 0xFF));
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (64, 128));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (50, 1, 8, 0x43));
        // Fine volume slide up 2.
        assert_eq!((pattern.cells[1].vol_cmd, pattern.cells[1].vol), (VolCmd::FineUp, 2));
        assert_eq!((pattern.cells[2].effect, pattern.cells[2].param), (1, 4));
        assert!(pattern.cells[3..].iter().all(|cell| cell.is_empty()));

        let sample = &module.samples[0];
        assert_eq!(sample.name, "lead");
        assert_eq!(sample.data[..3], [0, 0x1000, 0x2000]);
        assert_eq!(sample.data.len(), 10);
        assert_eq!((sample.volume, sample.c5_speed), (48, 8328));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 8 });
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(b"MTM").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..300]).err(), Some(LoadError::Truncated));
        let module = load(&file[..file.len() - 4]).unwrap();
        assert_eq!(module.samples[0].data[5..], [-0x1000, 0, 0, 0, 0]);
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
