//! The two formats that go by `.amf`: the ASYLUM Music Format of the
//! Crusader games, an eight-channel relative of MOD, and DSMI's Advanced
//! Module Format, in which patterns are lists of tracks of events. DSMI's
//! compact variant (signature `DMF`, found in Webfoot games) loads here
//! too.

use crate::load::common::{Cmd, Event, Grid, MAX_PADDING, Rules, mod_effect, no_pattern, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_CUT, NOTE_MAX, NOTE_MIN, Sample, VolCmd};

pub fn load(data: &[u8]) -> Result<Module> {
    match load_asylum(data) {
        Err(LoadError::NotThisFormat) => load_dsmi(data),
        result => result,
    }
}

const ASYLUM_SIGNATURE: &[u8] = b"ASYLUM Music Format V1.0\0";
const ASYLUM_CHANNELS: usize = 8;
const ASYLUM_SAMPLE_SLOTS: usize = 64;
const ASYLUM_SAMPLE_HEADER: usize = 37;
const ROWS: usize = 64;

fn load_asylum(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    if data.get(..ASYLUM_SIGNATURE.len()) != Some(ASYLUM_SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    reader.skip(32)?;
    let speed = reader.u8()?;
    let tempo = reader.u8()?;
    let sample_count = reader.u8()? as usize;
    let pattern_count = reader.u8()? as usize;
    let order_count = reader.u8()? as usize;
    let restart = reader.u8()? as usize;
    if sample_count > ASYLUM_SAMPLE_SLOTS {
        return Err(LoadError::NotThisFormat);
    }
    let pattern_bytes = ROWS * ASYLUM_CHANNELS * 4;
    if reader.remaining() < 256 + ASYLUM_SAMPLE_SLOTS * ASYLUM_SAMPLE_HEADER + pattern_bytes * pattern_count {
        return Err(LoadError::Truncated);
    }

    // Panning runs 0..=128 here.
    let rules = Rules { pan7: true, ..Rules::new(Format::Mod) };
    let mut module = Module::new(rules.family);
    module.type_name = "amf".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.format_name = "ASYLUM Music Format".to_string();
    module.channels = ASYLUM_CHANNELS;
    module.channel_settings = (0..ASYLUM_CHANNELS)
        .map(|channel| ChannelSetting { pan: if matches!(channel & 3, 1 | 2) { 0xC0 } else { 0x40 }, ..ChannelSetting::default() })
        .collect();
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = if tempo == 0 { 125 } else { tempo as u32 };
    if restart < order_count {
        module.restart = restart;
    }
    module.orders = reader.bytes(256)?[..order_count].iter().map(|order| *order as u16).collect();

    let headers = reader.bytes(ASYLUM_SAMPLE_SLOTS * ASYLUM_SAMPLE_HEADER)?;
    let mut lengths = Vec::with_capacity(sample_count);
    let mut transposes = Vec::with_capacity(sample_count);
    for header in headers.chunks(ASYLUM_SAMPLE_HEADER).take(sample_count) {
        let mut header = Reader::new(header);
        let mut sample = Sample { c5_speed: 8363, global_volume: 64, ..Sample::default() };
        sample.name = header.string(22)?;
        // A signed nibble, as in MOD.
        sample.finetune = ((header.u8()? << 4) as i8) >> 4;
        sample.volume = header.u8()?.min(64);
        transposes.push(header.i8()?);
        let length = header.u32le()?;
        let loop_start = header.u32le()?;
        let loop_length = header.u32le()?;
        let loop_end = loop_start.saturating_add(loop_length);
        if loop_length > 2 && loop_end <= length {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end: loop_end };
        }
        lengths.push(length as usize);
        module.samples.push(sample);
    }

    // A sample's transposition is applied to the notes that play it: the
    // ones with its number, and those after them in the channel.
    let mut current = [0usize; ASYLUM_CHANNELS];
    for _ in 0..pattern_count {
        let mut grid = Grid::new(ROWS, ASYLUM_CHANNELS);
        let bytes = reader.bytes(pattern_bytes)?;
        for (index, (event, bytes)) in grid.events.iter_mut().zip(bytes.chunks_exact(4)).enumerate() {
            let (note, instrument, command, param) = (bytes[0], bytes[1], bytes[2], bytes[3]);
            let channel = index % ASYLUM_CHANNELS;
            if instrument != 0 {
                current[channel] = instrument as usize;
            }
            if note != 0 && note as u32 + 12 + NOTE_MIN as u32 <= NOTE_MAX as u32 {
                let transpose = transposes.get(current[channel].wrapping_sub(1)).copied().unwrap_or(0);
                let shifted = note as i32 + 12 + NOTE_MIN as i32 + transpose as i32;
                if (NOTE_MIN as i32..=NOTE_MAX as i32).contains(&shifted) {
                    event.note = shifted as u8;
                }
            }
            event.instrument = instrument;
            (event.cmd, event.param) = mod_effect(command, param);
            if event.cmd == Cmd::None {
                event.param = 0;
            }
        }
        module.patterns.push(grid.pattern(&rules));
    }

    let mut padding = MAX_PADDING;
    for (sample, length) in module.samples.iter_mut().zip(lengths) {
        (sample.data, _) = read_sample(&mut reader, Pcm::default(), length, &mut padding);
        sample.loop_.end = sample.loop_.end.min(sample.data.len() as u32);
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        }
    }
    Ok(module)
}

/// A DSMI sample header, in any of its three layouts.
struct DsmiSample {
    kind: u8,
    name: String,
    filename: String,
    /// Which block of sample data this is, counting from 1; 0 for none.
    index: u32,
    length: u32,
    rate: u32,
    volume: u8,
    loop_start: u32,
    loop_end: u32,
}

/// The effects, by event command with the high bit off.
const DSMI_EFFECTS: [Cmd; 24] = [
    Cmd::None,
    Cmd::Speed,
    Cmd::VolumeSlide,
    Cmd::Volume,
    Cmd::PortaUp,
    Cmd::None,
    Cmd::TonePorta,
    Cmd::Tremor,
    Cmd::Arpeggio,
    Cmd::Vibrato,
    Cmd::TonePortaVol,
    Cmd::VibratoVol,
    Cmd::Break,
    Cmd::Jump,
    Cmd::None,
    Cmd::Retrig,
    Cmd::Offset,
    Cmd::VolumeSlide,
    Cmd::PortaUp,
    Cmd::S3mEx,
    Cmd::S3mEx,
    Cmd::Tempo,
    Cmd::PortaUp,
    Cmd::Panning,
];

/// The amount a signed slide parameter slides down by.
fn negated(param: u8) -> u8 {
    (param as i8).wrapping_neg() as u8
}

/// Plays a track's events into one channel of a pattern.
fn read_track(grid: &mut Grid, channel: usize, track: &[u8]) {
    for bytes in track.chunks_exact(3) {
        let (row, command, value) = (bytes[0] as usize, bytes[1], bytes[2]);
        let Some(event) = grid.get_mut(row, channel) else { break };
        match command {
            0x00..=0x7E => {
                if command == 0 && value == 0 {
                    event.note = NOTE_CUT;
                } else {
                    event.note = if command < NOTE_MAX { command + NOTE_MIN } else { 0 };
                    if value != 0xFF {
                        event.set_volume(value);
                    }
                }
            }
            // An instrument without a note in the MOD this came from.
            0x7F => {}
            0x80 => event.instrument = value.wrapping_add(1),
            _ => dsmi_effect(event, command & 0x7F, value),
        }
    }
}

fn dsmi_effect(event: &mut Event, command: u8, value: u8) {
    let mut param = value;
    let mut cmd = DSMI_EFFECTS.get(command as usize).copied().unwrap_or(Cmd::None);
    let down = param & 0x80 != 0;
    match command {
        // Volume slides, alone or with a portamento or vibrato.
        0x02 | 0x0A | 0x0B => param = if down { negated(param) & 0x0F } else { (param & 0x0F) << 4 },
        0x03 => {
            param = param.min(64);
            if matches!(event.vol_cmd, VolCmd::None | VolCmd::Volume) {
                event.set_volume(param);
                cmd = Cmd::None;
            }
        }
        // Portamento up or down.
        0x04 => {
            if down {
                param = negated(param) & 0x7F;
            } else {
                cmd = Cmd::PortaDown;
            }
        }
        // Fine volume slide.
        0x11 => match param {
            0 => cmd = Cmd::None,
            _ if down => param = 0xF0 | negated(param) & 0x0F,
            _ => param = 0x0F | (param & 0x0F) << 4,
        },
        // Fine and extra-fine portamento.
        0x12 | 0x16 => {
            if param == 0 {
                cmd = Cmd::None;
            } else {
                cmd = if down { Cmd::PortaUp } else { Cmd::PortaDown };
                if down {
                    param = negated(param) & 0x0F;
                }
                // The extra-fine kind moves a quarter as far.
                param |= if command == 0x16 { 0xE0 } else { 0xF0 };
            }
        }
        // Note delay and note cut.
        0x13 => param = 0xD0 | param & 0x0F,
        0x14 => param = 0xC0 | param & 0x0F,
        0x17 => {
            if param == 100 {
                // Surround.
                param = 0xA4;
            } else {
                param = (param as i8 as i32 + 64).clamp(0, 128) as u8;
                if event.cmd != Cmd::None {
                    // The effect column is taken.
                    if matches!(event.vol_cmd, VolCmd::None | VolCmd::Panning) {
                        (event.vol_cmd, event.vol) = (VolCmd::Panning, param / 2);
                    }
                    cmd = Cmd::None;
                }
            }
        }
        _ => {}
    }
    if cmd != Cmd::None {
        (event.cmd, event.param) = (cmd, param);
    }
}

fn load_dsmi(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    let mut reader = file;
    let Ok(signature) = reader.bytes(4) else { return Err(LoadError::NotThisFormat) };
    let version = signature[3];
    let compact = match &signature[..3] {
        b"AMF" if version == 1 || (8..=14).contains(&version) => false,
        b"DMF" if (10..=14).contains(&version) => true,
        _ => return Err(LoadError::NotThisFormat),
    };
    let title = if compact { &[][..] } else { reader.bytes(32).map_err(|_| LoadError::NotThisFormat)? };
    let (Ok(sample_count), Ok(order_count), Ok(track_count)) = (reader.u8(), reader.u8(), reader.u16le()) else {
        return Err(LoadError::NotThisFormat);
    };
    let (sample_count, order_count, track_count) = (sample_count as usize, order_count as usize, track_count as usize);
    let channels = if version >= 9 { reader.u8().map_err(|_| LoadError::NotThisFormat)? as usize } else { 4 };
    let max_channels = if version < 12 { 16 } else { 32 };
    if sample_count == 0 || order_count == 0 || track_count == 0 || !(1..=max_channels).contains(&channels) {
        return Err(LoadError::NotThisFormat);
    }

    // Panning runs 0..=128, 0xA4 being surround.
    let rules = Rules { pan7: true, ..Rules::new(Format::S3m) };
    let mut module = Module::new(rules.family);
    if compact {
        module.type_name = "dmf".to_string();
        module.format_name = format!("DSMI Advanced Music Format (Compact) v{version}");
    } else {
        module.type_name = "amf".to_string();
        module.format_name = format!("DSMI Advanced Music Format v{version}");
        module.title = decode_text(title);
    }
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    module.channels = channels;
    module.channel_settings = (0..channels)
        .map(|channel| ChannelSetting { pan: if channel & 1 != 0 { 0xC0 } else { 0x40 }, ..ChannelSetting::default() })
        .collect();
    if version >= 11 {
        for setting in module.channel_settings.iter_mut() {
            match reader.i8().unwrap_or(0) {
                100 => (setting.pan, setting.surround) = (128, true),
                pan => setting.pan = ((pan as i32 + 64) * 2).clamp(0, 255) as u8,
            }
        }
        let _ = reader.bytes_lenient(max_channels - channels);
    } else if version >= 9 {
        let _ = reader.bytes_lenient(16);
    }
    if version >= 13 {
        let (tempo, speed) = (reader.u8().unwrap_or(0), reader.u8().unwrap_or(0));
        module.initial_tempo = if tempo < 32 { 125 } else { tempo as u32 };
        module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    }

    // The order list is just the patterns in order; each entry is a
    // length (in later versions) and a track per channel.
    module.orders = (0..order_count as u16).collect();
    let has_lengths = version >= 14;
    let entry_size = channels * 2 + if has_lengths { 2 } else { 0 };
    let table_start = reader.pos();
    let mut pattern_rows = Vec::with_capacity(order_count);
    for _ in 0..order_count {
        pattern_rows.push(if has_lengths { reader.u16le().unwrap_or(0) as usize } else { ROWS });
        let _ = reader.bytes_lenient(channels * 2);
    }

    // Version 10 files exist with the shorter sample headers of the
    // versions before: found out by whether the long ones make sense.
    let mut short_headers = false;
    if version == 10 && !compact {
        let mut probe = reader;
        for _ in 0..sample_count {
            let Ok(header) = probe.bytes(65) else { continue };
            let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
            let (index, length, loop_start, loop_end) = (word(46), word(50), word(57), word(61));
            let valid = header[0] <= 1
                && index as usize <= sample_count
                && length <= 0x100000
                && header[56] <= 64
                && loop_start <= length
                && loop_end <= length;
            if !valid {
                short_headers = true;
                break;
            }
        }
    }

    let mut samples = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        // A header the file ends in reads as zeros, in part or in whole.
        let size = if compact {
            20
        } else if version < 10 || short_headers {
            59
        } else {
            65
        };
        let mut bytes = [0u8; 65];
        if version < 10 || compact {
            if let Ok(present) = reader.bytes(size) {
                bytes[..size].copy_from_slice(present);
            }
        } else {
            let present = reader.bytes_lenient(size);
            bytes[..present.len()].copy_from_slice(present);
        }
        let mut header = Reader::new(&bytes);
        let kind = header.u8()?;
        let sample = if compact {
            // All that is left of the name is its first character.
            let filename = decode_text(header.bytes(1)?);
            let (index, length) = (header.u32le()?, header.u32le()?);
            let (rate, volume) = (header.u16le()? as u32, header.u8()?);
            let loop_start = header.u32le()?;
            let loop_end = header.u16le()? as u32 | (header.u8()? as u32) << 16;
            DsmiSample { kind, name: String::new(), filename, index, length, rate, volume, loop_start, loop_end }
        } else {
            let name = header.string(32)?;
            let filename = header.string(13)?;
            let index = header.u32le()?;
            if version < 10 {
                let (length, rate, volume) = (header.u16le()? as u32, header.u16le()? as u32, header.u8()?);
                let (mut loop_start, mut loop_end) = (header.u16le()? as u32, header.u16le()? as u32);
                if loop_end == 0xFFFF {
                    (loop_start, loop_end) = (0, 0);
                }
                DsmiSample { kind, name, filename, index, length, rate, volume, loop_start, loop_end }
            } else {
                let (length, rate, volume) = (header.u32le()?, header.u16le()? as u32, header.u8()?);
                let (loop_start, mut loop_end) = (header.u32le()?, header.u32le()?);
                if short_headers && loop_start > 0 {
                    loop_end = length;
                }
                DsmiSample { kind, name, filename, index, length, rate, volume, loop_start, loop_end }
            }
        };
        samples.push(sample);
    }

    // The track table maps the tracks patterns name to stored tracks.
    let mut track_map = Vec::with_capacity(track_count);
    for _ in 0..track_count {
        track_map.push(reader.u16le()? as usize);
    }
    let stored_tracks = track_map.iter().copied().max().unwrap_or(0);
    let mut tracks: Vec<&[u8]> = Vec::with_capacity(stored_tracks);
    for _ in 0..stored_tracks {
        let events = reader.u16le().unwrap_or(0) as usize;
        let _ = reader.u8();
        tracks.push(if events == 0 { &[] } else { reader.bytes_lenient(events * 3 + if version == 1 { 3 } else { 0 }) });
    }

    // Sample data, in the order of the samples' indices; samples sharing
    // an index share the data.
    let pcm = Pcm { unsigned: !compact, delta: compact, ..Pcm::default() };
    let mut padding = MAX_PADDING;
    let mut decoded: Vec<Vec<i16>> = vec![Vec::new(); sample_count];
    for index in 1..=sample_count as u32 {
        if reader.remaining() == 0 {
            break;
        }
        let start = reader;
        for (target, sample) in samples.iter().enumerate() {
            if sample.index != index {
                continue;
            }
            reader = start;
            (decoded[target], _) = read_sample(&mut reader, pcm, sample.length as usize, &mut padding);
            if compact {
                // Delta-coded unsigned values.
                for value in decoded[target].iter_mut() {
                    *value ^= i16::MIN;
                }
            }
        }
    }
    for (header, data) in samples.into_iter().zip(decoded) {
        let mut sample = Sample { global_volume: 64, ..Sample::default() };
        sample.name = header.name;
        sample.filename = header.filename;
        sample.c5_speed = header.rate;
        sample.volume = header.volume.min(64);
        let end = header.loop_end.min(data.len() as u32);
        if header.kind != 0 && header.loop_end > header.loop_start.saturating_add(2) && header.loop_end <= header.length {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: header.loop_start, end };
        }
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        }
        sample.data = data;
        module.samples.push(sample);
    }

    for (pattern, rows) in pattern_rows.into_iter().enumerate() {
        if rows == 0 || rows > 1024 {
            module.patterns.push(no_pattern());
            continue;
        }
        let mut grid = Grid::new(rows, channels);
        let entry = table_start + pattern * entry_size + if has_lengths { 2 } else { 0 };
        if let Ok(entry) = file.at(entry).and_then(|mut reader| reader.bytes(channels * 2)) {
            for (channel, track) in entry.chunks_exact(2).enumerate() {
                let track = u16::from_le_bytes([track[0], track[1]]) as usize;
                let stored = track.checked_sub(1).and_then(|index| track_map.get(index)).copied().unwrap_or(0);
                if let Some(events) = stored.checked_sub(1).and_then(|index| tracks.get(index)) {
                    read_track(&mut grid, channel, events);
                }
            }
        }
        module.patterns.push(grid.pattern(&rules));
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asylum() -> Vec<u8> {
        let mut file = ASYLUM_SIGNATURE.to_vec();
        file.resize(32, 0);
        // Speed, tempo, samples, patterns, orders, restart.
        file.extend([4, 130, 2, 1, 2, 1]);
        let mut orders = [0u8; 256];
        orders[1] = 0;
        file.extend(orders);
        for (finetune, transpose, length) in [(0x0Fu8, 0i8, 4u32), (1, 12, 2)] {
            let mut header = b"sample".to_vec();
            header.resize(22, 0);
            header.extend([finetune, 50, transpose as u8]);
            header.extend(length.to_le_bytes());
            header.extend(1u32.to_le_bytes());
            header.extend(3u32.to_le_bytes());
            file.extend(header);
        }
        file.resize(38 + 256 + 64 * 37, 0);
        let mut pattern = vec![0u8; ROWS * ASYLUM_CHANNELS * 4];
        pattern[..4].copy_from_slice(&[36, 1, 0x0D, 0x32]);
        pattern[4..8].copy_from_slice(&[36, 2, 0x08, 0x40]);
        // The next row of the second channel: no instrument, still transposed.
        pattern[36..40].copy_from_slice(&[38, 0, 0x0F, 0x80]);
        file.extend(pattern);
        file.extend([10, 20, 30, 40, 50, 60]);
        file
    }

    #[test]
    fn loads_an_asylum_file() {
        let module = load(&asylum()).unwrap();
        assert_eq!((module.type_name.as_str(), module.format), ("amf", Format::Mod));
        assert_eq!(module.format_name, "ASYLUM Music Format");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo, module.restart), (8, 4, 130, 1));
        assert_eq!(module.orders, vec![0, 0]);
        let pans: Vec<u8> = module.channel_settings.iter().map(|channel| channel.pan).collect();
        assert_eq!(pans, [0x40, 0xC0, 0xC0, 0x40, 0x40, 0xC0, 0xC0, 0x40]);
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 512);
        assert_eq!((cells[0].note, cells[0].instrument, cells[0].effect, cells[0].param), (49, 1, 13, 0x32));
        // The second sample is transposed an octave; panning 0x40 of 0x80 is the centre.
        assert_eq!((cells[1].note, cells[1].effect, cells[1].param), (61, 8, 0x7F));
        assert_eq!((cells[9].note, cells[9].effect, cells[9].param), (63, 15, 0x80));
        let sample = &module.samples[0];
        assert_eq!((sample.finetune, sample.volume), (-1, 50));
        assert_eq!(sample.data, vec![10 << 8, 20 << 8, 30 << 8, 40 << 8]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 4 });
        assert_eq!(module.samples[1].data, vec![50 << 8, 60 << 8]);
        assert_eq!(module.samples[1].loop_, Loop::default());
    }

    /// Version 14: two channels, one pattern of three rows, two samples
    /// sharing one block of data.
    fn dsmi() -> Vec<u8> {
        let mut file = b"AMF\x0E".to_vec();
        let mut title = b"demo".to_vec();
        title.resize(32, 0);
        file.extend(title);
        // Samples, orders, tracks, channels.
        file.extend([2, 1, 2, 0, 2]);
        let mut pans = [0u8; 32];
        pans[..2].copy_from_slice(&[(-64i8) as u8, 100]);
        file.extend(pans);
        file.extend([140, 5]);
        // The pattern: three rows, tracks 1 and 2.
        file.extend([3, 0, 1, 0, 2, 0]);
        for index in [1u32, 1] {
            let mut header = vec![1u8];
            let mut name = b"lead".to_vec();
            name.resize(32, 0);
            header.extend(name);
            header.extend([0; 13]);
            header.extend(index.to_le_bytes());
            header.extend(4u32.to_le_bytes());
            header.extend(8363u16.to_le_bytes());
            header.push(48);
            header.extend(0u32.to_le_bytes());
            header.extend(4u32.to_le_bytes());
            file.extend(header);
        }
        // Track map: track 1 is stored track 2, track 2 stored track 1.
        file.extend([2, 0, 1, 0]);
        // Stored track 1: a cut on row 2.
        file.extend([1, 0, 0]);
        file.extend([2, 0, 0]);
        // Stored track 2: a note with a volume, an instrument, a slide
        // down, a pan (which finds the effect column taken) on row 0; a
        // volume on row 1; and an event past the pattern's end.
        file.extend([6, 0, 0]);
        file.extend([0, 60, 40, 0, 0x80, 1, 0, 0x82, 0xFE, 0, 0x97, 32, 1, 0x83, 20, 9, 60, 0xFF]);
        file.extend([0x80, 0x90, 0xA0, 0xB0]);
        file
    }

    #[test]
    fn loads_a_dsmi_file() {
        let module = load(&dsmi()).unwrap();
        assert_eq!((module.type_name.as_str(), module.format), ("amf", Format::S3m));
        assert_eq!(module.format_name, "DSMI Advanced Music Format v14");
        assert_eq!(module.title, "demo");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (2, 5, 140));
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].surround), (0, true));
        assert_eq!(module.orders, vec![0]);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (3, 6));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (61, 2, 4, 0x02));
        // The volume column held the note's volume, so the pan is lost.
        assert_eq!((cell.vol_cmd, cell.vol), (VolCmd::Volume, 40));
        assert_eq!((pattern.cells[2].vol_cmd, pattern.cells[2].vol), (VolCmd::Volume, 20));
        assert_eq!(pattern.cells[5].note, NOTE_CUT);
        for sample in &module.samples {
            assert_eq!(sample.data, vec![0, 0x1000, 0x2000, 0x3000]);
            assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 0, end: 4 });
            assert_eq!((sample.volume, sample.c5_speed), (48, 8363));
        }
    }

    #[test]
    fn dsmi_effects() {
        let effect = |command: u8, value: u8| {
            let mut event = Event::default();
            dsmi_effect(&mut event, command, value);
            (event.cmd, event.param)
        };
        assert_eq!(effect(0x04, 0x10), (Cmd::PortaDown, 0x10));
        assert_eq!(effect(0x04, 0xF0), (Cmd::PortaUp, 0x10));
        assert_eq!(effect(0x11, 0xFD), (Cmd::VolumeSlide, 0xF3));
        assert_eq!(effect(0x11, 0x03), (Cmd::VolumeSlide, 0x3F));
        assert_eq!(effect(0x12, 0xFE), (Cmd::PortaUp, 0xF2));
        assert_eq!(effect(0x16, 0x02), (Cmd::PortaDown, 0xE2));
        assert_eq!(effect(0x13, 0x03), (Cmd::S3mEx, 0xD3));
        assert_eq!(effect(0x17, 100), (Cmd::Panning, 0xA4));
        assert_eq!(effect(0x17, 0), (Cmd::Panning, 64));
        assert_eq!(effect(0x30, 5), (Cmd::None, 0));
    }

    #[test]
    fn truncated_and_garbage() {
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"AMF\x0E").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"AMF\x05 and then some more bytes to be going on with").err(), Some(LoadError::NotThisFormat));
        let file = asylum();
        assert_eq!(load(&file[..1000]).err(), Some(LoadError::Truncated));
        assert_eq!(load(&file[..file.len() - 3]).unwrap().samples[1].data, vec![0, 0]);
        let file = dsmi();
        assert_eq!(load(&file[..file.len() - 2]).unwrap().samples[1].data, vec![0, 0x1000, 0, 0]);
        for file in [asylum(), dsmi()] {
            for length in 0..file.len() {
                let _ = load(&file[..length]);
            }
        }
    }
}
