//! General Digital Music `.gdm` files: the BWSB sound system's format,
//! made by converting other modules with 2GDM.
//!
//! The header names the format the song was converted from, and, as in
//! libopenmpt, the song is played by that format's rules.

use crate::load::common::{Cmd, Event, Grid, MAX_PADDING, Retry, Rules, no_pattern, orders, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::load::stm::{MIN_TEMPO, st2_tempo};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_MIN, Sample, VolCmd};

const HEADER_LENGTH: usize = 157;
const SAMPLE_HEADER_LENGTH: usize = 62;
const ROWS: usize = 64;

/// The format a file was converted from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Mod,
    Mtm,
    S3m,
    Composer669,
    Far,
    Ult,
    Stm,
    Med,
    Psm,
}

impl Origin {
    fn from_id(id: u16) -> Option<Origin> {
        Some(match id {
            1 => Origin::Mod,
            2 => Origin::Mtm,
            3 => Origin::S3m,
            4 => Origin::Composer669,
            5 => Origin::Far,
            6 => Origin::Ult,
            7 => Origin::Stm,
            8 => Origin::Med,
            9 => Origin::Psm,
            _ => return None,
        })
    }

    /// The rules the song plays by.
    fn family(self) -> Format {
        match self {
            Origin::Mod | Origin::Med => Format::Mod,
            Origin::Ult => Format::It,
            _ => Format::S3m,
        }
    }

    /// Sample rates stand for ProTracker finetunes, and only for those.
    fn finetuned(self) -> bool {
        matches!(self, Origin::Mod | Origin::Med | Origin::Mtm)
    }
}

/// The sample rates 2GDM writes for ProTracker's sixteen finetunes.
const FINETUNE_RATES: [u16; 16] =
    [8363, 8424, 8485, 8547, 8608, 8671, 8734, 8797, 7894, 7951, 8009, 8067, 8125, 8184, 8244, 8303];

const EFFECTS: [Cmd; 32] = [
    Cmd::None,
    Cmd::PortaUp,
    Cmd::PortaDown,
    Cmd::TonePorta,
    Cmd::Vibrato,
    Cmd::TonePortaVol,
    Cmd::VibratoVol,
    Cmd::Tremolo,
    Cmd::Tremor,
    Cmd::Offset,
    Cmd::VolumeSlide,
    Cmd::Jump,
    Cmd::Volume,
    Cmd::Break,
    Cmd::ModEx,
    Cmd::Speed,
    Cmd::Arpeggio,
    // Sets an internal flag.
    Cmd::None,
    Cmd::Retrig,
    Cmd::GlobalVolume,
    Cmd::FineVibrato,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::None,
    Cmd::S3mEx,
    Cmd::Tempo,
];

/// Reads a cell's chain of effects into `event`.
fn read_effects(event: &mut Event, chunk: &mut Reader, classic: bool) {
    (event.cmd, event.param) = (Cmd::None, 0);
    (event.vol_cmd, event.vol) = (VolCmd::None, 0);
    while chunk.remaining() >= 2 {
        let old = (event.cmd, event.param);
        let (effect, param) = (chunk.u8().unwrap_or(0), chunk.u8().unwrap_or(0));
        event.cmd = EFFECTS[(effect & 0x1F) as usize];
        event.param = param;
        match event.cmd {
            // Not to be taken for fine slides.
            Cmd::PortaUp | Cmd::PortaDown if param >= 0xE0 && !classic => event.param = 0xDF,
            Cmd::TonePortaVol | Cmd::VibratoVol if param & 0xF0 != 0 => event.param &= 0xF0,
            Cmd::Volume => {
                event.param = param.min(64);
                if !classic {
                    event.set_volume(param);
                    (event.cmd, event.param) = old;
                }
            }
            Cmd::ModEx => match param >> 4 {
                // Extra-fine slides.
                0x8 => (event.cmd, event.param) = (Cmd::PortaUp, 0xE0 | param & 0x0F),
                0x9 => (event.cmd, event.param) = (Cmd::PortaDown, 0xE0 | param & 0x0F),
                _ => {}
            },
            Cmd::Retrig if classic => (event.cmd, event.param) = (Cmd::ModEx, 0x90 | param & 0x0F),
            Cmd::S3mEx => {
                if param == 0x01 {
                    // Surround.
                    event.param = 0x91;
                } else if param & 0xF0 == 0x80 {
                    if classic {
                        event.cmd = Cmd::ModEx;
                    }
                } else {
                    event.cmd = Cmd::None;
                }
            }
            _ => {}
        }
        if event.cmd == Cmd::S3mEx && event.param >> 4 == 0x8 && event.vol_cmd == VolCmd::None {
            (event.vol_cmd, event.vol) = (VolCmd::Panning, (((event.param & 0x0F) as u32 * 64 + 8) / 15) as u8);
            (event.cmd, event.param) = old;
        }
        if effect & 0x20 == 0 {
            break;
        }
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    if data.get(..4) != Some(b"GDM\xFE") {
        return Err(LoadError::NotThisFormat);
    }
    let Ok(header) = file.at(0).and_then(|mut reader| reader.bytes(HEADER_LENGTH)) else {
        return Err(LoadError::NotThisFormat);
    };
    let mut header = Reader::new(header);
    header.skip(4)?;
    let title = header.bytes(32)?;
    let _musician = header.bytes(32)?;
    let eof = header.bytes(3)?;
    let magic = header.bytes(4)?;
    let format_version = (header.u8()?, header.u8()?);
    let _tracker_id = header.u16le()?;
    let tracker_major = header.u8()?;
    let _tracker_minor = header.u8()?;
    let pan_map = header.bytes(32)?;
    let master_volume = header.u8()?;
    let speed = header.u8()?;
    let tempo = header.u8()?;
    let origin = Origin::from_id(header.u16le()?);
    let order_offset = header.u32le()? as usize;
    let last_order = header.u8()? as usize;
    let pattern_offset = header.u32le()? as usize;
    let last_pattern = header.u8()? as usize;
    let sample_header_offset = header.u32le()? as usize;
    let sample_data_offset = header.u32le()? as usize;
    let last_sample = header.u8()? as usize;
    let message_offset = header.u32le()? as usize;
    let message_length = header.u32le()? as usize;
    let channels = pan_map.iter().position(|pan| *pan == 0xFF).unwrap_or(32);
    let Some(origin) = origin else { return Err(LoadError::NotThisFormat) };
    if eof != [13, 10, 26] || magic != b"GMFS" || format_version != (1, 0) || channels == 0 {
        return Err(LoadError::NotThisFormat);
    }

    let rules = Rules::new(origin.family());
    let classic = rules.family == Format::Mod;
    let mut module = Module::new(rules.family);
    module.type_name = "gdm".to_string();
    module.format_name = "General Digital Music".to_string();
    module.tracker = format!("BWSB 2GDM {}.{}", tracker_major, format_version.1);
    module.title = decode_text(title);
    module.channels = channels;
    for pan in &pan_map[..channels] {
        let mut setting = ChannelSetting::default();
        match *pan {
            0..=15 => setting.pan = pan * 16 + 8,
            16 => setting.surround = true,
            _ => {}
        }
        module.channel_settings.push(setting);
    }
    module.global_volume = (master_volume as u32 * 2).min(128) as u8;
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = if tempo == 0 { 125 } else { tempo as u32 };

    if let Ok(mut reader) = file.at(order_offset)
        && let Ok(bytes) = reader.bytes(last_order + 1)
    {
        module.orders = orders(bytes, Some(0xFF), Some(0xFE));
    }

    let mut reader = file.at(sample_header_offset).map_err(|_| LoadError::Truncated)?;
    let mut formats = Vec::with_capacity(last_sample + 1);
    for _ in 0..=last_sample {
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        let Ok(header) = reader.bytes(SAMPLE_HEADER_LENGTH) else {
            formats.push((Pcm::default(), 0));
            module.samples.push(sample);
            continue;
        };
        let mut header = Reader::new(header);
        sample.name = header.string(32)?;
        sample.filename = header.string(12)?;
        header.skip(1)?;
        let mut length = header.u32le()?;
        let loop_start = header.u32le()?;
        let loop_end = header.u32le()?.wrapping_sub(1);
        let flags = header.u8()?;
        let rate = header.u16le()?;
        let volume = header.u8()?;
        let panning = header.u8()?;
        sample.c5_speed = rate as u32;
        if origin.finetuned() {
            // Any other rate plays as if untuned.
            let finetune = FINETUNE_RATES.iter().position(|known| *known == rate).unwrap_or(0);
            sample.finetune = if finetune < 8 { finetune as i8 } else { finetune as i8 - 16 };
            sample.c5_speed = FINETUNE_RATES[finetune] as u32;
        }
        let bits16 = flags & 0x02 != 0;
        if bits16 {
            length /= 2;
        }
        if flags & 0x01 != 0 {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end: loop_end };
        }
        // Without the flag the sample has no volume of its own.
        if flags & 0x04 != 0 && volume != 0xFF {
            sample.volume = volume.min(64);
        }
        if flags & 0x08 != 0 {
            sample.panning = Some(if panning > 15 { 128 } else { panning * 16 + 8 });
        }
        formats.push((Pcm { bits16, unsigned: true, ..Pcm::default() }, length as usize));
        module.samples.push(sample);
    }
    if let Ok(mut reader) = file.at(sample_data_offset) {
        let mut padding = MAX_PADDING;
        for (sample, (pcm, length)) in module.samples.iter_mut().zip(formats) {
            (sample.data, _) = read_sample(&mut reader, pcm, length, &mut padding);
        }
    }
    for sample in module.samples.iter_mut() {
        sample.loop_.end = sample.loop_.end.min(sample.data.len() as u32);
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        }
    }

    let mut only_amiga_notes = true;
    let mut slow = false;
    let mut reader = file.at(pattern_offset).unwrap_or(file.at(data.len())?);
    for _ in 0..=last_pattern {
        let length = reader.u16le().unwrap_or(0) as usize;
        if length <= 2 {
            module.patterns.push(no_pattern());
            continue;
        }
        let mut chunk = Reader::new(reader.bytes_lenient(length - 2));
        let mut grid = Grid::new(ROWS, channels);
        for row in 0..ROWS {
            loop {
                let what = chunk.u8().unwrap_or(0);
                if what == 0 {
                    break;
                }
                let Some(event) = grid.get_mut(row, (what & 0x1F) as usize) else { break };
                if what & 0x20 != 0 {
                    let (note, instrument) = match chunk.bytes(2) {
                        Ok(bytes) => (bytes[0], bytes[1]),
                        Err(_) => (0, 0),
                    };
                    if note != 0 {
                        // The high bit: do not retrigger (set on notes with a portamento).
                        let note = (note & 0x7F).wrapping_sub(1);
                        let note = (note & 0x0F) as u32 + 12 * (note >> 4) as u32 + 12 + NOTE_MIN as u32;
                        event.note = if note <= 120 { note as u8 } else { 0 };
                        only_amiga_notes &= event.note == 0 || (49..85).contains(&event.note);
                    }
                    event.instrument = instrument;
                }
                if what & 0x40 != 0 {
                    read_effects(event, &mut chunk, classic);
                }
            }
        }
        for row in 0..ROWS {
            for channel in 0..channels {
                let Some(event) = grid.get_mut(row, channel) else { continue };
                match (event.cmd, origin) {
                    // Played as Scream Tracker 2 would: the byte is a speed and a tempo.
                    (Cmd::Speed, Origin::Stm) if event.param != 0 => {
                        let tempo = st2_tempo(event.param).round().clamp(1.0, 255.0) as u8;
                        event.param = (event.param >> 4).max(1);
                        slow |= tempo < MIN_TEMPO;
                        grid.write_effect(row, Cmd::Tempo, tempo.max(MIN_TEMPO), Retry::PreviousRow);
                    }
                    // MultiTracker's vibrato is half as deep as Scream
                    // Tracker's: the fine vibrato, a quarter as deep, with
                    // the depth doubled.
                    (Cmd::Vibrato, Origin::Mtm) => {
                        let (speed, depth) = (event.param >> 4, event.param & 0x0F);
                        (event.cmd, event.param) = match depth {
                            0..=7 => (Cmd::FineVibrato, speed << 4 | depth * 2),
                            _ => (Cmd::Vibrato, speed << 4 | depth.div_ceil(2)),
                        };
                    }
                    _ => {}
                }
            }
        }
        module.patterns.push(grid.pattern(&rules));
    }
    if slow {
        module.warnings.push(format!("tempos below {MIN_TEMPO} are played as {MIN_TEMPO}"));
    }
    module.amiga_limits = origin == Origin::Mod && channels == 4 && only_amiga_notes;

    if message_length > 0
        && let Ok(mut reader) = file.at(message_offset)
    {
        let text = reader.bytes_lenient(message_length);
        let text = text.strip_suffix(&[0]).unwrap_or(text);
        let lines: Vec<String> = text
            .split(|byte| *byte == b'\n')
            .flat_map(|line| line.strip_suffix(b"\r").unwrap_or(line).split(|byte| *byte == b'\r'))
            .map(decode_text)
            .collect();
        module.message = lines.join("\n").trim_end().to_string();
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::ORDER_SKIP;

    /// Two channels (the second surround), one pattern, one sample,
    /// converted from the given format.
    fn demo(origin: u16) -> Vec<u8> {
        let mut file = b"GDM\xFE".to_vec();
        let mut title = b"demo".to_vec();
        title.resize(32, 0);
        file.extend(title);
        file.extend([0; 32]);
        file.extend([13, 10, 26]);
        file.extend(b"GMFS");
        file.extend([1, 0, 0, 0, 1, 6]);
        let mut pans = [0xFFu8; 32];
        pans[..2].copy_from_slice(&[0, 16]);
        file.extend(pans);
        file.extend([64, 5, 130]);
        file.extend(origin.to_le_bytes());
        // Orders at 160, patterns at 240, sample header at 170, data at 232.
        file.extend(160u32.to_le_bytes());
        file.push(2);
        file.extend(240u32.to_le_bytes());
        file.push(0);
        file.extend(170u32.to_le_bytes());
        file.extend(232u32.to_le_bytes());
        file.push(0);
        file.extend(300u32.to_le_bytes());
        file.extend(8u32.to_le_bytes());
        file.extend([0; 12]);
        assert_eq!(file.len(), HEADER_LENGTH);
        file.resize(160, 0);
        file.extend([0, 0xFE, 0]);
        file.resize(170, 0);
        let mut name = b"bell".to_vec();
        name.resize(32, 0);
        file.extend(name);
        file.extend([0; 13]);
        file.extend(6u32.to_le_bytes());
        file.extend(1u32.to_le_bytes());
        file.extend(6u32.to_le_bytes());
        file.push(0x01 | 0x04 | 0x08);
        file.extend(8424u16.to_le_bytes());
        file.extend([50, 15]);
        assert_eq!(file.len(), 232);
        file.extend([0x80, 0x90, 0xA0, 0x70, 0x60, 0x50]);
        file.resize(240, 0);
        // The pattern: a note with a volume and a porta; a fine volume
        // slide with a pan; then on the next row a speed.
        let pattern = [
            0x60, 0x31, 1, 0x20 | 0x0C, 40, 0x01, 0xF0, //
            0x41, 0x20 | 0x0E, 0xA3, 0x1E, 0x8F, 0, //
            0x40, 0x0F, 0x45, 0,
        ];
        file.extend((pattern.len() as u16 + 2).to_le_bytes());
        file.extend(pattern);
        file.resize(300, 0);
        file.extend(b"hi\r\nyou\0");
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo(3)).unwrap();
        assert_eq!((module.type_name.as_str(), module.format), ("gdm", Format::S3m));
        assert_eq!(module.tracker, "BWSB 2GDM 1.0");
        assert_eq!(module.title, "demo");
        assert_eq!(module.message, "hi\nyou");
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (5, 130, 128));
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].surround), (8, true));
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 128);
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 1, VolCmd::Volume, 40));
        // A slide of 0xF0 is kept from being a fine slide.
        assert_eq!((cell.effect, cell.param), (6, 0xDF));
        // The pan goes to the volume column, the fine slide stays.
        let cell = cells[1];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::Panning, 64, 4, 0x3F));
        assert_eq!((cells[2].effect, cells[2].param), (1, 0x45));

        let sample = &module.samples[0];
        assert_eq!(sample.name, "bell");
        assert_eq!(sample.data, vec![0, 0x1000, 0x2000, -0x1000, -0x2000, -0x3000]);
        assert_eq!((sample.volume, sample.c5_speed, sample.panning), (50, 8424, Some(248)));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 5 });
    }

    #[test]
    fn plays_by_the_rules_of_the_original_format() {
        // From a MOD: ProTracker's numbering; the volume stays an effect
        // (the second of the chain wins), the pan becomes E8x.
        let module = load(&demo(1)).unwrap();
        assert_eq!(module.format, Format::Mod);
        let cells = &module.patterns[0].cells;
        assert_eq!((cells[0].vol_cmd, cells[0].effect, cells[0].param), (VolCmd::None, 1, 0xF0));
        assert_eq!((cells[1].effect, cells[1].param), (14, 0x8F));
        assert_eq!((module.samples[0].finetune, module.samples[0].c5_speed), (1, 8424));
        // From an STM: the speed byte is a speed and a tempo.
        let module = load(&demo(7)).unwrap();
        let cells = &module.patterns[0].cells;
        assert_eq!((cells[2].effect, cells[2].param), (1, 4));
        assert_eq!((cells[3].effect, cells[3].param), (20, 118));
        // From a ULT: Impulse Tracker's numbering.
        assert_eq!(load(&demo(6)).unwrap().format, Format::It);
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo(3);
        assert_eq!(load(b"GDM\xFE").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&demo(0)).err(), Some(LoadError::NotThisFormat));
        assert!(load(&file[..165]).is_err());
        let module = load(&file[..235]).unwrap();
        assert_eq!(module.samples[0].data, vec![0, 0x1000, 0x2000, 0, 0, 0]);
        assert_eq!(module.patterns[0].rows, 0);
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
