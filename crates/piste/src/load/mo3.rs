//! Un4seen MO3 (`.mo3`): a module with its song data packed and its
//! samples packed one by one, losslessly or as MP3 or Ogg Vorbis.
//!
//! The file is a signature, a version, the unpacked size of the song data
//! and then that data, packed with an LZ scheme. Unpacked, it is one
//! already-unified description of an IT, XM, S3M, MOD or MTM song: title
//! and message, a fixed header, the order list, patterns as lists of
//! shared tracks, instruments and sample headers, and a few optional
//! chunks. The sample data follows the packed song data in the file.
//!
//! Lossless samples (stored, delta-coded or delta-predicted) are decoded.
//! MP3 and Ogg Vorbis samples would need those codecs: they load as
//! silence, with a warning.

use crate::load::reader::{Pcm, Reader, decode_text};
use crate::load::unpack::MAX_UNPACKED;
use crate::load::{LoadError, Result};
use crate::module::{
    AutoVibrato, Cell, ChannelSetting, DuplicateAction, DuplicateCheck, Envelope, EnvelopePoint, Format, Instrument,
    Loop, LoopKind, Macros, Module, NOTE_CUT, NOTE_FADE, NOTE_MAX, NOTE_OFF, NewNoteAction, ORDER_END, ORDER_SKIP, Pattern,
    Sample, VolCmd,
};
use crate::quirks::Quirk;

const SIGNATURE: &[u8] = b"MO3";
const MAX_VERSION: u8 = 5;
const HEADER_SIZE: usize = 422;
const INSTRUMENT_SIZE: usize = 826;
const ENVELOPE_POINTS: usize = 25;

const MAX_CHANNELS: usize = 192;
const MAX_INSTRUMENTS: usize = 255;
const MAX_SAMPLES: usize = 3999;
/// Order entries are bytes, so no more patterns than this can be played.
const MAX_PATTERNS: usize = 256;
const MAX_ROWS: usize = 1024;
/// Rows of a pattern that is not loaded.
const DEFAULT_ROWS: usize = 64;
/// Cells in all patterns together; patterns past this are left empty.
const MAX_TOTAL_CELLS: usize = 8 << 20;
/// A track cannot be longer: 65535 rows of 15 events at most.
const MAX_TRACK_LEN: usize = 0x20_0000;
/// Track bytes read to fill all patterns together. Far more than any song
/// needs, and little enough to take no time.
const MAX_TRACK_BYTES: usize = 64 << 20;

// Song flags.
const SONG_LINEAR_SLIDES: u32 = 0x0001;
const SONG_IS_S3M: u32 = 0x0002;
const SONG_FAST_SLIDES: u32 = 0x0004;
const SONG_IS_MTM: u32 = 0x0008;
const SONG_AMIGA_LIMITS: u32 = 0x0010;
const SONG_IS_MOD: u32 = 0x0080;
const SONG_IS_IT: u32 = 0x0100;
const SONG_INSTRUMENT_MODE: u32 = 0x0200;
/// Set when the IT file did *not* have "compatible Gxx".
const SONG_NOT_COMPATIBLE_GXX: u32 = 0x0400;
/// Set when the IT file did *not* have "old effects".
const SONG_NOT_OLD_EFFECTS: u32 = 0x0800;
const SONG_MODPLUG_MODE: u32 = 0x1_0000;
const SONG_VBLANK: u32 = 0x8_0000;
const SONG_HAS_PLUGINS: u32 = 0x10_0000;

// Sample flags.
const SAMPLE_16BIT: u16 = 0x0001;
const SAMPLE_LOOP: u16 = 0x0010;
const SAMPLE_PING_PONG: u16 = 0x0020;
const SAMPLE_SUSTAIN: u16 = 0x0100;
const SAMPLE_SUSTAIN_PING_PONG: u16 = 0x0200;
const SAMPLE_STEREO: u16 = 0x0400;
const SAMPLE_PACKING_MASK: u16 = 0xF000;
const PACKING_NONE: u16 = 0;
const PACKING_MPEG: u16 = 0x1000;
const PACKING_DELTA: u16 = 0x2000;
const PACKING_OGG: u16 = 0x3000;
const PACKING_DELTA_PREDICTION: u16 = 0x4000;
const PACKING_SHARED_OGG: u16 = 0x7000;
const PACKING_OPL: u16 = 0x8000;

// Envelope flags.
const ENVELOPE_ENABLED: u8 = 0x01;
const ENVELOPE_SUSTAIN: u8 = 0x02;
const ENVELOPE_LOOP: u8 = 0x04;
const ENVELOPE_FILTER: u8 = 0x10;
const ENVELOPE_CARRY: u8 = 0x20;

/// The tone portamento speeds Impulse Tracker's volume column can name.
const VOLUME_COLUMN_PORTAMENTO: [u8; 10] = [0x00, 0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x60, 0x80, 0xFF];

/// The kind of song the file was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    It,
    S3m,
    Mod,
    Mtm,
    Xm,
}

impl Origin {
    fn format(self) -> Format {
        match self {
            Origin::It => Format::It,
            Origin::S3m => Format::S3m,
            // MultiTracker is a ProTracker relative; its files play by
            // those rules here.
            Origin::Mod | Origin::Mtm => Format::Mod,
            Origin::Xm => Format::Xm,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Origin::It => "Impulse Tracker",
            Origin::S3m => "Scream Tracker 3",
            Origin::Mod => "ProTracker",
            Origin::Mtm => "MultiTracker",
            Origin::Xm => "FastTracker 2",
        }
    }
}

// ---------------------------------------------------------------------
// The bit stream
// ---------------------------------------------------------------------

/// The stream both packers use: bytes, some of which are batches of eight
/// control bits. A batch is fetched from wherever the stream has got to
/// when a control bit is wanted and the last batch is used up.
struct Stream<'a> {
    data: &'a [u8],
    pos: usize,
    /// The unused bits of the current batch, above a marker bit.
    control: u16,
}

impl<'a> Stream<'a> {
    fn new(data: &'a [u8]) -> Stream<'a> {
        Stream { data, pos: 0, control: 0 }
    }

    fn byte(&mut self) -> Result<u8> {
        let byte = *self.data.get(self.pos).ok_or(LoadError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn bit(&mut self) -> Result<u32> {
        self.control <<= 1;
        if self.control & 0xFF == 0 {
            // Only the marker was left: a new batch, with a marker under it.
            self.control = (self.byte()? as u16) << 1 | 1;
        }
        let bit = self.control >> 8 & 1;
        self.control &= 0xFF;
        Ok(bit as u32)
    }

    /// A number in bit pairs: a digit, then whether another digit follows.
    /// The digits extend `start`.
    fn number(&mut self, start: usize) -> Result<usize> {
        let mut value = start;
        loop {
            value = value << 1 | self.bit()? as usize;
            // Nothing this large is a valid length or offset; stopping
            // here also keeps the shift from overflowing.
            if value > MAX_UNPACKED {
                return Err(LoadError::Invalid("MO3 packed data"));
            }
            if self.bit()? == 0 {
                return Ok(value);
            }
        }
    }
}

/// Unpacks the song data: exactly `size` bytes. Also returns how many
/// bytes of `packed` that took.
fn unpack_song(packed: &[u8], size: usize) -> Result<(Vec<u8>, usize)> {
    let mut stream = Stream::new(packed);
    // Grown as data arrives, so the declared size alone reserves little.
    let mut out: Vec<u8> = Vec::with_capacity(size.min(packed.len().saturating_mul(2)));
    if size > 0 {
        out.push(stream.byte()?);
    }
    // How far back the last copy reached; a copy can reuse it.
    let mut distance = 0usize;
    while out.len() < size {
        if stream.bit()? == 0 {
            out.push(stream.byte()?);
            continue;
        }
        // 2 means "the same distance again"; anything more is the new
        // distance's high bits plus 3, and its low byte follows.
        let code = stream.number(1)?;
        let mut length = 0usize;
        if code >= 3 {
            let high = code - 3;
            if high > MAX_UNPACKED >> 8 {
                return Err(LoadError::Invalid("MO3 packed data copies from before its start"));
            }
            distance = (high << 8 | stream.byte()? as usize) + 1;
            // Far copies are only worth coding when longer.
            length = 1 + (distance > 1280) as usize + (distance > 32000) as usize;
        }
        if distance == 0 || distance > out.len() {
            return Err(LoadError::Invalid("MO3 packed data copies from before its start"));
        }
        length += match stream.bit()? << 1 | stream.bit()? {
            0 => stream.number(1)? + 2,
            short => short as usize,
        };
        if length > size - out.len() {
            return Err(LoadError::Invalid("MO3 packed data overruns its size"));
        }
        let from = out.len() - distance;
        for index in from..from + length {
            let byte = *out.get(index).ok_or(LoadError::Invalid("MO3 packed data copies from before its start"))?;
            out.push(byte);
        }
    }
    Ok((out, stream.pos))
}

/// Unpacks a delta-coded sample: `frames` values for each of `channels`,
/// one channel after the other in the stream. Each value is the difference
/// from the one before it or, with `prediction`, from a guess that carries
/// on the slope of the last two. A stream that ends early leaves the rest
/// silent; the second result says whether it was complete.
///
/// A coded difference is its magnitude with the sign in the lowest bit.
/// Its low `width` bits are stored plainly and what is above them in
/// digit-and-continue pairs; `width` follows the size of the differences.
fn unpack_delta(
    packed: &[u8],
    frames: usize,
    channels: usize,
    bits16: bool,
    prediction: bool,
) -> (Vec<Vec<i16>>, bool) {
    let mut out = vec![vec![0i16; frames]; channels];
    let mut stream = Stream::new(packed);
    let (mask, top_bit) = if bits16 { (0xFFFFu32, 15u32) } else { (0xFF, 7) };
    let sign_extend = |value: u32| if bits16 { value as u16 as i16 as i32 } else { value as u8 as i8 as i32 };
    let (lowest, highest) = if bits16 { (i16::MIN as i32, i16::MAX as i32) } else { (i8::MIN as i32, i8::MAX as i32) };

    // All of this carries over from one channel to the next.
    let mut width: u32 = if bits16 { 8 } else { 4 };
    let mut previous = 0i32;
    let mut predicted = 0i32;
    let mut decode = |stream: &mut Stream| -> Result<i32> {
        let mut code = 0u32;
        // The high part. 16-bit data takes two digits at a time while the
        // differences are small.
        let digits = if bits16 && width < 5 { 2 } else { 1 };
        loop {
            for _ in 0..digits {
                code = (code << 1 | stream.bit()?) & mask;
            }
            if stream.bit()? == 0 {
                break;
            }
        }
        for _ in 0..width {
            code = (code << 1 | stream.bit()?) & mask;
        }
        // The next width: halfway to this code's size.
        let size = if code >= 4 { (2..=top_bit).rev().find(|bit| code >> bit & 1 != 0).unwrap_or(1) } else { 1 };
        width = (width + size) >> 1;

        let magnitude = code >> 1;
        let difference = if code & 1 != 0 { magnitude } else { !magnitude & mask };
        if prediction {
            let value = sign_extend(difference.wrapping_add(predicted as u32) & mask);
            predicted = (value * 2 + (sign_extend(difference) >> 1) - previous).clamp(lowest, highest);
            previous = value;
            Ok(value)
        } else {
            previous = sign_extend(difference.wrapping_add(previous as u32) & mask);
            Ok(previous)
        }
    };

    for channel in &mut out {
        for frame in channel.iter_mut() {
            match decode(&mut stream) {
                Ok(value) => *frame = if bits16 { value as i16 } else { (value << 8) as i16 },
                Err(_) => return (out, false),
            }
        }
    }
    (out, true)
}

// ---------------------------------------------------------------------
// Patterns
// ---------------------------------------------------------------------

/// The effects the track data can name, whatever the song's format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Command {
    #[default]
    None,
    Arpeggio,
    PortaUp,
    PortaDown,
    TonePorta,
    Vibrato,
    TonePortaVol,
    VibratoVol,
    Tremolo,
    Panning,
    Offset,
    VolumeSlide,
    PositionJump,
    Volume,
    PatternBreak,
    Retrigger,
    Speed,
    Tempo,
    Tremor,
    /// ProTracker's `Exy`.
    Extended,
    /// Scream Tracker's `Sxy`.
    Special,
    ChannelVolume,
    ChannelVolSlide,
    GlobalVolume,
    GlobalVolSlide,
    KeyOff,
    FineVibrato,
    Panbrello,
    ExtraFinePorta,
    PanningSlide,
    EnvelopePosition,
    MidiMacro,
}

/// The command a track event code stands for, for the codes that need no
/// special treatment.
fn plain_command(code: u8) -> Command {
    match code {
        0x03 => Command::Arpeggio,
        0x04 => Command::PortaUp,
        0x05 => Command::PortaDown,
        0x08 => Command::TonePortaVol,
        0x09 => Command::VibratoVol,
        0x0A => Command::Tremolo,
        0x0C => Command::Offset,
        0x0D => Command::VolumeSlide,
        0x0E => Command::PositionJump,
        0x11 => Command::Extended,
        0x13 => Command::Tremor,
        0x16 => Command::GlobalVolume,
        0x17 => Command::GlobalVolSlide,
        0x18 => Command::KeyOff,
        0x19 => Command::EnvelopePosition,
        0x1A => Command::PanningSlide,
        0x1C => Command::Retrigger,
        0x21 => Command::Speed,
        0x23 => Command::PortaDown,
        0x24 => Command::PortaUp,
        0x25 => Command::Tremor,
        0x26 => Command::Retrigger,
        0x27 => Command::FineVibrato,
        0x28 => Command::ChannelVolume,
        0x29 => Command::ChannelVolSlide,
        0x2A => Command::PanningSlide,
        0x2B => Command::Special,
        0x2C => Command::Tempo,
        0x2D => Command::GlobalVolSlide,
        0x2E => Command::Panbrello,
        0x2F => Command::MidiMacro,
        // Smooth MIDI macros, OpenMPT's extended parameters and its
        // finetune effects, and the unused XM "W": nothing here plays them.
        _ => Command::None,
    }
}

/// The effect number of a command in the MOD and XM numbering, where
/// there is one.
fn classic_effect(command: Command, param: u8) -> Option<u8> {
    Some(match command {
        Command::Arpeggio => 0,
        Command::PortaUp => 1,
        Command::PortaDown => 2,
        Command::TonePorta => 3,
        Command::Vibrato => 4,
        Command::TonePortaVol => 5,
        Command::VibratoVol => 6,
        Command::Tremolo => 7,
        Command::Panning => 8,
        Command::Offset => 9,
        Command::VolumeSlide => 10,
        Command::PositionJump => 11,
        Command::Volume => 12,
        Command::PatternBreak => 13,
        Command::Extended => 14,
        // One effect, told apart by the parameter.
        Command::Speed if param < 0x20 => 15,
        Command::Tempo if param >= 0x20 => 15,
        Command::GlobalVolume => 16,
        Command::GlobalVolSlide => 17,
        Command::KeyOff => 20,
        Command::EnvelopePosition => 21,
        Command::PanningSlide => 25,
        Command::Retrigger => 27,
        Command::Tremor => 29,
        Command::ExtraFinePorta => 33,
        Command::Panbrello => 34,
        Command::MidiMacro => 35,
        _ => return None,
    })
}

/// The effect number of a command in the S3M and IT numbering (1 is `A`),
/// where there is one.
fn scream_effect(command: Command) -> Option<u8> {
    Some(match command {
        Command::Speed => 1,
        Command::PositionJump => 2,
        Command::PatternBreak => 3,
        Command::VolumeSlide => 4,
        Command::PortaDown => 5,
        Command::PortaUp => 6,
        Command::TonePorta => 7,
        Command::Vibrato => 8,
        Command::Tremor => 9,
        Command::Arpeggio => 10,
        Command::VibratoVol => 11,
        Command::TonePortaVol => 12,
        Command::ChannelVolume => 13,
        Command::ChannelVolSlide => 14,
        Command::Offset => 15,
        Command::PanningSlide => 16,
        Command::Retrigger => 17,
        Command::Tremolo => 18,
        Command::Special => 19,
        Command::Tempo => 20,
        Command::FineVibrato => 21,
        Command::GlobalVolume => 22,
        Command::GlobalVolSlide => 23,
        Command::Panning => 24,
        Command::Panbrello => 25,
        Command::MidiMacro => 26,
        _ => return None,
    })
}

/// A cell being put together from a track's events.
#[derive(Clone, Copy, Default)]
struct Event {
    note: u8,
    instrument: u8,
    vol_cmd: VolCmd,
    vol: u8,
    command: Command,
    param: u8,
}

impl Event {
    fn volume(&mut self, vol_cmd: VolCmd, vol: u8) {
        self.vol_cmd = vol_cmd;
        self.vol = vol;
    }

    fn effect(&mut self, command: Command, param: u8) {
        self.command = command;
        self.param = param;
    }

    /// Applies one two-byte event. The file keeps the volume column and
    /// the effect column in one list; which column an event lands in
    /// depends on the song's kind and on what the cell already holds.
    fn apply(&mut self, origin: Origin, note_offset: u8, code: u8, value: u8) {
        let free = self.vol_cmd == VolCmd::None;
        match code {
            0x01 => {
                self.note = match value {
                    0..=119 => match value + note_offset {
                        note @ 1..=NOTE_MAX => note,
                        _ => 0,
                    },
                    0xFF => NOTE_OFF,
                    0xFE => NOTE_CUT,
                    _ => NOTE_FADE,
                }
            }
            0x02 => self.instrument = value.wrapping_add(1),
            0x06 => {
                let column = match origin {
                    Origin::Xm if free && value & 0x0F == 0 => Some(value >> 4),
                    Origin::It if free => {
                        VOLUME_COLUMN_PORTAMENTO.iter().position(|speed| *speed == value).map(|i| i as u8)
                    }
                    _ => None,
                };
                match column {
                    Some(speed) => self.volume(VolCmd::TonePorta, speed),
                    None => self.effect(Command::TonePorta, value),
                }
            }
            0x07 => {
                if free && value < 10 && origin == Origin::It {
                    self.volume(VolCmd::VibratoDepth, value);
                } else {
                    self.effect(Command::Vibrato, value);
                }
            }
            0x0B => {
                if free && origin == Origin::It && value == 0xFF {
                    self.volume(VolCmd::Panning, 64);
                } else if free
                    && ((origin == Origin::It && value & 0x03 == 0) || (origin == Origin::Xm && value & 0x0F == 0))
                {
                    self.volume(VolCmd::Panning, value / 4);
                } else {
                    self.effect(Command::Panning, value);
                }
            }
            0x0F => {
                if origin != Origin::Mod && free && value <= 64 {
                    self.volume(VolCmd::Volume, value);
                } else {
                    self.effect(Command::Volume, value);
                }
            }
            // The row is in decimal digits except in IT songs; the player
            // reads it the same way, by format.
            0x10 => self.effect(Command::PatternBreak, value),
            0x12 => self.effect(if value < 0x20 { Command::Speed } else { Command::Tempo }, value),
            0x14 | 0x15 => {
                let fine = code == 0x15;
                if value & 0xF0 != 0 {
                    self.volume(if fine { VolCmd::FineUp } else { VolCmd::SlideUp }, value >> 4);
                } else {
                    self.volume(if fine { VolCmd::FineDown } else { VolCmd::SlideDown }, value & 0x0F);
                }
            }
            0x1B => {
                if value & 0xF0 != 0 {
                    self.volume(VolCmd::PanSlideRight, value >> 4);
                } else {
                    self.volume(VolCmd::PanSlideLeft, value & 0x0F);
                }
            }
            0x1D => self.effect(Command::ExtraFinePorta, 0x10 | value),
            0x1E => self.effect(Command::ExtraFinePorta, 0x20 | value),
            0x1F => self.volume(VolCmd::VibratoSpeed, value),
            0x20 => self.volume(VolCmd::VibratoDepth, value),
            0x22 => {
                // S3M and IT's volume slide; after a portamento or vibrato
                // event it turns that into the combined effect.
                self.command = match self.command {
                    Command::TonePorta => Command::TonePortaVol,
                    Command::Vibrato => Command::VibratoVol,
                    _ => Command::VolumeSlide,
                };
                self.param = value;
            }
            0x30 => {
                self.vol = value % 10;
                match value {
                    0..=9 => self.vol_cmd = VolCmd::FineUp,
                    10..=19 => self.vol_cmd = VolCmd::FineDown,
                    20..=29 => self.vol_cmd = VolCmd::SlideUp,
                    30..=39 => self.vol_cmd = VolCmd::SlideDown,
                    _ => {}
                }
            }
            0x31 => self.volume(VolCmd::PortaDown, value),
            0x32 => self.volume(VolCmd::PortaUp, value),
            // OpenMPT's volume column extensions: nothing here plays them.
            0x34 => {}
            _ => self.effect(plain_command(code), value),
        }
    }

    /// S3M and IT have no "set volume" effect: the volume belongs in the
    /// volume column. When an earlier event took that column (a
    /// portamento, vibrato or panning that would fit there), it goes back
    /// to the effect column, where it came from.
    fn volume_to_column(&mut self) {
        let displaced = match (self.vol_cmd, self.vol) {
            (VolCmd::None, _) => Some((Command::None, 0)),
            (VolCmd::TonePorta, speed) => {
                VOLUME_COLUMN_PORTAMENTO.get(speed as usize).map(|speed| (Command::TonePorta, *speed))
            }
            (VolCmd::VibratoDepth, depth) => Some((Command::Vibrato, depth)),
            (VolCmd::Panning, pan) => Some((Command::Panning, if pan >= 64 { 0xFF } else { pan * 4 })),
            _ => None,
        };
        if let Some((command, param)) = displaced {
            self.volume(VolCmd::Volume, self.param.min(64));
            self.effect(command, param);
        }
    }

    fn cell(&self, format: Format) -> Cell {
        let mut event = *self;
        if event.command == Command::Volume && matches!(format, Format::S3m | Format::It) {
            event.volume_to_column();
        }
        let this = &event;
        let mut cell = Cell {
            note: this.note,
            instrument: this.instrument,
            vol_cmd: this.vol_cmd,
            vol: this.vol,
            effect: 0,
            param: 0,
        };
        if cell.vol_cmd == VolCmd::None {
            cell.vol = 0;
        }
        let effect = match format {
            Format::Mod | Format::Xm => classic_effect(this.command, this.param),
            Format::S3m | Format::It => scream_effect(this.command),
        };
        if let Some(effect) = effect {
            cell.effect = effect;
            cell.param = this.param;
        }
        cell
    }
}

/// Lays one track out down a channel of a pattern.
///
/// `budget` is how many more track bytes may be read in all: an entry can
/// repeat for no rows at all, so a damaged track can be long without
/// filling a pattern, and many patterns can name the same track.
fn read_track(
    track: &[u8],
    rows: usize,
    origin: Origin,
    note_offset: u8,
    budget: &mut usize,
    mut set: impl FnMut(usize, Cell),
) {
    let format = origin.format();
    let mut reader = Reader::new(track);
    let mut row = 0;
    while row < rows {
        // Low nibble: events in the cell; high nibble: rows it repeats for.
        let Ok(head) = reader.u8() else { return };
        if head == 0 {
            return;
        }
        let cost = 1 + 2 * (head & 0x0F) as usize;
        if *budget < cost {
            *budget = 0;
            return;
        }
        *budget -= cost;
        let mut event = Event::default();
        for _ in 0..head & 0x0F {
            // Events the track ends inside of read as zeros.
            let code = reader.u8().unwrap_or(0);
            let value = reader.u8().unwrap_or(0);
            event.apply(origin, note_offset, code, value);
        }
        let cell = event.cell(format);
        let end = (row + (head >> 4) as usize).min(rows);
        while row < end {
            if !cell.is_empty() {
                set(row, cell);
            }
            row += 1;
        }
    }
}

// ---------------------------------------------------------------------
// Instruments and samples
// ---------------------------------------------------------------------

/// A NUL-terminated string; the reader is left after the NUL.
fn c_string<'a>(reader: &mut Reader<'a>) -> Result<&'a [u8]> {
    let mut probe = *reader;
    let mut len = 0;
    while probe.u8()? != 0 {
        len += 1;
    }
    let text = reader.bytes(len)?;
    reader.skip(1)?;
    Ok(text)
}

/// Impulse Tracker's MIDI macros, kept as what each sets: a parameter of the
/// filter for `Z00`..`Z7F`, and one with its value for the rest. 0 is none,
/// and with nothing but those the song has no macros of its own.
fn read_macros(raw: &[u8]) -> Option<Macros> {
    let mut macros = Macros { parametric: vec![String::new(); 16], fixed: vec![String::new(); 128] };
    let empty = macros.clone();
    let (parametric, fixed) = raw.split_at(raw.len().min(16));
    for (macro_, target) in macros.parametric.iter_mut().zip(parametric).filter(|(_, target)| **target != 0) {
        *macro_ = format!("F0F0{:02X}z", target - 1);
    }
    for (macro_, pair) in macros.fixed.iter_mut().zip(fixed.chunks_exact(2)).filter(|(_, pair)| pair[1] != 0) {
        *macro_ = format!("F0F0{:02X}{:02X}", pair[1] - 1, pair[0]);
    }
    Some(macros).filter(|macros| *macros != empty && *macros != Macros::default())
}

/// A message: lines end in CR, LF or both.
fn decode_message(bytes: &[u8]) -> String {
    let mut lines = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let line_end = rest.iter().position(|byte| *byte == b'\r' || *byte == b'\n').unwrap_or(rest.len());
        lines.push(decode_text(rest.get(..line_end).unwrap_or(rest)));
        let mut next = line_end + 1;
        if rest.get(line_end) == Some(&b'\r') && rest.get(line_end + 1) == Some(&b'\n') {
            next += 1;
        }
        rest = rest.get(next..).unwrap_or(&[]);
    }
    lines.join("\n").trim_end().to_string()
}

/// One 106-byte envelope. `shift` scales the stored values down: pitch
/// envelopes are stored 32 times finer.
fn read_envelope(reader: &mut Reader, shift: u32, origin: Origin) -> Result<Envelope> {
    let flags = reader.u8()?;
    let count = (reader.u8()? as usize).min(ENVELOPE_POINTS);
    let sustain_start = reader.u8()?;
    let sustain_end = reader.u8()?;
    let loop_start = reader.u8()?;
    let loop_end = reader.u8()?;
    let mut points: Vec<EnvelopePoint> = Vec::with_capacity(count);
    for index in 0..ENVELOPE_POINTS {
        let tick = reader.u16le()?;
        let value = reader.u16le()? as i16;
        if index >= count {
            continue;
        }
        let tick = match points.last() {
            None => 0,
            // Never backwards.
            Some(previous) if tick < previous.tick => previous.tick.saturating_add(1),
            Some(_) => tick,
        };
        points.push(EnvelopePoint { tick, value: (value >> shift).clamp(0, 64) as u8 });
    }

    let mut envelope = Envelope {
        enabled: flags & ENVELOPE_ENABLED != 0 && !points.is_empty(),
        carry: flags & ENVELOPE_CARRY != 0,
        filter: flags & ENVELOPE_FILTER != 0,
        points,
        loop_: None,
        sustain: None,
    };
    if let Some(last) = envelope.points.len().checked_sub(1) {
        let span = |start: u8, end: u8| {
            let end = (end as usize).min(last) as u8;
            (start.min(end), end)
        };
        if flags & ENVELOPE_LOOP != 0 {
            envelope.loop_ = Some(span(loop_start, loop_end));
        }
        if flags & ENVELOPE_SUSTAIN != 0 {
            // FastTracker sustains on a single point.
            let sustain_end = if origin == Origin::Xm { sustain_start } else { sustain_end };
            envelope.sustain = Some(span(sustain_start, sustain_end));
        }
    }
    Ok(envelope)
}

/// One 826-byte instrument, and the automatic vibrato it gives its
/// samples in an XM song.
fn read_instrument(reader: &mut Reader, origin: Origin) -> Result<(Instrument, AutoVibrato)> {
    let mut instrument = Instrument::default();
    let _flags = reader.u32le()?;
    for key in 0..120usize {
        let note = reader.u16le()?;
        // Zero-based in the file; 0xFFFF, "none", wraps to our 0. The
        // keymap holds a byte: samples past 255 cannot be mapped.
        let sample = u8::try_from(reader.u16le()?.wrapping_add(1)).unwrap_or(0);
        if origin == Origin::Xm {
            // 96 keys, from C-1.
            if key < 96
                && let Some(entry) = instrument.keymap.get_mut(key + 12)
            {
                entry.1 = sample;
            }
        } else if let Some(entry) = instrument.keymap.get_mut(key) {
            *entry = (if note < 120 { note as u8 + 1 } else { key as u8 + 1 }, sample);
        }
    }
    instrument.volume_envelope = read_envelope(reader, 0, origin)?;
    instrument.panning_envelope = read_envelope(reader, 0, origin)?;
    instrument.pitch_envelope = read_envelope(reader, 5, origin)?;
    let vibrato = AutoVibrato { waveform: reader.u8()?, sweep: reader.u8()?, depth: reader.u8()?, rate: reader.u8()? };
    // Stored in 1/32768ths of full volume per tick.
    instrument.fadeout = reader.u16le()? as u32 * 2;
    reader.skip(4)?; // MIDI channel, bank, patch, bend
    let global_volume = reader.u8()?;
    if origin == Origin::It {
        instrument.global_volume = global_volume.min(128);
    }
    let panning = reader.u16le()?;
    if panning <= 256 {
        instrument.default_pan = Some(panning.min(255) as u8);
    }
    instrument.new_note_action = match reader.u8()? {
        1 => NewNoteAction::Continue,
        2 => NewNoteAction::Off,
        3 => NewNoteAction::Fade,
        _ => NewNoteAction::Cut,
    };
    instrument.pitch_pan_separation = reader.i8()?;
    instrument.pitch_pan_centre = reader.u8()?;
    instrument.duplicate_check = match reader.u8()? {
        1 => DuplicateCheck::Note,
        2 => DuplicateCheck::Sample,
        3 => DuplicateCheck::Instrument,
        _ => DuplicateCheck::Off,
    };
    instrument.duplicate_action = match reader.u8()? {
        1 => DuplicateAction::Off,
        2 => DuplicateAction::Fade,
        _ => DuplicateAction::Cut,
    };
    instrument.volume_swing = reader.u16le()?.min(100) as u8;
    // Stored four times finer than Impulse Tracker's 0..=64.
    instrument.pan_swing = (reader.u16le()?.min(256) / 4) as u8;
    let cutoff = reader.u8()?;
    let resonance = reader.u8()?;
    instrument.cutoff = (cutoff & 0x80 != 0).then_some(cutoff & 0x7F);
    instrument.resonance = (resonance & 0x80 != 0).then_some(resonance & 0x7F);
    Ok((instrument, vibrato))
}

/// What a sample header says about the sample's data.
struct SampleData {
    flags: u16,
    length: usize,
    /// Positive: bytes of packed data. Negative: the sample has the same
    /// data as the one that many places before it. Zero: stored plainly.
    packed_size: i32,
}

fn sample_loop(enabled: bool, ping_pong: bool, start: u32, end: u32) -> Loop {
    if !enabled || start >= end {
        return Loop::default();
    }
    Loop { kind: if ping_pong { LoopKind::PingPong } else { LoopKind::Forward }, start, end }
}

/// One 41-byte sample header (after the names).
fn read_sample(reader: &mut Reader, origin: Origin, version: u8, hertz: bool) -> Result<(Sample, SampleData)> {
    let name = decode_text(c_string(reader)?);
    let filename = if version >= 5 { decode_text(c_string(reader)?) } else { String::new() };
    let tuning = reader.u32le()?;
    let transpose = reader.i8()?;
    let volume = reader.u8()?;
    let panning = reader.u16le()?;
    let length = reader.u32le()?;
    let loop_start = reader.u32le()?;
    let loop_end = reader.u32le()?;
    let flags = reader.u16le()?;
    let vibrato = AutoVibrato { waveform: reader.u8()?, sweep: reader.u8()?, depth: reader.u8()?, rate: reader.u8()? };
    let global_volume = reader.u8()?;
    let sustain_start = reader.u32le()?;
    let sustain_end = reader.u32le()?;
    let packed_size = reader.u32le()? as i32;
    let _encoder_delay = reader.u16le()?;
    if version >= 5 && flags & SAMPLE_PACKING_MASK == PACKING_SHARED_OGG {
        // Which sample holds the Vorbis header this one shares.
        reader.skip(2)?;
    }

    let mut sample = Sample {
        name,
        filename,
        loop_: sample_loop(flags & SAMPLE_LOOP != 0, flags & SAMPLE_PING_PONG != 0, loop_start, loop_end),
        sustain: sample_loop(
            flags & SAMPLE_SUSTAIN != 0,
            flags & SAMPLE_SUSTAIN_PING_PONG != 0,
            sustain_start,
            sustain_end,
        ),
        c5_speed: 8363,
        volume: volume.min(64),
        global_volume: 64,
        panning: (panning <= 256).then_some(panning.min(255) as u8),
        ..Sample::default()
    };
    match origin {
        Origin::It | Origin::S3m => {
            // A rate in hertz, or (old files with linear slides) a pitch
            // in 1/128ths of a semitone, offset by 1408.
            sample.c5_speed = if hertz {
                tuning
            } else {
                let pitch = (tuning.wrapping_add(1408) as i32) as f64 / 1536.0;
                (8363.0 * pitch.exp2()).round().clamp(0.0, u32::MAX as f64) as u32
            };
            if sample.c5_speed == 0 {
                sample.c5_speed = 8363;
            }
            if origin == Origin::It {
                sample.global_volume = global_volume.min(64);
                // The waveform numbering is Impulse Tracker's own.
                sample.vibrato = vibrato;
            }
        }
        Origin::Xm => {
            // 0..=255 around 128, in 1/128ths of a semitone.
            sample.finetune = (tuning as u8).wrapping_sub(128) as i8;
            sample.relative_note = transpose;
            let pitch = (transpose as f64 * 128.0 + sample.finetune as f64) / 1536.0;
            sample.c5_speed = (8363.0 * pitch.exp2()).round() as u32;
        }
        Origin::Mod | Origin::Mtm => {
            // ProTracker's sixteen finetunes, in eighths of a semitone.
            let stored =
                if origin == Origin::Mod { (tuning as u8).wrapping_sub(128) as i8 / 16 } else { tuning as u8 as i8 };
            sample.finetune = stored.clamp(-8, 7);
            sample.c5_speed = (8363.0 * (sample.finetune as f64 / 96.0).exp2()).round() as u32;
        }
    }
    Ok((sample, SampleData { flags, length: length as usize, packed_size }))
}

// ---------------------------------------------------------------------
// The loader
// ---------------------------------------------------------------------

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Reader::new(data);
    let (Ok(signature), Ok(version), Ok(song_size)) = (file.bytes(3), file.u8(), file.u32le()) else {
        return Err(LoadError::NotThisFormat);
    };
    let song_size = song_size as usize;
    if signature != SIGNATURE || version > MAX_VERSION || song_size <= HEADER_SIZE || song_size >= 0x2000_0000 {
        return Err(LoadError::NotThisFormat);
    }
    if song_size > MAX_UNPACKED {
        return Err(LoadError::Invalid("MO3 song data too large"));
    }

    // Since version 5 the packed song data states its length; before, the
    // samples start wherever unpacking it stopped.
    let (song, samples_at) = if version >= 5 {
        let packed_size = file.u32le()? as usize;
        let packed = file.bytes(packed_size)?;
        (unpack_song(packed, song_size)?.0, file.pos())
    } else {
        let start = file.pos();
        let (song, used) = unpack_song(file.bytes_lenient(usize::MAX), song_size)?;
        (song, start + used)
    };

    let mut warnings: Vec<String> = Vec::new();
    let mut song = Reader::new(&song);
    let title = decode_text(c_string(&mut song)?);
    let message = decode_message(c_string(&mut song)?);

    let channels = song.u8()? as usize;
    let order_count = song.u16le()? as usize;
    let restart = song.u16le()? as usize;
    let pattern_count = song.u16le()? as usize;
    let track_count = song.u16le()? as usize;
    let instrument_count = song.u16le()? as usize;
    let sample_count = song.u16le()? as usize;
    let speed = song.u8()?;
    let tempo = song.u8()?;
    let flags = song.u32le()?;
    let global_volume = song.u8()?;
    let pan_separation = song.u8()?;
    let sample_volume = song.i8()?;
    let channel_volume = song.bytes(64)?;
    let channel_pan = song.bytes(64)?;
    let macros = song.bytes(16 + 256)?;
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(LoadError::Invalid("MO3 channel count out of range"));
    }
    if restart > order_count || instrument_count > MAX_INSTRUMENTS || sample_count > MAX_SAMPLES {
        return Err(LoadError::Invalid("MO3 header"));
    }

    let origin = if flags & SONG_IS_IT != 0 {
        Origin::It
    } else if flags & SONG_IS_S3M != 0 {
        Origin::S3m
    } else if flags & SONG_IS_MOD != 0 {
        Origin::Mod
    } else if flags & SONG_IS_MTM != 0 {
        Origin::Mtm
    } else {
        Origin::Xm
    };
    let format = origin.format();
    let mut module = Module::new(format);
    module.type_name = "mo3".to_string();
    // Whatever the song was saved from, MO3 players pan it plainly.
    module.pan_law = crate::module::PanLaw::Linear;
    module.format_name = format!("Un4seen MO3 v{version} ({})", origin.name());
    module.tracker = format!("MO3 v{version}");
    module.title = title;
    module.message = message;
    module.channels = channels;
    if speed != 0 {
        module.initial_speed = speed as u32;
    }
    if tempo != 0 {
        module.initial_tempo = tempo as u32;
    }
    module.linear_slides = flags & SONG_LINEAR_SLIDES != 0;
    module.amiga_limits = origin == Origin::S3m && flags & SONG_AMIGA_LIMITS != 0;
    module.fast_volume_slides = origin == Origin::S3m && flags & SONG_FAST_SLIDES != 0;
    module.old_effects = origin == Origin::It && flags & SONG_NOT_OLD_EFFECTS == 0;
    module.compatible_gxx = origin == Origin::It && flags & SONG_NOT_COMPATIBLE_GXX == 0;
    module.global_volume = match origin {
        Origin::It => global_volume.min(128),
        Origin::S3m => global_volume.min(64) * 2,
        _ => 128,
    };
    // The mixing level is stored as a gain in steps of 3.1 dB, or below
    // zero as an offset.
    let mix_volume = if sample_volume < 0 {
        sample_volume as i32 + 52
    } else {
        (sample_volume as f64 * 3.1 / 20.0).exp() as i32 + 51
    };
    module.mix_volume = mix_volume.clamp(0, 128) as u8;
    if origin == Origin::Mtm {
        warnings.push("Made from a MultiTracker song: played by ProTracker's rules.".to_string());
    }
    if origin == Origin::Mod && flags & SONG_VBLANK != 0 {
        // Its tempo effects are speeds.
        module.quirks.set(Quirk::VblankTiming);
    }
    if origin == Origin::It {
        module.pan_separation = pan_separation.min(128);
        module.macros = read_macros(macros);
    }

    // The header has settings for 64 channels.
    for channel in 0..channels {
        let mut setting = ChannelSetting::default();
        if origin == Origin::It
            && let Some(volume) = channel_volume.get(channel)
        {
            setting.volume = (*volume).min(64);
        }
        if origin != Origin::Xm
            && let Some(pan) = channel_pan.get(channel)
        {
            match *pan {
                127 => setting.surround = true,
                pan => setting.pan = pan,
            }
        }
        module.channel_settings.push(setting);
    }

    // Orders: MOD and XM have no markers.
    let markers = !matches!(origin, Origin::Mod | Origin::Xm);
    module.orders = song
        .bytes(order_count)?
        .iter()
        .map(|order| match *order {
            0xFF if markers => ORDER_END,
            0xFE if markers => ORDER_SKIP,
            pattern => pattern as u16,
        })
        .collect();
    while module.orders.last() == Some(&ORDER_END) {
        module.orders.pop();
    }
    module.restart = if restart < module.orders.len() { restart } else { 0 };

    // Patterns: for each, a track per channel and a row count; then the
    // tracks themselves.
    let assignments = song.bytes(pattern_count.saturating_mul(channels).saturating_mul(2))?;
    let lengths = song.bytes(pattern_count.saturating_mul(2))?;
    let mut tracks: Vec<&[u8]> = Vec::with_capacity(track_count);
    for _ in 0..track_count {
        let len = song.u32le()? as usize;
        if len >= MAX_TRACK_LEN {
            return Err(LoadError::Invalid("MO3 track too long"));
        }
        tracks.push(song.bytes(len)?);
    }

    let note_offset = match origin {
        Origin::It => 1,
        Origin::Mtm => 14,
        _ => 13,
    };
    if pattern_count > MAX_PATTERNS {
        warnings.push(format!("{pattern_count} patterns; only the first {MAX_PATTERNS} can be played and are kept."));
    }
    let mut assignments = Reader::new(assignments);
    let mut lengths = Reader::new(lengths);
    let mut total_cells = 0usize;
    let mut track_budget = MAX_TRACK_BYTES;
    let mut skipped = 0usize;
    let mut only_amiga_notes = true;
    for _ in 0..pattern_count.min(MAX_PATTERNS) {
        let stored_rows = lengths.u16le()? as usize;
        let pattern_tracks = assignments.bytes(channels * 2)?;
        let fits = (1..=MAX_ROWS).contains(&stored_rows)
            && total_cells.saturating_add(stored_rows.saturating_mul(channels)) <= MAX_TOTAL_CELLS;
        let rows = if fits { stored_rows } else { DEFAULT_ROWS };
        let mut cells = vec![Cell::default(); rows * channels];
        total_cells = total_cells.saturating_add(cells.len());
        if fits {
            for (channel, index) in pattern_tracks.chunks_exact(2).enumerate() {
                let index = index.iter().rev().fold(0usize, |value, byte| value << 8 | *byte as usize);
                let Some(track) = tracks.get(index) else { continue };
                read_track(track, rows, origin, note_offset, &mut track_budget, |row, cell| {
                    only_amiga_notes &= !(1..=NOTE_MAX).contains(&cell.note) || (49..=84).contains(&cell.note);
                    if let Some(slot) = cells.get_mut(row * channels + channel) {
                        *slot = cell;
                    }
                });
            }
        } else {
            skipped += 1;
        }
        module.patterns.push(Pattern { rows, cells });
    }
    if skipped > 0 {
        warnings.push(format!("{skipped} patterns of impossible size left empty."));
    }
    if track_budget == 0 {
        warnings.push("The pattern data is implausibly long; the patterns are incomplete.".to_string());
    }
    if origin == Origin::Mod && channels == 4 && only_amiga_notes {
        module.amiga_limits = true;
    }

    // Instruments. A song in sample mode still stores them.
    module.use_instruments = origin == Origin::Xm || flags & SONG_INSTRUMENT_MODE != 0;
    let mut instrument_vibrato: Vec<AutoVibrato> = Vec::new();
    for _ in 0..instrument_count {
        let name = decode_text(c_string(&mut song)?);
        let filename = if version >= 5 { decode_text(c_string(&mut song)?) } else { String::new() };
        let mut stored = Reader::new(song.bytes(INSTRUMENT_SIZE)?);
        if module.use_instruments {
            let (mut instrument, vibrato) = read_instrument(&mut stored, origin)?;
            instrument.name = name;
            instrument.filename = filename;
            module.instruments.push(instrument);
            instrument_vibrato.push(vibrato);
        }
    }

    // Sample headers.
    let hertz = version >= 5 || flags & SONG_LINEAR_SLIDES == 0;
    let mut sample_data: Vec<SampleData> = Vec::with_capacity(sample_count);
    for _ in 0..sample_count {
        let (sample, data) = read_sample(&mut song, origin, version, hertz)?;
        module.samples.push(sample);
        sample_data.push(data);
    }
    if origin == Origin::Xm {
        // FastTracker's automatic vibrato belongs to the instrument.
        for (instrument, vibrato) in module.instruments.iter().zip(&instrument_vibrato) {
            for (_, sample) in &instrument.keymap {
                if let Some(sample) = (*sample as usize).checked_sub(1).and_then(|index| module.samples.get_mut(index))
                {
                    sample.vibrato = *vibrato;
                }
            }
        }
    }

    // What follows is optional; damage to it loses only itself.
    let saved_with = read_extras(&mut song, flags, channels, origin, &mut module);
    if let Some(version) = saved_with {
        let [a, b, c, d] = version.to_be_bytes();
        module.tracker = format!("{} (OpenMPT {a:x}.{b:02x}.{c:02x}.{d:02x})", module.tracker);
    } else if flags & SONG_MODPLUG_MODE != 0 {
        // Old ModPlug Tracker wrote panning swing four times too large.
        for instrument in &mut module.instruments {
            instrument.pan_swing = instrument.pan_swing.div_ceil(4);
        }
    }

    load_samples(data, samples_at, &sample_data, &mut module, &mut warnings);
    warnings.append(&mut module.warnings);
    module.warnings = warnings;
    Ok(module)
}

/// Reads the plugin data (to step over it) and the chunks after the
/// sample headers. Returns the OpenMPT version that saved the song, if it
/// says.
fn read_extras(song: &mut Reader, flags: u32, channels: usize, origin: Origin, module: &mut Module) -> Option<u32> {
    let mut saved_with = None;
    let mut tracker = String::new();
    let _ = (|| -> Result<()> {
        if flags & SONG_HAS_PLUGINS != 0 && song.remaining() > 0 {
            if song.u8()? & 1 != 0 {
                song.skip(channels * 4)?;
            }
            let mut plugins = 0;
            while song.remaining() > 0 && song.u8()? != 0 {
                let len = song.u32le()? as usize;
                song.skip(len)?;
                plugins += 1;
            }
            if plugins > 0 {
                module.warnings.push("The song uses effect plug-ins, which are not supported.".to_string());
            }
        }
        while song.remaining() >= 8 {
            let id = song.bytes(4)?;
            let len = song.u32le()? as usize;
            let mut chunk = Reader::new(song.bytes(len)?);
            match id {
                b"VERS" => match origin {
                    Origin::Xm => tracker = decode_text(chunk.bytes_lenient(32)),
                    Origin::Mtm => {
                        let version = chunk.u8()?;
                        tracker = format!("MultiTracker {}.{}", version >> 4, version & 0x0F);
                    }
                    _ => {}
                },
                b"PRHI" => {
                    let (beat, measure) = (chunk.u8()?, chunk.u8()?);
                    if beat != 0 {
                        module.rows_per_beat = beat;
                    }
                    if measure != 0 {
                        module.rows_per_measure = measure;
                    }
                }
                b"OMPT" => saved_with = openmpt_properties(chunk.bytes_lenient(len), origin, module),
                _ => {}
            }
        }
        Ok(())
    })();
    if !tracker.is_empty() {
        module.tracker = format!("{} ({tracker})", module.tracker);
    }
    saved_with
}

/// Applies OpenMPT's song properties: a list of tagged little-endian
/// fields after the marker `STPM`. Returns the "last saved with" version,
/// if there is one.
fn openmpt_properties(chunk: &[u8], origin: Origin, module: &mut Module) -> Option<u32> {
    let start = chunk.windows(4).position(|window| window == b"STPM")?;
    let mut reader = Reader::new(chunk.get(start + 4..)?);
    let mut saved_with = None;
    while reader.remaining() >= 6 {
        let Ok(tag) = reader.bytes(4) else { break };
        // A tag is ASCII; anything else is where OpenMPT's own format
        // extensions begin.
        if tag.iter().any(|byte| *byte >= 0x80) || tag.iter().all(|byte| *byte < 0x20) {
            break;
        }
        let Ok(size) = reader.u16le() else { break };
        let Ok(field) = reader.bytes(size as usize) else { break };
        let value = field.iter().take(4).rev().fold(0u32, |value, byte| value << 8 | *byte as u32);
        // The tags read backwards.
        match tag {
            b"VWSL" if value != 0 => saved_with = Some(value),
            b".APS" => module.mix_volume = value.min(128) as u8,
            b".VGD" => module.global_volume = (value / 2).min(128) as u8,
            b"..TD" if value != 0 => module.initial_tempo = value,
            b".BPR" if value != 0 => module.rows_per_beat = value.min(255) as u8,
            b".MPR" if value != 0 => module.rows_per_measure = value.min(255) as u8,
            b"..PR" if origin != Origin::Xm => {
                module.restart = if (value as usize) < module.orders.len() { value as usize } else { 0 }
            }
            b"..MT" if value != 0 => module.warnings.push(
                "The song uses one of OpenMPT's own tempo modes, which is not supported: its speed is off.".to_string(),
            ),
            // 4 and 5 are the modes that mix as the original trackers do.
            b".MMP" if value < 4 => module.warnings.push(
                "The song uses one of OpenMPT's older mixing modes, which is not supported: its volume is off."
                    .to_string(),
            ),
            _ => {}
        }
    }
    saved_with
}

/// Reads every sample's data, which starts at `pos` in the file.
fn load_samples(data: &[u8], pos: usize, headers: &[SampleData], module: &mut Module, warnings: &mut Vec<String>) {
    let mut file = Reader::new(data);
    let mut truncated = file.seek(pos).is_err();
    if truncated {
        let _ = file.seek(data.len());
    }
    let (mut lossy, mut synth, mut unknown, mut damaged, mut dropped) = (0usize, 0usize, 0usize, 0usize, 0usize);
    // Decoded values the whole file may produce. Packed data needs two
    // bits a value, but a sample can also copy another: without a limit a
    // small file could ask for the same large sample thousands of times.
    let mut budget = data.len().saturating_mul(8).saturating_add(1 << 20);

    for (index, header) in headers.iter().enumerate() {
        let bits16 = header.flags & SAMPLE_16BIT != 0;
        let stereo = header.flags & SAMPLE_STEREO != 0;
        let channels = if stereo { 2 } else { 1 };
        let packing = header.flags & SAMPLE_PACKING_MASK;
        let (mut left, mut right) = (Vec::new(), Vec::new());

        if header.packed_size < 0 {
            // The same data as an earlier sample.
            let source = (header.packed_size.unsigned_abs() as usize <= index)
                .then(|| module.samples.get(index - header.packed_size.unsigned_abs() as usize))
                .flatten();
            if let Some(source) = source {
                (left, right) = (source.data.clone(), source.right.clone());
            }
        } else if header.packed_size == 0 {
            if packing == PACKING_NONE && header.length > 0 {
                // Plain little-endian PCM: the left channel's block, then
                // the right's, each `header.length` frames.
                let pcm = Pcm { bits16, ..Pcm::default() };
                let block = pcm.byte_len(header.length);
                let wanted = block.saturating_mul(channels);
                let bytes = file.bytes_lenient(wanted);
                truncated |= bytes.len() < wanted;
                // No longer than the file can hold.
                let frames = header.length.min(bytes.len() / pcm.byte_len(1).max(1));
                left = pcm.decode(bytes, frames).0;
                if stereo {
                    right = pcm.decode(bytes.get(block..).unwrap_or(&[]), frames).0;
                }
            }
        } else {
            let wanted = header.packed_size as usize;
            let packed = file.bytes_lenient(wanted);
            truncated |= packed.len() < wanted;
            match packing {
                PACKING_DELTA | PACKING_DELTA_PREDICTION if header.length > 0 => {
                    // A value takes two bits at the least.
                    let frames = header.length.min(packed.len().saturating_mul(4) / channels);
                    let (mut decoded, complete) =
                        unpack_delta(packed, frames, channels, bits16, packing == PACKING_DELTA_PREDICTION);
                    damaged += !complete as usize;
                    right = if stereo { decoded.pop().unwrap_or_default() } else { Vec::new() };
                    left = decoded.pop().unwrap_or_default();
                }
                PACKING_DELTA | PACKING_DELTA_PREDICTION => {}
                PACKING_MPEG | PACKING_OGG | PACKING_SHARED_OGG => lossy += 1,
                PACKING_OPL => synth += 1,
                _ => unknown += 1,
            }
        }

        let values = left.len() + right.len();
        if values > budget {
            dropped += 1;
            continue;
        }
        budget -= values;
        if let Some(sample) = module.samples.get_mut(index) {
            sample.data = left;
            sample.right = right;
        }
    }

    if lossy > 0 {
        let noun = if lossy == 1 { "sample is" } else { "samples are" };
        warnings.push(format!("{lossy} {noun} stored as MP3 or Ogg Vorbis, which is not supported, and silent."));
    }
    if synth > 0 {
        let noun = if synth == 1 { "sample is an OPL instrument" } else { "samples are OPL instruments" };
        warnings.push(format!("{synth} {noun}, which is not supported, and silent."));
    }
    if unknown > 0 {
        warnings.push(format!("{unknown} samples are packed in an unknown way and silent."));
    }
    if dropped > 0 {
        warnings.push(format!("{dropped} samples left out: together the samples are larger than the file allows."));
    }
    if damaged > 0 {
        warnings.push(format!("{damaged} samples have damaged packed data and are partly silent."));
    }
    if truncated {
        warnings.push("The file is cut short; some samples are missing or incomplete.".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- Writers for the two packed streams --------------------------------

    /// Writes the song-data stream: bytes, with control bits gathered into
    /// bytes placed where the reader will fetch them.
    #[derive(Default)]
    struct Packer {
        out: Vec<u8>,
        /// Index of the control byte being filled, and bits used in it.
        control: Option<(usize, u32)>,
    }

    impl Packer {
        fn bit(&mut self, bit: bool) {
            let (at, used) = match self.control {
                Some((at, used)) if used < 8 => (at, used),
                _ => {
                    self.out.push(0);
                    (self.out.len() - 1, 0)
                }
            };
            self.out[at] |= (bit as u8) << (7 - used);
            self.control = Some((at, used + 1));
        }

        fn literal(&mut self, byte: u8) {
            if self.out.is_empty() {
                // The first byte has no control bit.
                self.out.push(byte);
            } else {
                self.bit(false);
                self.out.push(byte);
            }
        }

        fn literals(&mut self, bytes: &[u8]) {
            for byte in bytes {
                self.literal(*byte);
            }
        }

        /// A number above 1 in digit-and-continue pairs, without its top bit.
        fn number(&mut self, value: usize) {
            let digits = usize::BITS - 1 - value.leading_zeros();
            for digit in (0..digits).rev() {
                self.bit(value >> digit & 1 != 0);
                self.bit(digit != 0);
            }
        }

        /// A copy of `length` bytes from `distance` back; `None` reuses the
        /// last distance.
        fn copy(&mut self, distance: Option<usize>, length: usize) {
            self.bit(true);
            let mut base = length;
            match distance {
                None => self.number(2),
                Some(distance) => {
                    self.number(((distance - 1) >> 8) + 3);
                    self.out.push((distance - 1) as u8);
                    base -= 1 + (distance > 1280) as usize + (distance > 32000) as usize;
                }
            }
            if base <= 3 {
                self.bit(base & 2 != 0);
                self.bit(base & 1 != 0);
            } else {
                self.bit(false);
                self.bit(false);
                self.number(base - 2);
            }
        }
    }

    /// Stores data as literals only.
    fn stored(data: &[u8]) -> Vec<u8> {
        let mut packer = Packer::default();
        packer.literals(data);
        packer.out
    }

    /// Packs sample values the way `unpack_delta` reads them.
    fn pack_delta(channels: &[Vec<i32>], bits16: bool, prediction: bool) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let (mask, top_bit) = if bits16 { (0xFFFFi32, 15u32) } else { (0xFF, 7) };
        let sign_extend = |value: i32| if bits16 { value as u16 as i16 as i32 } else { value as u8 as i8 as i32 };
        let (lowest, highest) = if bits16 { (-32768, 32767) } else { (-128, 127) };
        let mut width: u32 = if bits16 { 8 } else { 4 };
        let (mut previous, mut predicted) = (0i32, 0i32);
        for channel in channels {
            for &value in channel {
                let base = if prediction { predicted } else { previous };
                let difference = sign_extend((value - base) & mask);
                let code =
                    if difference >= 0 { (difference << 1 | 1) & mask } else { ((-difference - 1) << 1) & mask } as u32;
                let high = code >> width;
                let group = if bits16 && width < 5 { 2 } else { 1 };
                let mut digits = (32 - high.leading_zeros()).max(1);
                digits = digits.div_ceil(group) * group;
                for digit in (0..digits).rev() {
                    bits.push(high >> digit & 1 != 0);
                    if digit % group == 0 {
                        bits.push(digit != 0);
                    }
                }
                for bit in (0..width).rev() {
                    bits.push(code >> bit & 1 != 0);
                }
                let size =
                    if code >= 4 { (2..=top_bit).rev().find(|bit| code >> bit & 1 != 0).unwrap_or(1) } else { 1 };
                width = (width + size) >> 1;
                if prediction {
                    predicted = (value * 2 + (difference >> 1) - previous).clamp(lowest, highest);
                }
                previous = value;
            }
        }
        let mut out = vec![0u8; bits.len().div_ceil(8)];
        for (index, bit) in bits.iter().enumerate() {
            out[index / 8] |= (*bit as u8) << (7 - index % 8);
        }
        out
    }

    // -- A minimal file writer ---------------------------------------------

    struct TestSample {
        name: &'static str,
        tuning: u32,
        length: u32,
        flags: u16,
        packed_size: i32,
        /// What goes into the sample area of the file.
        data: Vec<u8>,
    }

    impl TestSample {
        fn new(name: &'static str, length: u32, flags: u16, packed_size: i32, data: Vec<u8>) -> TestSample {
            TestSample { name, tuning: 22050, length, flags, packed_size, data }
        }
    }

    struct TestFile {
        version: u8,
        flags: u32,
        channels: u8,
        orders: Vec<u8>,
        /// Row count and a track index per channel.
        patterns: Vec<(u16, Vec<u16>)>,
        tracks: Vec<Vec<u8>>,
        instruments: Vec<(&'static str, Vec<u8>)>,
        samples: Vec<TestSample>,
        chunks: Vec<u8>,
    }

    impl TestFile {
        fn new(flags: u32) -> TestFile {
            TestFile {
                version: 5,
                flags,
                channels: 2,
                orders: vec![0, 1, 0xFE, 0xFF],
                patterns: vec![(4, vec![0, 1]), (2, vec![1, 9])],
                tracks: vec![Vec::new(), Vec::new()],
                instruments: Vec::new(),
                samples: Vec::new(),
                chunks: Vec::new(),
            }
        }

        fn song(&self) -> Vec<u8> {
            let mut out = b"test song\0line one\rline two\0".to_vec();
            out.push(self.channels);
            for value in [
                self.orders.len(),
                1,
                self.patterns.len(),
                self.tracks.len(),
                self.instruments.len(),
                self.samples.len(),
            ] {
                out.extend_from_slice(&(value as u16).to_le_bytes());
            }
            out.extend_from_slice(&[3, 140]); // speed, tempo
            out.extend_from_slice(&self.flags.to_le_bytes());
            out.extend_from_slice(&[100, 96, 0]); // global volume, separation, sample volume
            let mut channel_volume = [64u8; 64];
            channel_volume[1] = 32;
            out.extend_from_slice(&channel_volume);
            let mut channel_pan = [128u8; 64];
            channel_pan[0] = 0;
            channel_pan[1] = 127;
            out.extend_from_slice(&channel_pan);
            // SF1 is for the resonance; Z80 puts the cutoff at 0x40.
            let mut macros = [0u8; 16 + 256];
            (macros[0], macros[1], macros[16], macros[17]) = (1, 2, 0x40, 1);
            out.extend_from_slice(&macros);
            out.extend_from_slice(&self.orders);
            for (_, tracks) in &self.patterns {
                for track in tracks {
                    out.extend_from_slice(&track.to_le_bytes());
                }
            }
            for (rows, _) in &self.patterns {
                out.extend_from_slice(&rows.to_le_bytes());
            }
            for track in &self.tracks {
                out.extend_from_slice(&(track.len() as u32).to_le_bytes());
                out.extend_from_slice(track);
            }
            for (name, body) in &self.instruments {
                out.extend_from_slice(name.as_bytes());
                out.push(0);
                if self.version >= 5 {
                    out.extend_from_slice(b"file.iti\0");
                }
                out.extend_from_slice(body);
            }
            for sample in &self.samples {
                out.extend_from_slice(sample.name.as_bytes());
                out.push(0);
                if self.version >= 5 {
                    out.extend_from_slice(b"file.wav\0");
                }
                out.extend_from_slice(&sample.tuning.to_le_bytes());
                out.extend_from_slice(&[0xFE, 48]); // transpose -2, volume
                out.extend_from_slice(&256u16.to_le_bytes()); // panning
                out.extend_from_slice(&sample.length.to_le_bytes());
                out.extend_from_slice(&1u32.to_le_bytes()); // loop start
                out.extend_from_slice(&3u32.to_le_bytes()); // loop end
                out.extend_from_slice(&sample.flags.to_le_bytes());
                out.extend_from_slice(&[4, 3, 2, 1]); // vibrato
                out.push(50); // global volume
                out.extend_from_slice(&[0; 8]); // sustain
                out.extend_from_slice(&sample.packed_size.to_le_bytes());
                out.extend_from_slice(&[0; 2]);
                if self.version >= 5 && sample.flags & SAMPLE_PACKING_MASK == PACKING_SHARED_OGG {
                    out.extend_from_slice(&(-1i16).to_le_bytes());
                }
            }
            out.extend_from_slice(&self.chunks);
            out
        }

        fn build(&self) -> Vec<u8> {
            let song = self.song();
            let packed = stored(&song);
            let mut out = SIGNATURE.to_vec();
            out.push(self.version);
            out.extend_from_slice(&(song.len() as u32).to_le_bytes());
            if self.version >= 5 {
                out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            }
            out.extend_from_slice(&packed);
            for sample in &self.samples {
                out.extend_from_slice(&sample.data);
            }
            out
        }
    }

    fn envelope(flags: u8, points: &[(i16, i16)], sustain: (u8, u8), loop_: (u8, u8)) -> Vec<u8> {
        let mut out = vec![flags, points.len() as u8, sustain.0, sustain.1, loop_.0, loop_.1];
        for index in 0..ENVELOPE_POINTS {
            let (tick, value) = points.get(index).copied().unwrap_or((0, 0));
            out.extend_from_slice(&tick.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        out
    }

    fn instrument_body() -> Vec<u8> {
        let mut out = vec![0; 4];
        for key in 0..120u16 {
            // Every key plays the note above it with sample 2; key 5 has none.
            out.extend_from_slice(&(key + 1).to_le_bytes());
            out.extend_from_slice(&(if key == 5 { 0xFFFFu16 } else { 1 }).to_le_bytes());
        }
        out.extend(envelope(
            ENVELOPE_ENABLED | ENVELOPE_SUSTAIN | ENVELOPE_LOOP,
            &[(0, 64), (10, 32), (5, 0)],
            (1, 2),
            (0, 9),
        ));
        out.extend(envelope(ENVELOPE_CARRY, &[(0, 32)], (0, 0), (0, 0)));
        out.extend(envelope(ENVELOPE_ENABLED | ENVELOPE_FILTER, &[(0, 32 * 32), (8, 64 * 32)], (0, 0), (0, 0)));
        out.extend_from_slice(&[1, 2, 3, 4]); // vibrato
        out.extend_from_slice(&512u16.to_le_bytes()); // fadeout
        out.extend_from_slice(&[0; 4]);
        out.push(96); // global volume
        out.extend_from_slice(&64u16.to_le_bytes()); // panning
        out.extend_from_slice(&[2, 0xF0, 50, 3, 1]); // NNA, PPS, PPC, DCT, DCA
        out.extend_from_slice(&40u16.to_le_bytes()); // volume swing
        out.extend_from_slice(&128u16.to_le_bytes()); // pan swing
        out.extend_from_slice(&[0x80 | 100, 20]); // cutoff, resonance
        assert_eq!(out.len(), INSTRUMENT_SIZE);
        out
    }

    const IT_FLAGS: u32 = SONG_IS_IT | SONG_INSTRUMENT_MODE | SONG_LINEAR_SLIDES | SONG_NOT_OLD_EFFECTS | 0x2_0000;

    fn rich_file() -> TestFile {
        let mut file = TestFile::new(IT_FLAGS);
        file.tracks = vec![
            // Row 0: note, instrument, volume. Rows 1-2: empty. Row 3: speed.
            vec![0x13, 0x01, 60, 0x02, 0, 0x0F, 40, 0x20, 0x11, 0x21, 5, 0],
            // Rows 0-1: portamento that fits the volume column, then a break.
            vec![0x22, 0x06, 0x20, 0x10, 0x16, 0],
        ];
        file.instruments = vec![("lead", instrument_body())];
        let wave: Vec<i32> = vec![0, 5, -3, 100, -128, 127, 2, 2];
        file.samples = vec![
            TestSample::new("plain", 3, 0, 0, vec![1, 0xFF, 0x80]),
            TestSample::new("delta", 8, PACKING_DELTA, 0, pack_delta(&[wave.clone()], false, false)),
            TestSample::new("same", 8, 0, -1, Vec::new()),
            TestSample::new("mp3", 1000, PACKING_MPEG, 4, vec![0xFF, 0xFB, 0, 0]),
            TestSample::new("ogg", 1000, PACKING_SHARED_OGG | SAMPLE_16BIT, 4, b"OggS".to_vec()),
            TestSample::new(
                "stereo",
                2,
                SAMPLE_16BIT | SAMPLE_STEREO | SAMPLE_LOOP | SAMPLE_PING_PONG,
                0,
                vec![1, 0, 2, 0, 3, 0, 4, 0],
            ),
        ];
        for sample in &mut file.samples {
            if sample.packed_size > 0 || sample.flags & SAMPLE_PACKING_MASK == PACKING_DELTA {
                sample.packed_size = sample.data.len() as i32;
            }
        }
        file.chunks = b"PRHI\x02\0\0\0\x08\x20".to_vec();
        file
    }

    // -- Song data unpacking -------------------------------------------------

    #[test]
    fn literals_only() {
        let (out, used) = unpack_song(&stored(b"hello, world"), 12).unwrap();
        assert_eq!(out, b"hello, world");
        // Twelve bytes and two control bytes.
        assert_eq!(used, 14);
        // The unpacker stops at the size it is given.
        assert_eq!(unpack_song(&stored(b"hello, world"), 5).unwrap().0, b"hello");
    }

    #[test]
    fn copies() {
        // "abcabcabcabcX": a copy that overlaps its own output.
        let mut packer = Packer::default();
        packer.literals(b"abc");
        packer.copy(Some(3), 9);
        packer.literal(b'X');
        assert_eq!(unpack_song(&packer.out, 13).unwrap().0, b"abcabcabcabcX");

        // The same distance again, and the short lengths.
        let mut packer = Packer::default();
        packer.literals(b"0123456789");
        packer.copy(Some(10), 2);
        packer.literal(b'-');
        packer.copy(None, 3);
        packer.copy(None, 1);
        packer.copy(Some(1), 2);
        assert_eq!(unpack_song(&packer.out, 19).unwrap().0, b"012345678901-345666");

        // A far copy: distances past 1280 add one to the length.
        let mut data: Vec<u8> = (0..2000u32).map(|i| (i * 7 % 251) as u8).collect();
        let mut packer = Packer::default();
        packer.literals(&data);
        packer.copy(Some(1500), 40);
        data.extend_from_within(500..540);
        assert_eq!(unpack_song(&packer.out, 2040).unwrap().0, data);
    }

    #[test]
    fn corrupt_copies_are_errors() {
        // From before the start of the data.
        let mut packer = Packer::default();
        packer.literals(b"abc");
        packer.copy(Some(4), 3);
        assert_eq!(
            unpack_song(&packer.out, 6),
            Err(LoadError::Invalid("MO3 packed data copies from before its start"))
        );
        // "The same distance" with no copy before it.
        let mut packer = Packer::default();
        packer.literals(b"abc");
        packer.copy(None, 3);
        assert!(matches!(unpack_song(&packer.out, 6), Err(LoadError::Invalid(_))));
        // Longer than what is left to unpack.
        let mut packer = Packer::default();
        packer.literals(b"abc");
        packer.copy(Some(3), 9);
        assert_eq!(unpack_song(&packer.out, 8), Err(LoadError::Invalid("MO3 packed data overruns its size")));
        // A length that never ends.
        let mut endless = vec![b'a', 0xFF];
        endless.extend_from_slice(&[0xFF; 64]);
        assert!(unpack_song(&endless, 1 << 20).is_err());
    }

    #[test]
    fn truncated_song_data_is_an_error() {
        let packed = stored(b"hello, world");
        for len in 0..packed.len() {
            assert_eq!(unpack_song(&packed[..len], 12), Err(LoadError::Truncated), "length {len}");
        }
        let mut packer = Packer::default();
        packer.literals(b"abc");
        packer.copy(Some(3), 9);
        for len in 0..packer.out.len() {
            assert!(unpack_song(&packer.out[..len], 12).is_err(), "length {len}");
        }
    }

    // -- Samples ---------------------------------------------------------------

    fn waves() -> Vec<Vec<i32>> {
        let ramp: Vec<i32> = (0..300).map(|i| (i * 37 % 255) - 127).collect();
        let slow: Vec<i32> = (0..300).map(|i| ((i as f64 / 9.0).sin() * 100.0) as i32).collect();
        let extremes = vec![127, -128, 127, -128, 0, 0, 0, 1, -1, 64, -64];
        vec![ramp, slow, extremes]
    }

    #[test]
    fn delta_samples_round_trip() {
        for prediction in [false, true] {
            for wave in waves() {
                let packed = pack_delta(&[wave.clone()], false, prediction);
                let (out, complete) = unpack_delta(&packed, wave.len(), 1, false, prediction);
                assert!(complete);
                let expected: Vec<i16> = wave.iter().map(|value| (*value << 8) as i16).collect();
                assert_eq!(out, vec![expected], "8 bit, prediction {prediction}");

                let wide: Vec<i32> = wave.iter().map(|value| value * 256 + (value & 0x55)).collect();
                let packed = pack_delta(&[wide.clone()], true, prediction);
                let (out, complete) = unpack_delta(&packed, wide.len(), 1, true, prediction);
                assert!(complete);
                let expected: Vec<i16> = wide.iter().map(|value| *value as i16).collect();
                assert_eq!(out, vec![expected], "16 bit, prediction {prediction}");
            }
        }
    }

    #[test]
    fn stereo_delta_samples_follow_each_other() {
        let left: Vec<i32> = (0..50).map(|i| i * 300 - 7000).collect();
        let right: Vec<i32> = (0..50).map(|i| 9000 - i * 250).collect();
        for prediction in [false, true] {
            let packed = pack_delta(&[left.clone(), right.clone()], true, prediction);
            let (out, complete) = unpack_delta(&packed, 50, 2, true, prediction);
            assert!(complete);
            assert_eq!(out[0], left.iter().map(|value| *value as i16).collect::<Vec<_>>());
            assert_eq!(out[1], right.iter().map(|value| *value as i16).collect::<Vec<_>>());
        }
    }

    #[test]
    fn short_delta_data_is_padded_with_silence() {
        let wave = waves().remove(0);
        let packed = pack_delta(&[wave.clone()], false, false);
        let (out, complete) = unpack_delta(&packed[..packed.len() / 2], wave.len(), 1, false, false);
        assert!(!complete);
        assert_eq!(out[0].len(), wave.len());
        assert_eq!(out[0][0], (wave[0] << 8) as i16);
        assert_eq!(out[0].last(), Some(&0));
        assert_eq!(unpack_delta(&[], 4, 2, true, true), (vec![vec![0; 4]; 2], false));
    }

    // -- Whole files -------------------------------------------------------------

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"MO3").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"IMPM and so on").err(), Some(LoadError::NotThisFormat));
        // A version from the future, and song data too small to be any.
        assert_eq!(load(b"MO3\x06\0\x10\0\0rest").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"MO3\x05\x10\0\0\0rest").err(), Some(LoadError::NotThisFormat));
        // Signature and sizes in order, nothing behind them.
        assert_eq!(load(b"MO3\x05\0\x10\0\0\x08\0\0\0").err(), Some(LoadError::Truncated));
    }

    #[test]
    fn header_orders_and_channels() {
        let module = load(&rich_file().build()).unwrap();
        assert_eq!(module.format, Format::It);
        assert_eq!(module.type_name, "mo3");
        assert_eq!(module.format_name, "Un4seen MO3 v5 (Impulse Tracker)");
        assert_eq!(module.tracker, "MO3 v5");
        assert_eq!(module.title, "test song");
        assert_eq!(module.message, "line one\nline two");
        assert_eq!(module.channels, 2);
        assert_eq!((module.initial_speed, module.initial_tempo), (3, 140));
        assert_eq!((module.global_volume, module.mix_volume), (100, 52));
        assert_eq!(module.pan_separation, 96);
        let macros = module.macros.unwrap();
        assert_eq!((macros.parametric[0].as_str(), macros.parametric[1].as_str()), ("F0F000z", "F0F001z"));
        assert_eq!((macros.fixed[0].as_str(), macros.fixed[1].as_str()), ("F0F00040", ""));
        assert!(module.linear_slides && module.use_instruments);
        // The flags say what the song is *not*.
        assert!(!module.old_effects && module.compatible_gxx);
        // The trailing end marker goes; the skip marker stays.
        assert_eq!(module.orders, [0, 1, ORDER_SKIP]);
        assert_eq!(module.restart, 1);
        assert_eq!((module.rows_per_beat, module.rows_per_measure), (8, 32));
        let settings = &module.channel_settings;
        assert_eq!((settings[0].pan, settings[0].volume, settings[0].surround), (0, 64, false));
        assert_eq!((settings[1].volume, settings[1].surround), (32, true));
    }

    #[test]
    fn patterns_from_tracks() {
        let module = load(&rich_file().build()).unwrap();
        assert_eq!(module.patterns.len(), 2);
        assert_eq!((module.patterns[0].rows, module.patterns[1].rows), (4, 2));
        let cell = |pattern, row, channel| *module.cell(pattern, row, channel).unwrap();
        assert_eq!(
            cell(0, 0, 0),
            Cell { note: 61, instrument: 1, vol_cmd: VolCmd::Volume, vol: 40, effect: 0, param: 0 }
        );
        assert!(cell(0, 1, 0).is_empty() && cell(0, 2, 0).is_empty());
        assert_eq!(cell(0, 3, 0), Cell { effect: 1, param: 5, ..Cell::default() });
        // A tone portamento of 0x20 is the volume column's sixth speed;
        // the break row stays as stored.
        let glide = Cell { vol_cmd: VolCmd::TonePorta, vol: 5, effect: 3, param: 0x16, ..Cell::default() };
        assert_eq!((cell(0, 0, 1), cell(0, 1, 1)), (glide, glide));
        assert!(cell(0, 2, 1).is_empty());
        // The second pattern reuses track 1; its other track does not exist.
        assert_eq!(cell(1, 1, 0), glide);
        assert!(cell(1, 0, 1).is_empty());
    }

    /// The cell a list of events makes in a song of the given kind.
    fn cell_of(origin: Origin, events: &[(u8, u8)]) -> Cell {
        let mut event = Event::default();
        for (code, value) in events {
            event.apply(origin, if origin == Origin::It { 1 } else { 13 }, *code, *value);
        }
        event.cell(origin.format())
    }

    #[test]
    fn event_translation() {
        let effect = |effect, param| Cell { effect, param, ..Cell::default() };
        let column = |vol_cmd, vol| Cell { vol_cmd, vol, ..Cell::default() };

        // Notes: offset by an octave except in IT songs.
        assert_eq!(cell_of(Origin::It, &[(0x01, 0)]).note, 1);
        assert_eq!(cell_of(Origin::Xm, &[(0x01, 0)]).note, 13);
        assert_eq!(cell_of(Origin::Xm, &[(0x01, 119)]).note, 0);
        assert_eq!(cell_of(Origin::It, &[(0x01, 0xFF)]).note, NOTE_OFF);
        assert_eq!(cell_of(Origin::It, &[(0x01, 0xFE)]).note, NOTE_CUT);
        assert_eq!(cell_of(Origin::It, &[(0x01, 200)]).note, NOTE_FADE);
        assert_eq!(cell_of(Origin::It, &[(0x02, 255)]).instrument, 0);

        // XM: one effect for speed and tempo, digits in the break row.
        assert_eq!(cell_of(Origin::Xm, &[(0x12, 6)]), effect(15, 6));
        assert_eq!(cell_of(Origin::Xm, &[(0x12, 125)]), effect(15, 125));
        assert_eq!(cell_of(Origin::Xm, &[(0x10, 0x32)]), effect(13, 0x32));
        assert_eq!(cell_of(Origin::Xm, &[(0x1D, 3)]), effect(33, 0x13));
        assert_eq!(cell_of(Origin::Xm, &[(0x1E, 3)]), effect(33, 0x23));
        assert_eq!(cell_of(Origin::Xm, &[(0x16, 40)]), effect(16, 40));
        assert_eq!(cell_of(Origin::Xm, &[(0x1C, 0x93)]), effect(27, 0x93));
        // XM volume column.
        assert_eq!(cell_of(Origin::Xm, &[(0x06, 0x30)]), column(VolCmd::TonePorta, 3));
        assert_eq!(cell_of(Origin::Xm, &[(0x06, 0x31)]), effect(3, 0x31));
        assert_eq!(cell_of(Origin::Xm, &[(0x0B, 0x80)]), column(VolCmd::Panning, 32));
        assert_eq!(cell_of(Origin::Xm, &[(0x0B, 0x81)]), effect(8, 0x81));
        assert_eq!(cell_of(Origin::Xm, &[(0x14, 0x30)]), column(VolCmd::SlideUp, 3));
        assert_eq!(cell_of(Origin::Xm, &[(0x14, 0x03)]), column(VolCmd::SlideDown, 3));
        assert_eq!(cell_of(Origin::Xm, &[(0x15, 0x03)]), column(VolCmd::FineDown, 3));
        assert_eq!(cell_of(Origin::Xm, &[(0x1B, 0x40)]), column(VolCmd::PanSlideRight, 4));
        assert_eq!(cell_of(Origin::Xm, &[(0x1F, 7)]), column(VolCmd::VibratoSpeed, 7));
        // The column is taken: the second event stays an effect.
        assert_eq!(
            cell_of(Origin::Xm, &[(0x0F, 20), (0x06, 0x30)]),
            Cell { vol_cmd: VolCmd::Volume, vol: 20, effect: 3, param: 0x30, ..Cell::default() }
        );
        // MOD has no volume column.
        assert_eq!(cell_of(Origin::Mod, &[(0x0F, 20)]), effect(12, 20));
        assert_eq!(cell_of(Origin::Mod, &[(0x11, 0xC1)]), effect(14, 0xC1));

        // IT and S3M.
        assert_eq!(cell_of(Origin::It, &[(0x21, 6)]), effect(1, 6));
        assert_eq!(cell_of(Origin::It, &[(0x2C, 125)]), effect(20, 125));
        assert_eq!(cell_of(Origin::S3m, &[(0x2B, 0xB2)]), effect(19, 0xB2));
        assert_eq!(cell_of(Origin::It, &[(0x07, 9)]), column(VolCmd::VibratoDepth, 9));
        assert_eq!(cell_of(Origin::It, &[(0x07, 0x49)]), effect(8, 0x49));
        assert_eq!(cell_of(Origin::S3m, &[(0x07, 9)]), effect(8, 9));
        assert_eq!(cell_of(Origin::It, &[(0x0B, 0xFF)]), column(VolCmd::Panning, 64));
        assert_eq!(cell_of(Origin::It, &[(0x0B, 0x82)]), effect(24, 0x82));
        assert_eq!(cell_of(Origin::It, &[(0x30, 25)]), column(VolCmd::SlideUp, 5));
        assert_eq!(cell_of(Origin::It, &[(0x30, 13)]), column(VolCmd::FineDown, 3));
        assert_eq!(cell_of(Origin::It, &[(0x31, 4)]), column(VolCmd::PortaDown, 4));
        // A volume slide joins the portamento or vibrato before it.
        assert_eq!(cell_of(Origin::S3m, &[(0x06, 0), (0x22, 0x04)]), effect(12, 0x04));
        assert_eq!(cell_of(Origin::S3m, &[(0x07, 0), (0x22, 0x40)]), effect(11, 0x40));
        assert_eq!(cell_of(Origin::S3m, &[(0x22, 0x40)]), effect(4, 0x40));
        // Volume after a portamento that took the volume column: each
        // goes back where an IT file has it.
        assert_eq!(
            cell_of(Origin::It, &[(0x06, 0xFF), (0x0F, 21)]),
            Cell { vol_cmd: VolCmd::Volume, vol: 21, effect: 7, param: 0xFF, ..Cell::default() }
        );
        // Codes nothing here plays leave the cell empty.
        assert!(cell_of(Origin::It, &[(0x35, 1)]).is_empty());
        assert!(cell_of(Origin::It, &[(0x99, 1)]).is_empty());
    }

    #[test]
    fn instruments() {
        let module = load(&rich_file().build()).unwrap();
        assert_eq!(module.instruments.len(), 1);
        let instrument = &module.instruments[0];
        assert_eq!((instrument.name.as_str(), instrument.filename.as_str()), ("lead", "file.iti"));
        assert_eq!(instrument.keymap[0], (2, 2));
        assert_eq!(instrument.keymap[5], (7, 0));
        assert_eq!(instrument.keymap[119], (120, 2));
        assert_eq!(instrument.fadeout, 1024);
        assert_eq!(instrument.global_volume, 96);
        assert_eq!(instrument.default_pan, Some(64));
        assert_eq!(instrument.new_note_action, NewNoteAction::Off);
        assert_eq!((instrument.pitch_pan_separation, instrument.pitch_pan_centre), (-16, 50));
        assert_eq!(instrument.duplicate_check, DuplicateCheck::Instrument);
        assert_eq!(instrument.duplicate_action, DuplicateAction::Off);
        assert_eq!((instrument.volume_swing, instrument.pan_swing), (40, 32));
        assert_eq!((instrument.cutoff, instrument.resonance), (Some(100), None));

        let volume = &instrument.volume_envelope;
        assert!(volume.enabled && !volume.carry);
        // A point that goes backwards is moved just past the one before.
        let ticks: Vec<u16> = volume.points.iter().map(|point| point.tick).collect();
        assert_eq!(ticks, [0, 10, 11]);
        assert_eq!(volume.sustain, Some((1, 2)));
        // The loop end is pulled in to the last point.
        assert_eq!(volume.loop_, Some((0, 2)));
        assert!(!instrument.panning_envelope.enabled && instrument.panning_envelope.carry);
        let pitch = &instrument.pitch_envelope;
        assert!(pitch.enabled && pitch.filter);
        assert_eq!(pitch.points.iter().map(|point| point.value).collect::<Vec<_>>(), [32, 64]);
    }

    #[test]
    fn samples() {
        let module = load(&rich_file().build()).unwrap();
        assert_eq!(module.samples.len(), 6);
        let plain = &module.samples[0];
        assert_eq!((plain.name.as_str(), plain.filename.as_str()), ("plain", "file.wav"));
        assert_eq!(plain.data, [0x0100, -0x0100, -0x8000]);
        assert_eq!((plain.c5_speed, plain.volume, plain.global_volume, plain.panning), (22050, 48, 50, Some(255)));
        assert_eq!(plain.vibrato, AutoVibrato { waveform: 4, sweep: 3, depth: 2, rate: 1 });
        assert_eq!(plain.loop_, Loop::default());

        let expected: Vec<i16> = [0, 5, -3, 100, -128, 127, 2, 2].iter().map(|value| value << 8).collect();
        assert_eq!(module.samples[1].data, expected);
        // The duplicate has the data of the sample before it.
        assert_eq!(module.samples[2].data, expected);
        // Lossy samples are empty, and counted in one warning.
        assert!(module.samples[3].data.is_empty() && module.samples[4].data.is_empty());
        assert_eq!(module.warnings, ["2 samples are stored as MP3 or Ogg Vorbis, which is not supported, and silent."]);
        // Plain stereo: the left block, then the right.
        let stereo = &module.samples[5];
        assert_eq!((stereo.data.as_slice(), stereo.right.as_slice()), ([1, 2].as_slice(), [3, 4].as_slice()));
        assert_eq!(stereo.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 3 });
    }

    #[test]
    fn older_versions_find_samples_after_the_song_data() {
        let mut file = rich_file();
        file.version = 3;
        let module = load(&file.build()).unwrap();
        assert_eq!(module.tracker, "MO3 v3");
        assert_eq!(module.instruments[0].filename, "");
        assert_eq!(module.samples[0].data, [0x0100, -0x0100, -0x8000]);
        assert_eq!(module.samples[5].right, [3, 4]);
    }

    #[test]
    fn other_origins() {
        // XM: instruments always, FastTracker's key range, its vibrato.
        let mut file = rich_file();
        file.flags = SONG_LINEAR_SLIDES | 0x2_0000;
        file.orders = vec![0, 0xFF];
        file.samples[0].tuning = 128 + 16;
        file.chunks = b"VERS\x04\0\0\0FT2 ".to_vec();
        let module = load(&file.build()).unwrap();
        assert_eq!(module.format, Format::Xm);
        assert_eq!(module.tracker, "MO3 v5 (FT2)");
        assert_eq!(module.orders, [0, 0xFF]);
        assert!(module.use_instruments);
        let instrument = &module.instruments[0];
        assert_eq!(
            (instrument.keymap[11], instrument.keymap[12], instrument.keymap[107]),
            ((12, 0), (13, 2), (108, 2))
        );
        assert_eq!(instrument.volume_envelope.sustain, Some((1, 1)));
        assert_eq!(instrument.global_volume, 128);
        assert_eq!((module.samples[0].finetune, module.samples[0].relative_note), (16, -2));
        // Sample 2 is the one the instrument maps.
        assert_eq!(module.samples[1].vibrato, AutoVibrato { waveform: 1, sweep: 2, depth: 3, rate: 4 });
        assert_eq!(module.samples[0].vibrato, AutoVibrato::default());
        assert_eq!(module.channel_settings[1], ChannelSetting::default());
        assert_eq!(module.global_volume, 128);

        // MOD: samples only, ProTracker finetunes.
        let mut file = rich_file();
        file.flags = SONG_IS_MOD | 0x2_0000;
        file.samples[0].tuning = 128 - 32;
        let module = load(&file.build()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert!(!module.use_instruments && module.instruments.is_empty());
        assert_eq!((module.samples[0].finetune, module.samples[0].c5_speed), (-2, 8243));
        // A note outside the Amiga's three octaves: no Amiga limits.
        assert!(!module.amiga_limits);

        // S3M: sample mode, its two flags, the volume scale.
        let mut file = rich_file();
        file.flags = SONG_IS_S3M | SONG_FAST_SLIDES | SONG_AMIGA_LIMITS | 0x2_0000;
        let module = load(&file.build()).unwrap();
        assert_eq!(module.format, Format::S3m);
        assert!(module.fast_volume_slides && module.amiga_limits && !module.use_instruments);
        assert_eq!(module.global_volume, 128);
        assert_eq!(module.samples[0].global_volume, 64);
    }

    #[test]
    fn openmpt_properties_are_applied() {
        let mut file = rich_file();
        let mut chunk = b"junkSTPM".to_vec();
        for (tag, value) in [(b".APS", 100u32), (b".VGD", 128), (b"VWSL", 0x0129_1000), (b"..TD", 99)] {
            chunk.extend_from_slice(tag);
            chunk.extend_from_slice(&4u16.to_le_bytes());
            chunk.extend_from_slice(&value.to_le_bytes());
        }
        file.chunks = b"OMPT".to_vec();
        file.chunks.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        file.chunks.extend_from_slice(&chunk);
        let module = load(&file.build()).unwrap();
        assert_eq!(module.tracker, "MO3 v5 (OpenMPT 1.29.10.00)");
        assert_eq!((module.mix_volume, module.global_volume, module.initial_tempo), (100, 64, 99));
    }

    #[test]
    fn impossible_sizes_do_not_allocate() {
        // A sample that claims a gigabyte of plain data that is not there.
        let mut file = rich_file();
        file.samples[5].length = 1 << 30;
        let module = load(&file.build()).unwrap();
        // Its eight bytes are four frames of the left channel.
        assert_eq!(module.samples[5].data, [1, 2, 3, 4]);
        assert_eq!(module.samples[5].right, [0, 0, 0, 0]);
        assert!(module.warnings.iter().any(|warning| warning.contains("cut short")));
        // A delta sample that claims more than its data could hold.
        let mut file = rich_file();
        file.samples[1].length = 1 << 30;
        let module = load(&file.build()).unwrap();
        assert!(module.samples[1].data.len() <= file.samples[1].data.len() * 4);
        // Patterns of 65535 rows are left empty.
        let mut file = rich_file();
        file.patterns[0].0 = 0xFFFF;
        let module = load(&file.build()).unwrap();
        assert_eq!(module.patterns[0].rows, DEFAULT_ROWS);
        assert!(module.patterns[0].cells.iter().all(Cell::is_empty));
        // Song data that claims to be huge but is not there.
        let mut bytes = rich_file().build();
        bytes[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_le_bytes());
        assert!(load(&bytes).is_err());
    }

    #[test]
    fn copied_samples_cannot_outgrow_the_file() {
        // One large sample and many copies of it: more than a file of
        // this size may unpack to.
        let mut file = rich_file();
        let large = 600_000;
        file.samples = vec![TestSample::new("large", large as u32, 0, 0, vec![1; large])];
        for back in 1..=12 {
            file.samples.push(TestSample::new("copy", large as u32, 0, -back, Vec::new()));
        }
        let module = load(&file.build()).unwrap();
        let loaded = module.samples.iter().filter(|sample| sample.data.len() == large).count();
        assert!((2..12).contains(&loaded), "{loaded} loaded");
        assert!(module.samples.iter().all(|sample| sample.data.is_empty() || sample.data.len() == large));
        assert!(module.warnings.iter().any(|warning| warning.contains("larger than the file allows")));
    }

    #[test]
    fn endless_tracks_are_cut_off() {
        // Entries that repeat for no rows fill nothing: a long track of
        // them, named by many patterns, would take for ever to read.
        let mut file = rich_file();
        let mut track = Vec::new();
        while track.len() < MAX_TRACK_LEN - 64 {
            track.extend_from_slice(&[0x0F; 31]);
        }
        file.tracks = vec![track, vec![0x11, 0x01, 60, 0]];
        file.channels = 1;
        file.patterns = (0..40).map(|_| (64, vec![0])).collect();
        file.patterns.push((64, vec![1]));
        let module = load(&file.build()).unwrap();
        assert_eq!(module.patterns.len(), 41);
        assert!(module.warnings.iter().any(|warning| warning.contains("implausibly long")));
        // What came after the budget ran out is left empty.
        assert!(module.patterns[40].cells.iter().all(Cell::is_empty));
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        for version in [0, 5] {
            let mut file = rich_file();
            file.version = version;
            let bytes = file.build();
            let song_end = bytes.len() - file.samples.iter().map(|sample| sample.data.len()).sum::<usize>();
            for len in 0..bytes.len() {
                match load(&bytes[..len]) {
                    // Losing sample data loses only that.
                    Ok(module) => {
                        assert!(len >= song_end, "length {len}");
                        assert_eq!(module.samples.len(), 6);
                    }
                    Err(_) => assert!(len < song_end, "length {len}"),
                }
            }
        }
    }

    #[test]
    fn damaged_files_never_panic() {
        let bytes = rich_file().build();
        // Song data is stored as literals, so damage reaches every field.
        for at in 0..bytes.len() {
            for flip in [0x01, 0x10, 0x80, 0xFF] {
                let mut damaged = bytes.clone();
                damaged[at] ^= flip;
                let _ = load(&damaged);
            }
        }
        let mut state = 0x2545_F491u32;
        let mut random = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for _ in 0..300 {
            let mut garbage = b"MO3\x05".to_vec();
            garbage.extend_from_slice(&(500 + random() % 3000).to_le_bytes());
            let len = random() % 600;
            garbage.extend_from_slice(&len.to_le_bytes());
            garbage.extend((0..len + 40).map(|_| random() as u8));
            let _ = load(&garbage);
            garbage[3] = (random() % 5) as u8;
            let _ = load(&garbage);
        }
    }
}
