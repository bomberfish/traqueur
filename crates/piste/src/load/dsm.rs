//! Digital Sound Interface Kit `.dsm` files: a RIFF-like list of chunks
//! holding the song header, the patterns and the samples, with
//! ProTracker's effects.

use crate::load::common::{Event, Grid, MAX_PADDING, Rules, mod_effect, orders, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_FADE, NOTE_MAX, NOTE_MIN, Sample};

const SONG_HEADER_LENGTH: usize = 192;
const SAMPLE_HEADER_LENGTH: usize = 64;
const ROWS: usize = 64;
const MAX_PATTERNS: usize = 256;
const MAX_SAMPLES: usize = 4000;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    let Ok(magic) = reader.bytes(12) else { return Err(LoadError::NotThisFormat) };
    if &magic[..4] == b"DSMF" {
        // The headerless form has four more bytes here.
        reader.skip(4).map_err(|_| LoadError::NotThisFormat)?;
    } else if &magic[..4] != b"RIFF" || &magic[8..] != b"DSMF" {
        return Err(LoadError::NotThisFormat);
    }
    let (Ok(chunk), Ok(size)) = (reader.bytes(4), reader.u32le()) else { return Err(LoadError::NotThisFormat) };
    if chunk != b"SONG" {
        return Err(LoadError::NotThisFormat);
    }
    // What the chunk lacks of the header reads as zeros; what it has
    // beyond the header is taken for the next chunk.
    let mut header = [0u8; SONG_HEADER_LENGTH];
    let present = reader.bytes_lenient(SONG_HEADER_LENGTH.min(size as usize));
    header[..present.len()].copy_from_slice(present);
    let mut header = Reader::new(&header);
    let title = header.bytes(28)?;
    let _version = header.u16le()?;
    let _flags = header.u16le()?;
    let _order_position = header.u16le()?;
    let restart = header.u16le()? as usize;
    let order_count = header.u16le()? as usize;
    let _sample_count = header.u16le()?;
    let pattern_count = header.u16le()? as usize;
    let channels = header.u16le()? as usize;
    let global_volume = header.u8()?;
    let master_volume = header.u8()?;
    let speed = header.u8()?;
    let tempo = header.u8()?;
    let pans = header.bytes(16)?;
    let order_bytes = header.bytes(128)?;
    if order_count > 128 || channels > 16 || pattern_count > 256 || restart > 128 {
        return Err(LoadError::NotThisFormat);
    }
    let channels = channels.max(1);

    // Panning runs 0..=128, 0xA4 being surround.
    let rules = Rules { pan7: true, ..Rules::new(Format::S3m) };
    let mut module = Module::new(rules.family);
    module.type_name = "dsm".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.format_name = "DSIK Format".to_string();
    module.title = decode_text(title);
    module.channels = channels;
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = if tempo == 0 { 125 } else { tempo as u32 };
    module.global_volume = match global_volume.min(64) * 2 {
        0 => 128,
        volume => volume,
    };
    module.mix_volume = if master_volume == 0x80 { (256 / channels).min(128) as u8 } else { master_volume & 0x7F };
    module.channel_settings = pans[..channels]
        .iter()
        .map(|pan| ChannelSetting {
            pan: if *pan <= 0x80 { (*pan as u32 * 2).min(255) as u8 } else { 128 },
            surround: *pan == 0xA4,
            ..ChannelSetting::default()
        })
        .collect();
    module.orders = orders(&order_bytes[..order_count], Some(0xFF), Some(0xFE));
    if restart < order_count {
        module.restart = restart;
    }

    let mut padding = MAX_PADDING;
    while let (Ok(magic), Ok(size)) = (reader.bytes(4), reader.u32le()) {
        let mut chunk = Reader::new(reader.bytes_lenient(size as usize));
        match magic {
            b"PATT" if module.patterns.len() < MAX_PATTERNS => {
                let mut grid = Grid::new(ROWS, channels);
                let _ = chunk.bytes_lenient(2);
                let mut row = 0;
                while row < ROWS {
                    let Ok(flags) = chunk.u8() else { break };
                    if flags == 0 {
                        row += 1;
                        continue;
                    }
                    // Channels beyond those in use are read and dropped.
                    let mut scratch = Event::default();
                    let event = grid.get_mut(row, (flags & 0x0F) as usize).unwrap_or(&mut scratch);
                    if flags & 0x80 != 0 {
                        event.note = match chunk.u8().unwrap_or(0) {
                            0 => event.note,
                            note @ 1..=108 => note + 11 + NOTE_MIN,
                            // Fade, cut and key-off have Impulse Tracker's numbers.
                            note @ NOTE_FADE..=0xFF => note,
                            note if note <= NOTE_MAX => note,
                            _ => 0,
                        };
                    }
                    if flags & 0x40 != 0 {
                        event.instrument = chunk.u8().unwrap_or(0);
                    }
                    if flags & 0x20 != 0 {
                        event.set_volume(chunk.u8().unwrap_or(0));
                    }
                    if flags & 0x10 != 0 {
                        let (command, param) = match chunk.bytes(2) {
                            Ok(bytes) => (bytes[0], bytes[1]),
                            Err(_) => (0, 0),
                        };
                        (event.cmd, event.param) = mod_effect(command, param);
                        if event.cmd == crate::load::common::Cmd::None {
                            event.param = 0;
                        }
                    }
                }
                module.patterns.push(grid.pattern(&rules));
            }
            b"INST" if module.samples.len() < MAX_SAMPLES => {
                let mut sample = Sample { global_volume: 64, ..Sample::default() };
                let mut bytes = [0u8; SAMPLE_HEADER_LENGTH];
                if let Ok(present) = chunk.bytes(SAMPLE_HEADER_LENGTH) {
                    bytes.copy_from_slice(present);
                }
                let mut header = Reader::new(&bytes);
                sample.filename = header.string(13)?;
                let flags = header.u16le()?;
                sample.volume = header.u8()?.min(64);
                let length = header.u32le()?;
                let loop_start = header.u32le()?;
                let loop_end = header.u32le()?;
                header.skip(4)?;
                sample.c5_speed = header.u32le()?;
                sample.name = header.string(28)?;
                let pcm = Pcm {
                    bits16: flags & 0x04 != 0,
                    delta: flags & 0x40 != 0,
                    unsigned: flags & 0x42 == 0,
                    ..Pcm::default()
                };
                // The data is the rest of the chunk and no more.
                let frames = (length as usize).min(chunk.remaining() / pcm.byte_len(1) + padding);
                padding -= frames.saturating_sub(chunk.remaining() / pcm.byte_len(1));
                (sample.data, _) = read_sample(&mut chunk, pcm, frames, &mut 0);
                sample.data.resize(frames, 0);
                let end = loop_end.min(sample.data.len() as u32);
                if flags & 1 != 0 && loop_start < end {
                    sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end };
                }
                module.samples.push(sample);
            }
            _ => {}
        }
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{NOTE_OFF, VolCmd};

    fn chunk(file: &mut Vec<u8>, magic: &[u8; 4], body: &[u8]) {
        file.extend(magic);
        file.extend((body.len() as u32).to_le_bytes());
        file.extend(body);
    }

    fn demo() -> Vec<u8> {
        let mut file = b"RIFF\0\0\0\0DSMF".to_vec();
        let mut song = b"demo".to_vec();
        song.resize(28, 0);
        // Version, flags, order position, restart, orders, samples,
        // patterns, channels.
        for word in [0u16, 0, 0, 1, 2, 1, 1, 2] {
            song.extend(word.to_le_bytes());
        }
        song.extend([32, 0x80, 5, 130]);
        let mut pans = [0u8; 16];
        pans[1] = 0x80;
        song.extend(pans);
        let mut orders = [0xFFu8; 128];
        orders[..2].copy_from_slice(&[0, 0]);
        song.extend(orders);
        chunk(&mut file, b"SONG", &song);
        let mut pattern = vec![0, 0];
        // A note with everything; a key-off in a channel not in use and
        // one in use; then the rest of the rows.
        pattern.extend([0xF0, 49, 1, 40, 0x0D, 0x10]);
        pattern.extend([0x85, 0xFF, 0x81, 0xFF, 0]);
        pattern.extend([0; 63]);
        chunk(&mut file, b"PATT", &pattern);
        let mut sample = b"bass.smp\0\0\0\0\0".to_vec();
        sample.extend(3u16.to_le_bytes());
        sample.push(48);
        sample.extend(4u32.to_le_bytes());
        sample.extend(1u32.to_le_bytes());
        sample.extend(4u32.to_le_bytes());
        sample.extend(0u32.to_le_bytes());
        sample.extend(8000u32.to_le_bytes());
        let mut name = b"bass".to_vec();
        name.resize(28, 0);
        sample.extend(name);
        sample.extend([1, 2, 3, 0xFF]);
        chunk(&mut file, b"INST", &sample);
        chunk(&mut file, b"JUNK", &[1, 2, 3]);
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!((module.type_name.as_str(), module.format), ("dsm", Format::S3m));
        assert_eq!(module.title, "demo");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (2, 5, 130));
        assert_eq!((module.global_volume, module.mix_volume, module.restart), (64, 128, 1));
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 255));
        assert_eq!(module.orders, vec![0, 0]);
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 128);
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 40));
        assert_eq!((cell.effect, cell.param), (3, 0x10));
        assert_eq!(cells[1].note, NOTE_OFF);
        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.filename.as_str()), ("bass", "bass.smp"));
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, -0x100]);
        assert_eq!((sample.volume, sample.c5_speed), (48, 8000));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 4 });
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"RIFF\0\0\0\0DSMF").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"RIFF\0\0\0\0WAVEfmt \0\0\0\0").err(), Some(LoadError::NotThisFormat));
        // Cut inside the sample data: silence for the rest.
        let module = load(&file[..file.len() - 13]).unwrap();
        assert_eq!(module.samples[0].data, vec![0x100, 0x200, 0, 0]);
        // The headerless form.
        let mut bare = b"DSMF\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
        bare.extend(&file[12..]);
        assert_eq!(load(&bare).unwrap().title, "demo");
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
