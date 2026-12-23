//! The files of MED itself, before the MMD modules: `MED\x02` (MED 1.12),
//! `MED\x03` (MED 2.00) and `MED\x04` (MED 2.10 to 3.2).
//!
//! MED read its older songs into the structures it saves as MMD0, and so does
//! this: each file is turned into an MMD0 module in memory, which
//! [`med`](super::med) loads, and what the older players did otherwise is
//! then set right.
//!
//! The layouts and the rules are those of MED's own sources (the 1.12 player,
//! the 2.00 program and player, 3.00's `modplayer.a`) and of the loaders in
//! the MED 3.00 program; libxmp's loaders helped to find them.
//!
//! - In MED 1.12 and 2.00 command `3` is the vibrato MED 3 renumbered `5`
//!   ([`EFFECT_MED_VIBRATO`]).
//! - Arpeggios run low digit, high digit, note ([`Arpeggio::Med`]).
//! - MED 1.12 times a tick as 625000 / tempo microseconds, has no commands
//!   past `FF0`, slides volume on `E` as on `D`, and loops a sample only
//!   from past its start.
//! - Tracks past the fourth played MIDI instruments alone; only their tempo
//!   commands are kept.
//! - `MED\x02` and `MED\x03` files that name samples kept in other files, and
//!   `MED\x04` songs saved without theirs, load with those samples empty.

use crate::load::reader::{LoadError, Reader, Result};
use crate::module::{
    Arpeggio, EFFECT_MED_VIBRATO, EFFECT_PARAMETER_LOW, EFFECT_TEMPO, MedClock, Module,
};

const INSTRUMENTS: usize = 63;
/// MMD0 keeps the play sequence in 256 bytes.
const MAX_ORDERS: usize = 256;
const MAX_BLOCKS: usize = 256;
const MAX_TRACKS: usize = 16;
const MED2_HEADER: usize = 1574;
const MED2_BLOCK: usize = 1028;
/// The periods of MED 1.12's blocks, one per note.
const PERIODS: [u16; 48] = [
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226,
    214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113, 107, 101, 95, 90, 85, 80, 75, 72, 68, 64, 60, 57,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Version {
    Med2,
    Med3,
    Med4,
}

#[derive(Clone, Default)]
struct Instrument<'a> {
    name: &'a [u8],
    /// The loop, in words.
    repeat: u16,
    repeat_length: u16,
    midi_channel: u8,
    midi_preset: u8,
    volume: u8,
    transpose: i8,
    hold: u8,
    decay: u8,
    /// The type and what follows it, for a module's own samples.
    data: Option<(i16, &'a [u8])>,
}

/// Cells as MMD0 has them, which the older files have too: the note and two
/// bits of the instrument, the rest of it and the command, the data byte.
struct Block {
    tracks: usize,
    rows: usize,
    cells: Vec<[u8; 3]>,
}

impl Block {
    fn new(tracks: usize, rows: usize) -> Block {
        Block { tracks, rows, cells: vec![[0; 3]; tracks * rows] }
    }
}

struct Song<'a> {
    version: Version,
    instruments: Vec<Instrument<'a>>,
    blocks: Vec<Block>,
    orders: Vec<u8>,
    tempo: u16,
    transpose: i8,
    /// MMD0's song flags.
    flags: u8,
    /// Ticks per line.
    speed: u8,
    /// Slides sit out a line's first tick, as Soundtracker's do.
    five_slides: bool,
    track_volumes: [u8; 16],
    master_volume: u8,
    annotation: &'a [u8],
    /// MED 3 marks its files with its version.
    saved_by_med3: bool,
}

impl<'a> Song<'a> {
    fn new(version: Version) -> Song<'a> {
        Song {
            version,
            instruments: vec![Instrument::default(); INSTRUMENTS],
            blocks: Vec::new(),
            orders: Vec::new(),
            tempo: 0,
            transpose: 0,
            flags: 0,
            speed: 6,
            five_slides: false,
            track_volumes: [64; 16],
            master_volume: 64,
            annotation: &[],
            saved_by_med3: false,
        }
    }
}

fn play_sequence(entries: &[u8], blocks: usize) -> Vec<u8> {
    // The players take a block past the last for the last.
    let last = blocks.saturating_sub(1).min(255) as u8;
    entries.iter().take(MAX_ORDERS).map(|&entry| entry.min(last)).collect()
}

/// `MED\x02`: a header of fixed size, then blocks of 64 lines to the end.
fn read_med2(data: &[u8]) -> Result<Song<'_>> {
    let header = data.get(..MED2_HEADER).ok_or(LoadError::Truncated)?;
    let word = |at| u16::from_be_bytes([header[at], header[at + 1]]);
    let mut song = Song::new(Version::Med2);
    // Entry 0 of each table is for "no instrument".
    for (index, instrument) in song.instruments.iter_mut().take(31).enumerate() {
        let number = index + 1;
        instrument.name = &header[4 + number * 40..4 + number * 40 + 40];
        instrument.volume = header[1284 + number].min(64);
        // In bytes. MED 1.12 does not loop from the very start.
        let repeat = word(1316 + number * 2);
        instrument.repeat = repeat / 2;
        instrument.repeat_length = if repeat == 0 { 0 } else { word(1380 + number * 2) / 2 };
    }
    let present = (data.len() - MED2_HEADER).div_ceil(MED2_BLOCK);
    let blocks = (word(1444) as usize).min(present).min(MAX_BLOCKS);
    if blocks == 0 {
        return Err(LoadError::Truncated);
    }
    for stored in data[MED2_HEADER..].chunks(MED2_BLOCK).take(blocks) {
        let mut block = Block::new(4, 64);
        // Four bytes of the block's own, then period and command words.
        for (cell, raw) in block.cells.iter_mut().zip(stored.get(4..).unwrap_or_default().chunks_exact(4)) {
            let mut period = u16::from_be_bytes([raw[0], raw[1]]);
            // The instrument's fifth bit rides on the period.
            let high = if period & 0x9000 != 0 { 0x80 } else { 0 };
            period &= !0x9000;
            let note = if period == 0 {
                0
            } else {
                PERIODS.iter().position(|&of| of <= period).unwrap_or(PERIODS.len() - 1) as u8 + 1
            };
            *cell = [note | high, raw[2], raw[3]];
        }
        song.blocks.push(block);
    }
    let length = (word(1546) as usize).min(100);
    song.orders = play_sequence(&header[1446..1446 + length], song.blocks.len());
    song.tempo = word(1548);
    song.flags = header[1551] & 0x01;
    song.five_slides = word(1552) == 5;
    // A module has its samples after the blocks.
    if header[1551] & 0x08 != 0 {
        let mut reader = Reader::new(data);
        if reader.seek(MED2_HEADER + word(1444) as usize * MED2_BLOCK).is_ok() {
            read_samples(&mut reader, &mut song);
        }
    }
    Ok(song)
}

/// The mask that says which of 32 entries follow, and calls `read` for them.
fn masked<'a>(reader: &mut Reader<'a>, mut read: impl FnMut(&mut Reader<'a>, usize) -> Result<()>) -> Result<()> {
    let mask = reader.u32be()?;
    for index in 0..32usize {
        if mask & (0x8000_0000 >> index) != 0 {
            read(reader, index)?;
        }
    }
    Ok(())
}

/// A stream of half bytes, high first. Past its end it reads zeros.
struct Nibbles<'a> {
    data: &'a [u8],
    at: usize,
}

impl Nibbles<'_> {
    fn read(&mut self, count: usize) -> u32 {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.data.get(self.at / 2).copied().unwrap_or(0);
            let nibble = if self.at % 2 == 0 { byte >> 4 } else { byte & 15 };
            value = value << 4 | nibble as u32;
            self.at += 1;
        }
        value
    }
}

/// The cells of a packed block: for each line a mask of the tracks with a
/// note, then their notes, and the same for commands. Which lines have
/// either is in `lines` and `commands`, 32 lines to a word.
fn unpack(block: &mut Block, lines: &[u32], commands: &[u32], data: &[u8]) {
    let mut stream = Nibbles { data, at: 0 };
    let tracks = block.tracks;
    let mask_nibbles = tracks.div_ceil(4);
    for row in 0..block.rows {
        let bit = 0x8000_0000u32 >> (row % 32);
        let has = |masks: &[u32]| masks.get(row / 32).is_some_and(|mask| mask & bit != 0);
        for (part, present) in [has(lines), has(commands)].into_iter().enumerate() {
            if !present {
                continue;
            }
            let mask = stream.read(mask_nibbles) << (16 - mask_nibbles * 4);
            for track in 0..tracks {
                if mask & (0x8000 >> track) == 0 {
                    continue;
                }
                let value = stream.read(3);
                let Some(cell) = block.cells.get_mut(row * tracks + track) else { continue };
                if part == 0 {
                    cell[0] = (value >> 4) as u8;
                    cell[1] |= ((value & 15) << 4) as u8;
                } else {
                    cell[1] |= (value >> 8) as u8;
                    cell[2] = value as u8;
                }
            }
        }
    }
}

/// The attached samples of a `MED\x03` or `MED\x04` module. What the file
/// lacks of one is left out.
fn read_samples<'a>(reader: &mut Reader<'a>, song: &mut Song<'a>) {
    let Ok(first) = reader.u32be() else { return };
    let second = if first & 0x8000_0000 != 0 { reader.u32be().unwrap_or(0) } else { 0 };
    let mask = (first as u64) << 32 | second as u64;
    for (index, instrument) in song.instruments.iter_mut().enumerate() {
        if mask & (1 << (62 - index)) == 0 {
            continue;
        }
        let (Ok(length), Ok(kind)) = (reader.u32be(), reader.u16be()) else { return };
        instrument.data = Some((kind as i16, reader.bytes_lenient(length as usize)));
    }
}

/// `MED\x03`: MED 2.00's songs and modules.
fn read_med3(data: &[u8]) -> Result<Song<'_>> {
    let mut reader = Reader::new(data);
    reader.bytes(4)?;
    let mut song = Song::new(Version::Med3);
    // 32 names, the first for "no instrument", each ending in a zero.
    for index in 0..32usize {
        let rest = data.get(reader.pos()..).unwrap_or_default();
        let length = rest.iter().take(40).position(|&byte| byte == 0).ok_or(LoadError::Truncated)?;
        let name = reader.bytes(length + 1)?;
        if let Some(instrument) = (index as usize).checked_sub(1).and_then(|at| song.instruments.get_mut(at)) {
            instrument.name = &name[..length];
        }
    }
    let instruments = &mut song.instruments;
    // (Instrument 0's bit is the highest.)
    let at = |index: usize| index.checked_sub(1);
    masked(&mut reader, |reader, index| {
        let value = reader.u8()?;
        if let Some(number) = at(index) {
            instruments[number].volume = value.min(64);
        }
        Ok(())
    })?;
    masked(&mut reader, |reader, index| {
        let value = reader.u16be()?;
        if let Some(number) = at(index) {
            instruments[number].repeat = value / 2;
        }
        Ok(())
    })?;
    masked(&mut reader, |reader, index| {
        let value = reader.u16be()?;
        if let Some(number) = at(index) {
            instruments[number].repeat_length = value / 2;
        }
        Ok(())
    })?;
    let blocks = reader.u16be()? as usize;
    let length = reader.u16be()? as usize;
    if blocks > MAX_BLOCKS || length > MAX_ORDERS {
        return Err(LoadError::Invalid("too many blocks"));
    }
    song.orders = play_sequence(reader.bytes(length)?, blocks);
    song.tempo = reader.u16be()?;
    song.transpose = reader.i8()?;
    song.flags = reader.u8()? & 0x09;
    song.five_slides = reader.u16be()? == 5;
    // The pointer's jumping and the screen's colours.
    reader.bytes(20)?;
    let instruments = &mut song.instruments;
    for part in 0..2 {
        masked(&mut reader, |reader, index| {
            let value = reader.u8()?;
            if let Some(number) = at(index) {
                let instrument = &mut instruments[number];
                if part == 0 {
                    instrument.midi_channel = value;
                } else {
                    instrument.midi_preset = value;
                }
            }
            Ok(())
        })?;
    }
    for _ in 0..blocks {
        let tracks = reader.u8()? as usize;
        let packing = reader.u8()?;
        let size = reader.u16be()? as usize;
        if tracks > MAX_TRACKS {
            return Err(LoadError::Invalid("too many tracks"));
        }
        // Each word of the masks is left out if it is all ones or all
        // zeros, as a bit of `packing` then says.
        let mut masks = [0u32; 4];
        for (index, mask) in masks.iter_mut().enumerate() {
            let (none, all) = [(0x10, 0x01), (0x20, 0x02), (0x40, 0x04), (0x80, 0x08)][index];
            *mask = if packing & none != 0 {
                0
            } else if packing & all != 0 {
                u32::MAX
            } else {
                reader.u32be()?
            };
        }
        let mut block = Block::new(tracks.max(4), 64);
        // MED 2.00 packs whole groups of four tracks.
        unpack(&mut block, &masks[..2], &masks[2..], reader.bytes(size)?);
        song.blocks.push(block);
    }
    if song.flags & 0x08 != 0 {
        read_samples(&mut reader, &mut song);
    }
    Ok(song)
}

/// `MED\x04`: the songs and modules of MED 2.10 and after.
fn read_med4(data: &[u8]) -> Result<Song<'_>> {
    let mut reader = Reader::new(data);
    reader.bytes(4)?;
    let mut song = Song::new(Version::Med4);
    // A bit for each of the eight bytes of the next mask that is not zero.
    let present = reader.u8()?;
    let mut mask = 0u64;
    for index in 0..8 {
        if present & (0x80 >> index) != 0 {
            mask |= (reader.u8()? as u64) << (56 - index * 8);
        }
    }
    for (index, instrument) in song.instruments.iter_mut().enumerate() {
        if mask & (0x8000_0000_0000_0000 >> index) == 0 {
            continue;
        }
        // A bit set for each thing left out.
        let without = reader.u8()?;
        let length = (reader.u8()? & 0x3F) as usize;
        instrument.name = reader.bytes(length)?;
        if without & 0x01 == 0 {
            instrument.repeat = reader.u16be()?;
        }
        if without & 0x02 == 0 {
            instrument.repeat_length = reader.u16be()?;
        }
        if without & 0x04 == 0 {
            instrument.midi_channel = reader.u8()?;
        }
        if without & 0x08 == 0 {
            instrument.midi_preset = reader.u8()?;
        }
        instrument.volume = if without & 0x10 != 0 {
            0
        } else if without & 0x20 != 0 {
            64
        } else {
            reader.u8()?.min(64)
        };
        if without & 0x40 == 0 {
            instrument.transpose = reader.i8()?;
        }
    }
    let blocks = reader.u16be()? as usize;
    let length = reader.u16be()? as usize;
    if blocks > MAX_BLOCKS || length > MAX_ORDERS {
        return Err(LoadError::Invalid("too many blocks"));
    }
    song.orders = play_sequence(reader.bytes(length)?, blocks);
    song.tempo = reader.u16be()?;
    song.transpose = reader.i8()?;
    // Filter, attached samples, hex volumes, Soundtracker's slides.
    song.flags = reader.u8()? & 0x39;
    // Ticks per line since MED 3; before, the kind of slides.
    let ticks = reader.u16be()? as u8;
    reader.bytes(20)?;
    for volume in &mut song.track_volumes {
        *volume = reader.u8()?;
    }
    song.master_volume = reader.u8()?;
    for _ in 0..blocks {
        let header = reader.u8()? as usize;
        let start = reader.pos();
        let tracks = reader.u8()? as usize;
        let rows = reader.u8()? as usize + 1;
        let size = reader.u16be()? as usize;
        if tracks > MAX_TRACKS {
            return Err(LoadError::Invalid("too many tracks"));
        }
        // A byte for every 64 lines says which of the masks that follow,
        // one for 32 lines of notes and one of commands, are all ones or
        // all zeros and left out.
        let kinds = reader.bytes(rows.div_ceil(64))?;
        let mut lines = [0u32; 8];
        let mut commands = [0u32; 8];
        for part in 0..rows.div_ceil(32) {
            let kind = kinds[part / 2] << (4 * (part % 2));
            for (mask, all, none) in [(&mut lines[part], 0x80, 0x40), (&mut commands[part], 0x20, 0x10)] {
                *mask = if kind & all != 0 {
                    u32::MAX
                } else if kind & none != 0 {
                    0
                } else {
                    reader.u32be()?
                };
            }
        }
        reader.seek(start + header)?;
        let mut block = Block::new(tracks.max(1), rows);
        unpack(&mut block, &lines, &commands, reader.bytes(size)?);
        song.blocks.push(block);
    }
    if song.flags & 0x08 != 0 {
        read_samples(&mut reader, &mut song);
    }
    // Then chunks: the version of the program (none before MED 3), a text,
    // and hold and decay.
    while let (Ok(id), Ok(length)) = (reader.bytes(4), reader.u32be()) {
        let chunk = reader.bytes_lenient(length as usize);
        match id {
            b"MEDV" => song.saved_by_med3 = true,
            b"ANNO" => song.annotation = chunk,
            b"HLDC" => {
                for (instrument, pair) in song.instruments.iter_mut().zip(chunk.chunks_exact(2)) {
                    (instrument.hold, instrument.decay) = (pair[0], pair[1]);
                }
            }
            _ => {}
        }
    }
    if song.saved_by_med3 {
        song.speed = ticks;
    }
    Ok(song)
}

/// Keeps four tracks. What the others say of time goes to a track with no
/// command of its own on that line, if there is one.
fn four_tracks(block: &Block) -> Block {
    let mut kept = Block::new(4, block.rows);
    for row in 0..block.rows {
        let line = &block.cells[row * block.tracks..(row + 1) * block.tracks];
        let to = &mut kept.cells[row * 4..row * 4 + 4];
        for (to, from) in to.iter_mut().zip(line) {
            *to = *from;
        }
        for from in line.iter().skip(4) {
            let command = from[1] & 15;
            let timing = command == 0x9 || command == 0xB || (command == 0xF && (from[2] <= 0xF0 || from[2] == 0xFE));
            if !timing {
                continue;
            }
            if let Some(cell) = to.iter_mut().find(|cell| cell[1] & 15 == 0 && cell[2] == 0) {
                cell[1] |= command;
                cell[2] = from[2];
            }
        }
    }
    kept
}

/// A command left out of the MMD0 module, to be written as it is meant.
struct Fix {
    pattern: usize,
    row: usize,
    track: usize,
    what: Meant,
}

enum Meant {
    OldVibrato(u8),
    /// A tempo, in the beats per minute the module counts.
    Tempo(u16),
}

/// The tempo MED 1.12 means, as the module counts it: a tick lasts 625000 /
/// `tempo` microseconds, which is `4 * tempo` beats per minute.
fn med112_bpm(tempo: u16) -> u16 {
    tempo.clamp(1, 255) * 4
}

/// Sorts out the commands MMD0's loader would not read as the file's player
/// did: they are cleared, rewritten, or noted to be written afterwards.
fn settle(song: &mut Song) -> Vec<Fix> {
    let version = song.version;
    let mut fixes = Vec::new();
    for (pattern, block) in song.blocks.iter_mut().enumerate() {
        let tracks = block.tracks;
        for (index, cell) in block.cells.iter_mut().enumerate() {
            let (command, param) = (cell[1] & 15, cell[2]);
            let mut fix = |what| fixes.push(Fix { pattern, row: index / tracks, track: index % tracks, what });
            let keep = match (version, command) {
                (_, 0..=2 | 0xC) => true,
                (Version::Med2 | Version::Med3, 3) | (Version::Med4, 5) => {
                    fix(Meant::OldVibrato(param));
                    false
                }
                (Version::Med2 | Version::Med3, 0xD) => true,
                // MED 1.12's second volume slide.
                (Version::Med2, 0xE) => {
                    cell[1] = cell[1] & 0xF0 | 0xD;
                    true
                }
                (Version::Med2, 0xF) if param != 0 => {
                    fix(Meant::Tempo(med112_bpm(param as u16)));
                    false
                }
                (Version::Med2, 0xF) => true,
                (Version::Med3 | Version::Med4, 0xF) if param == 1 || param == 2 => {
                    // Soundtracker's tempos 1 and 2.
                    fix(Meant::Tempo(if param == 1 { 734 } else { 367 }));
                    false
                }
                (Version::Med3, 0xF) => param <= 0xF0 || matches!(param, 0xF1..=0xF3 | 0xFF),
                (Version::Med4, 3 | 4 | 8..=0xB | 0xD..=0xF) => true,
                _ => false,
            };
            if !keep {
                cell[1] &= 0xF0;
                cell[2] = 0;
            }
        }
    }
    fixes
}

fn put16(file: &mut [u8], at: usize, value: u16) {
    file[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

fn put32(file: &mut [u8], at: usize, value: usize) {
    file[at..at + 4].copy_from_slice(&(value as u32).to_be_bytes());
}

/// Appends `bytes`, keeping to even offsets, and returns where they went.
fn add(file: &mut Vec<u8>, bytes: &[u8]) -> usize {
    let at = file.len();
    file.extend_from_slice(bytes);
    if file.len() % 2 != 0 {
        file.push(0);
    }
    at
}

/// A synthetic or hybrid instrument as MMD0 lays it out, from MED's own
/// (`MSH`), whose tables are only as long as they need be. `None` if it is
/// not one.
fn mmd_synth(kind: i16, msh: &[u8]) -> Option<Vec<u8>> {
    let mut reader = Reader::new(msh);
    if reader.bytes(4).ok()? != b"MSH\0" {
        return None;
    }
    reader.bytes(6).ok()?;
    // The loop, the tables' lengths and speeds, and the waveforms.
    let repeat = reader.bytes(4).ok()?;
    let volume_length = reader.u16be().ok()? as usize;
    let wave_length = reader.u16be().ok()? as usize;
    let speeds = reader.bytes(2).ok()?;
    let waves = reader.u16be().ok()?;
    if volume_length > 128 || wave_length > 128 || waves > 64 {
        return None;
    }
    let volume = reader.bytes(volume_length).ok()?;
    let wave = reader.bytes(wave_length).ok()?;
    // Length and type, then the rest of the header at its place.
    let mut out = vec![0; 278 + waves as usize * 4];
    put16(&mut out, 4, kind as u16);
    out[10..14].copy_from_slice(repeat);
    put16(&mut out, 14, volume_length as u16);
    put16(&mut out, 16, wave_length as u16);
    out[18..20].copy_from_slice(speeds);
    put16(&mut out, 20, waves);
    out[22..22 + volume_length].copy_from_slice(volume);
    out[150..150 + wave_length].copy_from_slice(wave);
    // Each waveform is its length and its data; a hybrid's first is a
    // sample with a header. They may share, so their sum is bounded.
    let mut left = 1 << 22;
    for index in 0..waves as usize {
        let at = reader.u32be().ok()? as usize;
        let stored = msh.get(at..).unwrap_or_default();
        let mut head = Reader::new(stored);
        let length = if kind == -2 && index == 0 {
            head.u32be().map_or(0, |length| (length as usize).saturating_add(6))
        } else {
            head.u16be().map_or(0, |words| words as usize * 2 + 2)
        };
        let length = length.min(stored.len()).min(left);
        if length == 0 {
            continue;
        }
        left -= length;
        let placed = add(&mut out, &stored[..length]);
        put32(&mut out, 278 + index * 4, placed);
    }
    // The length MMD0 gives leaves the waveforms' offsets out.
    put32(&mut out, 0, 272);
    Some(out)
}

/// The song as an MMD0 module.
fn mmd0(song: &Song) -> Vec<u8> {
    const HEADER: usize = 52;
    const SONG: usize = 788;
    let used = song
        .instruments
        .iter()
        .rposition(|instrument| !instrument.name.is_empty() || instrument.data.is_some())
        .map_or(0, |last| last + 1);
    let named = song.blocks.iter().flat_map(|block| &block.cells).map(|cell| {
        ((cell[0] & 0x80) >> 3 | (cell[0] & 0x40) >> 1 | cell[1] >> 4) as usize
    });
    let count = used.max(named.max().unwrap_or(0)).min(INSTRUMENTS);

    let mut file = vec![0; HEADER + SONG];
    file[..4].copy_from_slice(b"MMD0");
    put32(&mut file, 8, HEADER);
    for (index, instrument) in song.instruments.iter().take(count).enumerate() {
        let at = HEADER + index * 8;
        put16(&mut file, at, instrument.repeat);
        put16(&mut file, at + 2, instrument.repeat_length);
        file[at + 4] = instrument.midi_channel;
        file[at + 5] = instrument.midi_preset;
        file[at + 6] = instrument.volume;
        file[at + 7] = instrument.transpose as u8;
    }
    let at = HEADER + INSTRUMENTS * 8;
    put16(&mut file, at, song.blocks.len() as u16);
    put16(&mut file, at + 2, song.orders.len() as u16);
    file[at + 4..at + 4 + song.orders.len()].copy_from_slice(&song.orders);
    put16(&mut file, at + 260, song.tempo);
    file[at + 262] = song.transpose as u8;
    file[at + 263] = song.flags & !0x08;
    file[at + 265] = song.speed;
    file[at + 266..at + 282].copy_from_slice(&song.track_volumes);
    file[at + 282] = song.master_volume;
    file[at + 283] = count as u8;

    let table = add(&mut file, &vec![0; song.blocks.len() * 4]);
    put32(&mut file, 16, table);
    for (index, block) in song.blocks.iter().enumerate() {
        let mut bytes = vec![block.tracks as u8, (block.rows - 1) as u8];
        bytes.extend(block.cells.iter().flatten());
        let at = add(&mut file, &bytes);
        put32(&mut file, table + index * 4, at);
    }

    let table = add(&mut file, &vec![0; count.max(1) * 4]);
    put32(&mut file, 24, table);
    for (index, instrument) in song.instruments.iter().take(count).enumerate() {
        let Some((kind, data)) = instrument.data else { continue };
        // A MIDI instrument sounds no sample.
        if instrument.midi_channel != 0 {
            continue;
        }
        let bytes = if kind < 0 {
            let Some(synth) = mmd_synth(kind, data) else { continue };
            synth
        } else {
            let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
            bytes.extend(kind.to_be_bytes());
            bytes.extend(data);
            bytes
        };
        let at = add(&mut file, &bytes);
        put32(&mut file, table + index * 4, at);
    }

    let holds: Vec<u8> = song.instruments.iter().take(count).flat_map(|i| [i.hold, i.decay, 0, 0]).collect();
    let holds = add(&mut file, &holds);
    let mut names = vec![0; count * 40];
    for (name, instrument) in names.chunks_exact_mut(40).zip(&song.instruments) {
        for (to, from) in name.iter_mut().zip(instrument.name) {
            *to = *from;
        }
    }
    let names = add(&mut file, &names);
    let text = add(&mut file, song.annotation);
    file.push(0);
    let expansion = add(&mut file, &[0; 80]);
    put32(&mut file, 32, expansion);
    put32(&mut file, expansion + 4, holds);
    put16(&mut file, expansion + 8, count as u16);
    put16(&mut file, expansion + 10, 4);
    put32(&mut file, expansion + 12, text);
    put32(&mut file, expansion + 16, song.annotation.len() + 1);
    put32(&mut file, expansion + 20, names);
    put16(&mut file, expansion + 24, count as u16);
    put16(&mut file, expansion + 26, 40);
    file
}

/// Writes the commands [`settle`] left out.
fn apply(module: &mut Module, fixes: Vec<Fix>) {
    let channels = module.channels;
    for Fix { pattern, row, track, what } in fixes {
        let Some(pattern) = module.patterns.get_mut(pattern) else { continue };
        let at = row * channels + track;
        let Some(cell) = pattern.cells.get_mut(at) else { continue };
        match what {
            Meant::OldVibrato(param) => (cell.effect, cell.param) = (EFFECT_MED_VIBRATO, param),
            Meant::Tempo(bpm) => match u8::try_from(bpm) {
                Ok(bpm) if bpm >= 0x20 => (cell.effect, cell.param) = (15, bpm),
                Ok(bpm) => (cell.effect, cell.param) = (EFFECT_TEMPO, bpm),
                Err(_) => {
                    // The low byte goes in the row below, if it is free.
                    let [high, low] = bpm.to_be_bytes();
                    (cell.effect, cell.param) = (EFFECT_TEMPO, high);
                    match pattern.cells.get_mut(at + channels) {
                        Some(below) if below.effect == 0 && below.param == 0 => {
                            (below.effect, below.param) = (EFFECT_PARAMETER_LOW, low);
                        }
                        _ => {
                            if let Some(cell) = pattern.cells.get_mut(at) {
                                (cell.effect, cell.param) = (15, 255);
                            }
                        }
                    }
                }
            },
        }
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut song = match data.get(..4) {
        Some(b"MED\x02") => read_med2(data)?,
        Some(b"MED\x03") => read_med3(data)?,
        Some(b"MED\x04") => read_med4(data)?,
        _ => return Err(LoadError::NotThisFormat),
    };
    if song.blocks.is_empty() {
        return Err(LoadError::Invalid("a song with no blocks"));
    }
    for block in &mut song.blocks {
        *block = four_tracks(block);
    }
    let fixes = settle(&mut song);
    let mut module = super::med::load(&mmd0(&song))?;
    apply(&mut module, fixes);

    let (number, program) = match song.version {
        Version::Med2 => (2, "MED 1.12"),
        Version::Med3 => (3, "MED 2.00"),
        Version::Med4 => (4, if song.saved_by_med3 { "MED 3.x" } else { "MED 2.1x" }),
    };
    module.format_name = format!("MED (MED{number})");
    module.tracker = program.to_string();
    module.arpeggio = Arpeggio::Med;
    if song.version != Version::Med4 {
        // Slides stop at both ends of the three octaves' periods.
        module.period_limits = Some((113 * 4, 856 * 4));
        if song.five_slides {
            module.fast_portamentos = false;
        }
    }
    if song.version == Version::Med2 {
        module.med_clock = Some(MedClock::Microseconds);
        module.set_initial_tempo(med112_bpm(song.tempo) as f64);
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Cell, NOTE_CUT};

    fn med2() -> Vec<u8> {
        let mut file = vec![0; MED2_HEADER + MED2_BLOCK];
        file[..4].copy_from_slice(b"MED\x02");
        file[44..49].copy_from_slice(b"piano");
        file[1284 + 1] = 40;
        put16(&mut file, 1316 + 2, 0);
        put16(&mut file, 1380 + 2, 100);
        put16(&mut file, 1444, 1);
        put16(&mut file, 1546, 1);
        put16(&mut file, 1548, 33);
        put16(&mut file, 1552, 5);
        let cells = MED2_HEADER + 4;
        // C-2 with instrument 1 and command 3; then E and F.
        file[cells..cells + 4].copy_from_slice(&[0x01, 0xAC, 0x13, 0x04]);
        file[cells + 4..cells + 8].copy_from_slice(&[0, 0, 0x0E, 0x02]);
        file[cells + 8..cells + 12].copy_from_slice(&[0, 0, 0x0F, 0xC0]);
        file
    }

    /// Five tracks' cells: on line 0, note 13 on instrument 1 with command
    /// `3` 04 in track 1 and `9` 03 in track 5; on line 1, `5` 04.
    const PACKED: [u8; 9] = [0x80, 0x0D, 0x18, 0x83, 0x04, 0x90, 0x38, 0x05, 0x04];

    fn med3() -> Vec<u8> {
        let mut file = b"MED\x03\0piano\0".to_vec();
        file.extend([0; 30]);
        // Volumes, repeats and their lengths.
        file.extend(0x4000_0000u32.to_be_bytes());
        file.push(50);
        file.extend([0; 8]);
        file.extend([0, 1, 0, 1, 0]); // blocks, length, the sequence
        file.extend([0, 33, 0, 0x08, 0, 6]);
        file.extend([0; 20]);
        file.extend([0; 8]); // MIDI
        // A block: notes on line 0, commands on lines 0 and 1.
        file.extend([4, 0x20 | 0x80, 0, 6]);
        file.extend(0x8000_0000u32.to_be_bytes());
        file.extend(0xC000_0000u32.to_be_bytes());
        // Mask 8, note 13 and instrument 1; mask 8, command 3 04; mask 8, 5 04.
        file.extend([0x80, 0xD1, 0x83, 0x04, 0x85, 0x04]);
        // A sample for instrument 1.
        file.extend(0x4000_0000u32.to_be_bytes());
        file.extend([0, 0, 0, 4, 0, 0, 1, 2, 3, 4]);
        file
    }

    fn med4() -> Vec<u8> {
        let mut file = b"MED\x04\x80\x80".to_vec();
        // Instrument 1: volume 64, nothing else.
        file.extend([0x6F, 4]);
        file.extend(b"lead");
        file.extend([0, 1, 0, 1, 0]);
        file.extend([0, 33, 0, 0x08, 0, 4]);
        file.extend([0; 20]);
        file.extend([64; 17]);
        // A block of two lines and five tracks: its masks, then six cells'
        // nibbles. Track 5 sets the speed.
        file.extend([13, 5, 1, 0, PACKED.len() as u8, 0x00]);
        file.extend(0x8000_0000u32.to_be_bytes());
        file.extend(0xC000_0000u32.to_be_bytes());
        file.extend(PACKED);
        // A synthetic instrument with one waveform.
        file.extend(0xC000_0000_0000_0000u64.to_be_bytes());
        let mut msh = b"MSH\0\xFF\xFF\0\0\0\0\0\0\0\0".to_vec();
        msh.extend([0, 2, 0, 2, 1, 1, 0, 1]);
        msh.extend([0x40, 0xFF, 0x00, 0xFF]);
        msh.extend(30u32.to_be_bytes());
        msh.extend([0, 1, 0x7F, 0x80]);
        file.extend((msh.len() as u32).to_be_bytes());
        file.extend([0xFF, 0xFF]);
        file.extend(msh);
        file.extend(b"MEDV\0\0\0\x04\0\0\x03\0");
        file.extend(b"ANNO\0\0\0\x05hello");
        file
    }

    fn cell(module: &Module, row: usize, channel: usize) -> Cell {
        *module.cell(0, row, channel).unwrap()
    }

    #[test]
    fn med_1_12() {
        let module = crate::load::med::load(&med2()).unwrap();
        assert_eq!(module.format_name, "MED (MED2)");
        assert_eq!(module.med_clock, Some(MedClock::Microseconds));
        assert_eq!(module.initial_tempo, 132);
        assert!(!module.fast_portamentos);
        let first = cell(&module, 0, 0);
        assert_eq!((first.instrument, first.effect, first.param), (1, EFFECT_MED_VIBRATO, 4));
        assert!(first.note != 0 && first.note != NOTE_CUT);
        assert_eq!((cell(&module, 0, 1).effect, cell(&module, 0, 1).param), (10, 2));
        // 768 beats a minute, the low byte below.
        assert_eq!((cell(&module, 0, 2).effect, cell(&module, 0, 2).param), (EFFECT_TEMPO, 3));
        assert_eq!((cell(&module, 1, 2).effect, cell(&module, 1, 2).param), (EFFECT_PARAMETER_LOW, 0));
        // A repeat from the start is none.
        assert_eq!(module.samples[0].loop_.end, 0);
        assert_eq!(module.samples[0].volume, 40);
    }

    #[test]
    fn med_2_00() {
        let module = crate::load::med::load(&med3()).unwrap();
        assert_eq!(module.channels, 4);
        assert_eq!(module.samples[0].name, "piano");
        assert_eq!(module.samples[0].data.len(), 4);
        assert_eq!(module.samples[0].volume, 50);
        assert_eq!((cell(&module, 0, 0).effect, cell(&module, 0, 0).param), (EFFECT_MED_VIBRATO, 4));
        assert_eq!(cell(&module, 0, 0).instrument, 1);
        // Command 5 means nothing to MED 2.00.
        assert_eq!((cell(&module, 1, 0).effect, cell(&module, 1, 0).param), (0, 0));
    }

    #[test]
    fn med_2_10_and_after() {
        let module = crate::load::med::load(&med4()).unwrap();
        assert_eq!(module.channels, 4);
        assert_eq!(module.initial_speed, 4);
        assert_eq!(module.message, "hello");
        // The speed in the fifth track is kept.
        assert_eq!((cell(&module, 0, 1).effect, cell(&module, 0, 1).param), (15, 3));
        // Command 3 is a glide here, and 5 the old vibrato.
        assert_eq!(cell(&module, 0, 0).effect, 3);
        assert_eq!((cell(&module, 1, 0).effect, cell(&module, 1, 0).param), (EFFECT_MED_VIBRATO, 4));
        assert!(module.instruments[0].synth.is_some());
    }

    #[test]
    fn old_vibrato_raises_the_pitch_for_three_ticks() {
        let mut file = med3();
        // A sample long enough to still sound at the end of the line.
        file.truncate(file.len() - 14);
        file.extend(0x4000_0000u32.to_be_bytes());
        file.extend(20_000u32.to_be_bytes());
        file.extend([0; 20_002]);
        let song = crate::Song::load(&file).unwrap();
        let mut player = crate::Player::new(song, 48_000);
        let rates: Vec<f64> = (0..6)
            .map(|_| {
                player.skip_tick();
                player.voices_sounding().next().map_or(0.0, |voice| voice.rate)
            })
            .collect();
        assert!(rates[0] > rates[3] && rates[2] > rates[3] && rates[3] == rates[5], "{rates:?}");
    }

    #[test]
    fn broken_files_do_not_panic() {
        for file in [med2(), med3(), med4()] {
            for length in 0..file.len() {
                let _ = crate::load::med::load(&file[..length]);
            }
            let mut state = 0x1234_5678u32;
            for _ in 0..4000 {
                let mut broken = file.clone();
                for _ in 0..1 + state % 8 {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    let at = 4 + state as usize % (broken.len() - 4);
                    broken[at] = (state >> 16) as u8;
                }
                let _ = crate::load::med::load(&broken);
            }
        }
        for magic in [b"MED\x02", b"MED\x03", b"MED\x04"] {
            let mut garbage = magic.to_vec();
            garbage.extend((0..5000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8));
            let _ = crate::load::med::load(&garbage);
            let mut ones = magic.to_vec();
            ones.resize(5000, 0xFF);
            let _ = crate::load::med::load(&ones);
        }
    }
}
