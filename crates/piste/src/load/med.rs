//! OctaMED and MED Soundstudio files (`.med`, `.mmd0` to `.mmd3`).
//!
//! The file is a web of absolute offsets: a header points at the song, the
//! block (pattern) table, the instrument table and an optional expansion
//! structure, which points in turn at names, extra instrument data and the
//! next song of a multi-song file. Everything is big-endian.
//!
//! Loading follows libopenmpt, which plays these files by ProTracker's
//! rules ([`Format::Mod`]). Blocks are first read into libopenmpt's own
//! terms, effect for effect, and then written out in ProTracker's
//! numbering. Reads past the end of the file give zeros, as they do there,
//! so damaged files load alike in both. (One exception: a sample whose data
//! is cut short keeps its length and ends in silence, where libopenmpt
//! shortens it.)
//!
//! What the model cannot hold, and what is done instead:
//! - Synthetic and hybrid instruments become scripts
//!   ([`Synth`]): a track for the level's table and
//!   one for the waveform's, their waveforms as looped samples, and one
//!   silent sample more, after all the others, for voices to rest on.
//! - A sample's transposition is not something the MOD rules know, so any
//!   file that uses one gets instruments, whose key maps do the
//!   transposing. Key maps also choose the sample of a multi-octave
//!   instrument, and bring down the notes the Amiga cannot reach.
//! - libopenmpt's notes run eight semitones higher than the model's. A
//!   file that goes there has all its notes written an octave lower, and
//!   its key maps make up for it.
//! - An instrument's "hold" and "decay" are kept for the player
//!   ([`Module::med_holds`]), which counts them as the Amiga's player does,
//!   and command `08` is written with [`EFFECT_HOLD`].
//! - In the five to eight channel mode the samples are given full volume, as
//!   its player gives them, and the player shares a volume between the two
//!   channels mixed into one of Paula's.
//! - Tempos in an effect are whole numbers (those `Fxx` cannot say are
//!   written with [`EFFECT_TEMPO`]); speeds stop at 31.
//! - "Set pitch" is written with [`EFFECT_RETUNE`], the synth jump with
//!   [`EFFECT_SYNTH_JUMP`]. Commands for MIDI, relative sample offsets and
//!   backwards play have no counterpart and are dropped.
//! - Only the first song of a multi-song file gets an order list; the
//!   blocks of the others are kept after its own.

use std::collections::BTreeMap;

use crate::load::reader::{LoadError, Pcm, Reader, Result};
use crate::synth::{Change, Step, Synth};
use crate::module::{
    Arpeggio, Cell, ChannelSetting, EFFECT_HOLD, EFFECT_MED_SHALLOW_VIBRATO, EFFECT_PARAMETER_LOW, EFFECT_RETUNE, EFFECT_SYNTH_JUMP, EFFECT_TEMPO, FirstTick, Format, Instrument, Loop,
    LoopKind, MedClock, Module, NOTE_CUT, NOTE_MAX,
    NOTE_MIN, ORDER_END, ORDER_SKIP, Pattern, Sample, VolCmd,
};

const HEADER_SIZE: usize = 52;
/// Every song starts with 63 of these, used or not.
const SAMPLE_HEADER_SIZE: usize = 8;
const SAMPLE_HEADERS: usize = 63;
const SONG_SIZE: usize = 284;
const EXPANSION_SIZE: usize = 80;
/// The fixed part of a synthetic instrument, after its length and type.
const SYNTH_SIZE: usize = 272;

const MAX_CHANNELS: usize = 192;
const MAX_ROWS: usize = 4096;
const MAX_SONGS: usize = 50;
const MAX_SAMPLES: usize = 4000;
/// Key maps name samples with a byte.
const MAX_MAPPED_SAMPLE: usize = 255;
const MAX_ORDERS: usize = 0xFFFE;
/// The most pattern cells kept in all. Pattern sizes are not bounded by the
/// file's (missing data reads as empty), so a hostile header could
/// otherwise ask for any amount.
const MAX_CELLS: usize = 1 << 22;
/// The most cells translated from extra command pages, which cost time
/// rather than memory.
const MAX_PAGE_CELLS: usize = 1 << 24;
/// The most play sequence entries and commands read for one song.
const MAX_SEQUENCE_WORK: usize = 1 << 22;
/// The most silence, in frames, added in all to samples whose data the
/// file lacks.
const MAX_PADDING: usize = 1 << 24;

/// Middle C as libopenmpt numbers it; notes two octaves above cannot be
/// played by the Amiga's hardware and wrap down instead.
const MIDDLE_C: i32 = 61;
/// The lowest note there is a period for, C-1 to OctaMED.
const LOWEST_NOTE: i32 = MIDDLE_C - 12;
/// libopenmpt's notes run to G-10, eight more than the model's. Blocks
/// and key maps are read its way; a file that uses the notes beyond
/// [`NOTE_MAX`] is then written an octave lower.
const WIDE_NOTE_MAX: u8 = 128;
const WIDE_NOTES: usize = WIDE_NOTE_MAX as usize;

// Song flags.
const FLAG_VOLUME_HEX: u8 = 0x10;
const FLAG_ST_SLIDE: u8 = 0x20;
const FLAG_8_CHANNEL: u8 = 0x40;
const FLAG2_BEAT_MASK: u8 = 0x1F;
const FLAG2_BPM: u8 = 0x20;
const FLAG2_MIX: u8 = 0x80;
const FLAG3_STEREO: u32 = 0x01;
const FLAG3_FREE_PAN: u32 = 0x02;

// Instrument types: negative ones are synthesised.
const TYPE_HYBRID: i16 = -2;
const TYPE_SYNTHETIC: i16 = -1;
const TYPE_EXT_SAMPLE: usize = 7;
const TYPE_16_BIT: i16 = 0x10;
const TYPE_STEREO: i16 = 0x20;
const TYPE_DELTA: i16 = 0x40;

// Extended instrument flags.
const INSTR_LOOP: u8 = 0x01;
const INSTR_DISABLED: u8 = 0x04;
const INSTR_PING_PONG: u8 = 0x08;

/// A cursor that fails the way libopenmpt's does: a seek past the end
/// leaves it where it was, and a read that does not fit gives zeros and
/// does not move it.
#[derive(Clone, Copy)]
struct Cursor<'a> {
    reader: Reader<'a>,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Cursor<'a> {
        Cursor { reader: Reader::new(data) }
    }

    /// A chunk that holds nothing is "invalid" to libopenmpt, which some
    /// decisions hang on.
    fn is_valid(&self) -> bool {
        !self.reader.is_empty()
    }

    fn pos(&self) -> usize {
        self.reader.pos()
    }

    fn left(&self) -> usize {
        self.reader.remaining()
    }

    fn can_read(&self, count: usize) -> bool {
        count <= self.left()
    }

    fn seek(&mut self, pos: u64) -> bool {
        usize::try_from(pos).is_ok_and(|pos| self.reader.seek(pos).is_ok())
    }

    /// Moves on by `count` bytes, stopping at the end.
    fn skip(&mut self, count: usize) {
        let _ = self.reader.bytes_lenient(count);
    }

    fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut array = [0; N];
        if let Ok(bytes) = self.reader.bytes(N) {
            for (to, from) in array.iter_mut().zip(bytes) {
                *to = *from;
            }
        }
        array
    }

    fn u8(&mut self) -> u8 {
        self.reader.u8().unwrap_or(0)
    }

    fn u16(&mut self) -> u16 {
        self.reader.u16be().unwrap_or(0)
    }

    fn u32(&mut self) -> u32 {
        self.reader.u32be().unwrap_or(0)
    }

    /// The next `count` bytes, or as many as there are, as a cursor of
    /// their own.
    fn chunk(&mut self, count: usize) -> Cursor<'a> {
        Cursor::new(self.reader.bytes_lenient(count))
    }

    /// Like [`Cursor::chunk`], the bytes themselves.
    fn bytes(&mut self, count: usize) -> &'a [u8] {
        self.reader.bytes_lenient(count)
    }
}

fn be16(bytes: &[u8], at: usize) -> u16 {
    match bytes.get(at..at.saturating_add(2)) {
        Some(pair) => u16::from_be_bytes([pair[0], pair[1]]),
        None => 0,
    }
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    match bytes.get(at..at.saturating_add(4)) {
        Some(quad) => u32::from_be_bytes([quad[0], quad[1], quad[2], quad[3]]),
        None => 0,
    }
}

/// Text in the Amiga's character set (Latin-1), up to the first NUL.
fn amiga_text(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| match *byte {
            0..=31 | 127..=159 => ' ',
            byte => char::from(byte),
        })
        .collect()
}

/// A song message: Latin-1, with any kind of line ending.
fn amiga_message(bytes: &[u8]) -> String {
    let end = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
    let mut text = String::new();
    let mut previous = 0;
    for byte in &bytes[..end] {
        match *byte {
            b'\n' if previous == b'\r' => {}
            b'\r' | b'\n' => text.push('\n'),
            0..=31 | 127..=159 => text.push(' '),
            byte => text.push(char::from(byte)),
        }
        previous = *byte;
    }
    text
}

/// The header of the file, and of each further song in it.
#[derive(Clone, Copy, Default)]
struct Header {
    song_offset: u32,
    block_table: u32,
    sample_table: u32,
    expansion: u32,
    extra_songs: u8,
}

impl Header {
    fn read(file: &mut Cursor) -> Header {
        let raw: [u8; HEADER_SIZE] = file.array();
        Header {
            song_offset: be32(&raw, 8),
            block_table: be32(&raw, 16),
            sample_table: be32(&raw, 24),
            expansion: be32(&raw, 32),
            extra_songs: raw[51],
        }
    }

    /// The length the file must have for the header to make sense.
    fn needed(&self) -> u64 {
        let song = self.song_offset as u64 + (SAMPLE_HEADERS * SAMPLE_HEADER_SIZE + SONG_SIZE) as u64;
        let samples = if self.sample_table != 0 { self.sample_table as u64 } else { HEADER_SIZE as u64 };
        song.max(self.block_table as u64).max(samples).max(self.expansion as u64 + EXPANSION_SIZE as u64)
    }
}

/// The song structure, after the sample headers.
#[derive(Clone, Copy)]
struct SongHeader {
    blocks: u16,
    /// Entries in the play sequence (MMD0, MMD1) or sections (MMD2, MMD3).
    length: u16,
    /// The play sequence itself, or the newer formats' own header.
    body: [u8; 256],
    tempo: u16,
    transpose: i8,
    flags: u8,
    flags2: u8,
    /// Ticks per line.
    tempo2: u8,
    track_volumes: [u8; 16],
    master_volume: u8,
    samples: u8,
}

impl SongHeader {
    fn read(file: &mut Cursor) -> SongHeader {
        let raw: [u8; SONG_SIZE] = file.array();
        let mut body = [0; 256];
        for (to, from) in body.iter_mut().zip(&raw[4..260]) {
            *to = *from;
        }
        let mut track_volumes = [0; 16];
        for (to, from) in track_volumes.iter_mut().zip(&raw[266..282]) {
            *to = *from;
        }
        SongHeader {
            blocks: be16(&raw, 0),
            length: be16(&raw, 2),
            body,
            tempo: be16(&raw, 260),
            transpose: raw[262] as i8,
            flags: raw[263],
            flags2: raw[264],
            tempo2: raw[265],
            track_volumes,
            master_volume: raw[282],
            samples: raw[283],
        }
    }
}

/// The expansion structure: names, extra instrument data, the next song.
#[derive(Clone, Copy, Default)]
struct Expansion {
    next_song: u32,
    instr_ext: u32,
    instr_ext_entries: u16,
    instr_ext_size: u16,
    annotation: u32,
    annotation_length: u32,
    instr_info: u32,
    instr_info_entries: u16,
    instr_info_size: u16,
    song_name: u32,
    song_name_length: u32,
    info: u32,
    /// Which of Paula's channels the 5-8 channel mode leaves to one track.
    whole: [bool; 4],
}

impl Expansion {
    fn read(file: &mut Cursor) -> Expansion {
        let raw: [u8; EXPANSION_SIZE] = file.array();
        Expansion {
            next_song: be32(&raw, 0),
            instr_ext: be32(&raw, 4),
            instr_ext_entries: be16(&raw, 8),
            instr_ext_size: be16(&raw, 10),
            annotation: be32(&raw, 12),
            annotation_length: be32(&raw, 16),
            instr_info: be32(&raw, 20),
            instr_info_entries: be16(&raw, 24),
            instr_info_size: be16(&raw, 26),
            song_name: be32(&raw, 44),
            song_name_length: be32(&raw, 48),
            info: be32(&raw, 56),
            whole: std::array::from_fn(|channel| raw[36 + channel] != 0),
        }
    }
}

/// Reads the headers of the song the cursor is at.
fn read_song(file: &mut Cursor) -> (Header, Expansion, SongHeader) {
    let header = Header::read(file);
    file.seek(header.song_offset as u64 + (SAMPLE_HEADERS * SAMPLE_HEADER_SIZE) as u64);
    let song = SongHeader::read(file);
    let expansion = if header.expansion != 0 && file.seek(header.expansion as u64) {
        Expansion::read(file)
    } else {
        Expansion::default()
    };
    (header, expansion, song)
}

/// The widest block of any song, and how many songs there are; `None` for
/// a song whose counts are out of range.
fn scan_channels(file: &mut Cursor, version: u8) -> Option<(usize, usize)> {
    file.seek(0);
    let (mut header, mut expansion, mut song) = read_song(file);
    let mut songs = if header.expansion != 0 { header.extra_songs as usize + 1 } else { 1 }.min(MAX_SONGS);
    let mut channels = 4;
    let mut song_offset = 0;
    for index in 0..songs {
        if song.samples as usize > SAMPLE_HEADERS || song.blocks > 0x7FFF {
            return None;
        }
        for block in 0..song.blocks as u32 {
            if !file.seek(header.block_table.wrapping_add(block * 4) as u64) {
                continue;
            }
            let at = file.u32();
            if !file.seek(at as u64) {
                continue;
            }
            let tracks = if version < 1 { file.u8() as usize } else { file.u16() as usize };
            channels = channels.max(tracks);
        }
        // Songs must follow one another in the file.
        if expansion.next_song <= song_offset || !file.seek(expansion.next_song as u64) {
            songs = index + 1;
            break;
        }
        song_offset = expansion.next_song;
        (header, expansion, song) = read_song(file);
    }
    Some((channels, songs))
}

/// A note brought up by octaves until it is no lower than the lowest.
fn raised(note: i32, lowest: i32) -> i32 {
    if note < lowest { lowest + (note - lowest).rem_euclid(12) } else { note }
}

/// The tempo a MED tempo value stands for, in beats per minute.
fn tempo_to_bpm(tempo: u32, timing: &Timing) -> f64 {
    if timing.bpm_mode && !timing.eight_channel {
        // What OctaMED itself plays for very low values.
        if tempo < 7 {
            return 111.5;
        }
        return tempo as f64 * timing.rows_per_beat as f64 / 4.0;
    }
    if timing.eight_channel && tempo > 0 {
        // The 5-8 channel mode has ten tempos.
        const TEMPOS: [u8; 10] = [179, 164, 152, 141, 131, 123, 116, 110, 104, 99];
        TEMPOS[(tempo.min(10) - 1) as usize] as f64
    } else if !timing.software_mixing && tempo > 0 && tempo <= 10 {
        // The old Soundtracker-compatible tempos.
        (6.0 * 1_773_447.0 / 14_500.0) / tempo as f64
    } else if timing.software_mixing && tempo < 8 {
        157.86
    } else {
        tempo as f64 / 0.264
    }
}

impl Timing {
    /// The clock the Amiga's players keep for this song.
    fn clock(&self) -> Option<MedClock> {
        if self.eight_channel {
            Some(MedClock::EightChannel)
        } else if self.software_mixing {
            Some(MedClock::Mixed(self.bpm_mode.then_some(self.rows_per_beat)))
        } else if self.bpm_mode {
            Some(MedClock::Beats(self.rows_per_beat))
        } else {
            Some(MedClock::Timer)
        }
    }
}

/// How a song counts time and reads volumes.
#[derive(Clone, Copy)]
struct Timing {
    eight_channel: bool,
    software_mixing: bool,
    bpm_mode: bool,
    rows_per_beat: u8,
    volume_hex: bool,
}

/// The effects libopenmpt translates MED's commands into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Fx {
    #[default]
    None,
    Arpeggio,
    PortaUp,
    PortaDown,
    TonePorta,
    Vibrato,
    ShallowVibrato,
    TonePortaVol,
    VibratoVol,
    Tremolo,
    Panning,
    Offset,
    VolumeSlide,
    PositionJump,
    Volume,
    PatternBreak,
    Speed,
    Tempo,
    /// ProTracker's `Exy`.
    Extended,
    ChannelVolume,
    /// `X9F` is "play the sample backwards" there.
    ExtraFinePorta,
    Midi,
    /// The low byte of the parameter in the row above.
    ExtraParam,
    OffsetPercentage,
    SynthJump,
    Triplet,
    OldVibrato,
    ShareUp,
    ShareDown,
    Mix,
    TonePortaDuration,
    Hold,
}

impl Fx {
    /// libopenmpt's order of importance, for when two effects want one
    /// cell.
    fn weight(self) -> u8 {
        match self {
            Fx::None => 0,
            Fx::Hold | Fx::ExtraParam => 1,
            Fx::SynthJump => 2,
            // (As the other delays.)
            Fx::Triplet => Fx::Extended.weight(),
            Fx::OldVibrato => Fx::Vibrato.weight(),
            Fx::Mix => Fx::Panning.weight(),
            Fx::ShareUp | Fx::ShareDown => Fx::PortaUp.weight(),
            Fx::Tremolo => 3,
            Fx::Vibrato | Fx::ShallowVibrato => 4,
            Fx::ExtraFinePorta => 5,
            Fx::Extended => 6,
            Fx::Midi => 7,
            Fx::Panning => 8,
            Fx::PortaUp => 9,
            Fx::PortaDown => 10,
            Fx::VolumeSlide => 11,
            Fx::VibratoVol => 12,
            Fx::Volume => 13,
            Fx::OffsetPercentage => 14,
            Fx::Offset => 15,
            Fx::Arpeggio => 16,
            Fx::TonePortaDuration => 17,
            Fx::TonePorta => 18,
            Fx::TonePortaVol => 19,
            Fx::ChannelVolume => 20,
            Fx::Tempo => 21,
            Fx::Speed => 22,
            Fx::PositionJump => 23,
            Fx::PatternBreak => 24,
        }
    }
}

/// Volume column commands, likewise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Vol {
    #[default]
    None,
    Volume,
    Panning,
    SlideUp,
    SlideDown,
    FineUp,
    FineDown,
    VibratoDepth,
    TonePorta,
    PortaUp,
    PortaDown,
    Offset,
}

/// Impulse Tracker's volume-column portamento speeds.
const VOLUME_PORTA: [u8; 10] = [0x00, 0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x60, 0x80, 0xFF];

/// The volume column command that does what an effect does, if there is
/// one; with `force`, the nearest one.
fn to_volume_command(fx: Fx, param: u8, force: bool) -> (Vol, u8) {
    match fx {
        Fx::Volume => (Vol::Volume, param.min(64)),
        Fx::PortaUp | Fx::PortaDown => {
            if !force && (param & 3 != 0 || param >= 0xE0) {
                return (Vol::None, 0);
            }
            (if fx == Fx::PortaUp { Vol::PortaUp } else { Vol::PortaDown }, param / 4)
        }
        Fx::TonePorta => {
            if param >= 0xF0 {
                return (Vol::TonePorta, 9);
            }
            let found = VOLUME_PORTA.iter().position(|speed| if force { param <= *speed } else { param == *speed });
            found.map_or((Vol::None, 0), |index| (Vol::TonePorta, index as u8))
        }
        Fx::Vibrato => {
            if force {
                (Vol::VibratoDepth, (param & 0x0F).min(9))
            } else if param & 0x0F > 9 || param & 0xF0 != 0 {
                (Vol::None, 0)
            } else {
                (Vol::VibratoDepth, param & 0x0F)
            }
        }
        Fx::Panning => (Vol::Panning, if param == 255 { 64 } else { param / 4 }),
        Fx::VolumeSlide => match (param >> 4, param & 0x0F) {
            (0, 0) => (Vol::None, 0),
            (up, 0) => (Vol::SlideUp, up),
            (0, down) => (Vol::SlideDown, down),
            (up, 0x0F) => (Vol::FineUp, up),
            (0x0F, down) => (Vol::FineDown, down),
            _ => (Vol::None, 0),
        },
        Fx::Extended => match param & 0xF0 {
            0x80 => (Vol::Panning, ((param & 0x0F) << 2) + 2),
            0xA0 => (Vol::FineUp, param & 0x0F),
            0xB0 => (Vol::FineDown, param & 0x0F),
            _ => (Vol::None, 0),
        },
        _ => (Vol::None, 0),
    }
}

/// Merges a volume slide with a parameterless vibrato or portamento into
/// the one effect that does both. The result replaces the first effect.
fn combine(first: (Fx, u8), second: (Fx, u8)) -> Option<(Fx, u8)> {
    let merged = |other: Fx| if other == Fx::Vibrato { Fx::VibratoVol } else { Fx::TonePortaVol };
    let continues = |effect: (Fx, u8)| matches!(effect.0, Fx::Vibrato | Fx::TonePortaVol) && effect.1 == 0;
    if first.0 == Fx::VolumeSlide && continues(second) {
        Some((merged(second.0), first.1))
    } else if second.0 == Fx::VolumeSlide && continues(first) {
        Some((merged(first.0), second.1))
    } else {
        None
    }
}

/// A pattern cell while loading, in libopenmpt's terms.
#[derive(Clone, Copy, Default)]
struct Entry {
    note: u8,
    instrument: u8,
    vol_cmd: Vol,
    vol: u8,
    fx: Fx,
    param: u8,
}

impl Entry {
    fn has_note(&self) -> bool {
        (NOTE_MIN..=WIDE_NOTE_MAX).contains(&self.note)
    }

    /// Finds room for two effects: one of them in the volume column if
    /// either can go there, else the weightier one alone.
    fn fill_in(&mut self, mut first: (Fx, u8), mut second: (Fx, u8)) {
        if first.0 == second.0
            && matches!(
                first.0,
                Fx::Arpeggio
                    | Fx::Panning
                    | Fx::Offset
                    | Fx::PositionJump
                    | Fx::Volume
                    | Fx::PatternBreak
                    | Fx::Speed
                    | Fx::Tempo
                    | Fx::ChannelVolume
                    | Fx::Midi
                    | Fx::OffsetPercentage
                    | Fx::SynthJump
            )
        {
            // Two of an effect that sets something: one is enough.
            second.0 = Fx::None;
        }
        for attempt in 0..4 {
            let (vol_cmd, vol) = to_volume_command(first.0, first.1, attempt > 1);
            if first.0 == Fx::None || vol_cmd != Vol::None {
                (self.vol_cmd, self.vol) = (vol_cmd, vol);
                (self.fx, self.param) = second;
                return;
            }
            std::mem::swap(&mut first, &mut second);
        }
        if first.0.weight() > second.0.weight() {
            std::mem::swap(&mut first, &mut second);
        }
        if second.0 == Fx::Offset {
            // A coarse offset in the volume column is better than none.
            self.vol_cmd = Vol::Offset;
            self.vol = if second.1 != 0 { (second.1 as u32 * 9 / 255).max(1) as u8 } else { 0 };
            (self.fx, self.param) = first;
            return;
        }
        (self.vol_cmd, self.vol) = (Vol::None, 0);
        (self.fx, self.param) = second;
    }
}

/// A block (pattern) while loading.
#[derive(Clone)]
struct Block {
    rows: usize,
    /// Row-major, `channels` wide.
    cells: Vec<Entry>,
}

/// An effect to be written somewhere near a row, the way libopenmpt's
/// loaders add effects to patterns that are already full of them.
struct Writer {
    fx: Fx,
    param: u8,
    row: usize,
    /// One channel, or any.
    channel: Option<usize>,
    /// Which way to look for room: the rows after, or the rows before.
    forwards: bool,
}

impl Block {
    /// Has the block's jumps go `by` places further on; returns whether it
    /// has any.
    fn move_jumps(&mut self, by: usize) -> bool {
        // (255 is a command to stop.)
        let jumps = self.cells.iter_mut().filter(|cell| cell.fx == Fx::PositionJump && cell.param != 0xFF);
        jumps.map(|cell| cell.param = (cell.param as usize + by).min(0xFE) as u8).count() > 0
    }

    fn write_effect(&mut self, channels: usize, writer: Writer) -> bool {
        let Writer { mut fx, mut param, mut row, channel, forwards } = writer;
        if self.cells.is_empty() || row >= self.rows || channels == 0 || channel.is_some_and(|channel| channel >= channels) {
            return false;
        }
        let (first, last) = match channel {
            Some(channel) => (channel, channel),
            None => (0, channels - 1),
        };
        // The effect may end up in the volume column instead.
        let (mut as_volume, mut vol_cmd, mut vol) = (false, Vol::None, 0);
        let mut retry = true;
        loop {
            let start = row * channels;
            let Some(cells) = self.cells.get_mut(start + first..=start + last) else { return false };
            // The same effect is there already.
            if cells.iter().any(|cell| if as_volume { cell.vol_cmd == vol_cmd } else { cell.fx == fx }) {
                return true;
            }
            for cell in cells.iter_mut() {
                if !as_volume && cell.fx == Fx::None {
                    (cell.fx, cell.param) = (fx, param);
                    return true;
                }
                if as_volume && cell.vol_cmd == Vol::None {
                    (cell.vol_cmd, cell.vol) = (vol_cmd, vol);
                    return true;
                }
            }
            if retry {
                if !as_volume {
                    // Make room by moving a panning effect to the volume
                    // column. (A volume effect would move too, but the
                    // MOD rules libopenmpt loads these files under have
                    // no volume column to move it to.)
                    if let Some(cell) = cells.iter_mut().find(|cell| cell.fx == Fx::Panning) {
                        cell.vol_cmd = Vol::Panning;
                        cell.vol = ((cell.param as u32 + 2) / 4) as u8;
                        (cell.fx, cell.param) = (fx, param);
                        return true;
                    }
                }
                // Try the other column on the same row.
                if as_volume {
                    let converted = match vol_cmd {
                        Vol::Panning => Some((Fx::Panning, (vol as u32 * 4).min(255) as u8)),
                        Vol::Volume => Some((Fx::Volume, vol)),
                        _ => None,
                    };
                    if let Some(converted) = converted {
                        (fx, param) = converted;
                        (as_volume, retry) = (false, false);
                        continue;
                    }
                } else {
                    let converted = to_volume_command(fx, param, true);
                    if converted.0 != Vol::None {
                        (vol_cmd, vol) = converted;
                        (as_volume, retry) = (true, false);
                        continue;
                    }
                }
            }
            if forwards && row + 1 < self.rows {
                row += 1;
            } else if !forwards && row > 0 {
                row -= 1;
            } else {
                return false;
            }
            retry = true;
        }
    }
}

/// What a block's cells need to be read.
struct Translation<'a> {
    timing: &'a Timing,
    version: u8,
    /// Added to the file's note numbers.
    transpose: i32,
    /// Tracks in the block, at most the song's channels.
    tracks: usize,
    channels: usize,
    /// The block has a second parameter byte per command, which only MED
    /// Soundstudio writes; its volumes then run to 127.
    volume_7bit: bool,
    /// A further page of commands, without notes.
    extra_page: bool,
}

/// Translates one MED command into `cell`. Returns the effect that has to
/// go in the row below, if the parameter does not fit in one.
fn convert_effect(cell: &mut Entry, command: u8, param: u8, param2: u8, context: &Translation) -> (Fx, u8) {
    let low = param.min(0x0F);
    let timing = context.timing;
    let (fx, value) = match command {
        // No effect memory for these in MED.
        0x01 if param != 0 => (Fx::PortaUp, param),
        0x02 if param != 0 => (Fx::PortaDown, param),
        0x01 | 0x02 => return (Fx::None, 0),
        // Twice as deep as ProTracker's, which the player knows.
        0x04 => (Fx::Vibrato, param),
        0x05 if param != 0 => (Fx::TonePortaVol, param),
        0x05 => (Fx::TonePorta, 0),
        0x06 if param != 0 => (Fx::VibratoVol, param),
        0x06 => (Fx::Vibrato, 0),
        // Hold and decay.
        // (The 5-8 channel mode's player has no decay.)
        0x08 if timing.eight_channel => (Fx::Hold, param & 0x0F),
        0x08 => (Fx::Hold, param),
        // Ticks per line.
        0x09 if (1..=0x20).contains(&param) => (Fx::Speed, param),
        0x09 => return (Fx::None, 0),
        0x0C => {
            if !timing.volume_hex && param < 0x99 {
                // Decimal volumes. One past the loudest does nothing.
                match (param >> 4) * 10 + (param & 0x0F) {
                    volume @ 0..=64 => (Fx::Volume, volume),
                    _ => return (Fx::None, 0),
                }
            } else if timing.volume_hex && !context.volume_7bit {
                match param & 0x7F {
                    volume @ 0..=64 => (Fx::Volume, volume),
                    _ => return (Fx::None, 0),
                }
            } else if timing.volume_hex {
                (Fx::Volume, (param & 0x7F).div_ceil(2))
            } else {
                return (Fx::None, 0);
            }
        }
        0x0D if param != 0 => (Fx::VolumeSlide, param),
        0x0D => return (Fx::None, 0),
        0x0E => (Fx::SynthJump, param),
        0x0F => match param {
            0x00 => (Fx::PatternBreak, 0),
            // OctaMED plays these two as its default tempo.
            0x01 | 0x02 => (Fx::Tempo, 0x70),
            0x03..=0xF0 => {
                let tempo = tempo_to_bpm(param as u32, timing).round().clamp(0.0, 65535.0) as u32;
                if tempo <= 255 {
                    (Fx::Tempo, tempo as u8)
                } else {
                    (cell.fx, cell.param) = (Fx::Tempo, (tempo >> 8) as u8);
                    return (Fx::ExtraParam, tempo as u8);
                }
            }
            // Play the note twice, delayed, or three times.
            0xF1 => (Fx::Extended, 0x93),
            0xF2 => (Fx::Extended, 0xD3),
            0xF3 => (Fx::Extended, 0x92),
            // Play it a third, or two, of the way through the row.
            0xF4 | 0xF5 => (Fx::Triplet, param - 0xF3),
            // The Amiga's filter, off and on.
            0xF8 | 0xF9 => (Fx::Extended, 0xF9 - param),
            0xFD => (Fx::TonePortaDuration, 0),
            // The song stops: it goes on past its last block.
            0xFE => (Fx::PositionJump, 0xFF),
            0xFF => {
                if !cell.has_note() {
                    cell.note = NOTE_CUT;
                }
                return (Fx::None, 0);
            }
            _ => return (Fx::None, 0),
        },
        0x10 => (Fx::Midi, 0x80 | param),
        // Fine slides.
        0x11 => (Fx::Extended, 0x10 | low),
        0x12 => (Fx::Extended, 0x20 | low),
        // Up by so much, for three ticks.
        0x13 if param != 0 => (Fx::OldVibrato, param),
        // Vibrato as deep as ProTracker's.
        0x14 => (Fx::ShallowVibrato, param),
        0x15 => (Fx::Extended, 0x50 | (param & 0x0F)),
        0x16 => (Fx::Extended, 0x60 | low),
        0x18 => (Fx::Extended, 0xC0 | low),
        0x19 => (Fx::Offset, param),
        0x1A => (Fx::Extended, 0xA0 | low),
        0x1B => (Fx::Extended, 0xB0 | low),
        0x1C if (1..=128).contains(&param) => (Fx::Midi, param - 1),
        // Break to a line given in hexadecimal.
        0x1D => (Fx::PatternBreak, param),
        // Repeat the line.
        0x1E => (Fx::Extended, 0xE0 | low),
        // Delay and retrigger.
        0x1F if param & 0xF0 != 0 => (Fx::Extended, 0xD0 | (param >> 4)),
        0x1F if param & 0x0F != 0 => (Fx::Extended, 0x90 | param),
        // Play the sample backwards.
        0x20 if param == 0 && param2 == 0 && cell.has_note() => (Fx::ExtraFinePorta, 0x9F),
        0x21 if timing.software_mixing => (Fx::ShareUp, param),
        0x22 if timing.software_mixing => (Fx::ShareDown, param),
        0x2F if timing.software_mixing => (Fx::Mix, param),
        0x29 if param2 > 0 => (Fx::OffsetPercentage, (param as u32 * 0x100 / param2 as u32).min(255) as u8),
        0x2E if param <= 0x10 || param >= 0xF0 => {
            // -16..=16, left to right.
            (Fx::Panning, (((param ^ 0x80) as i32 - 0x70) * 8).clamp(0, 255) as u8)
        }
        // The rest of ProTracker's own.
        0x00 if param != 0 => (Fx::Arpeggio, param),
        0x03 => (Fx::TonePorta, param),
        // (The 5-8 channel mode's player works it out, and leaves it there.)
        0x07 if timing.eight_channel => return (Fx::None, 0),
        0x07 => (Fx::Tremolo, param),
        0x0A => (Fx::VolumeSlide, param),
        0x0B => (Fx::PositionJump, param),
        _ => return (Fx::None, 0),
    };
    (cell.fx, cell.param) = (fx, value);
    (Fx::None, 0)
}

/// Reads one page of a block's cells: the notes and first commands, or a
/// further page of commands. Returns whether a note needs the octave
/// wrapping that only instruments can do.
fn translate(file: &mut Cursor, second_params: &mut Cursor, block: &mut Block, context: &Translation) -> bool {
    let mut wraps = false;
    let channels = context.channels;
    for row in 0..block.rows {
        for channel in 0..context.tracks.min(channels) {
            let index = row * channels + channel;
            let Some(cell) = block.cells.get_mut(index) else { return wraps };
            let old = (cell.fx, cell.param);
            let mut note = 0i32;
            let (command, param, param2);
            if context.version < 1 {
                let [note_instr, instr_command, value] = file.array();
                if note_instr & 0x3F != 0 {
                    note = (note_instr & 0x3F) as i32 + context.transpose;
                }
                // The instrument number's two high bits ride on the note.
                cell.instrument = (instr_command >> 4) | ((note_instr & 0x80) >> 3) | ((note_instr & 0x40) >> 1);
                (command, param, param2) = (instr_command & 0x0F, value, 0);
            } else if context.extra_page {
                let [page_command, value] = file.array();
                (command, param, param2) = (page_command, value, second_params.u8());
            } else {
                let [note_value, instrument, block_command, value] = file.array();
                if note_value & 0x7F != 0 {
                    note = (note_value & 0x7F) as i32 + context.transpose;
                } else if note_value == 0x80 {
                    cell.note = NOTE_CUT;
                }
                if instrument & 0x3F != 0 {
                    cell.instrument = instrument & 0x3F;
                }
                (command, param, param2) = (block_command, value, second_params.u8());
            }
            if note >= MIDDLE_C + 24 {
                wraps = true;
            }
            // Notes above the range come down: by nine octaves in OctaMED,
            // by as many as it takes in MED Soundstudio.
            if note > NOTE_MIN as i32 + 131 && !context.volume_7bit {
                note -= 108;
            } else if note > WIDE_NOTE_MAX as i32 {
                note -= (note - (WIDE_NOTE_MAX as i32 - 11)) / 12 * 12;
            }
            if note >= NOTE_MIN as i32 {
                cell.note = note.min(u8::MAX as i32) as u8;
            }

            if command == 0 && param == 0 {
                continue;
            }
            let extra = convert_effect(cell, command, param, param2, context);
            // The cell had an effect already, from an earlier page or
            // from the row above.
            if old.0 != Fx::None && cell.fx != old.0 {
                let mut displaced = old.0;
                if let Some(merged) = combine((cell.fx, cell.param), old) {
                    (cell.fx, cell.param) = merged;
                    displaced = Fx::None;
                } else if cell.vol_cmd == Vol::None {
                    cell.fill_in((cell.fx, cell.param), old);
                }
                // A parameter extension that was overwritten leaves the
                // row above with the most a byte can say.
                let extension_lost = displaced == Fx::ExtraParam && block.cells.get(index).is_some_and(|cell| cell.fx != Fx::ExtraParam);
                if let Some(above) = index.checked_sub(channels).filter(|_| extension_lost).and_then(|above| block.cells.get_mut(above)) {
                    above.param = 255;
                }
            }
            if extra.0 != Fx::None {
                if row + 1 < block.rows {
                    if let Some(below) = block.cells.get_mut(index + channels) {
                        (below.fx, below.param) = extra;
                    }
                } else if let Some(cell) = block.cells.get_mut(index) {
                    cell.param = 255;
                }
            }
        }
    }
    wraps
}

/// An instrument while loading, in libopenmpt's terms.
struct Mapping {
    name: String,
    filename: &'static str,
    /// The one-based sample each note plays.
    keyboard: [u16; WIDE_NOTES],
    /// The note each of them plays it at.
    notes: [u8; WIDE_NOTES],
    /// Synthesised: silent here, unless it is one of MED's own.
    synth: bool,
    /// A synthetic or hybrid instrument's scripts, as the file has them.
    script: Option<Script>,
    /// Ticks the note is held for, then how fast it dies away.
    hold: u8,
    decay: u8,
    /// 0..=64.
    volume: u8,
    /// The lowest note the Amiga's players have for it: they raise any below
    /// by octaves.
    lowest: Option<i32>,
}

impl Mapping {
    fn new(sample: usize) -> Mapping {
        let mut notes = [0; WIDE_NOTES];
        for (index, note) in notes.iter_mut().enumerate() {
            *note = index as u8 + 1;
        }
        Mapping {
            name: String::new(),
            filename: "",
            keyboard: [sample.min(u16::MAX as usize) as u16; WIDE_NOTES],
            notes,
            synth: false,
            script: None,
            hold: 0,
            decay: 0,
            volume: 64,
            lowest: None,
        }
    }

    fn transpose(&mut self, amount: i32) {
        for note in &mut self.notes {
            *note = (*note as i32 + amount).clamp(NOTE_MIN as i32, WIDE_NOTE_MAX as i32) as u8;
        }
    }
}

/// The scripts of a synthetic or hybrid instrument, as the file has them.
struct Script {
    /// The level's table and the waveform's, and how many ticks each
    /// takes a step.
    volume: Vec<u8>,
    wave: Vec<u8>,
    volume_speed: u8,
    wave_speed: u8,
    /// Ticks a note holds before its level script goes on at `decay`.
    hold: u8,
    decay: u8,
    /// The one-based number of its first waveform.
    first: usize,
}

/// A sample while loading: its loop is settled only at the end.
#[derive(Default)]
struct Slot {
    sample: Sample,
    loop_start: u32,
    loop_end: u32,
    looped: bool,
    ping_pong: bool,
}

/// Samples in each kind of multi-octave instrument, by type number.
const SAMPLES_PER_TYPE: [usize; 7] = [1, 5, 3, 2, 4, 6, 7];
/// Which of an instrument's samples (0 is the highest octave's, which
/// comes first in the file) each octave from the fourth up plays, for
/// instruments of two to seven samples.
const OCTAVE_SAMPLE: [[u8; 8]; 6] = [
    [1, 1, 0, 0, 0, 0, 0, 0],
    [2, 2, 1, 1, 0, 0, 0, 0],
    [3, 3, 2, 2, 1, 0, 0, 0],
    [4, 3, 2, 1, 1, 0, 0, 0],
    [5, 4, 3, 2, 1, 0, 0, 0],
    [6, 5, 4, 3, 2, 1, 0, 0],
];
/// And how far each of those octaves is transposed to do so.
const OCTAVE_TRANSPOSE: [[i8; 8]; 6] = [
    [0, 0, -12, -12, -24, -36, -48, -60],
    [0, 0, -12, -12, -24, -36, -48, -60],
    [0, 0, -12, -12, -24, -36, -48, -60],
    [12, 0, -12, -24, -24, -36, -48, -60],
    [12, 0, -12, -24, -36, -48, -48, -60],
    [12, 0, -12, -24, -36, -48, -60, -72],
];

/// The instruments and their samples, which every song of the file shares.
struct Instruments {
    mappings: Vec<Mapping>,
    slots: Vec<Slot>,
    /// Something only instruments can express is in use.
    needed: bool,
}

impl Instruments {
    /// Whether an instrument's transpose takes a note below the lowest.
    fn too_low(&self, instrument: usize, note: i32) -> bool {
        let Some(at) = instrument.checked_sub(1) else { return false };
        let Some(mapping) = self.mappings.get(at) else { return false };
        let Some(slot) = self.slots.get((mapping.keyboard[0] as usize).wrapping_sub(1)) else { return false };
        mapping.lowest.is_some_and(|lowest| note >= lowest && note + (slot.sample.relative_note as i32) < lowest)
    }
}

fn read_instruments(
    file: &mut Cursor,
    header: &Header,
    song: &SongHeader,
    expansion: &Expansion,
    mut sample_headers: Cursor,
    version: u8,
    hardware_mixing: bool,
) -> Result<Instruments> {
    let count = song.samples as usize;
    let mut offsets = vec![0u32; count];
    if header.sample_table != 0 {
        file.seek(header.sample_table as u64);
        if file.can_read(count * 4) {
            for offset in &mut offsets {
                *offset = file.u32();
            }
        }
    } else if count > 0 {
        return Err(LoadError::Invalid("instruments without an instrument table"));
    }

    let mut extensions = Cursor::new(&[]);
    if expansion.instr_ext != 0 && file.seek(expansion.instr_ext as u64) {
        let entries = (expansion.instr_ext_entries as usize).min(count);
        extensions = file.chunk(expansion.instr_ext_size as usize * entries);
    }
    let mut infos = Cursor::new(&[]);
    if expansion.instr_info != 0 && file.seek(expansion.instr_info as u64) {
        let entries = (expansion.instr_info_entries as usize).min(count);
        infos = file.chunk(expansion.instr_info_size as usize * entries);
    }
    let extension_size = expansion.instr_ext_size as usize;

    let mut result = Instruments { mappings: Vec::new(), slots: Vec::new(), needed: false };
    result.slots.resize_with(count, Slot::default);
    let mut padding_left = MAX_PADDING;
    // The one-based number of the next instrument's first sample.
    let mut first = 1usize;
    for offset in offsets {
        let mut mapping = Mapping::new(first);

        // The extension entry, as much of it as the file has.
        let mut extension = [0u8; 22];
        let mut stored = extensions.chunk(extension_size);
        for (to, from) in extension.iter_mut().zip(stored.bytes(22)) {
            *to = *from;
        }
        let (hold, decay, finetune) = (extension[0], extension[1], extension[3]);
        let (default_pitch, instr_flags) = (extension[4], extension[5]);

        let mut kind = 0i16;
        // The instrument's data: as long as its header says, and what
        // the file has of it.
        let mut length = 0u32;
        let mut data = Cursor::new(&[]);
        if offset != 0 && file.seek(offset as u64) {
            let raw: [u8; 6] = file.array();
            length = be32(&raw, 0);
            kind = be16(&raw, 4) as i16;
            if kind > 0 && kind & TYPE_STEREO != 0 {
                length = length.wrapping_mul(2);
            }
            data = file.chunk(length as usize);
        }
        let synth = kind < 0;
        let masked = (kind & 0x0F) as usize;
        mapping.synth = synth;

        // Synthetic instruments have a sample per waveform.
        let mut waveforms = 0usize;
        if kind == TYPE_SYNTHETIC || kind == TYPE_HYBRID {
            result.needed = true;
            let raw: [u8; SYNTH_SIZE] = data.array();
            let (volume_table, wave_table, count) = (be16(&raw, 8), be16(&raw, 10), be16(&raw, 14));
            if volume_table > 128 || wave_table > 128 || (count > 64 && count != 0xFFFF) {
                return Err(LoadError::Invalid("a synthetic instrument's tables are too long"));
            }
            mapping.filename = if kind == TYPE_SYNTHETIC { "Synth" } else { "Hybrid" };
            if kind == TYPE_SYNTHETIC && version <= 2 {
                mapping.transpose(-24);
            }
            if count <= 64 {
                waveforms = count as usize;
            }
            mapping.script = Some(Script {
                volume: raw[16..16 + volume_table as usize].to_vec(),
                wave: raw[144..144 + wave_table as usize].to_vec(),
                volume_speed: raw[12],
                wave_speed: raw[13],
                hold,
                decay,
                first,
            });
        } else if synth {
            mapping.keyboard = [0; WIDE_NOTES];
        }

        let raw: [u8; SAMPLE_HEADER_SIZE] = sample_headers.array();
        let (loop_start, loop_length) = (be16(&raw, 0) as u32, be16(&raw, 2) as u32);
        let (midi_channel, volume) = (raw[4], raw[6]);
        let mut transpose = raw[7] as i8;

        let mut samples = waveforms.max(1);
        if !synth && masked < SAMPLES_PER_TYPE.len() {
            samples = SAMPLES_PER_TYPE[masked];
        }
        if samples > 1 {
            if result.slots.len() >= MAX_SAMPLES - (samples - 1) {
                result.mappings.push(mapping);
                continue;
            }
            let total = result.slots.len() + samples - 1;
            result.slots.resize_with(total, Slot::default);
            result.needed = true;
            if !synth {
                // One sample per octave or two, the highest first.
                let (which, shift) = (&OCTAVE_SAMPLE[samples - 2], &OCTAVE_TRANSPOSE[samples - 2]);
                for index in 0..WIDE_NOTES {
                    let mut note = index as i32 + transpose as i32;
                    if hardware_mixing && index as i32 >= LOWEST_NOTE - 1 {
                        note = raised(note, LOWEST_NOTE - 1);
                    } else if note < 0 {
                        note = -note % 12;
                    }
                    let octave = (note / 12 - 4).clamp(0, 7) as usize;
                    mapping.keyboard[index] = (first + which[octave] as usize).min(u16::MAX as usize) as u16;
                    mapping.notes[index] = (NOTE_MIN as i32 + note + shift[octave] as i32) as u8;
                }
                transpose = 0;
            }
        } else if masked == TYPE_EXT_SAMPLE {
            // Two extra octaves at the bottom.
            result.needed = true;
            mapping.transpose(-24);
        }

        let midi = (1..=16).contains(&midi_channel);
        if midi {
            result.needed = true;
        } else {
            // Notes above what the hardware (or the mixer) can play come
            // down by octaves until they fit.
            let limit = MIDDLE_C + if hardware_mixing { 24 } else { 36 };
            if hardware_mixing && !synth && samples == 1 {
                mapping.lowest = Some(if masked == TYPE_EXT_SAMPLE { LOWEST_NOTE - 24 } else { LOWEST_NOTE });
            }
            for note in &mut mapping.notes {
                let real = *note as i32 + transpose as i32;
                if real >= limit {
                    *note = note.wrapping_sub(((real - limit + 12) / 12 * 12) as u8);
                }
            }
        }

        let range = first - 1..(first - 1 + samples).min(result.slots.len());
        for slot in result.slots.get_mut(range.clone()).unwrap_or_default() {
            *slot = Slot::default();
            slot.sample.volume = volume.min(64);
            slot.sample.global_volume = 64;
            slot.sample.relative_note = transpose;
        }

        let has_loop = loop_length > 1;
        let mut start = loop_start * 2;
        let mut end = start + loop_length * 2;
        if synth {
            // The waveforms: 8-bit loops of a length in words, but for a
            // hybrid's first, which is a sample with a header of its own
            // and the instrument's loop. Their offsets follow the
            // instrument, all of them or none.
            let mut table = *file;
            if !table.can_read(waveforms * 4) {
                table = Cursor::new(&[]);
            }
            for index in 0..waveforms {
                let at = table.u32();
                if at as usize <= 6 + SYNTH_SIZE || !file.seek(offset.wrapping_add(at) as u64) {
                    continue;
                }
                let Some(slot) = result.slots.get_mut(first - 1 + index) else { continue };
                let wave = kind == TYPE_SYNTHETIC || index > 0;
                slot.sample.name = if wave { "Synth" } else { "Hybrid" }.to_string();
                let frames = if wave {
                    let frames = file.u16() as u32 * 2;
                    (slot.loop_start, slot.loop_end, slot.looped) = (0, frames, true);
                    frames
                } else {
                    let raw: [u8; 6] = file.array();
                    if be16(&raw, 4) != 0 {
                        continue;
                    }
                    if has_loop {
                        (slot.loop_start, slot.loop_end, slot.looped) = (start, end, true);
                    }
                    be32(&raw, 0)
                };
                // (What the file lacks is left out.)
                let bytes = file.bytes(frames as usize);
                slot.sample.data = Pcm::default().decode(bytes, bytes.len()).0;
            }
        } else {
            let pcm = Pcm {
                bits16: kind & TYPE_16_BIT != 0,
                big_endian: true,
                delta: kind & TYPE_DELTA != 0,
                // The left channel's block, then the right's.
                stereo: (kind & TYPE_STEREO != 0).then_some(false),
                ..Pcm::default()
            };
            let mut frames = length as usize / pcm.byte_len(1);
            if samples > 1 {
                frames /= (1 << samples) - 1;
            }
            for slot in result.slots.get_mut(range.clone()).unwrap_or_default() {
                // Each octave is twice as long as the one before. What
                // the file lacks is silence, within reason.
                let bytes = data.bytes(pcm.byte_len(frames));
                let present = bytes.len() / pcm.byte_len(1);
                let kept = frames.min(present.saturating_add(padding_left));
                padding_left -= kept.saturating_sub(present);
                (slot.sample.data, slot.sample.right) = pcm.decode(bytes, kept);
                if has_loop {
                    (slot.loop_start, slot.loop_end, slot.looped) = (start, end, true);
                }
                frames = frames.saturating_mul(2);
                start = start.wrapping_mul(2);
                end = end.wrapping_mul(2);
            }
        }

        // The extension: finetune, longer loops, hold and decay.
        if extensions.is_valid() {
            if hold != 0 && !synth {
                (mapping.hold, mapping.decay) = (hold, decay);
                result.needed = true;
            }
            if extension_size > 4 && default_pitch != 0 {
                // The note that key "F" plays.
                mapping.notes[24] = default_pitch.wrapping_add(NOTE_MIN + 23);
                result.needed = true;
            }
            if extension_size > 18 {
                mapping.volume = extension[18].div_ceil(2).min(64);
            }
            let mut start = be32(&extension, 10);
            let mut end = start.wrapping_add(be32(&extension, 14));
            for slot in result.slots.get_mut(range.clone()).unwrap_or_default() {
                // A nibble, as in ProTracker.
                slot.sample.finetune = ((finetune & 0x0F) ^ 8) as i8 - 8;
                if !synth && extension_size > 14 {
                    (slot.loop_start, slot.loop_end) = (start, end);
                    start = start.wrapping_mul(2);
                    end = end.wrapping_mul(2);
                }
                if extension_size > 5 {
                    if !synth {
                        slot.looped = instr_flags & INSTR_LOOP != 0;
                        slot.ping_pong = instr_flags & INSTR_PING_PONG != 0;
                    }
                    if instr_flags & INSTR_DISABLED != 0 {
                        slot.sample.global_volume = 0;
                    }
                }
            }
        }

        // The names.
        if infos.is_valid() {
            let size = expansion.instr_info_size as usize;
            let mut entry = infos.chunk(size);
            mapping.name = amiga_text(entry.bytes(40));
            for slot in result.slots.get_mut(range).unwrap_or_default() {
                slot.sample.name = mapping.name.clone();
            }
        }

        first += samples;
        result.mappings.push(mapping);
    }
    Ok(result)
}

/// A song's settings, as far as they end up in the module.
struct Settings {
    channels: Vec<ChannelSetting>,
    speed: u32,
    tempo: f64,
    clock: Option<MedClock>,
    rows_per_beat: Option<u8>,
    global_volume: u8,
    mix_volume: u32,
    fast_slides: bool,
    title: Option<String>,
    message: Option<String>,
}

/// Everything read from the songs of a file.
struct Songs {
    /// Blocks of all songs, one after another. `None` is a block the file
    /// does not really have.
    blocks: Vec<Option<Block>>,
    /// Cells in all of them.
    cells: usize,
    /// No block before this one is `None`.
    first_free: usize,
    /// Each song's order list.
    orders: Vec<Vec<u16>>,
    /// How many orders, of any song, play each block.
    uses: Vec<u32>,
    settings: Vec<Settings>,
    wraps: bool,
    warnings: Vec<String>,
}

impl Songs {
    fn is_block(&self, index: u16) -> bool {
        self.blocks.get(index as usize).is_some_and(|block| block.is_some())
    }

    fn count_use(&mut self, block: u16, change: i32) {
        if let Some(uses) = self.uses.get_mut(block as usize) {
            *uses = uses.saturating_add_signed(change);
        }
    }

    /// Points an order of the last song at another block.
    fn set_order(&mut self, order: usize, block: u16) {
        let Some(entry) = self.orders.last_mut().and_then(|orders| orders.get_mut(order)) else { return };
        let old = std::mem::replace(entry, block);
        self.count_use(old, -1);
        self.count_use(block, 1);
    }

    /// Puts a block in the first free place, or after the last.
    fn insert(&mut self, block: Block) -> Option<u16> {
        if self.cells + block.cells.len() > MAX_CELLS {
            return None;
        }
        while self.blocks.get(self.first_free).is_some_and(|block| block.is_some()) {
            self.first_free += 1;
        }
        let index = self.first_free.min(self.blocks.len());
        if index >= ORDER_SKIP as usize {
            return None;
        }
        self.cells += block.cells.len();
        if index == self.blocks.len() {
            self.blocks.push(Some(block));
        } else {
            self.blocks[index] = Some(block);
        }
        Some(index as u16)
    }

    /// Gives an order of the last song a block no other order plays, by
    /// copying its block if need be, so the block can be changed for that
    /// one place.
    fn make_unique(&mut self, order: usize) -> Option<u16> {
        let block = *self.orders.last()?.get(order)?;
        if !self.is_block(block) {
            return Some(block);
        }
        if self.uses.get(block as usize).is_some_and(|uses| *uses > 1) {
            let copy = self.blocks.get(block as usize).cloned().flatten()?;
            if let Some(copied) = self.insert(copy) {
                self.set_order(order, copied);
                return Some(copied);
            }
        }
        Some(block)
    }
}

/// The play sequences of an MMD2 or MMD3 song: one per section, joined by
/// "skip" markers. Returns the orders that jump, and where to, and the order
/// each section starts at. (Places within a section are counted from there.)
fn read_sections(file: &mut Cursor, song: &SongHeader, base: u16, orders: &mut Vec<u16>) -> (BTreeMap<usize, usize>, Vec<usize>) {
    let mut jumps = BTreeMap::new();
    let mut starts = Vec::new();
    let sequences = be32(&song.body, 0);
    let sequence_count = be16(&song.body, 14);
    let mut sections = *file;
    // Sections may share sequences, so the file's size does not bound the
    // work: this does.
    let mut work = 0usize;
    for _ in 0..song.length {
        if orders.len() >= MAX_ORDERS || work > MAX_SEQUENCE_WORK {
            break;
        }
        let section = sections.u16();
        if section > sequence_count {
            continue;
        }
        file.seek(sequences.wrapping_add(section as u32 * 4) as u64);
        let at = file.u32();
        if !file.seek(at as u64) || !file.can_read(42) {
            continue;
        }
        // A name, then the commands' offset and the length.
        let raw: [u8; 42] = file.array();
        let (commands, length) = (be32(&raw, 32), be16(&raw, 40) as usize);
        if !orders.is_empty() {
            orders.push(ORDER_SKIP);
        }
        let start = orders.len();
        starts.push(start);
        let entries = if file.can_read(length) { length } else { length.min(file.left()) };
        work += entries + 1;
        for _ in 0..entries {
            let block = file.u16();
            if block < 0x8000 && orders.len() < MAX_ORDERS {
                orders.push(base.wrapping_add(block));
            }
        }
        // Commands attached to places in the sequence: stop, or jump.
        if commands > 0 && file.seek(commands as u64) {
            while file.can_read(4) && work <= MAX_SEQUENCE_WORK {
                work += 1;
                let [high, low, command, extra_size] = file.array();
                let offset = u16::from_be_bytes([high, low]) as usize;
                let mut extra = file.chunk(extra_size as usize);
                let order = start + offset;
                if offset == 0xFFFF || order >= orders.len() {
                    break;
                }
                match command {
                    1 => orders[order] = ORDER_END,
                    2 => {
                        jumps.insert(order, start + extra.u16() as usize);
                        orders[order] = ORDER_SKIP;
                    }
                    _ => {}
                }
            }
        }
    }
    (jumps, starts)
}

/// Reads every song's order list, settings and blocks.
fn read_songs(file: &mut Cursor, version: u8, channels: usize, song_count: usize, hardware_mixing: bool) -> Result<Songs> {
    let mut songs = Songs {
        blocks: Vec::new(),
        cells: 0,
        first_free: 0,
        orders: Vec::new(),
        uses: vec![0; 1 << 16],
        settings: Vec::new(),
        wraps: false,
        warnings: Vec::new(),
    };
    let mut page_cells = 0usize;
    let mut base = 0usize;
    file.seek(0);
    for _ in 0..song_count {
        let (header, expansion, song) = read_song(file);
        let mut orders = Vec::new();
        let (mut jumps, mut sections) = (BTreeMap::new(), Vec::new());
        // Left, right, right, left, as on the Amiga.
        let mut settings: Vec<ChannelSetting> = (0..channels)
            .map(|channel| ChannelSetting { pan: if matches!(channel % 4, 1 | 2) { 192 } else { 64 }, ..Default::default() })
            .collect();
        let mut mix_volume = 32u32;
        // Block numbers are relative to the song's first.
        let first_block = base.min(u16::MAX as usize) as u16;
        let mut sections_missing = false;
        if version < 2 {
            if song.length > 256 {
                return Err(LoadError::Invalid("the play sequence is too long"));
            }
            orders.extend(song.body.iter().take(song.length as usize).map(|entry| first_block.wrapping_add(*entry as u16)));
            for (setting, volume) in settings.iter_mut().zip(song.track_volumes) {
                setting.volume = volume.min(64);
            }
        } else {
            let tracks = be16(&song.body, 12);
            if !(1..=64).contains(&tracks) || channels > 64 {
                return Err(LoadError::Invalid("too many tracks"));
            }
            let free_pan = !hardware_mixing && be32(&song.body, 20) & FLAG3_FREE_PAN != 0;
            let adjust = be16(&song.body, 24) as u32;
            if adjust != 0 {
                // A percentage, rounded.
                mix_volume = (mix_volume * adjust.min(800) + 50) / 100;
            }
            if free_pan {
                mix_volume /= 2;
            }
            if file.seek(be32(&song.body, 8) as u64) {
                for setting in &mut settings {
                    setting.volume = file.u8().min(64);
                }
            }
            let pans = be32(&song.body, 16);
            if (free_pan || version > 2) && pans != 0 && file.seek(pans as u64) {
                for setting in &mut settings {
                    // -16..=16, left to right.
                    let pan = (file.u8() as i8).clamp(-16, 16) as i32 + 16;
                    setting.pan = (pan * 8).min(255) as u8;
                }
            }
            if !hardware_mixing && (pans == 0 || be32(&song.body, 20) & FLAG3_STEREO == 0) {
                // Mixed in mono, or with nowhere said for the tracks to be.
                settings.iter_mut().for_each(|setting| setting.pan = 128);
            }
            sections_missing = !file.seek(be32(&song.body, 4) as u64) || !file.can_read(song.length as usize * 2);
            if !sections_missing {
                (jumps, sections) = read_sections(file, &song, first_block, &mut orders);
            }
        }
        for order in &orders {
            songs.count_use(*order, 1);
        }
        songs.orders.push(orders);
        if sections_missing {
            // Without its section table a song has no orders, and
            // libopenmpt reads nothing more of the file: not the song's
            // tempo, nor its blocks.
            songs.settings.push(Settings {
                channels: settings,
                speed: 6,
                tempo: 125.0,
                clock: None,
                rows_per_beat: None,
                global_volume: 128,
                mix_volume: 48,
                fast_slides: false,
                title: None,
                message: None,
            });
            break;
        }

        let timing = Timing {
            eight_channel: song.flags & FLAG_8_CHANNEL != 0,
            software_mixing: song.flags2 & FLAG2_MIX != 0,
            bpm_mode: song.flags2 & FLAG2_BPM != 0,
            rows_per_beat: 1 + (song.flags2 & FLAG2_BEAT_MASK),
            volume_hex: song.flags & FLAG_VOLUME_HEX != 0,
        };
        let mut title = None;
        if expansion.song_name != 0 && file.seek(expansion.song_name as u64) {
            title = Some(amiga_text(file.bytes(expansion.song_name_length as usize)));
        }
        let mut message = None;
        if expansion.annotation_length > 1 && file.seek(expansion.annotation as u64) {
            message = Some(amiga_message(file.bytes(expansion.annotation_length as usize - 1)));
        }
        if expansion.info != 0 && file.seek(expansion.info as u64) && file.can_read(12) {
            // A text file kept with the song.
            file.skip(6);
            if file.u16() == 1 {
                let length = file.u32() as usize;
                if length != 0 && file.can_read(length) {
                    let text = amiga_message(file.bytes(length));
                    message = Some(match message.filter(|message| !message.is_empty()) {
                        Some(annotation) => format!("{annotation}\n\n{text}"),
                        None => text,
                    });
                }
            }
        }
        // The 5-8 channel mode's player knows neither the tracks' volumes nor
        // the song's: two tracks have one of Paula's between them.
        let master = if timing.eight_channel { 64 } else { song.master_volume };
        if timing.eight_channel {
            settings.iter_mut().for_each(|setting| setting.volume = 64);
        }
        songs.settings.push(Settings {
            channels: settings,
            speed: song.tempo2.clamp(1, 32) as u32,
            tempo: tempo_to_bpm(song.tempo as u32, &timing),
            rows_per_beat: timing.bpm_mode.then_some(timing.rows_per_beat),
            clock: timing.clock(),
            global_volume: if master != 0 { master.min(64) * 2 } else { 128 },
            mix_volume,
            fast_slides: song.flags & FLAG_ST_SLIDE == 0,
            title,
            message,
        });

        // The blocks.
        let mut block_count = (song.blocks as usize).min((ORDER_END as usize).saturating_sub(base));
        songs.blocks.resize(base + block_count, None);
        for index in 0..block_count {
            if !file.seek(header.block_table.wrapping_add(index as u32 * 4) as u64) {
                continue;
            }
            let at = file.u32();
            if !file.seek(at as u64) {
                continue;
            }
            let mut transpose = NOTE_MIN as i32 + 47 + song.transpose as i32;
            let (tracks, rows);
            let mut pages = Cursor::new(&[]);
            let mut page_count = 0usize;
            let mut second_params = Cursor::new(&[]);
            let mut volume_7bit = false;
            if version < 1 {
                let [track_count, last_row] = file.array();
                (tracks, rows) = (track_count as usize, last_row as usize + 1);
            } else {
                if version > 2 {
                    transpose -= 24;
                }
                let raw: [u8; 8] = file.array();
                (tracks, rows) = (be16(&raw, 0) as usize, be16(&raw, 2) as usize + 1);
                let info = be32(&raw, 4);
                if info != 0 {
                    // Optional extras: more pages of commands, and a
                    // second parameter for every command.
                    let back = file.pos();
                    file.seek(info as u64);
                    let raw: [u8; 36] = file.array();
                    let (page_table, second_table) = (be32(&raw, 12), be32(&raw, 16));
                    if page_table != 0 && file.seek(page_table as u64) && file.can_read(8) {
                        page_count = file.u16() as usize;
                        file.skip(2);
                        pages = file.chunk(4 * page_count);
                    }
                    if second_table != 0 && file.seek(second_table as u64) {
                        let at = file.u32();
                        if file.seek(at as u64) {
                            volume_7bit = true;
                            let size = (tracks as u32).wrapping_mul(rows as u32).wrapping_mul(1 + page_count as u32);
                            second_params = file.chunk(size as usize);
                        }
                    }
                    file.seek(back as u64);
                }
            }
            if rows > MAX_ROWS {
                continue;
            }
            if songs.cells + rows * channels > MAX_CELLS {
                if !songs.warnings.iter().any(|warning| warning.starts_with("Too much")) {
                    songs.warnings.push("Too much pattern data: some patterns were left out".to_string());
                }
                continue;
            }
            songs.cells += rows * channels;
            let mut block = Block { rows, cells: vec![Entry::default(); rows * channels] };
            let mut context = Translation {
                timing: &timing,
                version,
                transpose,
                tracks: tracks.min(channels),
                channels,
                volume_7bit,
                extra_page: false,
            };
            songs.wraps |= translate(file, &mut second_params, &mut block, &context);
            context.extra_page = true;
            for _ in 0..page_count {
                let at = pages.u32();
                if at == 0 || !file.seek(at as u64) {
                    continue;
                }
                page_cells += rows * context.tracks;
                if page_cells > MAX_PAGE_CELLS {
                    break;
                }
                translate(file, &mut second_params, &mut block, &context);
            }
            songs.blocks[base + index] = Some(block);
        }

        // Blocks that jump mean a place in their own section: past the first,
        // each section has copies of them that count from the start.
        sections.push(usize::MAX);
        for pair in sections.windows(2).filter(|pair| pair[0] > 0) {
            let orders = songs.orders.last().map_or(Vec::new(), |orders| orders[pair[0]..pair[1].min(orders.len())].to_vec());
            let mut moved: BTreeMap<u16, u16> = BTreeMap::new();
            for (order, block) in (pair[0]..).zip(orders) {
                if let Some(copy) = moved.get(&block) {
                    songs.set_order(order, *copy);
                    continue;
                }
                let Some(mut copy) = songs.blocks.get(block as usize).cloned().flatten() else { continue };
                if !copy.move_jumps(pair[0]) {
                    continue;
                }
                if let Some(copied) = songs.insert(copy) {
                    songs.set_order(order, copied);
                    moved.insert(block, copied);
                    block_count = block_count.max((copied as usize + 1).saturating_sub(base));
                }
            }
        }

        // An order that jumps: the jump goes at the end of the block
        // before it, in a copy if the block plays elsewhere too, or else
        // in a one-row block of its own.
        for (from, to) in jumps {
            let previous = if from > 0 { songs.orders.last().and_then(|orders| orders.get(from - 1)).copied() } else { None };
            let block = match previous {
                Some(previous) if songs.is_block(previous) => songs.make_unique(from - 1),
                _ => {
                    if to == from + 1 {
                        continue;
                    }
                    let inserted = songs.insert(Block { rows: 1, cells: vec![Entry::default(); channels] });
                    if let Some(block) = inserted {
                        songs.set_order(from, block);
                    }
                    inserted
                }
            };
            let Some(index) = block else { continue };
            if let Some(Some(block)) = songs.blocks.get_mut(index as usize) {
                let row = block.rows.saturating_sub(1);
                let writer = Writer { fx: Fx::PositionJump, param: to.min(255) as u8, row, channel: None, forwards: false };
                block.write_effect(channels, writer);
            }
            block_count = block_count.max((index as usize + 1).saturating_sub(base));
        }

        // Songs differ in their channel settings, so each sets them in
        // its first block.
        if song_count > 1 {
            let first = songs.orders.last().and_then(|orders| orders.iter().position(|entry| songs.is_block(*entry)));
            if let Some(index) = first.and_then(|first| songs.make_unique(first)) {
                let settings = songs.settings.last().map(|settings| settings.channels.clone()).unwrap_or_default();
                if let Some(Some(block)) = songs.blocks.get_mut(index as usize) {
                    for (channel, setting) in settings.iter().enumerate() {
                        let channel = Some(channel);
                        let volume = Writer { fx: Fx::ChannelVolume, param: setting.volume, row: 0, channel, forwards: true };
                        block.write_effect(channels, volume);
                        let pan = Writer { fx: Fx::Panning, param: setting.pan, row: 0, channel, forwards: true };
                        block.write_effect(channels, pan);
                    }
                }
                block_count = block_count.max((index as usize + 1).saturating_sub(base));
            }
        }

        base += block_count;
        if expansion.next_song == 0 || !file.seek(expansion.next_song as u64) {
            break;
        }
    }
    Ok(songs)
}

/// One of a synthetic instrument's tables as a track of steps, with a
/// [`Step::Mark`] before each command for jumps to land on. Jumps within
/// the track are left as byte offsets, and so is a
/// jump into the other track, for [`synth`] to settle.
fn script_track(table: &[u8], speed: u8, volume: bool, first: usize, samples: usize) -> Vec<Step> {
    let mut steps = vec![Step::Pace(speed)];
    // A waveform, by its number in the instrument; past the last sample of
    // the file, there is none.
    let sample = |number: u8| {
        let sample = first + number as usize;
        (sample <= samples).then(|| u16::try_from(sample).unwrap_or(u16::MAX))
    };
    let mut table = Cursor::new(table);
    while table.can_read(1) {
        steps.push(Step::Mark(table.pos() as u16));
        let command = table.u8();
        match command {
            // End, halt.
            0xFF | 0xFB => steps.push(Step::End),
            0xFE => steps.push(Step::Jump(table.u8() as u16)),
            // The end of an arpeggio, out of place.
            0xFD => {}
            // An arpeggio: its notes, up to a byte that is not one.
            0xFC => {
                let mut notes = Vec::new();
                while table.can_read(1) {
                    match table.u8() {
                        note @ 0..0x80 => notes.push(Step::ArpeggioNote(note)),
                        _ => break,
                    }
                }
                if !notes.is_empty() {
                    steps.push(Step::Arpeggio(notes.len() as u8));
                    steps.extend(notes);
                }
            }
            // A jump in the other track.
            0xFA => steps.push(Step::Restart { track: volume as u8, step: table.u8() as u16 }),
            // The vibrato's waveform (255 is the sine). The level's
            // script has no such command, nor a parameter for it.
            0xF7 if !volume => {
                let wave = table.u8();
                steps.push(Step::VibratoWave(if wave == 0xFF { 0 } else { sample(wave).unwrap_or(u16::MAX) }));
            }
            0xF6 if !volume => steps.push(Step::ResetPitch),
            0xF7 | 0xF6 => {}
            0xF5 | 0xF4 if volume => {
                let looped = command == 0xF5;
                let number = first + (table.u8() & 0x3F) as usize;
                steps.push(Step::VolumeEnvelope { sample: u16::try_from(number).unwrap_or(u16::MAX), looped });
            }
            0xF5 => steps.push(Step::VibratoSpeed(table.u8())),
            0xF4 => steps.push(Step::VibratoDepth(table.u8())),
            0xF3 | 0xF2 => {
                let step = if command == 0xF3 { table.u8() as i16 } else { -(table.u8() as i16) };
                steps.push(if volume { Step::VolumeStep(step) } else { Step::PitchStep(step) });
            }
            0xF1 => steps.push(Step::Wait(table.u8().max(1) as u16 - 1)),
            0xF0 => steps.push(Step::Repace(table.u8())),
            level @ 0..=64 if volume => steps.push(Step::Volume(level)),
            _ if volume => {}
            // A waveform, which ends the turn even if there is none.
            wave => {
                if let Some(sample) = sample(wave) {
                    steps.push(Step::Wave { sample, when: Change::Now });
                }
                steps.push(Step::Wait(0));
            }
        }
    }
    steps
}

/// A synthetic or hybrid instrument's scripts: the level's, then the
/// waveform's. `samples` is how many samples the file has; no period is
/// ever shorter than `shortest`.
fn synth(script: &Script, samples: usize, rest: u16, shortest: u16) -> Synth {
    let mut tracks = vec![
        script_track(&script.volume, script.volume_speed, true, script.first, samples),
        script_track(&script.wave, script.wave_speed, false, script.first, samples),
    ];
    // Byte offsets become steps: the first command at the offset or after
    // it. (A jump past the last goes nowhere: the track ends. One into
    // the other track that finds nothing does nothing.)
    let marks: Vec<Vec<(u16, u16)>> = tracks
        .iter()
        .map(|steps| {
            let marks = steps.iter().enumerate().filter_map(|(index, step)| match step {
                Step::Mark(at) => Some((*at, index as u16)),
                _ => None,
            });
            marks.collect()
        })
        .collect();
    let find = |track: usize, at: u16| marks[track].iter().find(|(mark, _)| *mark >= at).map(|(_, index)| *index);
    for (index, steps) in tracks.iter_mut().enumerate() {
        for step in steps.iter_mut() {
            match step {
                Step::Jump(at) => *at = find(index, *at).unwrap_or(u16::MAX),
                Step::Restart { track, step: at } => match find(*track as usize, *at) {
                    Some(target) => *at = target,
                    None => *step = Step::ArpeggioNote(0),
                },
                _ => {}
            }
        }
    }
    Synth { tracks, periods: Vec::new(), period_range: (shortest, u16::MAX), rest, ..Synth::default() }
}

/// `round(8363 * 2^(semitones / 12 + finetune / 96))`: the rate a sample
/// plays at for C-5, for display; the player works from periods.
fn c5_speed(transpose: i8, finetune: i8) -> u32 {
    (8363.0 * 2f64.powf(transpose as f64 / 12.0 + finetune as f64 / 96.0)).round().clamp(1.0, u32::MAX as f64) as u32
}

/// The cell's effect in ProTracker's numbering, with the letters past `F`
/// (which only FastTracker's rules name) kept where libopenmpt shows them.
fn effect(entry: &Entry, below: Option<&Entry>, extended: bool) -> (u8, u8) {
    let param = entry.param;
    match entry.fx {
        Fx::None => (0, 0),
        Fx::Arpeggio => (0, param),
        Fx::PortaUp => (1, param),
        Fx::PortaDown => (2, param),
        Fx::TonePorta => (3, param),
        Fx::Vibrato => (4, param),
        Fx::ShallowVibrato => (EFFECT_MED_SHALLOW_VIBRATO, param),
        Fx::TonePortaVol => (5, param),
        Fx::VibratoVol => (6, param),
        Fx::Tremolo => (7, param),
        Fx::Panning => (8, param),
        Fx::Offset => (9, param),
        Fx::VolumeSlide => (10, param),
        Fx::PositionJump => (11, param),
        Fx::Volume => (12, param),
        Fx::PatternBreak => {
            // In decimal, as far as two digits go.
            let tens = (param / 10).min(15);
            (13, tens << 4 | (param - tens * 10).min(15))
        }
        Fx::Extended => (14, param),
        // `F20` would be a tempo.
        Fx::Speed => (15, param.clamp(1, 31)),
        Fx::Tempo => match below {
            // More than a byte holds: the rest is in the row below.
            Some(below) if below.fx == Fx::ExtraParam => (EFFECT_TEMPO, param),
            // Below 32, `F` would read it as a speed.
            _ if param < 0x20 => (EFFECT_TEMPO, param),
            _ => (15, param),
        },
        // "Set pitch": the note changes without starting over.
        Fx::TonePortaDuration => (EFFECT_RETUNE, 0),
        // Backwards.
        Fx::ExtraFinePorta if param == 0x9F => (crate::module::EFFECT_PLAY_BACKWARDS, 1),
        Fx::ExtraFinePorta if extended => (33, param),
        Fx::Midi if extended => (35, param),
        Fx::ExtraParam => (EFFECT_PARAMETER_LOW, param),
        Fx::SynthJump => (EFFECT_SYNTH_JUMP, param),
        Fx::Triplet => (crate::module::EFFECT_MED_TRIPLET, param),
        Fx::OldVibrato => (crate::module::EFFECT_MED_VIBRATO, param),
        Fx::ShareUp => (crate::module::EFFECT_MED_SHARE_UP, param),
        Fx::Mix => (crate::module::EFFECT_MED_MIX, param),
        Fx::ShareDown => (crate::module::EFFECT_MED_SHARE_DOWN, param),
        Fx::Hold => (EFFECT_HOLD, param),
        Fx::ExtraFinePorta | Fx::Midi | Fx::ChannelVolume | Fx::OffsetPercentage => (0, 0),
    }
}

fn volume_command(entry: &Entry) -> (VolCmd, u8) {
    let command = match entry.vol_cmd {
        Vol::None | Vol::Offset => return (VolCmd::None, 0),
        Vol::Volume => VolCmd::Volume,
        Vol::Panning => VolCmd::Panning,
        Vol::SlideUp => VolCmd::SlideUp,
        Vol::SlideDown => VolCmd::SlideDown,
        Vol::FineUp => VolCmd::FineUp,
        Vol::FineDown => VolCmd::FineDown,
        Vol::VibratoDepth => VolCmd::VibratoDepth,
        Vol::TonePorta => VolCmd::TonePorta,
        Vol::PortaUp => VolCmd::PortaUp,
        Vol::PortaDown => VolCmd::PortaDown,
    };
    (command, entry.vol)
}

pub fn load(data: &[u8]) -> Result<Module> {
    let version = match data.get(..4) {
        Some([b'M', b'M', b'D', version @ b'0'..=b'3']) => version - b'0',
        // MED's own files, before the modules.
        Some([b'M', b'E', b'D', 2..=4]) => return super::medold::load(data),
        _ => return Err(LoadError::NotThisFormat),
    };
    if data.len() < HEADER_SIZE {
        return Err(LoadError::Truncated);
    }
    let mut file = Cursor::new(data);
    let header = Header::read(&mut file);
    if (header.song_offset as usize) < HEADER_SIZE
        || (header.block_table as usize) < HEADER_SIZE
        || (header.sample_table != 0 && (header.sample_table as usize) < HEADER_SIZE)
    {
        return Err(LoadError::NotThisFormat);
    }
    if (data.len() as u64) < header.needed() {
        return Err(LoadError::Truncated);
    }

    file.seek(header.song_offset as u64);
    let sample_headers = file.chunk(SAMPLE_HEADERS * SAMPLE_HEADER_SIZE);
    let song = SongHeader::read(&mut file);
    let Some((channels, song_count)) = scan_channels(&mut file, version) else {
        return Err(LoadError::Invalid("too many instruments or blocks"));
    };
    if channels > MAX_CHANNELS {
        return Err(LoadError::Invalid("too many tracks"));
    }
    let mut expansion = Expansion::default();
    if header.expansion != 0 && file.seek(header.expansion as u64) {
        expansion = Expansion::read(&mut file);
    }

    // Without software mixing, notes are bound by what the Amiga's
    // hardware can play.
    let hardware_mixing = version < 2 || song.flags2 & FLAG2_MIX == 0;
    let mut instruments = read_instruments(&mut file, &header, &song, &expansion, sample_headers, version, hardware_mixing)?;
    let mut songs = read_songs(&mut file, version, channels, song_count, hardware_mixing)?;
    instruments.needed |= songs.wraps;

    let mut module = Module::new(Format::Mod);
    module.type_name = "med".to_string();
    module.format_name = format!("OctaMED (MMD{version})");
    module.tracker = match version {
        0 if channels > 4 => "OctaMED v2.10 (MMD0)",
        0 => "MED v2 (MMD0)",
        1 => "OctaMED v4 (MMD1)",
        2 => "OctaMED v5 (MMD2)",
        _ => "OctaMED Soundstudio (MMD3)",
    }
    .to_string();
    // MED played an arpeggio's low digit first, up to 3.21 at least, which
    // saves MMD0 too. OctaMED 5's replay routine has the high one first. A
    // name or a text for the song is taken for a sign of OctaMED.
    let by_med = version == 0 && channels <= 4 && expansion.song_name == 0 && expansion.info == 0;
    module.arpeggio = if by_med { Arpeggio::Med } else { Arpeggio::OctaMed };
    module.channels = channels;
    // MED's own ways: its vibrato runs on every tick, its envelopes rest
    // on a row's first, and periods stop at what the hardware (or the
    // mixer) can play.
    module.first_tick_vibrato = FirstTick::Run;
    module.envelopes_skip_first_tick = true;
    module.period_limits = Some((if hardware_mixing { 113 * 4 } else { 55 * 4 }, u32::MAX));
    // A retrigger brings back a note that has played to its end.
    module.retrigger_restarts_ended_notes = true;
    module.warnings = std::mem::take(&mut songs.warnings);
    if song_count > 1 {
        module.warnings.push(format!("The file holds {song_count} songs: only the first is played"));
    }

    if version >= 2 && !hardware_mixing {
        let [echo, depth, length_high, length_low, separation] = std::array::from_fn(|at| song.body[28 + at]);
        let stereo = be32(&song.body, 20) & FLAG3_STEREO != 0;
        module.med_mix = Some(crate::module::MedMix {
            echo,
            echo_depth: depth.min(15),
            echo_length: u16::from_be_bytes([length_high, length_low]),
            separation: if stereo { (separation as i8).clamp(-4, 4) } else { 0 },
            stereo,
        });
    }

    // The first song's settings.
    match songs.settings.first_mut() {
        Some(settings) => {
            module.channel_settings = std::mem::take(&mut settings.channels);
            module.initial_speed = settings.speed;
            module.med_clock = settings.clock;
            module.set_initial_tempo(settings.tempo);
            if let Some(rows) = settings.rows_per_beat {
                module.rows_per_beat = rows;
                module.rows_per_measure = rows.saturating_mul(4);
            }
            module.global_volume = settings.global_volume;
            module.mix_volume = settings.mix_volume.min(128) as u8;
            module.fast_volume_slides = settings.fast_slides;
            module.fast_portamentos = settings.fast_slides;
            module.title = settings.title.take().unwrap_or_default();
            module.message = settings.message.take().unwrap_or_default().trim_end().to_string();
        }
        None => module.channel_settings = vec![ChannelSetting::default(); channels],
    }

    // Blocks: up to the last one there is. The gaps are blocks the file
    // names but does not have, which the player passes over.
    let block_count = songs.blocks.iter().rposition(|block| block.is_some()).map_or(0, |last| last + 1);
    songs.blocks.truncate(block_count);
    // Which letters libopenmpt would show: ProTracker's for a file that
    // could be one, else FastTracker's.
    let uses_instruments = instruments.needed && !instruments.mappings.is_empty();
    // In the five to eight channel mode the player takes no heed of the
    // instruments' volumes: an instrument number gives full volume.
    let eight_channel = module.med_clock == Some(MedClock::EightChannel);
    let extended = uses_instruments || songs.blocks.iter().flatten().any(|block| block.rows != 64);
    // Played by ProTracker's rules, but not its loops: a pattern loop
    // waits for any other channel's to finish.
    module.one_loop_at_a_time = !extended;
    // Notes above the model's highest: where there are any, every note of
    // the file is written an octave lower, and the key maps make up for it.
    // (Should the lowest octave be in use as well, the high notes alone
    // come down, which for most instruments is the same pitch.)
    let notes = || songs.blocks.iter().flatten().flat_map(|block| &block.cells).filter(|cell| cell.has_note()).map(|cell| cell.note);
    let lowered = if uses_instruments && notes().any(|note| note > NOTE_MAX) && notes().all(|note| note > 12) { 12 } else { 0 };
    if lowered != 0 {
        module.warnings.push("Notes above B-9 are in use: all notes are shown an octave lower".to_string());
    }
    module.orders = songs.orders.first().cloned().unwrap_or_default();
    for order in &mut module.orders {
        if (*order as usize) < block_count && !songs.is_block(*order) {
            *order = ORDER_SKIP;
        }
    }
    for block in songs.blocks.drain(..) {
        let Some(block) = block else {
            module.patterns.push(Pattern { rows: 1, cells: vec![Cell::default(); channels] });
            continue;
        };
        let mut pattern = Pattern { rows: block.rows, cells: Vec::with_capacity(block.cells.len()) };
        // The instrument each track has named last in this block.
        let mut named = vec![0usize; channels];
        for (index, entry) in block.cells.iter().enumerate() {
            let channel = index % channels;
            if eight_channel && channel >= 8 {
                // The player reads no further tracks in this mode.
                pattern.cells.push(Cell::default());
                continue;
            }
            if entry.instrument != 0 {
                named[channel] = entry.instrument as usize;
            }
            let (vol_cmd, vol) = volume_command(entry);
            let (effect, param) = effect(entry, block.cells.get(index + channels), extended);
            // A glide to a note transposed below the lowest is no glide at
            // all: an earlier one goes on, if it is not at its end.
            let below = effect == 3 && instruments.too_low(named[channel], entry.note as i32);
            let param = if below { 0 } else { param };
            let note = match entry.note {
                note @ (0 | NOTE_CUT) => note,
                note @ ..=WIDE_NOTE_MAX => match note.saturating_sub(lowered) {
                    note @ ..=NOTE_MAX => note,
                    note => note - 12,
                },
                _ => 0,
            };
            // Where one of Paula's channels is left to a track, the track that
            // would share it is not heard. (It sets their volume all the same.)
            let silent = eight_channel && channel >= 4 && expansion.whole[channel - 4];
            let note = if silent || below { 0 } else { note };
            pattern.cells.push(Cell { note, instrument: entry.instrument, vol_cmd, vol, effect, param });
        }
        module.patterns.push(pattern);
    }

    // Samples, with their loops settled.
    let mut transposed = false;
    for slot in instruments.slots.drain(..) {
        let mut sample = slot.sample;
        let end = slot.loop_end.min(sample.data.len() as u32);
        if slot.looped && slot.loop_start < end {
            let kind = if slot.ping_pong { LoopKind::PingPong } else { LoopKind::Forward };
            sample.loop_ = Loop { kind, start: slot.loop_start, end };
        }
        sample.c5_speed = c5_speed(sample.relative_note, sample.finetune);
        transposed |= sample.relative_note != 0 && !sample.data.is_empty();
        module.samples.push(sample);
    }
    // Somewhere for a synthetic voice to rest when its wave runs out.
    let samples = module.samples.len();
    let scripted = uses_instruments && instruments.mappings.iter().any(|mapping| mapping.script.is_some());
    let rest = if scripted {
        module.samples.push(Sample {
            data: vec![0; 2],
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 2 },
            c5_speed: 8363,
            ..Sample::default()
        });
        u16::try_from(module.samples.len()).unwrap_or(0)
    } else {
        0
    };

    // Instruments: where libopenmpt has them, and also where a sample is
    // transposed, which these rules can only say with a key map.
    if uses_instruments || transposed {
        // The highest note the hardware, or the mixer, reaches.
        let highest = if hardware_mixing { 84 } else { 96 };
        let mut unmapped = false;
        for (index, mapping) in instruments.mappings.iter().enumerate() {
            let mut instrument = Instrument { name: mapping.name.clone(), filename: mapping.filename.to_string(), ..Default::default() };
            // Each key, as libopenmpt numbers it.
            let wide = mapping.notes.iter().zip(&mapping.keyboard).skip(lowered as usize);
            for ((key, entry), (note, sample)) in instrument.keymap.iter_mut().enumerate().zip(wide) {
                let (note, sample) = if uses_instruments { (*note, *sample as usize) } else { (key as u8 + 1, index + 1) };
                let Some(target) = module.samples.get(sample.wrapping_sub(1)) else { continue };
                if (mapping.synth && mapping.script.is_none()) || !(NOTE_MIN..=WIDE_NOTE_MAX).contains(&note) {
                    continue;
                }
                if sample > MAX_MAPPED_SAMPLE {
                    unmapped = true;
                    continue;
                }
                let played = note as i32 + target.relative_note as i32;
                // (A key already below was a note far too high, which finds
                // the low periods behind the table's end.)
                let lowest = mapping.lowest.filter(|&lowest| note as i32 >= lowest);
                let played = lowest.map_or(played, |lowest| raised(played, lowest)).clamp(12, highest);
                *entry = (played as u8, sample as u8);
            }
            if uses_instruments {
                let shortest = if hardware_mixing { 113 } else { 55 };
                instrument.synth = mapping.script.as_ref().map(|script| synth(script, samples, rest, shortest));
                instrument.global_volume = if eight_channel { 128 } else { mapping.volume.min(64) * 2 };
            }
            module.instruments.push(instrument);
            // (The 5-8 channel mode's player has no decay.)
            let decay = if eight_channel { 0 } else { mapping.decay };
            module.med_holds.push(mapping.script.as_ref().map_or((mapping.hold, decay), |script| (script.hold, script.decay)));
        }
        module.use_instruments = !module.instruments.is_empty();
        module.lone_instrument_restarts_envelopes = uses_instruments;
        if unmapped {
            module.warnings.push("Too many samples: some instruments will be silent".to_string());
        }
    }

    if eight_channel {
        module.samples.iter_mut().for_each(|sample| sample.volume = 64);
    }

    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct TestSample {
        kind: i16,
        data: Vec<u8>,
        /// In words, as the song's sample header has it.
        loop_: (u16, u16),
        volume: u8,
        transpose: i8,
        /// The entry in the expansion structure's instrument table.
        extension: Vec<u8>,
        name: &'static str,
        /// The whole instrument as it sits in the file, instead of
        /// `kind` and `data`.
        raw: Option<Vec<u8>>,
    }

    #[derive(Clone)]
    struct TestBlock {
        tracks: usize,
        rows: usize,
        /// Row, track, then note, instrument, command and parameter.
        cells: Vec<(usize, usize, [u8; 4])>,
    }

    #[derive(Clone)]
    struct TestSong {
        tempo: u16,
        tempo2: u8,
        flags: u8,
        flags2: u8,
        transpose: i8,
        track_volumes: Vec<u8>,
        master: u8,
        /// MMD0 and MMD1: the play sequence.
        orders: Vec<u8>,
        /// MMD2 and MMD3: play sequences with their command tables, the
        /// sections that name them, and track pans.
        sequences: Vec<(Vec<u16>, Vec<u8>)>,
        sections: Vec<u16>,
        pans: Vec<i8>,
        volume_adjust: u16,
        blocks: Vec<TestBlock>,
        title: &'static str,
        annotation: &'static str,
    }

    impl Default for TestSong {
        fn default() -> TestSong {
            TestSong {
                tempo: 33,
                tempo2: 6,
                flags: FLAG_ST_SLIDE,
                flags2: 0,
                transpose: 0,
                track_volumes: vec![64; 16],
                master: 64,
                orders: Vec::new(),
                sequences: Vec::new(),
                sections: Vec::new(),
                pans: Vec::new(),
                volume_adjust: 0,
                blocks: Vec::new(),
                title: "",
                annotation: "",
            }
        }
    }

    struct TestFile {
        version: u8,
        songs: Vec<TestSong>,
        samples: Vec<TestSample>,
    }

    fn put32(file: &mut [u8], at: usize, value: usize) {
        file[at..at + 4].copy_from_slice(&(value as u32).to_be_bytes());
    }

    fn put16(file: &mut [u8], at: usize, value: usize) {
        file[at..at + 2].copy_from_slice(&(value as u16).to_be_bytes());
    }

    /// Appends to the file, keeping everything on even offsets, and
    /// returns where it went.
    fn add(file: &mut Vec<u8>, bytes: &[u8]) -> usize {
        let at = file.len();
        file.extend(bytes);
        if file.len() % 2 == 1 {
            file.push(0);
        }
        at
    }

    impl TestFile {
        fn build(&self) -> Vec<u8> {
            let version = self.version;
            let mut file = vec![0; HEADER_SIZE * self.songs.len()];
            let extension_size = self.samples.iter().map(|sample| sample.extension.len()).max().unwrap_or(0);
            let has_names = self.samples.iter().any(|sample| !sample.name.is_empty());

            let mut expansions = Vec::new();
            for (index, song) in self.songs.iter().enumerate() {
                let song_at = add(&mut file, &[0; SAMPLE_HEADERS * SAMPLE_HEADER_SIZE + SONG_SIZE]);
                for (number, sample) in self.samples.iter().enumerate() {
                    let at = song_at + number * SAMPLE_HEADER_SIZE;
                    put16(&mut file, at, sample.loop_.0 as usize);
                    put16(&mut file, at + 2, sample.loop_.1 as usize);
                    file[at + 6] = sample.volume;
                    file[at + 7] = sample.transpose as u8;
                }
                let block_table = add(&mut file, &vec![0; 4 * song.blocks.len()]);
                for (number, block) in song.blocks.iter().enumerate() {
                    let width = if version < 1 { 3 } else { 4 };
                    let mut bytes = if version < 1 {
                        vec![block.tracks as u8, (block.rows - 1) as u8]
                    } else {
                        let mut bytes = (block.tracks as u16).to_be_bytes().to_vec();
                        bytes.extend(((block.rows - 1) as u16).to_be_bytes());
                        bytes.extend([0; 4]);
                        bytes
                    };
                    let start = bytes.len();
                    bytes.resize(start + block.rows * block.tracks * width, 0);
                    for (row, track, [note, instrument, command, param]) in &block.cells {
                        let at = start + (row * block.tracks + track) * width;
                        let packed = if version < 1 {
                            // Two bits of the instrument ride on the note.
                            vec![
                                (note & 0x3F) | (instrument & 0x10) << 3 | (instrument & 0x20) << 1,
                                (instrument & 0x0F) << 4 | (command & 0x0F),
                                *param,
                            ]
                        } else {
                            vec![*note, *instrument, *command, *param]
                        };
                        bytes[at..at + width].copy_from_slice(&packed);
                    }
                    let at = add(&mut file, &bytes);
                    put32(&mut file, block_table + 4 * number, at);
                }

                let song_struct = song_at + SAMPLE_HEADERS * SAMPLE_HEADER_SIZE;
                put16(&mut file, song_struct, song.blocks.len());
                if version < 2 {
                    put16(&mut file, song_struct + 2, song.orders.len());
                    file[song_struct + 4..song_struct + 4 + song.orders.len()].copy_from_slice(&song.orders);
                    for (track, volume) in song.track_volumes.iter().take(16).enumerate() {
                        file[song_struct + 266 + track] = *volume;
                    }
                } else {
                    let sequence_table = add(&mut file, &vec![0; 4 * song.sequences.len()]);
                    for (number, (entries, commands)) in song.sequences.iter().enumerate() {
                        let commands_at = if commands.is_empty() { 0 } else { add(&mut file, commands) };
                        let mut bytes = b"a sequence".to_vec();
                        bytes.resize(32, 0);
                        bytes.extend((commands_at as u32).to_be_bytes());
                        bytes.extend([0; 4]);
                        bytes.extend((entries.len() as u16).to_be_bytes());
                        for entry in entries {
                            bytes.extend(entry.to_be_bytes());
                        }
                        let at = add(&mut file, &bytes);
                        put32(&mut file, sequence_table + 4 * number, at);
                    }
                    let sections: Vec<u8> = song.sections.iter().flat_map(|section| section.to_be_bytes()).collect();
                    let sections_at = add(&mut file, &sections);
                    let volumes_at = add(&mut file, &song.track_volumes);
                    let pans: Vec<u8> = song.pans.iter().map(|pan| *pan as u8).collect();
                    let pans_at = if pans.is_empty() { 0 } else { add(&mut file, &pans) };
                    put16(&mut file, song_struct + 2, song.sections.len());
                    let body = song_struct + 4;
                    put32(&mut file, body, sequence_table);
                    put32(&mut file, body + 4, sections_at);
                    put32(&mut file, body + 8, volumes_at);
                    put16(&mut file, body + 12, 4);
                    put16(&mut file, body + 14, song.sequences.len());
                    put32(&mut file, body + 16, pans_at);
                    put16(&mut file, body + 24, song.volume_adjust as usize);
                }
                put16(&mut file, song_struct + 260, song.tempo as usize);
                file[song_struct + 262] = song.transpose as u8;
                file[song_struct + 263] = song.flags;
                file[song_struct + 264] = song.flags2;
                file[song_struct + 265] = song.tempo2;
                file[song_struct + 282] = song.master;
                file[song_struct + 283] = self.samples.len() as u8;

                let mut expansion = [0; EXPANSION_SIZE];
                if extension_size > 0 {
                    put16(&mut expansion, 8, self.samples.len());
                    put16(&mut expansion, 10, extension_size);
                }
                if has_names {
                    put16(&mut expansion, 24, self.samples.len());
                    put16(&mut expansion, 26, 40);
                }
                if !song.annotation.is_empty() {
                    let at = add(&mut file, format!("{}\0", song.annotation).as_bytes());
                    put32(&mut expansion, 12, at);
                    put32(&mut expansion, 16, song.annotation.len() + 1);
                }
                if !song.title.is_empty() {
                    let at = add(&mut file, format!("{}\0", song.title).as_bytes());
                    put32(&mut expansion, 44, at);
                    put32(&mut expansion, 48, song.title.len() + 1);
                }
                let expansion_at = add(&mut file, &expansion);
                expansions.push(expansion_at);

                let header = index * HEADER_SIZE;
                file[header..header + 4].copy_from_slice(&[b'M', b'M', b'D', b'0' + version]);
                put32(&mut file, header + 8, song_at);
                put32(&mut file, header + 16, block_table);
                put32(&mut file, header + 32, expansion_at);
                file[header + 51] = (self.songs.len() - 1) as u8;
            }
            // Each song's expansion structure points at the next song.
            for (index, expansion) in expansions.iter().enumerate().take(self.songs.len() - 1) {
                put32(&mut file, *expansion, (index + 1) * HEADER_SIZE);
            }

            // The instruments, shared by all songs: their extra data and
            // names, then the samples, last in the file.
            let mut extensions = 0;
            if extension_size > 0 {
                let mut bytes = Vec::new();
                for sample in &self.samples {
                    bytes.extend(&sample.extension);
                    bytes.resize(bytes.len() + extension_size - sample.extension.len(), 0);
                }
                extensions = add(&mut file, &bytes);
            }
            let mut names = 0;
            if has_names {
                let mut bytes = Vec::new();
                for sample in &self.samples {
                    let mut name = sample.name.as_bytes().to_vec();
                    name.resize(40, 0);
                    bytes.extend(name);
                }
                names = add(&mut file, &bytes);
            }
            let table = add(&mut file, &vec![0; 4 * self.samples.len()]);
            for (index, sample) in self.samples.iter().enumerate() {
                let at = match &sample.raw {
                    Some(raw) => add(&mut file, raw),
                    None if sample.data.is_empty() && sample.kind == 0 => continue,
                    None => {
                        let stereo = sample.kind > 0 && sample.kind & TYPE_STEREO != 0;
                        let length = sample.data.len() / if stereo { 2 } else { 1 };
                        let mut bytes = (length as u32).to_be_bytes().to_vec();
                        bytes.extend(sample.kind.to_be_bytes());
                        bytes.extend(&sample.data);
                        add(&mut file, &bytes)
                    }
                };
                put32(&mut file, table + 4 * index, at);
            }
            for (index, expansion) in expansions.iter().enumerate() {
                put32(&mut file, index * HEADER_SIZE + 24, table);
                put32(&mut file, expansion + 4, extensions);
                put32(&mut file, expansion + 20, names);
            }
            let length = file.len();
            put32(&mut file, 4, length);
            file
        }
    }

    fn cell(module: &Module, pattern: usize, row: usize, channel: usize) -> Cell {
        *module.cell(pattern, row, channel).unwrap()
    }

    /// A cell with only an effect.
    fn effect_cell(effect: u8, param: u8) -> Cell {
        Cell { effect, param, ..Cell::default() }
    }

    fn mmd0() -> TestFile {
        let cells = vec![
            // C-1 with instrument 1 and a volume, in decimal.
            (0, 0, [1, 1, 0x0C, 0x40]),
            // An instrument number beyond 15, and an arpeggio.
            (0, 1, [13, 17, 0x00, 0x37]),
            // "Note off", and a vibrato twice ProTracker's depth.
            (1, 0, [0, 0, 0x0F, 0xFF]),
            (1, 1, [0, 0, 0x04, 0x47]),
            // Break, ticks per line, a volume slide and two tempos.
            (2, 0, [0, 0, 0x0F, 0x00]),
            (2, 1, [0, 0, 0x09, 0x03]),
            (2, 2, [0, 0, 0x0D, 0x20]),
            (2, 3, [0, 0, 0x0F, 0x21]),
            (3, 0, [0, 0, 0x0F, 0x05]),
            // Slides without a parameter have no memory to recall.
            (3, 1, [0, 0, 0x01, 0x00]),
            (3, 2, [0, 0, 0x05, 0x00]),
            (3, 3, [0, 0, 0x06, 0x10]),
        ];
        TestFile {
            version: 0,
            songs: vec![TestSong {
                tempo: 6,
                tempo2: 4,
                track_volumes: vec![64, 32, 80, 0],
                master: 48,
                orders: vec![0, 1, 0],
                blocks: vec![TestBlock { tracks: 4, rows: 8, cells }, TestBlock { tracks: 4, rows: 3, cells: Vec::new() }],
                title: "a title",
                annotation: "a note\r\nabout it",
                ..TestSong::default()
            }],
            samples: vec![
                TestSample { data: vec![1, 2, 3, 4, 5, 6, 0xFF, 0x80], loop_: (1, 2), volume: 40, name: "lead", ..TestSample::default() },
                TestSample { volume: 70, ..TestSample::default() },
            ],
        }
    }

    #[test]
    fn loads_an_mmd0_file() {
        let module = load(&mmd0().build()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert_eq!((module.type_name.as_str(), module.format_name.as_str()), ("med", "OctaMED (MMD0)"));
        assert_eq!(module.tracker, "MED v2 (MMD0)");
        // The song has a name.
        assert_eq!(module.arpeggio, Arpeggio::OctaMed);
        assert_eq!((module.title.as_str(), module.message.as_str()), ("a title", "a note\nabout it"));
        assert_eq!(module.channels, 4);
        assert_eq!(module.orders, [0, 1, 0]);
        // Tempo 6 is 122.3 beats per minute, which the model rounds.
        assert_eq!((module.initial_speed, module.initial_tempo), (4, 122));
        assert_eq!((module.global_volume, module.mix_volume), (96, 32));
        assert!(!module.fast_volume_slides && !module.amiga_limits && !module.linear_slides);
        assert!(module.retrigger_restarts_ended_notes);
        let channels = &module.channel_settings;
        assert_eq!(channels.iter().map(|channel| channel.pan).collect::<Vec<_>>(), [64, 192, 192, 64]);
        assert_eq!(channels.iter().map(|channel| channel.volume).collect::<Vec<_>>(), [64, 32, 64, 0]);

        // Blocks have their own lengths.
        assert_eq!(module.patterns.iter().map(|pattern| pattern.rows).collect::<Vec<_>>(), [8, 3]);
        assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == pattern.rows * 4));
        // MED's C-1 is the C-4 of the model.
        assert_eq!(cell(&module, 0, 0, 0), Cell { note: 49, instrument: 1, effect: 12, param: 40, ..Cell::default() });
        assert_eq!(cell(&module, 0, 0, 1), Cell { note: 61, instrument: 17, effect: 0, param: 0x37, ..Cell::default() });
        assert_eq!(cell(&module, 0, 1, 0), Cell { note: NOTE_CUT, ..Cell::default() });
        assert_eq!(cell(&module, 0, 1, 1), effect_cell(4, 0x47));
        assert_eq!(cell(&module, 0, 2, 0), effect_cell(13, 0));
        assert_eq!(cell(&module, 0, 2, 1), effect_cell(15, 3));
        assert_eq!(cell(&module, 0, 2, 2), effect_cell(10, 0x20));
        // Tempo 33 is 125 beats per minute, tempo 5 is 146.8.
        assert_eq!(cell(&module, 0, 2, 3), effect_cell(15, 125));
        assert_eq!(cell(&module, 0, 3, 0), effect_cell(15, 147));
        assert_eq!(cell(&module, 0, 3, 1), Cell::default());
        assert_eq!(cell(&module, 0, 3, 2), effect_cell(3, 0));
        assert_eq!(cell(&module, 0, 3, 3), effect_cell(6, 0x10));
        assert_eq!(module.patterns[0].cells.iter().filter(|cell| !cell.is_empty()).count(), 11);
        assert!(module.patterns[1].cells.iter().all(Cell::is_empty));

        // No instruments: the samples are numbered as the file's instruments.
        assert!(module.instruments.is_empty() && !module.use_instruments);
        assert_eq!(module.samples.len(), 2);
        let sample = &module.samples[0];
        assert_eq!(sample.name, "lead");
        assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, -0x100, -0x8000]);
        assert!(sample.right.is_empty());
        // The loop is in words.
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!((sample.volume, sample.global_volume, sample.finetune, sample.relative_note), (40, 64, 0, 0));
        assert!(module.samples[1].data.is_empty());
        assert_eq!(module.samples[1].volume, 64);
        assert!(module.warnings.is_empty());
    }

    fn mmd1() -> TestFile {
        let cells = vec![
            // A volume in hexadecimal; a note cut.
            (0, 0, [1, 1, 0x0C, 0x30]),
            (0, 1, [0x80, 0, 0, 0]),
            // A note too high for the Amiga, delayed; a retrigger.
            (1, 0, [37, 2, 0x1F, 0x30]),
            (1, 1, [0, 0, 0x1F, 0x02]),
            // A break to line 33, in hexadecimal; a sample offset.
            (2, 0, [0, 0, 0x1D, 0x21]),
            (2, 1, [0, 0, 0x19, 0x12]),
            // "Set pitch", and tempos: 160 and 480 beats per minute.
            (3, 0, [25, 1, 0x0F, 0xFD]),
            (3, 1, [0, 0, 0x0F, 0x50]),
            (4, 0, [0, 0, 0x0F, 0xF0]),
            (6, 0, [0, 0, 0x16, 0x03]),
            (7, 0, [0, 0, 0x1E, 0x25]),
            (8, 0, [0, 0, 0x2E, 0x08]),
            (9, 0, [0, 0, 0x11, 0x03]),
            (9, 1, [0, 0, 0x0C, 0x7F]),
        ];
        // Finetune -2, a ping-pong loop over frames 1..3.
        let mut extension = vec![0, 0, 0, 0xFE, 0, INSTR_LOOP | INSTR_PING_PONG, 0, 0, 0, 0];
        extension.extend([0, 0, 0, 1, 0, 0, 0, 2]);
        // Held for two ticks, then four more to die away.
        let mut held = vec![2, 16, 0, 0, 0, 0, 0, 0, 0, 0];
        held.extend([0; 8]);
        TestFile {
            version: 1,
            songs: vec![TestSong {
                tempo: 60,
                tempo2: 6,
                flags: FLAG_VOLUME_HEX,
                flags2: FLAG2_BPM | 7,
                transpose: 1,
                orders: vec![1, 0],
                blocks: vec![TestBlock { tracks: 4, rows: 16, cells }, TestBlock { tracks: 2, rows: 100, cells: Vec::new() }],
                ..TestSong::default()
            }],
            samples: vec![
                TestSample { kind: TYPE_16_BIT, data: vec![0x12, 0x34, 0xFF, 0xFE, 0x80, 0x00], volume: 64, extension, ..TestSample::default() },
                TestSample { data: vec![10, 20, 30, 40], volume: 64, transpose: -12, extension: held, ..TestSample::default() },
            ],
        }
    }

    #[test]
    fn loads_an_mmd1_file() {
        let module = load(&mmd1().build()).unwrap();
        assert_eq!((module.format_name.as_str(), module.tracker.as_str()), ("OctaMED (MMD1)", "OctaMED v4 (MMD1)"));
        assert_eq!(module.arpeggio, Arpeggio::OctaMed);
        assert_eq!(module.orders, [1, 0]);
        // 60 beats of 8 lines are 120 of ProTracker's beats of 4.
        assert_eq!((module.initial_speed, module.initial_tempo), (6, 120));
        assert_eq!((module.rows_per_beat, module.rows_per_measure), (8, 32));
        assert!(module.fast_volume_slides);
        assert_eq!(module.patterns.iter().map(|pattern| pattern.rows).collect::<Vec<_>>(), [16, 100]);

        // The song is transposed up a semitone.
        assert_eq!(cell(&module, 0, 0, 0), Cell { note: 50, instrument: 1, effect: 12, param: 48, ..Cell::default() });
        assert_eq!(cell(&module, 0, 0, 1), Cell { note: NOTE_CUT, ..Cell::default() });
        assert_eq!(cell(&module, 0, 1, 0), Cell { note: 86, instrument: 2, effect: 14, param: 0xD3, ..Cell::default() });
        assert_eq!(cell(&module, 0, 1, 1), effect_cell(14, 0x92));
        // The break's row is in decimal in ProTracker's numbering.
        assert_eq!(cell(&module, 0, 2, 0), effect_cell(13, 0x33));
        assert_eq!(cell(&module, 0, 2, 1), effect_cell(9, 0x12));
        assert_eq!(cell(&module, 0, 3, 0), Cell { note: 74, instrument: 1, effect: EFFECT_RETUNE, param: 0, ..Cell::default() });
        assert_eq!(cell(&module, 0, 3, 1), effect_cell(15, 160));
        // More than a byte can say: 480 is 1 * 256 + 224, the rest in the row below.
        assert_eq!(cell(&module, 0, 4, 0), effect_cell(EFFECT_TEMPO, 1));
        assert_eq!(cell(&module, 0, 5, 0), effect_cell(EFFECT_PARAMETER_LOW, 224));
        assert_eq!(cell(&module, 0, 6, 0), effect_cell(14, 0x63));
        assert_eq!(cell(&module, 0, 7, 0), effect_cell(14, 0xEF));
        assert_eq!(cell(&module, 0, 8, 0), effect_cell(8, 192));
        assert_eq!(cell(&module, 0, 9, 0), effect_cell(14, 0x13));
        // A volume past the loudest is left out.
        assert_eq!(cell(&module, 0, 9, 1), Cell::default());

        let sample = &module.samples[0];
        assert_eq!(sample.data, [0x1234, -2, -0x8000]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 3 });
        assert_eq!(sample.finetune, -2);
        assert_eq!(module.samples[1].data, [0xA00, 0x1400, 0x1E00, 0x2800]);
        assert_eq!(module.samples[1].relative_note, -12);
        assert!(!module.samples[1].loop_.is_active());

        // The high note makes instruments necessary: their key maps wrap
        // it down, and do the second sample's transposing, never below the
        // lowest note.
        assert!(module.use_instruments);
        assert_eq!(module.instruments.len(), 2);
        let keys = &module.instruments[0].keymap;
        assert_eq!((keys[49], keys[83], keys[84], keys[85], keys[96], keys[119]), ((50, 1), (84, 1), (73, 1), (74, 1), (73, 1), (84, 1)));
        let keys = &module.instruments[1].keymap;
        assert_eq!((keys[11], keys[49], keys[95], keys[96], keys[108]), ((12, 2), (50, 2), (84, 2), (73, 2), (73, 2)));
        assert!(!module.instruments[1].volume_envelope.enabled);
    }

    #[test]
    fn the_eight_channel_mode_has_its_own_ways() {
        let cells = vec![
            (0, 0, [13, 1, 0x07, 0x44]),
            (0, 1, [13, 1, 0x08, 0x35]),
            (0, 4, [13, 1, 0x0C, 0x20]),
            (0, 5, [13, 1, 0, 0]),
        ];
        let song = |flags: u8| TestSong {
            flags,
            track_volumes: vec![30; 16],
            master: 20,
            orders: vec![0],
            blocks: vec![TestBlock { tracks: 8, rows: 1, cells: cells.clone() }],
            ..TestSong::default()
        };
        // Held four ticks, then dying away by two a tick.
        let sample = TestSample { data: vec![1; 8], extension: vec![4, 2, 0, 0], ..TestSample::default() };
        let mut file = TestFile { version: 1, songs: vec![song(FLAG_8_CHANNEL)], samples: vec![sample] };
        let mut bytes = file.build();
        let module = load(&bytes).unwrap();
        // No volumes but Paula's, no tremolo, and no decay.
        assert_eq!((module.global_volume, module.channel_settings[0].volume), (128, 64));
        assert_eq!((cell(&module, 0, 0, 0).effect, cell(&module, 0, 0, 1).param), (0, 0x05));
        assert!(module.med_holds.iter().all(|&(_, decay)| decay == 0));
        assert_eq!((cell(&module, 0, 0, 4).note, cell(&module, 0, 0, 5).note), (61, 61));
        // Tracks past the eighth are not read.
        let mut wide = song(FLAG_8_CHANNEL);
        wide.blocks[0].tracks = 9;
        wide.blocks[0].cells.push((0, 8, [13, 1, 0x0C, 0x20]));
        let sample = TestSample { data: vec![1; 8], ..TestSample::default() };
        let module = load(&TestFile { version: 1, songs: vec![wide], samples: vec![sample] }.build()).unwrap();
        assert_eq!((module.channels, cell(&module, 0, 0, 8)), (9, Cell::default()));
        // The first of Paula's channels left to track 1: track 5 has no
        // notes then, but its volume counts.
        let expansion = be32(&bytes, 32) as usize;
        bytes[expansion + 36] = 1;
        let module = load(&bytes).unwrap();
        assert_eq!((cell(&module, 0, 0, 4).note, cell(&module, 0, 0, 5).note), (0, 61));
        assert_eq!((cell(&module, 0, 0, 4).instrument, cell(&module, 0, 0, 4).param), (1, 20));
        // On four channels all of it is as it says.
        file.songs = vec![song(0)];
        let module = load(&file.build()).unwrap();
        assert_eq!((module.global_volume, module.channel_settings[0].volume), (40, 30));
        assert_eq!((cell(&module, 0, 0, 0).effect, cell(&module, 0, 0, 1).param), (7, 0x35));
    }

    #[test]
    fn notes_transposed_below_the_lowest_come_up_again() {
        let played = |transpose: i8, note: u8| {
            let song = TestSong {
                orders: vec![0],
                blocks: vec![TestBlock { tracks: 4, rows: 1, cells: vec![(0, 0, [note, 1, 0, 0])] }],
                ..TestSong::default()
            };
            let sample = TestSample { data: vec![1; 8], transpose, ..TestSample::default() };
            let module = load(&TestFile { version: 1, songs: vec![song], samples: vec![sample] }.build()).unwrap();
            module.instruments[0].keymap[cell(&module, 0, 0, 0).note as usize - 1].0 as i32
        };
        assert_eq!([13, 12, 1].map(|note| played(-12, note)), [49, 60, 49]);
        assert_eq!(played(-24, 2), 50);
        // A glide to one is left out, though not its instrument number.
        let song = TestSong {
            orders: vec![0],
            blocks: vec![TestBlock { tracks: 4, rows: 2, cells: vec![(0, 0, [20, 1, 0, 0]), (1, 0, [5, 1, 3, 9]), (1, 1, [14, 1, 3, 9])] }],
            ..TestSong::default()
        };
        let sample = TestSample { data: vec![1; 8], transpose: -12, ..TestSample::default() };
        let module = load(&TestFile { version: 1, songs: vec![song], samples: vec![sample] }.build()).unwrap();
        assert_eq!(cell(&module, 0, 1, 0), Cell { instrument: 1, ..effect_cell(3, 0) });
        assert_eq!(cell(&module, 0, 1, 1), Cell { instrument: 1, note: 62, ..effect_cell(3, 9) });
        // Very high ones still find the periods behind the table.
        assert_eq!(played(-2, 106), 44);
    }

    #[test]
    fn triplets_wait_for_thirds_of_the_row() {
        let cells = vec![(0, 0, [13, 1, 0x0F, 0xF4]), (0, 1, [13, 1, 0x0F, 0xF5]), (0, 2, [13, 1, 0, 0])];
        let song = TestSong {
            tempo2: 7,
            orders: vec![0],
            blocks: vec![TestBlock { tracks: 4, rows: 1, cells }],
            ..TestSong::default()
        };
        let sample = TestSample { data: vec![100; 60_000], loop_: (0, 30_000), volume: 64, ..TestSample::default() };
        let module = load(&TestFile { version: 1, songs: vec![song], samples: vec![sample] }.build()).unwrap();
        let mut player = crate::player::Player::new(crate::song::Song::new(module), 48_000);
        let mut starts = [None; 3];
        for tick in 0..7 {
            player.skip_tick();
            for (channel, start) in starts.iter_mut().enumerate() {
                if start.is_none() && player.channel_voice(channel).is_some() {
                    *start = Some(tick);
                }
            }
        }
        assert_eq!(starts, [Some(2), Some(4), Some(0)]);
    }

    #[test]
    fn a_mixed_song_keeps_its_echo_and_its_sides() {
        let song = TestSong {
            flags2: FLAG2_MIX,
            sequences: vec![(vec![0], Vec::new())],
            sections: vec![0],
            pans: vec![-16, 16, 0, 8],
            blocks: vec![TestBlock { tracks: 4, rows: 2, cells: vec![(0, 0, [13, 1, 0x21, 5]), (0, 1, [0, 0, 0x2F, 0xE2]), (1, 0, [0, 0, 0x0F, 0xFE])] }],
            ..TestSong::default()
        };
        let sample = TestSample { data: vec![1; 8], ..TestSample::default() };
        let mut file = TestFile { version: 3, songs: vec![song], samples: vec![sample] }.build();
        let at = be32(&file, 8) as usize;
        file[at + 536..at + 541].copy_from_slice(&[2, 3, 0x01, 0x2C, 0xFE]);
        file[at + 531] |= 1;
        let module = load(&file).unwrap();
        assert_eq!(module.med_clock, Some(MedClock::Mixed(None)));
        assert_eq!(module.med_mix, Some(crate::module::MedMix { echo: 2, echo_depth: 3, echo_length: 300, separation: -2, stereo: true }));
        assert_eq!(cell(&module, 0, 0, 0).effect, crate::module::EFFECT_MED_SHARE_UP);
        assert_eq!((cell(&module, 0, 0, 1).effect, cell(&module, 0, 0, 1).param), (crate::module::EFFECT_MED_MIX, 0xE2));
        // The song stops: off to where there is nothing.
        assert_eq!(cell(&module, 0, 1, 0), effect_cell(11, 0xFF));
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 255));
        // Without the flag for it, all in the middle.
        file[at + 531] &= !1;
        let module = load(&file).unwrap();
        assert!(module.channel_settings.iter().all(|channel| channel.pan == 128));
        assert!(!module.med_mix.unwrap().stereo);
    }

    #[test]
    fn tempo_conversion() {
        let load_with = |tempo: u16, tempo2: u8, flags: u8, flags2: u8| {
            let song = TestSong { tempo, tempo2, flags, flags2, orders: vec![0], ..TestSong::default() };
            let module = load(&TestFile { version: 1, songs: vec![song], samples: Vec::new() }.build()).unwrap();
            (module.initial_speed, (module.initial_tempo as f64 + module.initial_tempo_fraction as f64 / 1e4).round() as u32)
        };
        // The old tempos: Soundtracker's up to 10, then a timer's.
        assert_eq!(load_with(33, 6, 0, 0), (6, 125));
        assert_eq!(load_with(6, 3, 0, 0), (3, 122));
        assert_eq!(load_with(10, 0, 0, 0), (1, 73));
        assert_eq!(load_with(11, 40, 0, 0), (32, 42));
        assert_eq!(load_with(0, 6, 0, 0), (6, 125));
        // The eight-channel mode's ten.
        assert_eq!(load_with(1, 6, FLAG_8_CHANNEL, 0), (6, 179));
        assert_eq!(load_with(3, 6, FLAG_8_CHANNEL, 0), (6, 152));
        assert_eq!(load_with(200, 6, FLAG_8_CHANNEL, FLAG2_BPM | 3), (6, 99));
        // Beats per minute, with so many lines to the beat.
        assert_eq!(load_with(125, 6, 0, FLAG2_BPM | 3), (6, 125));
        assert_eq!(load_with(60, 6, 0, FLAG2_BPM | 7), (6, 120));
        assert_eq!(load_with(90, 6, 0, FLAG2_BPM | 5), (6, 135));
        assert_eq!(load_with(4, 6, 0, FLAG2_BPM | 3), (6, 112));
        // With software mixing.
        assert_eq!(load_with(5, 6, 0, FLAG2_MIX), (6, 158));
        assert_eq!(load_with(33, 6, 0, FLAG2_MIX), (6, 125));

        let timing = Timing { eight_channel: false, software_mixing: false, bpm_mode: false, rows_per_beat: 4, volume_hex: false };
        assert!((tempo_to_bpm(6, &timing) - 122.3067).abs() < 0.001);
        assert!((tempo_to_bpm(12, &timing) - 45.4545).abs() < 0.001);
        let bpm = Timing { bpm_mode: true, rows_per_beat: 6, ..timing };
        assert_eq!(tempo_to_bpm(125, &bpm), 187.5);
        assert_eq!(tempo_to_bpm(6, &bpm), 111.5);
    }

    #[test]
    fn multi_octave_and_synthetic_instruments() {
        // Three octaves: 4, 8 and 16 frames.
        let octaves = TestSample { kind: 2, data: (1..=28).collect(), loop_: (0, 2), volume: 64, ..TestSample::default() };
        // A synthetic instrument with two waveforms, the second missing.
        let mut synth = 272u32.to_be_bytes().to_vec();
        synth.extend(TYPE_SYNTHETIC.to_be_bytes());
        synth.resize(6 + SYNTH_SIZE, 0);
        synth[6 + 15] = 2;
        synth.extend(286u32.to_be_bytes());
        synth.extend(0u32.to_be_bytes());
        synth.extend([0, 2, 1, 2, 3, 4]);
        let synthetic = TestSample { raw: Some(synth.clone()), volume: 64, ..TestSample::default() };
        let cells = vec![(0, 0, [13, 1, 0, 0]), (1, 0, [13, 2, 0, 0])];
        let song = TestSong { orders: vec![0], blocks: vec![TestBlock { tracks: 4, rows: 64, cells }], ..TestSong::default() };
        let file = TestFile { version: 1, songs: vec![song.clone()], samples: vec![octaves.clone(), synthetic] };
        let module = load(&file.build()).unwrap();

        // The synthetic instrument's waveforms, then a silent loop for
        // its voices to rest on.
        assert_eq!(module.samples.len(), 6);
        assert_eq!(module.samples.iter().map(|sample| sample.data.len()).collect::<Vec<_>>(), [4, 8, 16, 4, 0, 2]);
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400]);
        assert_eq!(module.samples[2].data[0], 13 << 8);
        assert_eq!(module.samples[3].data, [0x100, 0x200, 0x300, 0x400]);
        assert_eq!(module.samples[5].data, [0, 0]);
        // The loop doubles with each octave; a waveform loops all of itself.
        let loops: Vec<(u32, u32)> = module.samples.iter().map(|sample| (sample.loop_.start, sample.loop_.end)).collect();
        assert_eq!(loops, [(0, 4), (0, 8), (0, 16), (0, 4), (0, 0), (0, 2)]);
        assert_eq!((module.samples[3].name.as_str(), module.samples[4].name.as_str()), ("Synth", ""));
        assert!(module.warnings.is_empty());

        assert!(module.use_instruments);
        assert_eq!(module.instruments.len(), 2);
        // The longest sample plays the low notes, the shortest the high.
        let keys = &module.instruments[0].keymap;
        assert_eq!((keys[0], keys[60], keys[72], keys[84], keys[96], keys[108]), ((12, 3), (61, 3), (61, 2), (73, 2), (73, 1), (73, 1)));
        // The synthetic one plays its first waveform two octaves down, and
        // has (empty) scripts.
        let synthetic = &module.instruments[1];
        assert_eq!(synthetic.filename, "Synth");
        assert_eq!((synthetic.keymap[0], synthetic.keymap[60]), ((12, 4), (37, 4)));
        let scripts = synthetic.synth.as_ref().unwrap();
        assert_eq!(scripts.tracks, [vec![Step::Pace(0)], vec![Step::Pace(0)]]);
        assert_eq!(scripts.rest, 6);

        // Tables longer than a synthetic instrument has room for.
        synth[6 + 9] = 200;
        let file = TestFile { version: 1, songs: vec![song], samples: vec![octaves, TestSample { raw: Some(synth), ..TestSample::default() }] };
        assert!(matches!(load(&file.build()), Err(LoadError::Invalid(_))));
    }

    #[test]
    fn synthetic_instrument_scripts() {
        let volume = vec![
            0x40, 0xF3, 0x02, 0xF2, 0x05, 0xF1, 0x03, 0xF0, 0x04, 0xF4, 0x41, 0xF5, 0x02, 0xFA, 0x03, 0xF7, 0x20, 0x50, 0xFE, 0x00,
        ];
        let wave = vec![
            0x00, 0xFC, 0x00, 0x0C, 0x07, 0xFD, 0xF4, 0x10, 0xF5, 0x20, 0xF7, 0xFF, 0xF7, 0x01, 0xF3, 0x03, 0xF2, 0x04, 0xF6, 0x05,
            0xF1, 0x00, 0xFA, 0x00, 0xFB,
        ];
        let script = Script { volume, wave, volume_speed: 2, wave_speed: 3, hold: 3, decay: 9, first: 2 };
        // Waveforms 2 to 4 are in the file; the rest sample is 9.
        let synth = synth(&script, 4, 9, 113);
        use Step::*;
        assert_eq!(
            synth.tracks[0],
            [
                Pace(2), Mark(0), Volume(64), Mark(1), VolumeStep(2), Mark(3), VolumeStep(-5),
                Mark(5), Wait(2), Mark(7), Repace(4), Mark(9), VolumeEnvelope { sample: 3, looped: false }, Mark(11),
                VolumeEnvelope { sample: 4, looped: true }, Mark(13), Restart { track: 1, step: 9 },
                // (The level's script has no vibrato waveform: F7 is a byte
                // on its own, and 0x50 is no level.)
                Mark(15), Mark(16), Volume(32), Mark(17), Mark(18), Jump(1),
            ]
        );
        assert_eq!(
            synth.tracks[1],
            [
                Pace(3), Mark(0), Wave { sample: 2, when: Change::Now }, Wait(0), Mark(1), Arpeggio(3), ArpeggioNote(0),
                ArpeggioNote(12), ArpeggioNote(7), Mark(6), VibratoDepth(16), Mark(8), VibratoSpeed(32), Mark(10),
                VibratoWave(0), Mark(12), VibratoWave(3), Mark(14), PitchStep(3), Mark(16), PitchStep(-4), Mark(18), ResetPitch,
                // A waveform past the file's last still ends the turn.
                Mark(19), Wait(0), Mark(20), Wait(0), Mark(22), Restart { track: 0, step: 1 }, Mark(24), End,
            ]
        );
        assert_eq!((synth.periods.len(), synth.period_range, synth.rest), (0, (113, u16::MAX), 9));

        // Jumps that find nothing: within the track it ends; into the
        // other it does nothing.
        let script = Script { volume: vec![0xFE, 0x7F, 0xFA, 0x7F], wave: vec![], hold: 255, ..script };
        let synth = super::synth(&script, 4, 9, 113);
        assert_eq!(synth.tracks[0], [Pace(2), Mark(0), Jump(u16::MAX), Mark(2), ArpeggioNote(0)]);
        assert_eq!(synth.tracks[1], [Pace(3)]);
    }

    #[test]
    fn hybrid_instruments_and_synth_jumps() {
        // A hybrid instrument: a 6-frame sample, then a 4-frame waveform.
        let mut hybrid = 272u32.to_be_bytes().to_vec();
        hybrid.extend(TYPE_HYBRID.to_be_bytes());
        hybrid.resize(6 + SYNTH_SIZE, 0);
        hybrid[6 + 15] = 2;
        let offsets = hybrid.len();
        hybrid.extend((offsets as u32 + 8).to_be_bytes());
        hybrid.extend((offsets as u32 + 20).to_be_bytes());
        hybrid.extend(6u32.to_be_bytes());
        hybrid.extend(0i16.to_be_bytes());
        hybrid.extend([1, 2, 3, 4, 5, 6]);
        hybrid.extend(2u16.to_be_bytes());
        hybrid.extend([0xFF, 0xFE, 0xFD, 0xFC]);
        let hybrid = TestSample { raw: Some(hybrid), loop_: (1, 2), volume: 64, ..TestSample::default() };
        let cells = vec![(0, 0, [13, 1, 0x0E, 0x05])];
        let song = TestSong { orders: vec![0], blocks: vec![TestBlock { tracks: 4, rows: 64, cells }], ..TestSong::default() };
        let module = load(&TestFile { version: 1, songs: vec![song], samples: vec![hybrid] }.build()).unwrap();
        assert_eq!(module.samples.len(), 3);
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600]);
        assert_eq!((module.samples[0].loop_.start, module.samples[0].loop_.end), (2, 6));
        assert_eq!(module.samples[1].data, [-0x100, -0x200, -0x300, -0x400]);
        assert_eq!((module.samples[1].loop_.start, module.samples[1].loop_.end), (0, 4));
        assert_eq!((module.samples[0].name.as_str(), module.samples[1].name.as_str()), ("Hybrid", "Synth"));
        // Not transposed, as synthetic instruments of older files are.
        let instrument = &module.instruments[0];
        assert_eq!((instrument.filename.as_str(), instrument.keymap[60]), ("Hybrid", (61, 1)));
        assert_eq!(instrument.synth.as_ref().unwrap().rest, 3);
        // The synth jump command.
        assert_eq!((cell(&module, 0, 0, 0).effect, cell(&module, 0, 0, 0).param), (EFFECT_SYNTH_JUMP, 5));
    }

    #[test]
    fn sections_and_sequence_commands() {
        let block = |note| TestBlock { tracks: 4, rows: 4, cells: vec![(0, 0, [note, 1, 0, 0])] };
        // The first sequence jumps back to the start from its third
        // entry; the second stops at once.
        let jump = vec![0, 2, 2, 2, 0, 0, 0xFF, 0xFF, 0, 0];
        let stop = vec![0, 0, 1, 0, 0xFF, 0xFF, 0, 0];
        let song = TestSong {
            flags2: FLAG2_MIX,
            track_volumes: vec![64, 50, 0, 70],
            pans: vec![-16, 16, 0, 8],
            volume_adjust: 150,
            sequences: vec![(vec![0, 1, 0], jump), (vec![1], stop)],
            sections: vec![0, 1],
            blocks: vec![block(1), block(2)],
            ..TestSong::default()
        };
        let sample = TestSample { data: vec![1, 2, 3, 4], volume: 64, ..TestSample::default() };
        let mut file = TestFile { version: 3, songs: vec![song], samples: vec![sample] }.build();
        let flags3 = be32(&file, 8) as usize + 531;
        file[flags3] |= FLAG3_STEREO as u8;
        let module = load(&file).unwrap();
        assert_eq!(module.tracker, "OctaMED Soundstudio (MMD3)");
        assert_eq!(module.orders, [0, 1, ORDER_SKIP, ORDER_SKIP, ORDER_END]);
        // MED Soundstudio's notes start two octaves lower.
        assert_eq!(cell(&module, 0, 0, 0), Cell { note: 25, instrument: 1, ..Cell::default() });
        // The jump is written at the end of the block before it.
        assert_eq!(cell(&module, 1, 3, 0), effect_cell(11, 0));
        assert_eq!(module.patterns.len(), 2);
        let channels = &module.channel_settings;
        assert_eq!(channels.iter().map(|channel| channel.pan).collect::<Vec<_>>(), [0, 255, 128, 192]);
        assert_eq!(channels.iter().map(|channel| channel.volume).collect::<Vec<_>>(), [64, 50, 0, 64]);
        assert_eq!(module.mix_volume, 48);
    }

    #[test]
    fn jumps_count_from_the_start_of_their_section() {
        let block = |note, command: [u8; 2]| TestBlock { tracks: 4, rows: 4, cells: vec![(0, 0, [note, 1, command[0], command[1]])] };
        // The second section's third entry jumps to its second, by a command
        // in the sequence.
        let jump = vec![0, 2, 2, 2, 0, 1, 0xFF, 0xFF, 0, 0];
        let song = TestSong {
            sequences: vec![(vec![0, 1], vec![]), (vec![1, 1, 0], jump)],
            sections: vec![0, 1],
            blocks: vec![block(1, [0, 0]), block(2, [0x0B, 1])],
            ..TestSong::default()
        };
        let sample = TestSample { data: vec![1, 2, 3, 4], volume: 64, ..TestSample::default() };
        let module = load(&TestFile { version: 2, songs: vec![song], samples: vec![sample] }.build()).unwrap();
        // In the first section a jump to 1 is one to order 1; the second
        // begins at order 3.
        assert_eq!((module.orders[2], module.orders[5]), (ORDER_SKIP, ORDER_SKIP));
        let target = |order: usize, row| cell(&module, module.orders[order] as usize, row, 0).param;
        assert_eq!((target(1, 0), target(3, 0), target(4, 0)), (1, 4, 4));
        assert_eq!(cell(&module, module.orders[4] as usize, 3, 0), effect_cell(11, 4));
    }

    #[test]
    fn only_the_first_of_several_songs_is_played() {
        let mut file = mmd0();
        let cells = vec![(0, 0, [5, 1, 0, 0])];
        file.songs.push(TestSong {
            tempo: 20,
            orders: vec![0],
            blocks: vec![TestBlock { tracks: 4, rows: 5, cells }],
            title: "another",
            ..TestSong::default()
        });
        let module = load(&file.build()).unwrap();
        assert_eq!(module.title, "a title");
        assert_eq!((module.initial_speed, module.initial_tempo), (4, 122));
        // The first block is copied for the first order, so that it can
        // set the channels up; the second song's blocks come after.
        assert_eq!(module.orders, [2, 1, 0]);
        assert_eq!(module.patterns.iter().map(|pattern| pattern.rows).collect::<Vec<_>>(), [8, 3, 8, 5]);
        assert_eq!(cell(&module, 3, 0, 0).note, 53);
        // The channels' pans go in the volume column, their effect
        // columns being taken by the cells' own effects and by channel
        // volumes, which these rules have no effect for.
        let panned = |pan| Cell { vol_cmd: VolCmd::Panning, vol: pan, ..Cell::default() };
        assert_eq!(cell(&module, 2, 0, 0), Cell { note: 49, instrument: 1, effect: 12, param: 40, ..panned(16) });
        assert_eq!(cell(&module, 2, 0, 1), Cell { note: 61, instrument: 17, effect: 0, param: 0x37, ..panned(48) });
        assert_eq!(cell(&module, 2, 0, 2), panned(48));
        assert_eq!(cell(&module, 2, 0, 3), panned(16));
        // The block's other use is left as it was.
        assert_eq!(cell(&module, 0, 0, 0), Cell { note: 49, instrument: 1, effect: 12, param: 40, ..Cell::default() });
        assert_eq!(cell(&module, 0, 0, 2), Cell::default());
        // The second song's first block is its own already.
        assert_eq!(cell(&module, 3, 0, 0), Cell { note: 53, instrument: 1, ..panned(16) });
        assert_eq!(module.warnings, ["The file holds 2 songs: only the first is played"]);
    }

    #[test]
    fn effects_that_share_a_cell() {
        // One of two effects moves to the volume column if it can.
        let mut entry = Entry::default();
        entry.fill_in((Fx::VolumeSlide, 0x02), (Fx::Volume, 40));
        assert_eq!((entry.vol_cmd, entry.vol, entry.fx, entry.param), (Vol::SlideDown, 2, Fx::Volume, 40));
        let mut entry = Entry::default();
        entry.fill_in((Fx::Tempo, 0x80), (Fx::Volume, 40));
        assert_eq!((entry.vol_cmd, entry.vol, entry.fx, entry.param), (Vol::Volume, 40, Fx::Tempo, 0x80));
        let mut entry = Entry::default();
        entry.fill_in((Fx::PositionJump, 3), (Fx::VolumeSlide, 0x30));
        assert_eq!((entry.vol_cmd, entry.vol, entry.fx, entry.param), (Vol::SlideUp, 3, Fx::PositionJump, 3));
        // If neither can, the weightier one stays.
        let mut entry = Entry::default();
        entry.fill_in((Fx::Tempo, 7), (Fx::ExtraParam, 0x80));
        assert_eq!((entry.vol_cmd, entry.fx, entry.param), (Vol::None, Fx::Tempo, 7));
        // A sample offset can stay, coarsely, beside a lighter effect.
        let mut entry = Entry::default();
        entry.fill_in((Fx::Offset, 0x80), (Fx::Extended, 0x93));
        assert_eq!((entry.vol_cmd, entry.vol, entry.fx), (Vol::Offset, 4, Fx::Extended));
        let mut entry = Entry::default();
        entry.fill_in((Fx::Offset, 0x80), (Fx::PatternBreak, 0));
        assert_eq!((entry.vol_cmd, entry.fx), (Vol::None, Fx::PatternBreak));
        // A volume slide beside a bare vibrato is one effect.
        assert_eq!(combine((Fx::VolumeSlide, 0x20), (Fx::Vibrato, 0)), Some((Fx::VibratoVol, 0x20)));
        assert_eq!(combine((Fx::TonePortaVol, 0), (Fx::VolumeSlide, 0x03)), Some((Fx::TonePortaVol, 0x03)));
        assert_eq!(combine((Fx::VolumeSlide, 0x20), (Fx::Vibrato, 0x41)), None);

        // An effect written into a full row goes to the row before.
        let full = Entry { fx: Fx::Volume, param: 1, ..Entry::default() };
        let mut block = Block { rows: 2, cells: vec![Entry::default(), Entry::default(), full, full] };
        let writer = |param| Writer { fx: Fx::PositionJump, param, row: 1, channel: None, forwards: false };
        assert!(block.write_effect(2, writer(5)));
        assert_eq!((block.cells[0].fx, block.cells[0].param), (Fx::PositionJump, 5));
        // Once it is there, it is not written again.
        assert!(block.write_effect(2, writer(6)));
        assert_eq!((block.cells[0].param, block.cells[1].fx), (5, Fx::None));
        // A panning effect in the way moves to the volume column.
        let mut block = Block { rows: 1, cells: vec![Entry { fx: Fx::Panning, param: 192, ..Entry::default() }] };
        assert!(block.write_effect(1, Writer { fx: Fx::ChannelVolume, param: 9, row: 0, channel: Some(0), forwards: true }));
        assert_eq!((block.cells[0].vol_cmd, block.cells[0].vol, block.cells[0].fx), (Vol::Panning, 48, Fx::ChannelVolume));
        assert!(!block.write_effect(1, Writer { fx: Fx::Speed, param: 3, row: 0, channel: Some(0), forwards: true }));
    }

    #[test]
    fn truncated_files() {
        let whole = mmd0().build();
        // Sample data cut short: silence in its place.
        let data = whole.windows(4).position(|window| window == [1, 2, 3, 4]).unwrap();
        assert_eq!(data + 8, whole.len());
        let module = load(&whole[..data + 5]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0, 0, 0]);
        assert_eq!(module.samples[0].loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!(module.patterns.len(), 2);
        assert_eq!(cell(&module, 0, 0, 0).note, 49);

        // A file that ends before what its header points at.
        let table = be32(&whole, 24) as usize;
        assert_eq!(load(&whole[..table - 1]).unwrap_err(), LoadError::Truncated);
        assert_eq!(load(&whole[..HEADER_SIZE]).unwrap_err(), LoadError::Truncated);
        assert_eq!(load(&whole[..20]).unwrap_err(), LoadError::Truncated);
        assert_eq!(load(&whole[..3]).unwrap_err(), LoadError::NotThisFormat);
        // The instrument table cut short: no instrument has any data.
        let module = load(&whole[..table + 6]).unwrap();
        assert_eq!(module.samples.len(), 2);
        assert!(module.samples.iter().all(|sample| sample.data.is_empty()));
        assert_eq!(module.samples[0].name, "lead");
        // A multi-octave instrument cut short keeps its octaves apart;
        // a stereo one, its channels.
        let octaves = TestSample { kind: 2, data: (1..=28).collect(), volume: 64, ..TestSample::default() };
        let stereo = TestSample { kind: TYPE_STEREO, data: vec![1, 2, 3, 4, 5, 6], volume: 64, ..TestSample::default() };
        let song = TestSong { orders: vec![0], ..TestSong::default() };
        let whole = TestFile { version: 1, songs: vec![song.clone()], samples: vec![octaves] }.build();
        let module = load(&whole[..whole.len() - 14]).unwrap();
        assert_eq!(module.samples.iter().map(|sample| sample.data.len()).collect::<Vec<_>>(), [4, 8, 16]);
        assert_eq!(module.samples[1].data[..2], [0x500, 0x600]);
        assert_eq!(module.samples[2].data, [0xD00, 0xE00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let whole = TestFile { version: 1, songs: vec![song], samples: vec![stereo] }.build();
        let module = load(&whole[..whole.len() - 2]).unwrap();
        assert_eq!((&module.samples[0].data[..], &module.samples[0].right[..]), (&[0x100, 0x200, 0x300][..], &[0x400, 0, 0][..]));
        // Whatever the length, loading ends in a module or an error.
        for file in [mmd0().build(), mmd1().build()] {
            let table = be32(&file, 24) as usize;
            for length in 0..file.len() {
                assert_eq!(load(&file[..length]).is_ok(), length >= table, "{length}");
            }
        }
        // Blocks that are not there read as empty.
        let mut file = mmd1().build();
        let blocks = be32(&file, 16) as usize;
        let length = file.len();
        put32(&mut file, blocks, length - 6);
        let module = load(&file).unwrap();
        assert_eq!(module.patterns.len(), 2);
        assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == pattern.rows * module.channels));
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(load(&[]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0; 4000]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"MMD4 and so on, for more than a header's worth of bytes...").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"MED\x05 was never written").unwrap_err(), LoadError::NotThisFormat);
        let mut seed = 1u32;
        let mut noise: Vec<u8> = (0..4000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        assert_eq!(load(&noise).unwrap_err(), LoadError::NotThisFormat);
        // The signature alone is not enough.
        noise[..4].copy_from_slice(b"MMD1");
        assert!(load(&noise).is_err());
        // Offsets that point back into the header.
        let mut file = mmd0().build();
        put32(&mut file, 8, 10);
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // More instruments than there can be.
        let mut file = mmd0().build();
        let song = be32(&file, 8) as usize + SAMPLE_HEADERS * SAMPLE_HEADER_SIZE;
        file[song + 283] = 64;
        assert!(matches!(load(&file), Err(LoadError::Invalid(_))));
    }

    #[test]
    fn absurd_sizes_are_bounded() {
        // A thousand blocks, every one of them the same enormous block
        // that the file does not really hold.
        let mut file = mmd1();
        file.songs[0].blocks = vec![TestBlock { tracks: 4, rows: 1, cells: Vec::new() }; 1000];
        let mut bytes = file.build();
        let table = be32(&bytes, 16) as usize;
        let huge = bytes.len();
        bytes.extend([0, 64, 0x0F, 0xFF, 0, 0, 0, 0]);
        for block in 0..1000 {
            put32(&mut bytes, table + 4 * block, huge);
        }
        let module = load(&bytes).unwrap();
        assert_eq!(module.channels, 64);
        let cells: usize = module.patterns.iter().map(|pattern| pattern.cells.len()).sum();
        assert!(cells <= MAX_CELLS, "{cells}");
        assert_eq!(module.patterns.len(), MAX_CELLS / (4096 * 64));
        assert!(module.patterns.iter().all(|pattern| pattern.rows == 4096 && pattern.cells.len() == 4096 * 64));
        assert!(module.warnings.iter().any(|warning| warning.starts_with("Too much pattern data")));
        // Orders that name the blocks left out are passed over by the player.
        assert_eq!(module.orders, [1, 0]);

        // Samples that claim four gigabytes each get only so much silence
        // between them.
        let mut file = mmd0();
        file.samples[1] = file.samples[0].clone();
        let mut bytes = file.build();
        let table = be32(&bytes, 24) as usize;
        for sample in 0..2 {
            let at = be32(&bytes, table + 4 * sample) as usize;
            put32(&mut bytes, at, 0xFFFF_FFFF);
        }
        let module = load(&bytes).unwrap();
        let frames: usize = module.samples.iter().map(|sample| sample.data.len()).sum();
        assert!(frames > MAX_PADDING && frames <= MAX_PADDING + bytes.len(), "{frames}");
        // The first has used the allowance up: the second is what the file has of it.
        assert_eq!(module.samples[1].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, -0x100, -0x8000]);
        for sample in &module.samples {
            assert!(sample.loop_.end as usize <= sample.data.len());
        }
    }
}
