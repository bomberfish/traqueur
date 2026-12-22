//! Scream Tracker 2 `.stm` files and their STMIK 0.2 `.stx` conversions,
//! which wrap the same patterns and effects in a layout close to S3M's.
//!
//! Scream Tracker 2 times its ticks from a "tempo" byte that also holds
//! the speed. The speed effect keeps that byte whole, and the module says
//! so ([`Module::st2_tempo`]): the player works out the tempo, which is
//! seldom a whole one. Versions 2.2 and 2.3 are played by rules of their
//! own, so their effects are kept as they are in the file.

use crate::load::common::{Cmd, Event, Grid, MAX_PADDING, Retry, Rules, read_sample, trim_orders};
use crate::tables::st2_tempo;
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_CUT, NOTE_MAX, NOTE_MIN, ORDER_END, Sample};

const CHANNELS: usize = 4;
const ROWS: usize = 64;
const STM_HEADER: usize = 48;
const STX_HEADER: usize = 64;

/// What the effects of a pattern leave to be settled at its end.
struct PatternState {
    /// File version (minor): before 2.21 tempos are in decimal.
    version: u8,
    /// The order a `B` effect asked for.
    break_position: Option<u8>,
    /// The row to put that jump on.
    break_row: usize,
}

impl PatternState {
    fn new(version: u8) -> PatternState {
        PatternState { version, break_position: None, break_row: ROWS - 1 }
    }

    /// Translates one effect into `event`.
    fn convert(&mut self, event: &mut Event, command: u8, mut param: u8, row: usize) {
        const EFFECTS: [Cmd; 16] = [
            Cmd::None,
            Cmd::Speed,
            Cmd::Jump,
            Cmd::Break,
            Cmd::VolumeSlide,
            Cmd::PortaDown,
            Cmd::PortaUp,
            Cmd::TonePorta,
            Cmd::Vibrato,
            Cmd::Tremor,
            Cmd::Arpeggio,
            // The rest can be entered but do nothing.
            Cmd::None,
            Cmd::None,
            Cmd::None,
            Cmd::None,
            Cmd::None,
        ];
        let mut cmd = EFFECTS[(command & 0x0F) as usize];
        match cmd {
            // The lower nibble has precedence, and there are no fine slides.
            Cmd::VolumeSlide => param &= if param & 0x0F != 0 { 0x0F } else { 0xF0 },
            Cmd::Break => {
                param = ((param & 0xF0) as u32 * 10 + (param & 0x0F) as u32) as u8;
                if let (Some(position), 0) = (self.break_position, param) {
                    // A jump followed by a break to row 0 is just the jump.
                    (cmd, param) = (Cmd::Jump, position);
                    self.break_position = None;
                }
                self.break_row = self.break_row.min(row);
            }
            Cmd::Jump => {
                // Not a jump at once: it names the order to go to when
                // the pattern ends, by a break or by running out.
                self.break_position = Some(param);
                self.break_row = ROWS - 1;
                cmd = Cmd::None;
            }
            Cmd::Tremor => {}
            Cmd::Speed => {
                if self.version < 21 {
                    param = ((param / 10) << 4).wrapping_add(param % 10);
                }
                // The byte stays whole: it is a speed and a tempo in one.
                if param == 0 {
                    cmd = Cmd::None;
                }
            }
            // Without a value the others do nothing: there is no effect memory.
            _ if param == 0 => cmd = Cmd::None,
            _ => {}
        }
        (event.cmd, event.param) = if cmd == Cmd::None { (Cmd::None, 0) } else { (cmd, param) };
    }

    /// At the end of a pattern: writes the pending jump.
    fn end_pattern(&mut self, grid: &mut Grid) {
        if let Some(position) = self.break_position {
            grid.write_effect(self.break_row, Cmd::Jump, position, Retry::PreviousRow);
        }
    }
}

/// An effect as versions 2.2 and 2.3 know it, by its letter's number. Tone
/// portamento with a volume slide, their `O`, is Scream Tracker 3's `L`.
fn own_effect(command: u8, param: u8) -> (u8, u8) {
    match command {
        1..=11 => (command, param),
        15 => (12, param),
        // The rest can be entered but do nothing.
        _ => (0, 0),
    }
}

/// The tracker name: any printable text.
fn valid_tracker_name(name: &[u8]) -> bool {
    name.iter().all(|byte| (0x20..0x7F).contains(byte))
}

/// Order lists end in 99s; a 255 is found now and then too. Anything
/// else above 63 means this is not such a file.
fn order_list(bytes: impl Iterator<Item = u8>) -> Option<Vec<u16>> {
    let mut orders = Vec::new();
    for entry in bytes {
        orders.push(match entry {
            99 | 255 => ORDER_END,
            0..=63 => entry as u16,
            _ => return None,
        });
    }
    trim_orders(&mut orders);
    Some(orders)
}

fn new_module(title: &[u8], tempo: u8, global_volume: Option<u8>) -> Module {
    let mut module = Module::new(Format::S3m);
    module.title = decode_text(title);
    module.channels = CHANNELS;
    module.channel_settings = vec![ChannelSetting::default(); CHANNELS];
    let tempo = if tempo == 0 { 0x60 } else { tempo };
    module.st2_first_tempo = tempo;
    module.set_initial_tempo(st2_tempo(tempo) as f64 / 10_000.0);
    module.st2_tempo = true;
    module.initial_speed = if tempo >> 4 == 0 { 6 } else { (tempo >> 4) as u32 };
    if let Some(volume) = global_volume {
        module.global_volume = volume.min(64) * 2;
    }
    module
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    let Ok(header) = reader.bytes(STM_HEADER) else { return Err(LoadError::NotThisFormat) };
    let (title, tracker_name) = (&header[..20], &header[20..28]);
    let (eof, file_type, major, minor) = (header[28], header[29], header[30], header[31]);
    let (mut tempo, pattern_count, global_volume) = (header[32], header[33] as usize, header[34]);
    if file_type != 2
        || (eof != 0x1A && eof != 2)
        || major != 2
        || !matches!(minor, 0 | 10 | 20 | 21)
        || pattern_count > 64
        || (global_volume > 64 && global_volume != 0x58)
        || !valid_tracker_name(tracker_name)
    {
        return Err(LoadError::NotThisFormat);
    }
    let order_count = if minor == 0 { 64 } else { 128 };
    if reader.remaining() < 31 * 32 + order_count + pattern_count * ROWS * CHANNELS {
        return Err(LoadError::NotThisFormat);
    }

    if minor < 21 {
        tempo = ((tempo / 10) << 4).wrapping_add(tempo % 10);
    }
    let mut module = new_module(title, tempo, (minor > 10).then_some(global_volume));
    module.type_name = "stm".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    // An arpeggio plays its notes outright, and the last one stays.
    module.arpeggio = crate::module::Arpeggio::Held;
    module.format_name = "Scream Tracker 2".to_string();
    module.tracker = match tracker_name {
        b"!Scream!" if minor >= 21 => "Scream Tracker 2.2 - 2.3 or compatible".to_string(),
        b"!Scream!" => format!("Scream Tracker {major}.{minor:02} or compatible"),
        b"BMOD2STM" => "BMOD2STM".to_string(),
        b"WUZAMOD!" => "Wuzamod".to_string(),
        b"SWavePro" => "SoundWave Pro".to_string(),
        _ => "Unknown".to_string(),
    };

    let mut offsets = Vec::with_capacity(31);
    for _ in 0..31 {
        let mut header = Reader::new(reader.bytes(32)?);
        let filename = header.bytes(12)?;
        let zero = header.u8()?;
        let _disk = header.u8()?;
        let offset = header.u16le()? as usize;
        let mut length = header.u16le()? as u32;
        let loop_start = header.u16le()? as u32;
        let loop_end = header.u16le()? as u32;
        let volume = header.u8()?;
        header.skip(1)?;
        let rate = header.u16le()? as u32;
        if zero != 0 && zero != 46 {
            return Err(LoadError::NotThisFormat);
        }
        let mut sample = Sample { volume: volume.min(64), global_volume: 64, c5_speed: rate, ..Sample::default() };
        sample.name = decode_text(filename);
        sample.filename = sample.name.clone();
        if length < 2 {
            length = 0;
        }
        if loop_start < length && loop_end > loop_start && loop_end != 0xFFFF {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: loop_start, end: loop_end };
            // Scream Tracker lets the loop run on into the next sample's data.
            length = length.max(loop_end);
        }
        offsets.push((offset << 4, length as usize));
        module.samples.push(sample);
    }

    let Some(orders) = order_list(reader.bytes(order_count)?.iter().copied()) else {
        return Err(LoadError::NotThisFormat);
    };
    module.orders = orders;

    // Versions 2.2 and 2.3 have their own way with everything. It mixes at
    // what its setup calls the speed of a 12 MHz AT, unless told otherwise.
    let own = minor >= 21;
    module.mix_rate = own.then_some(15_909);
    let rules = Rules::new(Format::S3m);
    for _ in 0..pattern_count {
        let mut grid = Grid::new(ROWS, CHANNELS);
        let mut plain = vec![(0, 0); ROWS * CHANNELS];
        let mut state = PatternState::new(minor);
        for row in 0..ROWS {
            for channel in 0..CHANNELS {
                let Some(event) = grid.get_mut(row, channel) else { continue };
                let mut note = reader.u8().unwrap_or(0);
                let rest = match note {
                    // All four bytes zero.
                    0xFB => {
                        note = 0;
                        [0; 3]
                    }
                    // Nothing.
                    0xFC => continue,
                    0xFD => {
                        event.note = NOTE_CUT;
                        continue;
                    }
                    _ => match reader.bytes(3) {
                        Ok(bytes) => [bytes[0], bytes[1], bytes[2]],
                        Err(_) => [0; 3],
                    },
                };
                let (ins_vol, vol_cmd, info) = (rest[0], rest[1], rest[2]);
                if note == 0xFE {
                    event.note = NOTE_CUT;
                } else if note < 0x60 {
                    event.note = (note >> 4) * 12 + (note & 0x0F) + 36 + NOTE_MIN;
                }
                event.instrument = ins_vol >> 3;
                let volume = (ins_vol & 0x07) | ((vol_cmd & 0xF0) >> 1);
                if volume <= 64 {
                    event.set_volume(volume);
                }
                if own {
                    plain[row * CHANNELS + channel] = own_effect(vol_cmd & 0x0F, info);
                } else {
                    state.convert(event, vol_cmd & 0x0F, info, row);
                }
            }
        }
        if !own {
            state.end_pattern(&mut grid);
        }
        let mut pattern = grid.pattern(&rules);
        if own {
            for (cell, effect) in pattern.cells.iter_mut().zip(plain) {
                (cell.effect, cell.param) = effect;
            }
        }
        module.patterns.push(pattern);
    }

    let mut padding = MAX_PADDING;
    for (sample, (offset, length)) in module.samples.iter_mut().zip(offsets) {
        // Scream Tracker plays noise for samples with no volume; some
        // files point samples past their own end.
        if length != 0 && sample.volume > 0 && offset > STM_HEADER {
            if let Ok(mut source) = reader.at(offset) {
                (sample.data, _) = read_sample(&mut source, Pcm::default(), length, &mut padding);
            }
        }
        let frames = sample.data.len() as u32;
        sample.loop_.end = sample.loop_.end.min(frames);
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        }
    }
    Ok(module)
}

/// STMIK 0.2 `.stx`.
pub fn load_stx(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    let mut reader = file;
    let Ok(header) = reader.bytes(STX_HEADER) else { return Err(LoadError::NotThisFormat) };
    let mut header = Reader::new(header);
    let title = header.bytes(20)?;
    let tracker_name = header.bytes(8)?;
    let pattern_size = header.u16le()?;
    let unknown1 = header.u16le()?;
    let pattern_table = (header.u16le()? as usize) << 4;
    let sample_table = (header.u16le()? as usize) << 4;
    let channel_table = (header.u16le()? as usize) << 4;
    let unknown2 = header.u32le()?;
    let global_volume = header.u8()?;
    let tempo = header.u8()?;
    let unknown3 = header.u32le()?;
    let pattern_count = header.u16le()? as usize;
    let sample_count = header.u16le()? as usize;
    let order_count = header.u16le()? as usize;
    header.skip(6)?;
    if header.bytes(4)? != b"SCRM"
        || (pattern_size < 64 && pattern_size != 0x1A)
        || pattern_size > 0x840
        || (global_volume > 64 && global_volume != 0x58)
        || pattern_count > 64
        || sample_count > 96
        || (order_count > 0x81 && order_count != 0x101)
        || unknown1 != 0
        || unknown2 != 0
        || unknown3 != 1
        || !valid_tracker_name(tracker_name)
    {
        return Err(LoadError::NotThisFormat);
    }
    let needed =
        (pattern_table + pattern_count * 2).max(sample_table + sample_count * 2).max(channel_table + 32 + order_count * 5);
    if data.len() < STX_HEADER + needed {
        return Err(LoadError::Truncated);
    }

    let mut module = new_module(title, tempo, Some(global_volume));
    module.type_name = "stx".to_string();
    // A pattern loop waits for any other channel's to finish.
    module.one_loop_at_a_time = true;
    // An arpeggio plays its notes outright, and the last one stays.
    module.arpeggio = crate::module::Arpeggio::Held;
    module.format_name = "Scream Tracker Music Interface Kit".to_string();

    let pointers = |offset: usize, count: usize| -> Result<Vec<usize>> {
        let mut reader = file.at(offset)?;
        (0..count).map(|_| Ok((reader.u16le()? as usize) << 4)).collect()
    };
    let pattern_offsets = pointers(pattern_table, pattern_count)?;
    let sample_offsets = pointers(sample_table, sample_count)?;

    // Each order is followed by four unused bytes.
    let mut reader = file.at(channel_table + 32)?;
    let entries = reader.bytes(order_count * 5)?;
    let Some(orders) = order_list(entries.chunks(5).map(|entry| entry[0])) else {
        return Err(LoadError::NotThisFormat);
    };
    module.orders = orders;

    // Samples, with Scream Tracker 3's headers.
    let mut padding = MAX_PADDING;
    for offset in sample_offsets {
        let mut reader = file.at(offset).map_err(|_| LoadError::Invalid("a sample lies outside the file"))?;
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        // A header the file ends in reads as zeros.
        let mut header = [0u8; 80];
        if let Ok(bytes) = reader.bytes(80) {
            header.copy_from_slice(bytes);
        }
        let mut header = Reader::new(&header);
        let kind = header.u8()?;
        sample.filename = header.string(12)?;
        sample.name = sample.filename.clone();
        let high = header.u8()? as usize;
        let low = header.u16le()? as usize;
        let length = header.u32le()?;
        let loop_start = header.u32le()?;
        let loop_end = header.u32le()?;
        sample.volume = header.u8()?.min(64);
        header.skip(1)?;
        let pack = header.u8()?;
        let flags = header.u8()?;
        sample.c5_speed = match header.u32le()? {
            0 => 8363,
            speed => speed.max(1024),
        };
        let pcm = Pcm { bits16: flags & 4 != 0, stereo: (flags & 2 != 0).then_some(false), ..Pcm::default() };
        let packed = pack == 4 && !pcm.bits16 && pcm.stereo.is_none();
        if kind == 1 && length != 0 && !packed {
            if let Ok(mut source) = file.at((high << 16 | low) << 4) {
                (sample.data, sample.right) = read_sample(&mut source, pcm, length as usize, &mut padding);
            }
            let start = loop_start.min(length - 1);
            let end = loop_end.min(length).min(sample.data.len() as u32);
            if flags & 1 != 0 && end >= 2 && start < end {
                sample.loop_ = Loop { kind: LoopKind::Forward, start, end };
            }
        }
        module.samples.push(sample);
    }

    // Patterns: packed as in S3M, in the older files after a length word.
    let outside = LoadError::Invalid("a pattern lies outside the file");
    let mut version = 1;
    if let Some(first) = pattern_offsets.first()
        && pattern_size != 0x1A
    {
        let mut reader = file.at(*first).map_err(|_| outside.clone())?;
        if reader.u16le().unwrap_or(0) == pattern_size {
            version = 0;
        }
    }
    let rules = Rules::new(Format::S3m);
    for offset in pattern_offsets {
        let mut reader = file.at(offset).map_err(|_| outside.clone())?;
        if version == 0 && reader.u16le().unwrap_or(0) > 0x840 {
            return Err(LoadError::Invalid("a pattern is too long"));
        }
        let mut grid = Grid::new(ROWS, CHANNELS);
        let mut state = PatternState::new(0xFF);
        let mut row = 0;
        while row < ROWS {
            let info = reader.u8().unwrap_or(0);
            if info == 0 {
                    row += 1;
                continue;
            }
            // Channels past the fourth are read and dropped.
            let mut scratch = Event::default();
            let event = grid.get_mut(row, (info & 31) as usize).unwrap_or(&mut scratch);
            if info & 0x20 != 0 {
                let (note, instrument) = pair(&mut reader);
                match note {
                    0..=0xEF => event.note = ((note & 0x0F) + 12 * (note >> 4) + 36 + NOTE_MIN).clamp(NOTE_MIN, NOTE_MAX),
                    0xFE => event.note = NOTE_CUT,
                    0xFF => event.note = 0,
                    _ => {}
                }
                event.instrument = instrument;
            }
            if info & 0x40 != 0 {
                event.set_volume(reader.u8().unwrap_or(0));
            }
            if info & 0x80 != 0 {
                let (command, param) = pair(&mut reader);
                state.convert(event, command, param, row);
            }
        }
        state.end_pattern(&mut grid);
        module.patterns.push(grid.pattern(&rules));
    }
    module.tracker = format!("STM2STX 1.{version}");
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

    fn stm() -> Vec<u8> {
        let mut file = b"demo\0".to_vec();
        file.resize(20, 0);
        file.extend(b"!Scream!");
        file.extend([0x1A, 2, 2, 21, 0x60, 1, 48]);
        file.resize(STM_HEADER, 0);
        for index in 0..31 {
            let mut header = if index == 0 { b"kick.smp".to_vec() } else { Vec::new() };
            header.resize(12, 0);
            header.extend([0, 0]);
            // Paragraph 0x5A.
            header.extend(if index == 0 { 0x5Au16 } else { 0 }.to_le_bytes());
            header.extend(if index == 0 { 8u16 } else { 0 }.to_le_bytes());
            header.extend(if index == 0 { 2u16 } else { 0 }.to_le_bytes());
            header.extend(if index == 0 { 6u16 } else { 0xFFFF }.to_le_bytes());
            header.extend([40, 0]);
            header.extend(8448u16.to_le_bytes());
            header.resize(32, 0);
            file.extend(header);
        }
        let mut orders = [99u8; 128];
        orders[0] = 0;
        file.extend(orders);
        // Row 0: C-4 ins 1 vol 32 with a slide whose low nibble wins; a
        // jump to order 3; a cut; nothing.
        file.extend([0x10, 1 << 3, 0x04 | 0x40, 0x23]);
        file.extend([0xFF, 1, 0x02 | 0x80, 3]);
        file.extend([0xFD, 0xFC]);
        // Row 1: tempo byte 0x45; all-zero cell; two empty.
        file.extend([0xFF, 1, 0x01 | 0x80, 0x45]);
        file.extend([0xFB, 0xFC, 0xFC]);
        // Row 2: break to row 0, which the jump merges with.
        file.extend([0xFF, 1, 0x03 | 0x80, 0x00]);
        file.extend([0xFC; 3]);
        file.extend(vec![0xFC; (ROWS - 3) * CHANNELS]);
        file.resize(0x5A0, 0);
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        file
    }

    #[test]
    fn loads_an_stm() {
        let module = load(&stm()).unwrap();
        assert_eq!(module.type_name, "stm");
        assert!(module.one_loop_at_a_time);
        assert_eq!(module.arpeggio, crate::module::Arpeggio::Held);
        assert_eq!(module.tracker, "Scream Tracker 2.2 - 2.3 or compatible");
        assert_eq!(module.title, "demo");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (4, 6, 125));
        assert_eq!(module.initial_tempo_fraction, 681);
        assert!(module.st2_tempo);
        assert_eq!(module.global_volume, 96);
        assert_eq!(module.orders, vec![0]);
        let cells = &module.patterns[0].cells;
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 1, VolCmd::Volume, 32));
        // Effects are as in the file: the player knows what they do.
        assert_eq!((cell.effect, cell.param), (4, 0x23));
        assert_eq!((cells[1].effect, cells[1].param), (2, 3));
        assert_eq!(cells[2].note, NOTE_CUT);
        // The tempo byte 0x45, whole: speed 4 and the tempo it stands for.
        assert_eq!((cells[4].effect, cells[4].param), (1, 0x45));
        assert_eq!((cells[5].note, cells[5].vol_cmd, cells[5].vol), (37, VolCmd::Volume, 0));
        assert_eq!((cells[5].effect, cells[5].param), (0, 0));
        assert_eq!((cells[8].effect, cells[8].param), (3, 0));
        assert_eq!(module.mix_rate, Some(15_909));

        let sample = &module.samples[0];
        assert_eq!(sample.name, "kick.smp");
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        assert_eq!((sample.volume, sample.c5_speed), (40, 8448));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert!(module.samples[1].data.is_empty());
    }

    #[test]
    fn effects_from_before_2_2_are_worked_out_here() {
        let mut file = stm();
        file[31] = 20;
        let module = load(&file).unwrap();
        assert_eq!(module.mix_rate, None);
        let cells = &module.patterns[0].cells;
        assert_eq!((cells[0].effect, cells[0].param), (4, 0x03));
        // The jump waits for the break.
        assert!(cells[1].is_empty());
        assert_eq!((cells[8].effect, cells[8].param), (2, 3));
    }

    fn stx() -> Vec<u8> {
        let mut file = b"demo".to_vec();
        file.resize(20, 0);
        file.extend(b"!Scream!");
        // Pattern size (matching the pattern's own length word), unknown,
        // tables at paragraphs 4 (patterns), 5 (samples), 6 (channels).
        for word in [70u16, 0, 4, 5, 6] {
            file.extend(word.to_le_bytes());
        }
        file.extend(0u32.to_le_bytes());
        file.extend([64, 0x60]);
        file.extend(1u32.to_le_bytes());
        for word in [1u16, 1, 2] {
            file.extend(word.to_le_bytes());
        }
        file.extend([0; 6]);
        file.extend(b"SCRM");
        assert_eq!(file.len(), 64);
        // Pattern pointer (paragraph 16), sample pointer (paragraph 10).
        file.extend(16u16.to_le_bytes());
        file.resize(0x50, 0);
        file.extend(10u16.to_le_bytes());
        file.resize(0x60 + 32, 0);
        file.extend([0, 0, 0, 0, 0, 99, 0, 0, 0, 0]);
        file.resize(0xA0, 0);
        // The sample header: data at paragraph 15.
        file.push(1);
        let mut name = b"bass".to_vec();
        name.resize(12, 0);
        file.extend(name);
        file.push(0);
        file.extend(15u16.to_le_bytes());
        file.extend(4u32.to_le_bytes());
        file.extend(1u32.to_le_bytes());
        file.extend(4u32.to_le_bytes());
        file.extend([50, 0, 0, 1]);
        file.extend(9000u32.to_le_bytes());
        file.resize(0xF0, 0);
        file.extend([10, 20, 30, 40]);
        file.resize(0x100, 0);
        // The pattern.
        file.extend(70u16.to_le_bytes());
        file.extend([0x20 | 0x40 | 0x80, 0x21, 1, 30, 1, 0x30, 0]);
        file.extend([0x20 | 5, 0x21, 1, 0]);
        file.extend([0x80 | 1, 3, 0x21, 0]);
        file.extend([0; 62]);
        file
    }

    #[test]
    fn loads_an_stx() {
        let module = load_stx(&stx()).unwrap();
        assert_eq!(module.type_name, "stx");
        assert_eq!(module.arpeggio, crate::module::Arpeggio::Held);
        assert_eq!(module.tracker, "STM2STX 1.0");
        assert_eq!(module.orders, vec![0]);
        assert_eq!(module.global_volume, 128);
        let cells = &module.patterns[0].cells;
        assert_eq!(cells.len(), 256);
        let cell = cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (62, 1, VolCmd::Volume, 30));
        // Tempo byte 0x30, whole.
        assert_eq!((cell.effect, cell.param), (1, 0x30));
        assert_eq!((cells[1].effect, cells[1].param), (0, 0));
        // Two rows on, a break whose row is misread just as libopenmpt misreads it.
        assert_eq!((cells[9].effect, cells[9].param), (3, bcd_of(0x20 * 10 + 1)));
        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.volume, sample.c5_speed), ("bass", 50, 9000));
        assert_eq!(sample.data, vec![10 << 8, 20 << 8, 30 << 8, 40 << 8]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 4 });
    }

    fn bcd_of(row: u32) -> u8 {
        let row = row as u8;
        (row / 10).min(15) << 4 | row % 10
    }

    #[test]
    fn truncated_and_garbage() {
        for (file, loader) in [(stm(), load as fn(&[u8]) -> Result<Module>), (stx(), load_stx)] {
            assert_eq!(loader(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
            assert_eq!(loader(&file[..40]).err(), Some(LoadError::NotThisFormat));
            for length in 0..file.len() {
                let _ = loader(&file[..length]);
            }
        }
        let file = stm();
        let module = load(&file[..file.len() - 5]).unwrap();
        assert_eq!(module.samples[0].data, vec![0x100, 0x200, 0x300, 0, 0, 0, 0, 0]);
        assert_eq!(load_stx(&stm()).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&stx()).err(), Some(LoadError::NotThisFormat));
    }
}
