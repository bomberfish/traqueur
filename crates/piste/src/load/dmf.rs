//! X-Tracker `.dmf` files (D-LUSiON's Digital Music Format).
//!
//! A row has more in it than a [`Cell`](crate::module::Cell): a volume and up
//! to three effects to each track, and an effect that is no track's. It is
//! kept whole in [`Module::xtracker`], which is what [`crate::player`] goes
//! by; the patterns have as much of it as fits, for show.

use crate::load::common::{Cmd, Grid, MAX_PADDING, Retry, Rules, padded_text, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{
    ChannelSetting, Format, Loop, LoopKind, Module, NOTE_CUT, NOTE_MAX, ORDER_SKIP, Pattern, Sample, XCell, XPattern, XTracker,
};

/// What the program itself has room for.
const MAX_TRACKS: usize = 32;
const MAX_PATTERNS: usize = 1024;
const MAX_ROWS: usize = 512;
/// The most places for a note, in all the patterns together: some five times
/// what the largest songs have, though packed they may take next to nothing.
const MAX_CELLS: usize = 1 << 22;
const MESSAGE_WIDTH: usize = 40;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    if reader.bytes(4).ok() != Some(b"DDMF") {
        return Err(LoadError::NotThisFormat);
    }
    let version = reader.u8()?;
    if version == 0 || version > 10 {
        return Err(LoadError::NotThisFormat);
    }
    let tracker = decode_text(reader.bytes(8)?);
    let mut module = Module::new(Format::S3m);
    module.type_name = "dmf".to_string();
    module.format_name = "X-Tracker".to_string();
    module.tracker = match tracker.trim() {
        "" | "XTRACKER" => "X-Tracker".to_string(),
        other => format!("X-Tracker ({other})"),
    };
    module.title = decode_text(reader.bytes(30)?);
    let composer = decode_text(reader.bytes(20)?);
    let _date = reader.bytes(3)?;
    module.native_interpolation = crate::mixer::Interpolation::Linear;

    let mut song = XTracker::default();
    let mut formats = Vec::new();
    // (Chunks it does not know it passes over by their length.)
    while let (Ok(id), Ok(length)) = (reader.bytes(4), reader.u32le()) {
        // In old files the length of the samples is not to be trusted, and
        // that of the orders leaves out the loop before them.
        let length = match (id, version) {
            (b"SMPD", ..8) => usize::MAX,
            (b"SEQU", 3) => length as usize + 2,
            (b"SEQU", 4) => length as usize + 4,
            _ => length as usize,
        };
        let body = reader.bytes_lenient(length);
        match id {
            b"CMSG" => module.message = message(body.get(1..).unwrap_or(&[])),
            b"SEQU" => sequence(body, version, &mut module),
            b"PATT" => patterns(body, version, &mut module, &mut song)?,
            b"SMPI" => samples(body, version, &mut module, &mut song, &mut formats)?,
            b"SMPD" => sample_data(body, &mut module, &formats),
            b"ENDE" => break,
            _ => {}
        }
    }
    if module.patterns.is_empty() {
        return Err(LoadError::Truncated);
    }
    let count = module.patterns.len();
    for order in &mut module.orders {
        if *order as usize >= count {
            *order = ORDER_SKIP;
        }
    }
    if !composer.is_empty() {
        module.message = format!("{composer}\n\n{}", module.message).trim_end().to_string();
    }
    // The tracks are to the right and the left by turns.
    module.channel_settings = (0..module.channels)
        .map(|track| ChannelSetting { pan: if track % 2 == 0 { 255 } else { 0 }, ..ChannelSetting::default() })
        .collect();
    let beat = song.patterns[0].beat;
    if beat >> 4 != 0 {
        module.rows_per_beat = beat >> 4;
        module.rows_per_measure = (beat >> 4).saturating_mul((beat & 15).max(1));
    }
    // A loop that some effect may leave holds only until it does.
    if crate::player::leaves_loops(&song) {
        for sample in &mut module.samples {
            sample.sustain = std::mem::take(&mut sample.loop_);
        }
    }
    module.xtracker = Some(Box::new(song));
    Ok(module)
}

fn message(text: &[u8]) -> String {
    let lines: Vec<String> = text.chunks(MESSAGE_WIDTH).map(padded_text).collect();
    lines.join("\n").trim_end().to_string()
}

fn sequence(body: &[u8], version: u8, module: &mut Module) {
    let mut words = body.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
    let start = if version >= 3 { words.next() } else { None };
    // (Where the loop ends: it takes no notice of it unless told to.)
    let _end = if version >= 4 { words.next() } else { None };
    // (In versions 3 and 4 there are as many more bytes after the orders.)
    let count = body.len() / 2 - match version { 3 => 2, 4 => 4, 5.. => 2, _ => 0 }.min(body.len() / 2);
    module.orders = words.take(count).collect();
    module.restart = (start.unwrap_or(0) as usize).min(module.orders.len().saturating_sub(1));
}

fn patterns(body: &[u8], version: u8, module: &mut Module, song: &mut XTracker) -> Result<()> {
    let mut reader = Reader::new(body);
    let count = (reader.u16le()? as usize).min(MAX_PATTERNS);
    module.channels = (reader.u8()? as usize).clamp(1, MAX_TRACKS);
    module.patterns.clear();
    song.patterns.clear();
    let mut room = MAX_CELLS;
    for _ in 0..count {
        let Ok(tracks) = reader.u8() else { break };
        let beat = if version >= 3 { reader.u8() } else { reader.skip(2).map(|()| 0) };
        let (Ok(beat), Ok(rows), Ok(length)) = (beat, reader.u16le(), reader.u32le()) else { break };
        let packed = reader.bytes_lenient(length as usize);
        let rows = (rows as usize).min(MAX_ROWS);
        if rows * module.channels > room {
            module.warnings.push("The patterns are too large to be true: the rest are left out.".to_string());
            break;
        }
        room -= rows * module.channels;
        let tracks = tracks.min(module.channels as u8);
        let beat = if version >= 6 { beat } else { 0 };
        let pattern = XPattern { tracks, beat, ..unpack(packed, rows, tracks as usize) };
        song.tracks = song.tracks.max(tracks);
        module.patterns.push(show(&pattern, rows, module.channels));
        song.patterns.push(pattern);
    }
    Ok(())
}

/// Unpacks a pattern. Rows the file leaves off at its end are empty.
fn unpack(packed: &[u8], rows: usize, tracks: usize) -> XPattern {
    let mut reader = Reader::new(packed);
    let mut pattern =
        XPattern { global: vec![(0, 0); rows], cells: vec![XCell::default(); rows * tracks], ..XPattern::default() };
    // How many rows to come are empty, on no track and on each.
    let mut empty = [0u8; MAX_TRACKS + 1];
    for row in 0..rows {
        for (place, empty) in empty.iter_mut().enumerate().take(tracks + 1) {
            if *empty > 0 {
                *empty -= 1;
                continue;
            }
            let Ok(info) = reader.u8() else { return pattern };
            if info & 0x80 != 0 {
                *empty = reader.u8().unwrap_or(0);
            }
            let Some(track) = place.checked_sub(1) else {
                if info & 0x7F != 0 {
                    pattern.global[row] = (info & 0x7F, reader.u8().unwrap_or(0));
                }
                continue;
            };
            let cell = &mut pattern.cells[row * tracks + track];
            // (To it a 0 is nothing written there.)
            let mut byte = |bit: u8| if info & bit != 0 { reader.u8().ok() } else { None };
            cell.instrument = byte(0x40).filter(|value| *value != 0);
            cell.note = byte(0x20).filter(|value| *value != 0);
            cell.volume = byte(0x10).filter(|value| *value != 0);
            for (effect, bit) in cell.effects.iter_mut().zip([0x08, 0x04, 0x02]) {
                *effect = byte(bit).zip(byte(bit)).filter(|(number, _)| *number != 0);
            }
        }
    }
    pattern
}

/// As much of a pattern as the usual kind of cell can show.
fn show(pattern: &XPattern, rows: usize, channels: usize) -> Pattern {
    let mut grid = Grid::new(rows, channels);
    let tracks = pattern.tracks as usize;
    for (index, cell) in pattern.cells.iter().enumerate() {
        let Some(event) = grid.get_mut(index / tracks, index % tracks) else { break };
        event.instrument = cell.instrument.unwrap_or(0);
        event.note = match cell.note {
            Some(255) => NOTE_CUT,
            Some(note @ 1..128) => (note + 24).min(NOTE_MAX),
            _ => 0,
        };
        let shown = |place: usize| cell.effects[place].map_or((Cmd::None, 0), |(number, parameter)| {
            effect(place, number & 15, parameter)
        });
        // The note's is the one that tells most, then the instrument's.
        let on_note = match (shown(1), shown(0)) {
            ((Cmd::None, _), other) | (other, _) => other,
        };
        let on_volume = match (cell.volume, shown(2)) {
            (Some(volume), (Cmd::None, _)) => (Cmd::Volume8, volume),
            (_, other) => other,
        };
        event.fill_two(on_volume, on_note);
    }
    for (row, &(number, parameter)) in pattern.global.iter().enumerate() {
        // (A speed in quarter rows a second is shown as a tempo of four rows
        // to a beat.)
        let tempo = match number & 7 {
            1 => ((parameter as u32 + 1) * 15 / 4).clamp(0x20, 255) as u8,
            2 => parameter.max(0x20),
            _ => continue,
        };
        grid.write_effect(row, Cmd::Tempo, tempo, Retry::NextRow);
    }
    grid.pattern(&Rules::new(Format::S3m))
}

/// The nearest usual effect to one of a track's three.
fn effect(place: usize, number: u8, parameter: u8) -> (Cmd, u8) {
    // A slide of so much in a row, for one of some ticks.
    let per_row = |amount: u8| (amount / 6).clamp((amount != 0) as u8, 0xDF);
    let digit = |amount: u8| (amount / 24).clamp(1, 15);
    match (place, number) {
        (0, 1) => (Cmd::S3mEx, 0xC0),
        (0, 4) | (1, 2) => (Cmd::S3mEx, 0xD0 | (parameter / 32).max(1)),
        (0, 5) => (Cmd::Retrig, (parameter / 32).max(1)),
        (0, 6..=9) => (Cmd::Offset, parameter),
        (0, 10) => (Cmd::S3mEx, 0x9F),
        (1, 3) => (Cmd::Arpeggio, parameter),
        (1, 4) => (Cmd::PortaUp, per_row(parameter)),
        (1, 5) => (Cmd::PortaDown, per_row(parameter)),
        (1, 6 | 7) => (Cmd::TonePorta, per_row(parameter)),
        (1, 8..=10) => (Cmd::Vibrato, parameter),
        (1, 11) | (2, 3) => (Cmd::Tremor, parameter),
        (1, 12) => (Cmd::S3mEx, 0xC0 | (parameter / 32).max(1)),
        (2, 1) => (Cmd::VolumeSlide, digit(parameter) << 4),
        (2, 2) => (Cmd::VolumeSlide, digit(parameter)),
        (2, 4..=6) => (Cmd::Tremolo, parameter),
        (2, 7) => (Cmd::Panning, parameter),
        (2, 8) => (Cmd::PanSlide, digit(parameter) << 4),
        (2, 9) => (Cmd::PanSlide, digit(parameter)),
        (2, 10) => (Cmd::Panbrello, parameter),
        _ => (Cmd::None, 0),
    }
}

/// How a sample is stored: bytes, words or packed bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Storage {
    Bytes,
    Words,
    Packed,
    /// It is in a library, elsewhere.
    Absent,
}

fn samples(
    body: &[u8],
    version: u8,
    module: &mut Module,
    song: &mut XTracker,
    formats: &mut Vec<(Storage, usize)>,
) -> Result<()> {
    let mut reader = Reader::new(body);
    module.samples.clear();
    song.volumes.clear();
    formats.clear();
    for _ in 0..reader.u8()? {
        let width = if version >= 2 { reader.u8().unwrap_or(0) as usize } else { 30 };
        let name = decode_text(reader.bytes_lenient(width));
        let (Ok(length), Ok(start), Ok(end)) = (reader.u32le(), reader.u32le(), reader.u32le()) else { break };
        let (Ok(rate), Ok(volume), Ok(kind)) = (reader.u16le(), reader.u8(), reader.u8()) else { break };
        let library = if version >= 8 { reader.bytes_lenient(8) } else { &[] };
        // (And a checksum.)
        reader.bytes_lenient(if version >= 2 { 6 } else { 2 });
        let (storage, width) = match kind {
            _ if kind & 0x80 != 0 => (Storage::Absent, 1),
            _ if kind & 4 != 0 => (Storage::Packed, 1),
            _ if kind & 2 != 0 => (Storage::Words, 2),
            _ => (Storage::Bytes, 1),
        };
        // It sets a loop right before it plays it.
        let end = if end > length { length.saturating_sub(1) } else { end };
        let start = if start > length { 0 } else { start };
        let mut sample = Sample { name, global_volume: 64, c5_speed: rate as u32, ..Sample::default() };
        sample.volume = ((volume as u32 + 2) / 4) as u8;
        if storage == Storage::Absent {
            module.warnings.push(format!("Sample {} is in the library {}, not here.", formats.len() + 1, decode_text(library)));
        }
        if kind & 1 != 0 && start < end {
            sample.loop_ = Loop { kind: LoopKind::Forward, start: start / width, end: end / width };
        }
        module.samples.push(sample);
        song.volumes.push(volume);
        formats.push((storage, (length / width) as usize));
    }
    Ok(())
}

fn sample_data(body: &[u8], module: &mut Module, formats: &[(Storage, usize)]) {
    let mut reader = Reader::new(body);
    let mut padding = MAX_PADDING;
    for (sample, &(storage, frames)) in module.samples.iter_mut().zip(formats) {
        let Ok(length) = reader.u32le() else { break };
        let bytes = reader.bytes_lenient(length as usize);
        sample.data = match storage {
            Storage::Absent => Vec::new(),
            Storage::Packed => unpack_sample(bytes, frames),
            _ => {
                let pcm = Pcm { bits16: storage == Storage::Words, ..Pcm::default() };
                let frames = if bytes.is_empty() { 0 } else { frames };
                read_sample(&mut Reader::new(bytes), pcm, frames, &mut padding).0
            }
        };
        if sample.loop_.end as usize > sample.data.len() {
            sample.loop_.end = sample.data.len() as u32;
        }
        if sample.loop_.start >= sample.loop_.end {
            sample.loop_ = Loop::default();
        } else if storage != Storage::Words {
            smooth(&mut sample.data, sample.loop_);
        }
    }
}

/// It eases the way over a loop's seam: the loop's first and last frame are
/// brought a third of the way from one another's neighbours.
fn smooth(data: &mut [i16], loop_: Loop) {
    let (start, end) = (loop_.start as usize, loop_.end as usize);
    if end - start < 2 {
        return;
    }
    let byte = |frame: usize| (data[frame] >> 8) as i32 + 128;
    let (second, last) = (byte(start + 1), byte(end - 2));
    data[start] = (((2 * second + last) / 3 - 128) << 8) as i16;
    data[end - 1] = (((second + 2 * last) / 3 - 128) << 8) as i16;
}

/// Bits from the lowest of each byte up.
struct Bits<'a> {
    bytes: &'a [u8],
    place: usize,
}

impl Bits<'_> {
    fn next(&mut self) -> Option<bool> {
        let byte = self.bytes.get(self.place / 8)?;
        let bit = byte >> (self.place % 8) & 1 != 0;
        self.place += 1;
        Some(bit)
    }
}

/// A fork in the tree a sample is packed with, or an end of it.
#[derive(Clone, Copy, Default)]
struct Node {
    value: u8,
    /// Which node comes after a bit that is not set, and one that is.
    next: [Option<u8>; 2],
}

/// Reads the tree: each node, then all there is to its left, then to its
/// right.
fn tree(bits: &mut Bits) -> Option<Vec<Node>> {
    let mut nodes: Vec<Node> = Vec::new();
    // The sides yet to be read, and whose they are.
    let mut waiting: Vec<(usize, usize)> = Vec::new();
    let mut parent = None;
    loop {
        let index = nodes.len();
        if let Some((parent, side)) = parent {
            let parent: &mut Node = nodes.get_mut::<usize>(parent)?;
            parent.next[side] = Some(u8::try_from(index).ok()?);
        }
        let mut node = Node::default();
        for bit in 0..7 {
            node.value |= (bits.next()? as u8) << bit;
        }
        let (left, right) = (bits.next()?, bits.next()?);
        nodes.push(node);
        if right {
            waiting.push((index, 1));
        }
        if left {
            waiting.push((index, 0));
        }
        parent = waiting.pop();
        if parent.is_none() {
            return Some(nodes);
        }
    }
}

/// Unpacks a sample: each frame is the last one and a difference, whose size
/// comes from the tree and whose sign goes before it. What the file lacks is
/// left off.
fn unpack_sample(packed: &[u8], frames: usize) -> Vec<i16> {
    let mut bits = Bits { bytes: packed, place: 0 };
    let Some(nodes) = tree(&mut bits) else { return Vec::new() };
    // (A frame takes a bit at the least.)
    let mut data = Vec::with_capacity(frames.min(packed.len().saturating_mul(8)));
    let mut value = 0u8;
    while data.len() < frames {
        let Some(negative) = bits.next() else { break };
        let mut node = nodes[0];
        while node.next != [None, None] {
            let Some(side) = bits.next() else { return data };
            let Some(next) = node.next[side as usize] else { return data };
            node = nodes[next as usize];
        }
        value = value.wrapping_add(if negative { !node.value } else { node.value });
        data.push((value as i8 as i16) << 8);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&id[..], &(body.len() as u32).to_le_bytes(), body].concat()
    }

    /// A song of one pattern on two tracks, with one looped sample.
    fn file(rows: u16, packed: &[u8], kind: u8, stored: &[u8], length: u32) -> Vec<u8> {
        let mut data = b"DDMF\x08XTRACKER".to_vec();
        data.extend([b'T'; 30]);
        data.extend([b'C'; 20]);
        data.extend([1, 2, 95]);
        data.extend(chunk(b"CMSG", &[&[0], &b"Hello"[..], &[b' '; 35], b"there"].concat()));
        data.extend(chunk(b"SEQU", &[0, 0, 1, 0, 0, 0, 9, 0]));
        let mut body = vec![1, 0, 2, 2, 0x44];
        body.extend(rows.to_le_bytes());
        body.extend((packed.len() as u32).to_le_bytes());
        body.extend(packed);
        data.extend(chunk(b"PATT", &body));
        let mut body = vec![1, 2, b's', b'n'];
        for value in [length, 1, 7] {
            body.extend(value.to_le_bytes());
        }
        body.extend(8363u16.to_le_bytes());
        body.extend([200, kind]);
        body.extend([0; 14]);
        data.extend(chunk(b"SMPI", &body));
        data.extend(chunk(b"SMPD", &[&(stored.len() as u32).to_le_bytes(), stored].concat()));
        data.extend(b"ENDE");
        data
    }

    const BYTES: [u8; 8] = [0, 30, 60, 90, 60, 30, 0, 0xE2];
    /// Row 0: a speed, then a note with everything, then two empty rows on
    /// track 1. Row 3: volume and note of 0 on track 0.
    const ROWS: [u8; 15] = [0x01, 0x20, 0x7E, 1, 37, 99, 6, 2, 3, 0x47, 1, 5, 0x80, 2, 0];

    #[test]
    fn rows_keep_all_they_have() {
        let module = load(&file(4, &ROWS, 1, &BYTES, 8)).unwrap();
        assert_eq!((module.channels, module.orders.as_slice(), module.samples[0].c5_speed), (2, &[0, ORDER_SKIP][..], 8363));
        assert_eq!(module.message, format!("{}\n\nHello\nthere", "C".repeat(20)));
        let song = module.xtracker.unwrap();
        assert_eq!((song.volumes.as_slice(), song.tracks), (&[200][..], 2));
        let pattern = &song.patterns[0];
        assert_eq!((pattern.beat, pattern.global.as_slice()), (0x44, &[(1, 0x20), (0, 0), (0, 0), (0, 0)][..]));
        let all = XCell {
            instrument: Some(1), note: Some(37), volume: Some(99),
            effects: [Some((6, 2)), Some((3, 0x47)), Some((1, 5))],
        };
        assert_eq!(pattern.cells[0], all);
        assert!(pattern.cells[1..].iter().all(|cell| *cell == XCell::default()));
    }

    #[test]
    fn a_zero_is_nothing_written() {
        let pattern = unpack(&[0, 0x70, 0, 0, 0], 1, 1);
        assert_eq!(pattern.cells, [XCell::default()]);
    }

    #[test]
    fn a_loops_seam_is_smoothed() {
        let sample = &load(&file(4, &ROWS, 1, &BYTES, 8)).unwrap().samples[0];
        assert_eq!((sample.loop_.start, sample.loop_.end), (1, 7));
        // The second frame is 60 and the last but one 30, from 128 up.
        let heard: Vec<i16> = sample.data.iter().map(|frame| frame >> 8).collect();
        assert_eq!(heard, [0, 50, 60, 90, 60, 30, 40, -30]);
    }

    #[test]
    fn a_packed_sample_is_differences_down_a_tree() {
        // A fork whose left end is 5 and right end 64, then +5, -5 (which is
        // six down) and +64.
        let mut bits = Vec::new();
        let mut put = |value: u32, count: u32| bits.extend((0..count).map(|bit| value >> bit & 1 != 0));
        put(0, 7);
        put(3, 2);
        put(5, 7);
        put(0, 2);
        put(64, 7);
        put(0, 2);
        for (negative, side) in [(0, 0), (1, 0), (0, 1)] {
            put(negative, 1);
            put(side, 1);
        }
        let packed: Vec<u8> =
            bits.chunks(8).map(|byte| byte.iter().enumerate().fold(0, |sum, (bit, set)| sum | (*set as u8) << bit)).collect();
        assert_eq!(unpack_sample(&packed, 3), [5 << 8, -1 << 8, 63 << 8]);
        // It ends where the bits do, however long it is said to be.
        assert!(unpack_sample(&packed, usize::MAX).len() < 10);
        assert!(unpack_sample(&[0xFF; 4000], 100).is_empty());
    }

    #[test]
    fn damaged_files_load_or_fail_quietly() {
        let whole = file(4, &ROWS, 1, &BYTES, 8);
        for length in 0..whole.len() {
            let _ = load(&whole[..length]);
        }
        for place in 13..whole.len() {
            for value in [0, 0x7F, 0xFF] {
                let mut data = whole.clone();
                data[place] = value;
                if let Ok(module) = load(&data) {
                    let mut player = crate::Player::new(crate::Song::new(module), 8000);
                    player.render_interleaved(&mut [0.0; 4000]);
                }
            }
        }
        assert!(matches!(load(b"DDMF\x20"), Err(LoadError::NotThisFormat)));
    }
}
