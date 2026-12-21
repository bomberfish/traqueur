//! What the loaders for the Amiga-era formats (Oktalyzer, DigiBooster,
//! Digital Tracker, Ice Tracker, SoundFX) share: a forgiving cursor for
//! chunked files, Amiga text, the ProTracker pattern entry, and an
//! intermediate cell whose effect is named rather than numbered.
//!
//! Each of those formats has its own effect set. Loaders first turn a
//! file's effects into [`Fx`] values, sort out cells that hold more than
//! one effect ([`Event::fill_two`], [`write_effect`]), and only then
//! number them for the rule family the song plays by ([`Event::to_it`],
//! [`Event::to_mod`]). The choices made on the way follow libopenmpt, so
//! that both show the same patterns.

use crate::load::reader::Pcm;
use crate::module::{Cell, ChannelSetting, VolCmd};

/// A cursor that never fails: reading past the end yields zeros and does
/// not move, which is how truncated chunked files are best read.
#[derive(Clone, Copy, Default)]
pub(crate) struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(data: &'a [u8]) -> Cursor<'a> {
        Cursor { data, pos: 0 }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn left(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn can_read(&self, count: usize) -> bool {
        self.left() >= count
    }

    /// Moves to an absolute offset if it lies within the data.
    pub fn seek(&mut self, pos: usize) -> bool {
        if pos <= self.data.len() {
            self.pos = pos;
            true
        } else {
            false
        }
    }

    /// Moves forward, stopping at the end.
    pub fn skip(&mut self, count: usize) {
        self.pos = self.pos.saturating_add(count).min(self.data.len());
    }

    /// Exactly `count` bytes, or `None` (without moving) if fewer remain.
    pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let bytes = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }

    /// Up to `count` bytes.
    pub fn take_lenient(&mut self, count: usize) -> &'a [u8] {
        let end = self.pos.saturating_add(count).min(self.data.len());
        let bytes = self.data.get(self.pos..end).unwrap_or(&[]);
        self.pos = end;
        bytes
    }

    /// A cursor over the next `count` bytes, or as many as there are.
    pub fn chunk(&mut self, count: usize) -> Cursor<'a> {
        Cursor::new(self.take_lenient(count))
    }

    /// Everything from the current position on.
    pub fn rest(&self) -> &'a [u8] {
        self.data.get(self.pos..).unwrap_or(&[])
    }

    /// `N` bytes, or zeros (without moving) if fewer remain.
    pub fn array<const N: usize>(&mut self) -> [u8; N] {
        let mut out = [0; N];
        if let Some(bytes) = self.take(N) {
            out.copy_from_slice(bytes);
        }
        out
    }

    pub fn u8(&mut self) -> u8 {
        self.array::<1>()[0]
    }

    pub fn u16be(&mut self) -> u16 {
        u16::from_be_bytes(self.array())
    }

    pub fn u32be(&mut self) -> u32 {
        u32::from_be_bytes(self.array())
    }
}

/// One chunk of an IFF-like file: a four-byte name and its data.
pub(crate) struct Chunk<'a> {
    pub id: [u8; 4],
    pub data: Cursor<'a>,
}

/// Splits the rest of `file` into chunks of a four-byte name, a
/// big-endian length and that many bytes. A chunk running past the end of
/// the file is kept, shortened.
pub(crate) fn chunks<'a>(file: &mut Cursor<'a>) -> Vec<Chunk<'a>> {
    let mut out = Vec::new();
    while file.can_read(8) {
        let id = file.array::<4>();
        let length = file.u32be() as usize;
        out.push(Chunk { id, data: file.chunk(length) });
    }
    out
}

/// The first chunk named `id`, or an empty one.
pub(crate) fn chunk<'a>(chunks: &[Chunk<'a>], id: &[u8; 4]) -> Cursor<'a> {
    chunks.iter().find(|chunk| &chunk.id == id).map(|chunk| chunk.data).unwrap_or_default()
}

/// Text in the Amiga's character set (Latin-1), up to the first NUL.
pub(crate) fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    latin1(&bytes[..end])
}

/// Text in a space-padded field: NULs inside it are spaces too.
pub(crate) fn padded_text(bytes: &[u8]) -> String {
    latin1(bytes).trim_end().to_string()
}

fn latin1(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| match *byte {
            0..=31 | 127..=159 => ' ',
            byte => char::from(byte),
        })
        .collect()
}

/// The Amiga's hard-wired left, right, right, left.
pub(crate) fn amiga_panning(channels: usize) -> Vec<ChannelSetting> {
    (0..channels)
        .map(|channel| ChannelSetting { pan: if matches!(channel % 4, 1 | 2) { 192 } else { 64 }, ..ChannelSetting::default() })
        .collect()
}

/// Keeps a loop inside `length` frames; `None` if nothing is left of it.
pub(crate) fn clip_loop(start: u32, end: u32, length: usize) -> Option<(u32, u32)> {
    let end = end.min(length.min(u32::MAX as usize) as u32);
    (start < end).then_some((start, end))
}

/// Decodes a sample of `frames` frames from the bytes the file has for
/// it. Frames the file lacks are silence, but only as many as `padding`
/// (counted in values, two to a stereo frame) still allows across the
/// whole file, so that a small file cannot ask for a huge allocation; the
/// sample is cut short beyond that.
pub(crate) fn decode_sample(pcm: Pcm, bytes: &[u8], frames: usize, padding: &mut usize) -> (Vec<i16>, Vec<i16>) {
    let channels = if pcm.stereo.is_some() { 2 } else { 1 };
    let present = bytes.len() / pcm.byte_len(1).max(1);
    let padded = frames.saturating_sub(present).min(*padding / channels);
    *padding -= padded * channels;
    pcm.decode(bytes, frames.min(present + padded))
}

/// The most silence, in values, [`decode_sample`] adds to one file's
/// samples.
pub(crate) const PADDING: usize = 1 << 20;

/// Finetune-0 periods for C-2 to B-8 in the unified note numbering.
const PERIODS: [u16; 84] = [
    3424, 3232, 3048, 2880, 2712, 2560, 2416, 2280, 2152, 2032, 1920, 1812, //
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907, //
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, //
    428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, //
    214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113, //
    107, 101, 95, 90, 85, 80, 75, 71, 67, 63, 60, 56, //
    53, 50, 47, 45, 42, 40, 37, 35, 33, 31, 30, 28,
];

/// The note of the first entry of [`PERIODS`].
const FIRST_NOTE: usize = 25;

/// The period of `note` at finetune 0, if the table reaches it.
pub(crate) fn note_period(note: u8) -> Option<u16> {
    PERIODS.get((note as usize).checked_sub(FIRST_NOTE)?).copied()
}

/// The note whose period is nearest to `period`; 0 for no note.
pub(crate) fn period_to_note(period: u16) -> u8 {
    if period == 0 || period == 0xFFF {
        return 0;
    }
    let below = PERIODS.iter().position(|entry| period >= *entry).unwrap_or(PERIODS.len());
    let index = match (below.checked_sub(1).and_then(|i| PERIODS.get(i)), PERIODS.get(below)) {
        // Between two entries: the higher note wins a tie.
        (Some(longer), Some(shorter)) if longer - period < period - shorter => below - 1,
        (Some(_), None) => below - 1,
        _ => below,
    };
    (index + FIRST_NOTE) as u8
}

/// `round(8363 * 2^(finetune / 96))`, indexed by the finetune nibble
/// (0..=7, then -8..=-1).
pub(crate) const FINETUNE_HZ: [u32; 16] =
    [8363, 8424, 8485, 8546, 8608, 8670, 8733, 8797, 7894, 7951, 8008, 8066, 8125, 8184, 8243, 8303];

/// A ProTracker sample header's length and loop, all in words, as bytes:
/// the length and the loop's start and end, if it has a loop worth the
/// name. `four_channels` drops a tiny loop at the very start of a longer
/// sample, most likely a mistake in a four-channel file.
pub(crate) fn mod_sample_shape(length: u16, loop_start: u16, loop_length: u16, four_channels: bool) -> (u32, Option<(u32, u32)>) {
    let mut length = length as u32 * 2;
    let mut start = loop_start as u32 * 2;
    let loop_length = loop_length as u32 * 2;
    // A loop start that only fits when read as bytes is one.
    if loop_length > 2 && start + loop_length > length && start / 2 + loop_length <= length {
        start /= 2;
    }
    // One word is the placeholder trackers write for "no sample".
    if length == 2 {
        length = 0;
    }
    if length == 0 {
        return (0, None);
    }
    let end = start + loop_length;
    let start = start.min(length - 1);
    let looped = end >= 4 && end - start >= 4 && !(end <= 8 && start == 0 && length > end && four_channels);
    (length, looped.then_some((start, end)))
}

/// A finetune nibble as -8..=7.
pub(crate) fn finetune(nibble: u8) -> i8 {
    let nibble = (nibble & 0x0F) as i8;
    if nibble >= 8 { nibble - 16 } else { nibble }
}

/// An effect by name, whichever format wrote it. The parameter keeps the
/// meaning the name implies: `VolumeSlide` is Scream Tracker's `Dxy` with
/// its fine slides, `ModEx` is ProTracker's `Exy`, `Special` is Scream
/// Tracker's `Sxy`, `Break` holds the row as a plain number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Fx {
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
    Jump,
    Volume,
    Break,
    Retrigger,
    Speed,
    Tempo,
    Tremor,
    ModEx,
    Special,
    ChannelVolume,
    ChannelVolSlide,
    GlobalVolume,
    GlobalVolSlide,
    KeyOff,
    Panbrello,
    ExtraFinePorta,
    PanSlide,
    EnvelopePosition,
    /// DigiBooster Pro's echo settings (`Wxx` to `Zxx`), the parameter
    /// encoded as [`EFFECT_ECHO_SETTING`](crate::module::EFFECT_ECHO_SETTING)
    /// takes it.
    Macro,
    /// Unused by any format here, but a slot some formats' tables name.
    Dummy,
    NoteSlideUp,
    NoteSlideDown,
    /// DigiBooster Pro: echo on or off.
    Echo,
    /// Digi Booster: play the sample backwards.
    Reverse,
}

impl Fx {
    /// Which of two effects to keep when a cell has room for one: the
    /// greater weight wins.
    pub fn weight(self) -> u8 {
        match self {
            Fx::None => 0,
            Fx::Dummy => 1,
            Fx::EnvelopePosition => 3,
            Fx::KeyOff => 5,
            Fx::Tremolo => 6,
            Fx::Vibrato => 8,
            Fx::ExtraFinePorta => 9,
            Fx::Panbrello => 12,
            Fx::Special => 13,
            Fx::ModEx => 14,
            Fx::Macro => 16,
            Fx::PanSlide => 18,
            Fx::Panning => 19,
            Fx::NoteSlideUp => 21,
            Fx::NoteSlideDown => 23,
            Fx::PortaUp => 24,
            Fx::PortaDown => 28,
            Fx::VolumeSlide => 31,
            Fx::VibratoVol => 33,
            Fx::Volume => 34,
            Fx::Reverse => 36,
            Fx::Offset => 39,
            Fx::Tremor => 40,
            Fx::Retrigger => 41,
            Fx::Arpeggio => 43,
            Fx::TonePorta => 45,
            Fx::TonePortaVol => 46,
            Fx::Echo => 47,
            Fx::ChannelVolSlide => 50,
            Fx::ChannelVolume => 51,
            Fx::GlobalVolSlide => 52,
            Fx::GlobalVolume => 53,
            Fx::Tempo => 54,
            Fx::Speed => 55,
            Fx::Jump => 56,
            Fx::Break => 57,
        }
    }

    /// Effects that act on the whole song, which are worth moving to
    /// another channel when their own cell has no room.
    pub fn is_global(self, param: u8) -> bool {
        match self {
            Fx::Jump | Fx::Break | Fx::Speed | Fx::Tempo | Fx::GlobalVolume | Fx::GlobalVolSlide | Fx::Macro | Fx::Echo => true,
            Fx::ModEx => matches!(param >> 4, 0x0 | 0x6 | 0xE),
            Fx::ExtraFinePorta | Fx::Special => matches!(param >> 4, 0x6 | 0x9 | 0xB | 0xE),
            _ => false,
        }
    }
}

/// Volume column commands by libopenmpt's numbers, which [`VolCmd`]
/// shares as far as it goes.
pub(crate) mod vol {
    pub const NONE: u8 = 0;
    pub const VOLUME: u8 = 1;
    pub const PANNING: u8 = 2;
    pub const SLIDE_UP: u8 = 3;
    pub const SLIDE_DOWN: u8 = 4;
    pub const FINE_UP: u8 = 5;
    pub const FINE_DOWN: u8 = 6;
    pub const VIBRATO_DEPTH: u8 = 8;
    pub const TONE_PORTA: u8 = 11;
    pub const PORTA_UP: u8 = 12;
    pub const PORTA_DOWN: u8 = 13;
    /// Sample offset, which [`super::VolCmd`] has no place for.
    pub const OFFSET: u8 = 15;
}

/// Impulse Tracker's volume column portamento speeds.
const VOLUME_PORTA: [u8; 10] = [0x00, 0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x60, 0x80, 0xFF];

/// The volume column command that does what an effect does, if there is
/// one. With `force`, an approximation will do.
pub(crate) fn to_volume_column(fx: Fx, param: u8, force: bool) -> Option<(u8, u8)> {
    match fx {
        Fx::Volume => Some((vol::VOLUME, param.min(64))),
        Fx::PortaUp | Fx::PortaDown => {
            // The volume column's slides are four times as coarse.
            if !force && (param & 3 != 0 || param >= 0xE0) {
                return None;
            }
            Some((if fx == Fx::PortaUp { vol::PORTA_UP } else { vol::PORTA_DOWN }, param / 4))
        }
        Fx::TonePorta => {
            if param >= 0xF0 {
                return Some((vol::TONE_PORTA, 9));
            }
            let fits = |speed: &u8| if force { param <= *speed } else { param == *speed };
            VOLUME_PORTA.iter().position(fits).map(|index| (vol::TONE_PORTA, index as u8))
        }
        Fx::Vibrato => {
            if force {
                Some((vol::VIBRATO_DEPTH, (param & 0x0F).min(9)))
            } else if param & 0x0F > 9 || param & 0xF0 != 0 {
                None
            } else {
                Some((vol::VIBRATO_DEPTH, param & 0x0F))
            }
        }
        Fx::Panning => Some((vol::PANNING, if param == 255 { 64 } else { param / 4 })),
        Fx::VolumeSlide => match (param >> 4, param & 0x0F) {
            (0, 0) => None,
            (up, 0) => Some((vol::SLIDE_UP, up)),
            (0, down) => Some((vol::SLIDE_DOWN, down)),
            (up, 0x0F) => Some((vol::FINE_UP, up)),
            (0x0F, down) => Some((vol::FINE_DOWN, down)),
            _ => None,
        },
        Fx::Special if param & 0xF0 == 0x80 => Some((vol::PANNING, ((param & 0x0F) << 2) + 2)),
        Fx::ModEx => match param & 0xF0 {
            0x80 => Some((vol::PANNING, ((param & 0x0F) << 2) + 2)),
            0xA0 => Some((vol::FINE_UP, param & 0x0F)),
            0xB0 => Some((vol::FINE_DOWN, param & 0x0F)),
            _ => None,
        },
        _ => None,
    }
}

/// A pattern cell on its way to becoming a [`Cell`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Event {
    pub note: u8,
    pub instrument: u8,
    /// One of [`vol`]'s numbers.
    pub vol_cmd: u8,
    pub vol: u8,
    pub fx: Fx,
    pub param: u8,
}

impl Event {
    pub fn set_fx(&mut self, fx: Fx, param: u8) {
        self.fx = fx;
        self.param = param;
    }

    pub fn set_volume_column(&mut self, command: u8, value: u8) {
        self.vol_cmd = command;
        self.vol = value;
    }

    /// Fits two effects into the cell's effect and volume columns as well
    /// as they will go, and returns the one left out, if any.
    pub fn fill_two(&mut self, mut fx1: Fx, mut param1: u8, mut fx2: Fx, mut param2: u8, low_res_offset: bool) -> (Fx, u8) {
        // Two settings of the same thing: the second adds nothing.
        if fx1 == fx2
            && matches!(
                fx1,
                Fx::Arpeggio
                    | Fx::Panning
                    | Fx::Offset
                    | Fx::Jump
                    | Fx::Volume
                    | Fx::Break
                    | Fx::Speed
                    | Fx::Tempo
                    | Fx::ChannelVolume
                    | Fx::GlobalVolume
                    | Fx::KeyOff
                    | Fx::EnvelopePosition
                    | Fx::Macro
                    | Fx::Dummy
                    | Fx::Echo
                    | Fx::Reverse
            )
        {
            fx2 = Fx::None;
        }

        // First exactly, then approximately, try each in the volume column.
        for attempt in 0..4 {
            let converted = to_volume_column(fx1, param1, attempt > 1);
            if fx1 == Fx::None || converted.is_some() {
                let (command, value) = converted.unwrap_or((vol::NONE, 0));
                self.set_volume_column(command, value);
                self.set_fx(fx2, param2);
                return (Fx::None, 0);
            }
            core::mem::swap(&mut fx1, &mut fx2);
            core::mem::swap(&mut param1, &mut param2);
        }

        // Only one can stay.
        if fx1.weight() > fx2.weight() {
            core::mem::swap(&mut fx1, &mut fx2);
            core::mem::swap(&mut param1, &mut param2);
        }
        if fx2 == Fx::Offset && (low_res_offset || param2 == 0) {
            let value = if param2 != 0 { (param2 as u32 * 9 / 255).max(1) as u8 } else { 0 };
            self.set_volume_column(vol::OFFSET, value);
            self.set_fx(fx1, param1);
            return (Fx::None, 0);
        }
        self.set_volume_column(vol::NONE, 0);
        self.set_fx(fx2, param2);
        (fx1, param1)
    }

    fn volume_column(&self) -> (VolCmd, u8) {
        let command = match self.vol_cmd {
            1 => VolCmd::Volume,
            2 => VolCmd::Panning,
            3 => VolCmd::SlideUp,
            4 => VolCmd::SlideDown,
            5 => VolCmd::FineUp,
            6 => VolCmd::FineDown,
            7 => VolCmd::VibratoSpeed,
            8 => VolCmd::VibratoDepth,
            9 => VolCmd::PanSlideLeft,
            10 => VolCmd::PanSlideRight,
            11 => VolCmd::TonePorta,
            12 => VolCmd::PortaUp,
            13 => VolCmd::PortaDown,
            // Sample offset has no place in the volume column here.
            _ => return (VolCmd::None, 0),
        };
        (command, self.vol)
    }

    /// The cell for a song played by Impulse Tracker's rules: effects
    /// numbered 1..=26 for `A`..`Z`.
    ///
    /// Effects with no letter there are rewritten into ones that do the
    /// same where there are any (a set-volume effect moves to the volume
    /// column, ProTracker's `Exy` becomes `Sxy` and friends) and are
    /// dropped otherwise. With `plain_slides`, portamento parameters from
    /// `E0` up are ordinary slides in the file, and are capped below the
    /// range where Impulse Tracker reads them as fine slides.
    pub fn to_it(mut self, plain_slides: bool) -> Cell {
        // ProTracker's extended effects, as Scream Tracker spells them.
        if self.fx == Fx::ModEx {
            let value = self.param & 0x0F;
            let (fx, param) = match self.param >> 4 {
                0x1 => (Fx::PortaUp, 0xF0 | value),
                0x2 => (Fx::PortaDown, 0xF0 | value),
                0x3 => (Fx::Special, 0x10 | value),
                0x4 => (Fx::Special, 0x30 | (value & 3)),
                0x5 => (Fx::Special, 0x20 | (value ^ 8)),
                0x6 => (Fx::Special, 0xB0 | value),
                0x7 => (Fx::Special, 0x40 | (value & 3)),
                0x8 => (Fx::Special, 0x80 | value),
                0x9 => (Fx::Retrigger, value),
                0xA if value != 0 => (Fx::VolumeSlide, value << 4 | 0x0F),
                0xB if value != 0 => (Fx::VolumeSlide, 0xF0 | value.min(0x0E)),
                0xC => (Fx::Special, 0xC0 | value),
                0xD => (Fx::Special, 0xD0 | value),
                0xE => (Fx::Special, 0xE0 | value),
                _ => (Fx::None, 0),
            };
            self.set_fx(fx, param);
        } else if plain_slides && matches!(self.fx, Fx::PortaUp | Fx::PortaDown) {
            self.param = self.param.min(0xDF);
        }
        match self.fx {
            Fx::Volume => {
                // The effect acts after the volume column, so it replaces
                // a volume there.
                if self.vol_cmd == vol::NONE || self.vol_cmd == vol::VOLUME {
                    self.set_volume_column(vol::VOLUME, self.param.min(64));
                }
                self.set_fx(Fx::None, 0);
            }
            // Whatever its parameter, on the first tick.
            Fx::KeyOff => self.param = 0,
            Fx::ExtraFinePorta => {
                let value = self.param & 0x0F;
                match self.param >> 4 {
                    1 => self.set_fx(Fx::PortaUp, 0xE0 | value),
                    2 => self.set_fx(Fx::PortaDown, 0xE0 | value),
                    _ => self.set_fx(Fx::None, 0),
                }
            }
            _ => {}
        }
        let effect = match self.fx {
            Fx::Speed => 1,
            Fx::Jump => 2,
            Fx::Break => 3,
            Fx::VolumeSlide => 4,
            Fx::PortaDown => 5,
            Fx::PortaUp => 6,
            Fx::TonePorta => 7,
            Fx::Vibrato => 8,
            Fx::Tremor => 9,
            Fx::Arpeggio => 10,
            Fx::VibratoVol => 11,
            Fx::TonePortaVol => 12,
            Fx::ChannelVolume => 13,
            Fx::ChannelVolSlide => 14,
            Fx::Offset => 15,
            Fx::PanSlide => 16,
            Fx::Retrigger => 17,
            Fx::Tremolo => 18,
            Fx::Special => 19,
            Fx::Tempo => 20,
            Fx::GlobalVolume => 22,
            Fx::GlobalVolSlide => 23,
            Fx::Panning => 24,
            Fx::Panbrello => 25,
            Fx::NoteSlideUp => crate::module::EFFECT_NOTE_SLIDE_UP,
            Fx::NoteSlideDown => crate::module::EFFECT_NOTE_SLIDE_DOWN,
            Fx::KeyOff => crate::module::EFFECT_KEY_OFF,
            Fx::Reverse => crate::module::EFFECT_REVERSE_SAMPLE,
            Fx::Echo => crate::module::EFFECT_ECHO_SWITCH,
            Fx::Macro => crate::module::EFFECT_ECHO_SETTING,
            // No letter.
            Fx::None | Fx::Volume | Fx::ModEx | Fx::ExtraFinePorta | Fx::EnvelopePosition | Fx::Dummy => 0,
        };
        // Scream Tracker's `S9F` and `S9E`, as libopenmpt plays them.
        let (effect, param) = match (effect, self.param) {
            (19, 0x9E | 0x9F) => (crate::module::EFFECT_PLAY_BACKWARDS, self.param & 1),
            _ => (effect, self.param),
        };
        let (vol_cmd, vol) = self.volume_column();
        // A parameter with no effect beside it is kept, as libopenmpt keeps
        // it; the parameter of an effect that was dropped is not.
        let param = if effect == 0 && self.fx != Fx::None { 0 } else { param };
        Cell { note: self.note, instrument: self.instrument, vol_cmd, vol, effect, param }
    }

    /// The cell for a song played by ProTracker's rules: effects numbered
    /// 0..=15. Effects ProTracker has no number for are dropped.
    pub fn to_mod(self) -> Cell {
        let (effect, param) = match self.fx {
            Fx::Arpeggio => (0, self.param),
            Fx::PortaUp => (1, self.param),
            Fx::PortaDown => (2, self.param),
            Fx::TonePorta => (3, self.param),
            Fx::Vibrato => (4, self.param),
            Fx::TonePortaVol => (5, self.param),
            Fx::VibratoVol => (6, self.param),
            Fx::Tremolo => (7, self.param),
            Fx::Panning => (8, self.param),
            Fx::Offset => (9, self.param),
            Fx::VolumeSlide => (10, self.param),
            Fx::Jump => (11, self.param),
            Fx::Volume => (12, self.param),
            // ProTracker writes the row in decimal digits.
            Fx::Break => (13, ((self.param / 10).min(15) << 4) | (self.param % 10)),
            Fx::ModEx => (14, self.param),
            Fx::Speed => (15, self.param.min(0x1F)),
            Fx::Tempo => (15, self.param.max(0x20)),
            Fx::KeyOff => (crate::module::EFFECT_KEY_OFF, 0),
            Fx::Reverse => (crate::module::EFFECT_REVERSE_SAMPLE, self.param),
            _ => (0, 0),
        };
        let (vol_cmd, vol) = self.volume_column();
        Cell { note: self.note, instrument: self.instrument, vol_cmd, vol, effect, param }
    }
}

/// A ProTracker effect number and parameter by name.
pub(crate) fn mod_effect(command: u8, param: u8) -> (Fx, u8) {
    const NAMES: [Fx; 36] = [
        Fx::Arpeggio,
        Fx::PortaUp,
        Fx::PortaDown,
        Fx::TonePorta,
        Fx::Vibrato,
        Fx::TonePortaVol,
        Fx::VibratoVol,
        Fx::Tremolo,
        Fx::Panning,
        Fx::Offset,
        Fx::VolumeSlide,
        Fx::Jump,
        Fx::Volume,
        Fx::Break,
        Fx::ModEx,
        Fx::Tempo,
        // FastTracker's additions, G to Z.
        Fx::GlobalVolume,
        Fx::GlobalVolSlide,
        Fx::None,
        Fx::None,
        Fx::KeyOff,
        Fx::EnvelopePosition,
        Fx::None,
        Fx::None,
        Fx::None,
        Fx::PanSlide,
        Fx::None,
        Fx::Retrigger,
        Fx::None,
        Fx::Tremor,
        Fx::None,
        Fx::None,
        Fx::Dummy,
        Fx::ExtraFinePorta,
        Fx::Panbrello,
        Fx::Macro,
    ];
    match (command, param) {
        (0, 0) => (Fx::None, 0),
        (0x0F, 0..=0x1F) => (Fx::Speed, param),
        (0x0D, _) => (Fx::Break, (param >> 4) * 10 + (param & 0x0F)),
        _ => match NAMES.get(command as usize) {
            Some(fx) => (*fx, param),
            None => (Fx::None, param),
        },
    }
}

/// The note, instrument, effect number and parameter of a four-byte
/// ProTracker pattern entry.
pub(crate) fn mod_entry(raw: [u8; 4]) -> (Event, u8, u8) {
    let [b0, b1, b2, b3] = raw;
    let event = Event {
        note: period_to_note((b0 as u16 & 0x0F) << 8 | b1 as u16),
        instrument: (b2 >> 4) | (b0 & 0x10),
        ..Event::default()
    };
    (event, b2 & 0x0F, b3)
}

/// Puts an effect in whichever cell of a row has room in its effect
/// column, moving a set-panning effect (and, where the format has a volume
/// column, a set-volume one) to its volume column to make room if need be.
/// Does nothing if the row already has the effect. Returns whether the
/// effect found a place.
pub(crate) fn write_effect(row: &mut [Event], fx: Fx, param: u8, volume_column: bool) -> bool {
    if row.is_empty() || row.iter().any(|event| event.fx == fx) {
        return !row.is_empty();
    }
    if let Some(event) = row.iter_mut().find(|event| event.fx == Fx::None) {
        event.set_fx(fx, param);
        return true;
    }
    for event in row.iter_mut() {
        match event.fx {
            Fx::Volume if volume_column => {
                event.set_volume_column(vol::VOLUME, event.param);
                event.set_fx(fx, param);
                return true;
            }
            Fx::Panning => {
                event.set_volume_column(vol::PANNING, ((event.param as u32 + 2) / 4) as u8);
                event.set_fx(fx, param);
                return true;
            }
            _ => {}
        }
    }
    // Last resort: the effect itself as a volume column command.
    if let Some((command, value)) = to_volume_column(fx, param, true) {
        if row.iter().any(|event| event.vol_cmd == command) {
            return true;
        }
        if let Some(event) = row.iter_mut().find(|event| event.vol_cmd == vol::NONE) {
            event.set_volume_column(command, value);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_reads_zeros_past_the_end() {
        let mut cursor = Cursor::new(&[1, 2, 3]);
        assert_eq!(cursor.u16be(), 0x0102);
        assert_eq!(cursor.u16be(), 0);
        assert_eq!(cursor.pos(), 2);
        assert_eq!(cursor.u8(), 3);
        assert_eq!(cursor.u8(), 0);
        assert!(!cursor.seek(4));
        assert!(cursor.take(1).is_none());
        assert_eq!(cursor.chunk(10).len(), 0);
    }

    #[test]
    fn chunks_are_split_and_clipped() {
        let mut file = Cursor::new(b"ABCD\0\0\0\x02xyEFGH\0\0\0\x09z");
        let list = chunks(&mut file);
        assert_eq!(list.len(), 2);
        assert_eq!(chunk(&list, b"ABCD").rest(), b"xy");
        assert_eq!(chunk(&list, b"EFGH").rest(), b"z");
        assert_eq!(chunk(&list, b"NONE").len(), 0);
    }

    #[test]
    fn periods_and_notes() {
        assert_eq!(period_to_note(856), 49);
        assert_eq!(period_to_note(428), 61);
        assert_eq!(period_to_note(0), 0);
        assert_eq!(note_period(61), Some(428));
        assert_eq!(note_period(1), None);
    }

    #[test]
    fn missing_sample_data_is_padded_within_a_budget() {
        let mut padding = 5;
        // Two frames are there, two more are padded.
        assert_eq!(decode_sample(Pcm::default(), &[1, 2], 4, &mut padding).0, [0x100, 0x200, 0, 0]);
        assert_eq!(padding, 3);
        // A stereo frame costs two; the budget runs out after one.
        let stereo = Pcm { stereo: Some(true), ..Pcm::default() };
        let (left, right) = decode_sample(stereo, &[1, 2], 9, &mut padding);
        assert_eq!((left, right), (vec![0x100, 0], vec![0x200, 0]));
        assert_eq!(padding, 1);
    }

    #[test]
    fn protracker_sample_shapes() {
        // Words to bytes; a loop of one word is no loop.
        assert_eq!(mod_sample_shape(100, 0, 1, true), (200, None));
        assert_eq!(mod_sample_shape(100, 10, 20, true), (200, Some((20, 60))));
        // A loop start that only fits as bytes is taken as bytes.
        assert_eq!(mod_sample_shape(100, 90, 20, true), (200, Some((90, 130))));
        // One word of length is "no sample".
        assert_eq!(mod_sample_shape(1, 0, 1, true), (0, None));
        // A tiny loop at the start of a long sample: dropped in
        // four-channel files only.
        assert_eq!(mod_sample_shape(100, 0, 4, true), (200, None));
        assert_eq!(mod_sample_shape(100, 0, 4, false), (200, Some((0, 8))));
    }

    #[test]
    fn two_effects_share_a_cell() {
        // A volume goes to the volume column, the other effect stays.
        let mut event = Event::default();
        assert_eq!(event.fill_two(Fx::Volume, 40, Fx::Vibrato, 0x42, false), (Fx::None, 0));
        assert_eq!((event.vol_cmd, event.vol, event.fx, event.param), (vol::VOLUME, 40, Fx::Vibrato, 0x42));
        // Neither fits the volume column: the heavier one stays.
        let mut event = Event::default();
        assert_eq!(event.fill_two(Fx::Tremolo, 0x11, Fx::Break, 0, false), (Fx::Tremolo, 0x11));
        assert_eq!(event.fx, Fx::Break);
    }

    #[test]
    fn cells_for_each_family() {
        let event = Event { fx: Fx::Volume, param: 70, ..Event::default() };
        let cell = event.to_it(false);
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect), (VolCmd::Volume, 64, 0));
        let event = Event { fx: Fx::ModEx, param: 0x12, ..Event::default() };
        assert_eq!((event.to_it(false).effect, event.to_it(false).param), (6, 0xF2));
        let event = Event { fx: Fx::Break, param: 32, ..Event::default() };
        assert_eq!((event.to_mod().effect, event.to_mod().param), (13, 0x32));
        assert_eq!(event.to_it(false).param, 32);
        let event = Event { fx: Fx::PortaUp, param: 0xF4, ..Event::default() };
        assert_eq!(event.to_it(true).param, 0xDF);
    }

    #[test]
    fn effects_find_room_in_a_row() {
        let mut row = [Event { fx: Fx::Volume, param: 20, ..Event::default() }, Event { fx: Fx::Vibrato, ..Event::default() }];
        assert!(write_effect(&mut row, Fx::Speed, 3, true));
        assert_eq!((row[0].vol_cmd, row[0].vol, row[0].fx, row[0].param), (vol::VOLUME, 20, Fx::Speed, 3));
        // Already there: nothing changes.
        assert!(write_effect(&mut row, Fx::Speed, 5, true));
        assert_eq!(row[0].param, 3);
    }
}
