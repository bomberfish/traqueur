//! PolyTracker `.ptm` files.
//!
//! The layout follows S3M's, the effects ProTracker's with a few more.
//! Sample data is delta-coded byte by byte, also in 16-bit samples. Effects
//! are written in Impulse Tracker's letters, which is how libopenmpt shows
//! them; [`crate::player`] has a way of its own with them, PolyTracker's.

use crate::load::common::{Cmd, Event, Grid, MAX_PADDING, Rules, orders};
use crate::load::reader::{LoadError, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_CUT, NOTE_NONE, Sample};

const HEADER_LENGTH: usize = 608;
const SAMPLE_HEADER_LENGTH: usize = 80;
const ROWS: usize = 64;

/// Decodes PolyTracker's sample data: a delta-coded byte stream which,
/// for 16-bit samples, then holds little-endian words.
fn decode(bytes: &[u8], bits16: bool, frames: usize, padding: &mut usize) -> Vec<i16> {
    let width = if bits16 { 2 } else { 1 };
    let present = bytes.len() / width;
    let decoded = frames.min(present.saturating_add(*padding));
    *padding -= decoded.saturating_sub(present).min(*padding);
    let mut value = 0u8;
    let mut stream = bytes.iter().map(|delta| {
        value = value.wrapping_add(*delta);
        value
    });
    let mut data = Vec::with_capacity(decoded);
    for _ in 0..decoded.min(present) {
        data.push(if bits16 {
            let low = stream.next().unwrap_or(0);
            i16::from_le_bytes([low, stream.next().unwrap_or(0)])
        } else {
            i16::from(stream.next().unwrap_or(0) as i8) << 8
        });
    }
    data.resize(decoded, 0);
    data
}

/// An effect as it is written for the player. What did nothing in
/// PolyTracker is nothing.
fn effect(command: u8, param: u8) -> (Cmd, u8) {
    let low = param & 15;
    match command {
        0 if param != 0 => (Cmd::Arpeggio, param),
        1 => (Cmd::PortaUp, param),
        2 => (Cmd::PortaDown, param),
        3 => (Cmd::TonePorta, param),
        4 => (Cmd::Vibrato, param),
        5 => (Cmd::TonePortaVol, param),
        6 => (Cmd::VibratoVol, param),
        7 => (Cmd::Tremolo, param),
        // From 0 to 128, in the card's sixteen steps.
        8 => (Cmd::S3mEx, 0x80 | ((param >> 3).max(1) - 1) & 15),
        9 => (Cmd::Offset, param),
        0xA => (Cmd::VolumeSlide, param),
        0xB => (Cmd::Jump, param),
        0xC => (Cmd::Volume, param),
        0xD => (Cmd::Break, param),
        0xE => match param >> 4 {
            1 => (Cmd::PortaUp, 0xF0 | low),
            2 => (Cmd::PortaDown, 0xF0 | low),
            4 if low < 4 => (Cmd::S3mEx, 0x30 | low),
            // Its middle is 8.
            5 => (Cmd::S3mEx, 0x20 | low ^ 8),
            6 => (Cmd::S3mEx, 0xB0 | low),
            7 if low < 4 => (Cmd::S3mEx, 0x40 | low),
            8 => (Cmd::S3mEx, param),
            9 if low != 0 => (Cmd::Retrig, low),
            0xA if low != 0 => (Cmd::VolumeSlide, low << 4 | 15),
            0xB if low != 0 => (Cmd::VolumeSlide, 0xF0 | low.min(14)),
            0xC if low != 0 => (Cmd::S3mEx, param),
            0xD | 0xE => (Cmd::S3mEx, param),
            _ => (Cmd::None, 0),
        },
        0xF if param > 0x20 => (Cmd::Tempo, param),
        0xF if param != 0 => (Cmd::Speed, param),
        0x10 => (Cmd::GlobalVolume, param.min(64) * 2),
        0x11 => (Cmd::Retrig, param),
        0x12 => (Cmd::FineVibrato, param),
        // Note slides, without and with retrigger.
        0x13 => (Cmd::NoteSlideUp, param),
        0x14 => (Cmd::NoteSlideDown, param),
        0x15 => (Cmd::NoteSlideUpRetrig, param),
        0x16 => (Cmd::NoteSlideDownRetrig, param),
        0x17 => (Cmd::ReverseOffset, param),
        _ => (Cmd::None, 0),
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    let mut reader = file;
    if data.get(44..48) != Some(b"PTMF") {
        return Err(LoadError::NotThisFormat);
    }
    let Ok(header) = reader.bytes(HEADER_LENGTH) else { return Err(LoadError::NotThisFormat) };
    let mut header = Reader::new(header);
    let title = header.bytes(28)?;
    let eof = header.u8()?;
    let version_low = header.u8()?;
    let version_high = header.u8()?;
    header.skip(1)?;
    let order_count = header.u16le()? as usize;
    let sample_count = header.u16le()? as usize;
    let pattern_count = header.u16le()? as usize;
    let channels = header.u16le()? as usize;
    let flags = header.u16le()?;
    header.skip(2 + 4 + 16)?;
    let pans = header.bytes(32)?;
    let order_bytes = header.bytes(256)?;
    if eof != 26
        || version_high > 2
        || flags != 0
        || !(1..=32).contains(&channels)
        || !(1..=256).contains(&order_count)
        || !(1..=255).contains(&sample_count)
        || !(1..=128).contains(&pattern_count)
    {
        return Err(LoadError::NotThisFormat);
    }
    let pattern_offsets: Vec<usize> =
        (0..pattern_count).map(|_| header.u16le().map(|offset| (offset as usize) << 4)).collect::<Result<_>>()?;
    if reader.remaining() < sample_count * SAMPLE_HEADER_LENGTH {
        return Err(LoadError::Truncated);
    }

    let rules = Rules { global7: true, ..Rules::new(Format::It) };
    let mut module = Module::new(rules.family);
    module.type_name = "ptm".to_string();
    module.format_name = "PolyTracker".to_string();
    module.tracker = format!("PolyTracker {version_high}.{version_low:02x}");
    module.title = decode_text(title);
    module.channels = channels;
    module.old_effects = true;
    module.pan_law = crate::module::PanLaw::EqualPower;
    module.compatible_gxx = true;
    module.orders = orders(&order_bytes[..order_count], Some(0xFF), Some(0xFE));
    module.channel_settings = pans[..channels]
        .iter()
        .map(|pan| ChannelSetting { pan: (pan & 0x0F) * 17, ..ChannelSetting::default() })
        .collect();

    let mut padding = MAX_PADDING;
    for _ in 0..sample_count {
        let mut header = Reader::new(reader.bytes(SAMPLE_HEADER_LENGTH)?);
        let mut sample = Sample { global_volume: 64, ..Sample::default() };
        let flags = header.u8()?;
        sample.filename = header.string(12)?;
        sample.volume = header.u8()?.min(64);
        // The speed is that of C-4.
        sample.c5_speed = header.u16le()? as u32 * 2;
        header.skip(2)?;
        let data_offset = header.u32le()? as usize;
        let mut length = header.u32le()?;
        let mut loop_start = header.u32le()?;
        let mut loop_end = header.u32le()?;
        header.skip(14)?;
        sample.name = header.string(28)?;
        let wide = flags & 0x10 != 0 && flags & 3 == 1;
        sample.bits16 = wide;
        if flags & 3 == 1 {
            // The card is told both ends a byte early, but for a 0.
            loop_start = loop_start.saturating_sub(1);
            loop_end = loop_end.saturating_sub(1);
            if wide {
                length /= 2;
                loop_start /= 2;
                loop_end /= 2;
            }
            if length != 0
                && let Ok(mut source) = file.at(data_offset)
            {
                let bytes = source.bytes_lenient((length as usize).saturating_mul(if wide { 2 } else { 1 }));
                sample.data = decode(bytes, wide, length as usize, &mut padding);
            }
            let end = loop_end.min(sample.data.len() as u32);
            if flags & 0x04 != 0 && loop_start < end {
                let kind = if flags & 0x08 != 0 { LoopKind::PingPong } else { LoopKind::Forward };
                sample.loop_ = Loop { kind, start: loop_start, end };
            }
        }
        module.samples.push(sample);
    }

    for offset in pattern_offsets {
        let mut grid = Grid::new(ROWS, channels);
        let source = if offset == 0 { None } else { file.at(offset).ok() };
        if let Some(mut source) = source {
            let mut row = 0;
            while row < ROWS {
                let Ok(what) = source.u8() else { break };
                if what == 0 {
                    row += 1;
                    continue;
                }
                // Channels beyond those in use are read and dropped.
                let mut scratch = Event::default();
                let event = grid.get_mut(row, (what & 0x1F) as usize).unwrap_or(&mut scratch);
                if what & 0x20 != 0 {
                    let (note, instrument) = pair(&mut source);
                    event.note = match note {
                        254 => NOTE_CUT,
                        1..=120 => note,
                        _ => NOTE_NONE,
                    };
                    event.instrument = instrument;
                }
                if what & 0x40 != 0 {
                    let (command, param) = pair(&mut source);
                    (event.cmd, event.param) = effect(command, param);
                }
                if what & 0x80 != 0 {
                    let volume = source.u8().unwrap_or(0);
                    if volume < 128 {
                        event.set_volume(volume);
                    }
                }
            }
        }
        module.patterns.push(grid.pattern(&rules));
    }
    Ok(module)
}

/// The next two bytes, or zeros (reading nothing) if both are not there.
fn pair(source: &mut Reader) -> (u8, u8) {
    match source.bytes(2) {
        Ok(bytes) => (bytes[0], bytes[1]),
        Err(_) => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::VolCmd;

    /// Two channels, one pattern, an 8-bit and a 16-bit sample.
    fn demo() -> Vec<u8> {
        let mut file = b"demo".to_vec();
        file.resize(28, 0);
        file.extend([26, 0x03, 0x02, 0]);
        for word in [2u16, 2, 1, 2, 0] {
            file.extend(word.to_le_bytes());
        }
        file.extend([0, 0]);
        file.extend(b"PTMF");
        file.extend([0; 16]);
        let mut pans = [7u8; 32];
        pans[1] = 15;
        file.extend(pans);
        let mut orders = [0xFFu8; 256];
        orders[0] = 0;
        file.extend(orders);
        // The pattern at paragraph 0x31.
        let mut offsets = [0u8; 256];
        offsets[0] = 0x31;
        file.extend(offsets);
        assert_eq!(file.len(), HEADER_LENGTH);
        for (index, (flags, length)) in [(0x05u8, 4u32), (0x11, 8)].into_iter().enumerate() {
            let mut header = vec![flags];
            header.extend(b"file.smp\0\0\0\0");
            header.push(40);
            header.extend(4181u16.to_le_bytes());
            header.extend([0, 0]);
            header.extend((0x300u32 + index as u32 * 4).to_le_bytes());
            header.extend(length.to_le_bytes());
            header.extend(1u32.to_le_bytes());
            header.extend(4u32.to_le_bytes());
            header.extend([0; 14]);
            let mut name = b"sample".to_vec();
            name.resize(28, 0);
            header.extend(name);
            header.extend(b"PTMS");
            file.extend(header);
        }
        assert_eq!(file.len(), 0x300);
        // Deltas: 1, 2, 3, 4 and then the words 0x0100, 0x0302...
        file.extend([1, 1, 1, 1]);
        file.extend([0, 1, 1, 1, 1, 1, 1, 1]);
        file.resize(0x310, 0);
        // Row 0: a note with volume and a pan; a global volume; row 1: an
        // offset into the 16-bit sample.
        file.extend([0x20 | 0x40 | 0x80, 61, 1, 0x08, 0x40, 33]);
        file.extend([0x40 | 1, 0x10, 0x30, 0]);
        file.extend([0x20 | 0x40, 62, 2, 0x09, 0x10, 0]);
        file.extend([0; 62]);
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!(module.type_name, "ptm");
        assert_eq!(module.tracker, "PolyTracker 2.03");
        assert_eq!(module.title, "demo");
        assert_eq!(module.orders, vec![0]);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0x77, 0xFF));
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 128);
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 33));
        // Panning 0x40 is S87.
        assert_eq!((cell.effect, cell.param), (19, 0x87));
        // Global volume 0x30 on Impulse Tracker's scale.
        assert_eq!((cells[1].effect, cells[1].param), (22, 0x60));
        // The offset is in bytes, which the player knows.
        assert_eq!((cells[2].note, cells[2].effect, cells[2].param), (62, 15, 0x10));
        assert!(!module.samples[0].bits16 && module.samples[1].bits16);

        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.filename.as_str()), ("sample", "file.smp"));
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, 0x400]);
        assert_eq!((sample.volume, sample.c5_speed), (40, 8362));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 0, end: 3 });
        let sample = &module.samples[1];
        assert_eq!(sample.data, vec![0x0100, 0x0302, 0x0504, 0x0706]);
        assert_eq!(sample.loop_, Loop::default());
    }

    #[test]
    fn effects_that_do_nothing_are_dropped() {
        assert_eq!(effect(0, 0), (Cmd::None, 0));
        assert_eq!(effect(0xE, 0x00), (Cmd::None, 0));
        assert_eq!(effect(0xE, 0x35), (Cmd::None, 0));
        assert_eq!(effect(0xE, 0x47), (Cmd::None, 0));
        assert_eq!(effect(0xF, 0), (Cmd::None, 0));
        assert_eq!(effect(0x18, 1), (Cmd::None, 0));
        // 32 is still a speed, and a break's row is not in decimal.
        assert_eq!(effect(0xF, 0x20), (Cmd::Speed, 0x20));
        assert_eq!(effect(0xF, 0x21), (Cmd::Tempo, 0x21));
        assert_eq!(effect(0xD, 0x20), (Cmd::Break, 0x20));
        assert_eq!(effect(8, 0x80), (Cmd::S3mEx, 0x8F));
        assert_eq!(effect(8, 0), (Cmd::S3mEx, 0x80));
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..100]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..700]).err(), Some(LoadError::Truncated));
        // Cut in the 16-bit sample: the patterns are gone, the samples
        // are padded.
        let module = load(&file[..0x300 + 7]).unwrap();
        assert_eq!(module.samples[1].data, vec![0x0100, 0, 0, 0]);
        assert!(module.patterns[0].cells.iter().all(|cell| cell.is_empty()));
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
