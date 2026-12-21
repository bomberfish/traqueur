//! What the loaders of the smaller PC formats share.
//!
//! These formats have effect sets of their own, which a loader first turns
//! into [`Cmd`], one vocabulary for all of them, and then into the
//! numbering of the [`Format`] whose rules the song is played by.

use crate::load::reader::{Pcm, Reader};
use crate::module::{
    Cell, EFFECT_KEY_OFF, EFFECT_NOTE_SLIDE_DOWN, EFFECT_PLAY_BACKWARDS, EFFECT_REVERSE_OFFSET, EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, EFFECT_NOTE_SLIDE_UP, EFFECT_NOTE_SLIDE_UP_RETRIGGER,
    Format, NOTE_CUT, ORDER_END, ORDER_SKIP, Pattern, VolCmd,
};

/// The most silence, in frames, added in all to samples whose data the
/// file lacks. Real truncated files need far less; a hostile header
/// asking for gigabytes gets no more.
pub(crate) const MAX_PADDING: usize = 1 << 24;

/// An effect, whichever format wrote it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Cmd {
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
    /// 0..=255, or 0..=128 for formats with [`Rules::pan7`].
    Panning,
    Offset,
    VolumeSlide,
    Jump,
    /// Set volume, 0..=64.
    Volume,
    /// Set volume, 0..=255.
    Volume8,
    /// Play backwards from an offset.
    ReverseOffset,
    /// To a row, as a plain number.
    Break,
    /// Scream Tracker's `Qxy`.
    Retrig,
    Speed,
    Tempo,
    Tremor,
    /// ProTracker's `Exy`.
    ModEx,
    /// Scream Tracker's `Sxy`.
    S3mEx,
    ChannelVolume,
    ChannelVolSlide,
    /// 0..=64, or 0..=128 for formats with [`Rules::global7`].
    GlobalVolume,
    GlobalVolSlide,
    KeyOff,
    FineVibrato,
    Panbrello,
    /// FastTracker's `X1y` and `X2y`.
    ExtraFinePorta,
    PanSlide,
    EnvelopePosition,
    /// Impulse Tracker's `Zxx`: filter cutoff (0..=0x7F) and resonance (0x80..=0x8F).
    Filter,
    /// Effects the player has no counterpart for; they only take part in
    /// deciding which of two effects is kept.
    Finetune,
    /// Slides by whole semitones: see
    /// [`EFFECT_NOTE_SLIDE_UP`](crate::module::EFFECT_NOTE_SLIDE_UP).
    NoteSlideUp,
    NoteSlideDown,
    /// The same, starting the sample over at each step.
    NoteSlideUpRetrig,
    NoteSlideDownRetrig,
}

/// A cell before it is written in a format's own numbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Event {
    pub note: u8,
    pub instrument: u8,
    pub vol_cmd: VolCmd,
    pub vol: u8,
    pub cmd: Cmd,
    pub param: u8,
}

impl Event {
    pub(crate) fn set_volume(&mut self, volume: u8) {
        self.vol_cmd = VolCmd::Volume;
        self.vol = volume.min(64);
    }
}

/// How a file type's effects are to be written down.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rules {
    pub family: Format,
    /// [`Cmd::Panning`] runs 0..=128, 0xA4 being surround.
    pub pan7: bool,
    /// [`Cmd::GlobalVolume`] runs 0..=128.
    pub global7: bool,
}

impl Rules {
    pub(crate) fn new(family: Format) -> Rules {
        Rules { family, pan7: false, global7: false }
    }
}

/// A row number as the binary-coded decimal ProTracker and Scream Tracker
/// write after a pattern break.
fn bcd(row: u8) -> u8 {
    (row / 10).min(15) << 4 | row % 10
}

impl Event {
    /// The cell in the numbering of `rules.family`.
    pub(crate) fn cell(mut self, rules: &Rules) -> Cell {
        // No family but ProTracker's has an effect to set the volume; the
        // others have a column for it. Applied after that column, the
        // effect is the one that counts.
        let scream = matches!(rules.family, Format::S3m | Format::It);
        if self.cmd == Cmd::Volume8 {
            (self.cmd, self.param) = (Cmd::Volume, ((self.param as u32 + 3) / 4) as u8);
        }
        if self.cmd == Cmd::Volume && scream {
            // A volume column busy with something else swaps places
            // with the effect.
            let moved = match self.vol_cmd {
                VolCmd::None | VolCmd::Volume => Some((Cmd::None, 0)),
                VolCmd::Panning => Some((Cmd::Panning, (self.vol as u32 * 4).min(255) as u8)),
                VolCmd::SlideUp => Some((Cmd::VolumeSlide, (self.vol & 15) << 4)),
                VolCmd::SlideDown => Some((Cmd::VolumeSlide, self.vol & 15)),
                VolCmd::FineUp => Some((Cmd::VolumeSlide, (self.vol & 15) << 4 | 0x0F)),
                VolCmd::FineDown => Some((Cmd::VolumeSlide, 0xF0 | self.vol & 15)),
                VolCmd::VibratoDepth => Some((Cmd::Vibrato, self.vol & 15)),
                VolCmd::TonePorta => Some((Cmd::TonePorta, VOLUME_PORTA[(self.vol as usize).min(9)])),
                VolCmd::PortaUp => Some((Cmd::PortaUp, self.vol.saturating_mul(4))),
                VolCmd::PortaDown => Some((Cmd::PortaDown, self.vol.saturating_mul(4))),
                _ => None,
            };
            match moved {
                Some((Cmd::Panning, pan)) if rules.pan7 => {
                    self.set_volume(self.param);
                    (self.cmd, self.param) = (Cmd::Panning, pan / 2);
                }
                Some(moved) => {
                    self.set_volume(self.param);
                    (self.cmd, self.param) = moved;
                }
                None => self.cmd = Cmd::None,
            }
        }
        if scream && self.cmd == Cmd::ModEx && self.param == 0xC0 {
            self.note = NOTE_CUT;
        }
        let (effect, param) = match rules.family {
            Format::Mod | Format::Xm => classic(self.cmd, self.param, rules),
            Format::S3m | Format::It => scream_tracker(self.cmd, self.param, rules),
        };
        Cell { note: self.note, instrument: self.instrument, vol_cmd: self.vol_cmd, vol: self.vol, effect, param }
    }
}

/// An effect in ProTracker's or FastTracker's numbering.
fn classic(cmd: Cmd, param: u8, rules: &Rules) -> (u8, u8) {
    let extended = rules.family == Format::Xm;
    let low = param & 15;
    match cmd {
        Cmd::None => (0, 0),
        Cmd::Arpeggio => (0, param),
        Cmd::PortaUp => (1, param),
        Cmd::PortaDown => (2, param),
        Cmd::TonePorta => (3, param),
        Cmd::Vibrato => (4, param),
        Cmd::TonePortaVol => (5, param),
        Cmd::VibratoVol => (6, param),
        Cmd::Tremolo => (7, param),
        Cmd::Panning if rules.pan7 => match param {
            0..=0x80 => (8, (param as u32 * 255 / 0x80) as u8),
            _ => (0, 0),
        },
        Cmd::Panning => (8, param),
        Cmd::Offset => (9, param),
        Cmd::VolumeSlide => (10, param),
        Cmd::Jump => (11, param),
        Cmd::Volume => (12, param),
        Cmd::Break => (13, bcd(param)),
        Cmd::ModEx => (14, param),
        Cmd::Speed => (15, param.min(0x1F)),
        Cmd::Tempo => (15, param.max(0x20)),
        Cmd::S3mEx if !extended && matches!(param, 0x9E | 0x9F) => (EFFECT_PLAY_BACKWARDS, param & 1),
        Cmd::S3mEx => match param >> 4 {
            1 => (14, 0x30 | low),
            2 => (14, 0x50 | low),
            3 => (14, 0x40 | low),
            4 => (14, 0x70 | low),
            8 => (14, 0x80 | low),
            0xB => (14, 0x60 | low),
            0xC => (14, 0xC0 | low),
            0xD => (14, 0xD0 | low),
            0xE => (14, 0xE0 | low),
            _ => (0, 0),
        },
        Cmd::Retrig if !extended => match low {
            0 => (0, 0),
            _ => (14, 0x90 | low),
        },
        Cmd::Retrig => (27, param),
        Cmd::GlobalVolume if extended => (16, if rules.global7 { param / 2 } else { param }),
        Cmd::GlobalVolSlide if extended => (17, param),
        Cmd::KeyOff if extended => (20, param),
        Cmd::KeyOff => (EFFECT_KEY_OFF, 0),
        Cmd::ReverseOffset if !extended => (EFFECT_REVERSE_OFFSET, param),
        Cmd::EnvelopePosition if extended => (21, param),
        Cmd::PanSlide if extended => (25, param),
        Cmd::Tremor if extended => (29, param),
        Cmd::ExtraFinePorta if extended => (33, param),
        Cmd::NoteSlideUp if !extended => (EFFECT_NOTE_SLIDE_UP, param),
        Cmd::NoteSlideDown if !extended => (EFFECT_NOTE_SLIDE_DOWN, param),
        Cmd::NoteSlideUpRetrig if !extended => (EFFECT_NOTE_SLIDE_UP_RETRIGGER, param),
        Cmd::NoteSlideDownRetrig if !extended => (EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, param),
        _ => (0, 0),
    }
}

/// An effect in Scream Tracker's or Impulse Tracker's numbering.
fn scream_tracker(cmd: Cmd, param: u8, rules: &Rules) -> (u8, u8) {
    let impulse = rules.family == Format::It;
    let low = param & 15;
    let letter = |letter: u8| letter - b'@';
    match cmd {
        Cmd::None | Cmd::Volume | Cmd::Volume8 | Cmd::EnvelopePosition => (0, 0),
        Cmd::ReverseOffset => (EFFECT_REVERSE_OFFSET, param),
        Cmd::S3mEx if matches!(param, 0x9E | 0x9F) => (EFFECT_PLAY_BACKWARDS, param & 1),
        // On the first tick, whatever its parameter.
        Cmd::KeyOff => (EFFECT_KEY_OFF, 0),
        Cmd::Finetune => (0, 0),
        Cmd::NoteSlideUp => (EFFECT_NOTE_SLIDE_UP, param),
        Cmd::NoteSlideDown => (EFFECT_NOTE_SLIDE_DOWN, param),
        Cmd::NoteSlideUpRetrig => (EFFECT_NOTE_SLIDE_UP_RETRIGGER, param),
        Cmd::NoteSlideDownRetrig => (EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, param),
        Cmd::Filter if impulse => (letter(b'Z'), param),
        Cmd::Filter => (0, 0),
        Cmd::Speed => (letter(b'A'), param),
        Cmd::Jump => (letter(b'B'), param),
        Cmd::Break => (letter(b'C'), if impulse { param } else { bcd(param) }),
        Cmd::VolumeSlide => (letter(b'D'), param),
        Cmd::PortaDown => (letter(b'E'), param),
        Cmd::PortaUp => (letter(b'F'), param),
        Cmd::TonePorta => (letter(b'G'), param),
        Cmd::Vibrato => (letter(b'H'), param),
        Cmd::Tremor => (letter(b'I'), param),
        Cmd::Arpeggio => (letter(b'J'), param),
        Cmd::VibratoVol => (letter(b'K'), param),
        Cmd::TonePortaVol => (letter(b'L'), param),
        Cmd::ChannelVolume => (letter(b'M'), param),
        Cmd::ChannelVolSlide => (letter(b'N'), param),
        Cmd::Offset => (letter(b'O'), param),
        Cmd::PanSlide => (letter(b'P'), param),
        Cmd::Retrig => (letter(b'Q'), param),
        Cmd::Tremolo => (letter(b'R'), param),
        Cmd::S3mEx => (letter(b'S'), param),
        Cmd::Tempo => (letter(b'T'), param),
        Cmd::FineVibrato => (letter(b'U'), param),
        Cmd::GlobalVolume => {
            let volume = match (rules.global7, impulse) {
                (true, false) => param / 2,
                (false, true) => param.min(64) * 2,
                _ => param,
            };
            (letter(b'V'), volume)
        }
        Cmd::GlobalVolSlide => (letter(b'W'), param),
        Cmd::Panning => match (rules.pan7, impulse) {
            // Impulse Tracker's runs 0..=255 and has surround elsewhere.
            (true, true) => match param {
                0..=0x80 => (letter(b'X'), (param as u32 * 255 / 0x80) as u8),
                0xA4 => (letter(b'S'), 0x91),
                _ => (0, 0),
            },
            // Scream Tracker's runs 0..=128.
            (false, false) => (letter(b'X'), ((param as u32 + 1) / 2) as u8),
            _ => (letter(b'X'), param),
        },
        Cmd::Panbrello => (letter(b'Y'), param),
        Cmd::ExtraFinePorta => match param >> 4 {
            1 => (letter(b'F'), 0xE0 | low),
            2 => (letter(b'E'), 0xE0 | low),
            _ => (0, 0),
        },
        Cmd::ModEx => match param >> 4 {
            1 => (letter(b'F'), 0xF0 | low),
            2 => (letter(b'E'), 0xF0 | low),
            3 => (letter(b'S'), 0x10 | low),
            4 => (letter(b'S'), 0x30 | low & 3),
            // ProTracker's finetune is a signed nibble.
            5 => (letter(b'S'), 0x20 | low ^ 8),
            6 => (letter(b'S'), 0xB0 | low),
            7 => (letter(b'S'), 0x40 | low & 3),
            9 => (letter(b'Q'), low),
            0xA if low != 0 => (letter(b'D'), low << 4 | 0x0F),
            0xB if low != 0 => (letter(b'D'), 0xF0 | low.min(0x0E)),
            // A cut at once is a note cut (see `Event::cell`); a delay of nothing is nothing.
            0xC | 0xD if low == 0 => (0, 0),
            8 | 0xC..=0xF => (letter(b'S'), param),
            _ => (0, 0),
        },
    }
}

/// Impulse Tracker's volume-column slide speeds.
const VOLUME_PORTA: [u8; 10] = [0x00, 0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x60, 0x80, 0xFF];

/// The volume-column command doing what an effect does, if there is one.
/// With `force`, one that does roughly the same will do.
pub(crate) fn volume_command(cmd: Cmd, param: u8, force: bool) -> Option<(VolCmd, u8)> {
    let (high, low) = (param >> 4, param & 15);
    match cmd {
        Cmd::Volume => Some((VolCmd::Volume, param.min(64))),
        Cmd::Volume8 if force || param & 3 == 0 => Some((VolCmd::Volume, ((param as u32 + 3) / 4) as u8)),
        // The volume column's slides are four times as coarse.
        Cmd::PortaUp if force || (param & 3 == 0 && param < 0xE0) => Some((VolCmd::PortaUp, param / 4)),
        Cmd::PortaDown if force || (param & 3 == 0 && param < 0xE0) => Some((VolCmd::PortaDown, param / 4)),
        Cmd::TonePorta if param >= 0xF0 => Some((VolCmd::TonePorta, 9)),
        Cmd::TonePorta => VOLUME_PORTA
            .iter()
            .position(|speed| if force { param <= *speed } else { param == *speed })
            .map(|index| (VolCmd::TonePorta, index as u8)),
        Cmd::Vibrato if force => Some((VolCmd::VibratoDepth, low.min(9))),
        Cmd::Vibrato if low <= 9 && high == 0 => Some((VolCmd::VibratoDepth, low)),
        Cmd::FineVibrato if force || param == 0 => Some((VolCmd::VibratoDepth, 0)),
        Cmd::Panning => Some((VolCmd::Panning, if param == 255 { 64 } else { param / 4 })),
        Cmd::VolumeSlide => match (high, low) {
            (0, 0) => None,
            (_, 0) => Some((VolCmd::SlideUp, high)),
            (0, _) => Some((VolCmd::SlideDown, low)),
            (_, 15) => Some((VolCmd::FineUp, high)),
            (15, _) => Some((VolCmd::FineDown, low)),
            _ => None,
        },
        Cmd::S3mEx | Cmd::ModEx if high == 8 => Some((VolCmd::Panning, (low << 2) + 2)),
        Cmd::ModEx if high == 0xA => Some((VolCmd::FineUp, low)),
        Cmd::ModEx if high == 0xB => Some((VolCmd::FineDown, low)),
        _ => None,
    }
}

/// How much an effect matters, for choosing which of two to keep.
fn weight(cmd: Cmd) -> u8 {
    const ORDER: [Cmd; 40] = [
        Cmd::None,
        Cmd::EnvelopePosition,
        Cmd::KeyOff,
        Cmd::Tremolo,
        Cmd::FineVibrato,
        Cmd::Vibrato,
        Cmd::ExtraFinePorta,
        Cmd::Finetune,
        Cmd::Panbrello,
        Cmd::S3mEx,
        Cmd::ModEx,
        Cmd::Filter,
        Cmd::PanSlide,
        Cmd::Panning,
        Cmd::NoteSlideUp,
        Cmd::NoteSlideDown,
        Cmd::NoteSlideUpRetrig,
        Cmd::NoteSlideDownRetrig,
        Cmd::PortaUp,
        Cmd::PortaDown,
        Cmd::VolumeSlide,
        Cmd::VibratoVol,
        Cmd::Volume,
        Cmd::Volume8,
        Cmd::ReverseOffset,
        Cmd::Offset,
        Cmd::Tremor,
        Cmd::Retrig,
        Cmd::Arpeggio,
        Cmd::TonePorta,
        Cmd::TonePortaVol,
        Cmd::ChannelVolSlide,
        Cmd::ChannelVolume,
        Cmd::GlobalVolSlide,
        Cmd::GlobalVolume,
        Cmd::Tempo,
        Cmd::Speed,
        Cmd::Jump,
        Cmd::Break,
        Cmd::None,
    ];
    ORDER.iter().position(|other| *other == cmd).unwrap_or(0) as u8
}

/// Whether an effect acts on the song rather than its channel, so that it
/// can move to another channel.
pub(crate) fn is_global(cmd: Cmd, param: u8) -> bool {
    match cmd {
        Cmd::Jump | Cmd::Break | Cmd::Speed | Cmd::Tempo | Cmd::GlobalVolume | Cmd::GlobalVolSlide | Cmd::Filter => true,
        Cmd::ModEx => matches!(param >> 4, 0 | 6 | 0xE),
        Cmd::S3mEx | Cmd::ExtraFinePorta => matches!(param >> 4, 6 | 9 | 0xB | 0xE),
        _ => false,
    }
}

/// Merges two effects that one effect can stand for: a volume slide with
/// a vibrato or portamento that only continues, an offset with "play
/// backwards". The result is the first of the pair; the second is none.
pub(crate) fn combine(first: (Cmd, u8), second: (Cmd, u8)) -> ((Cmd, u8), (Cmd, u8)) {
    let none = (Cmd::None, 0);
    let merged = |cmd| if cmd == Cmd::Vibrato { Cmd::VibratoVol } else { Cmd::TonePortaVol };
    match (first, second) {
        ((Cmd::VolumeSlide, slide), (cmd @ (Cmd::Vibrato | Cmd::TonePortaVol), 0)) => ((merged(cmd), slide), none),
        ((cmd @ (Cmd::Vibrato | Cmd::TonePortaVol), 0), (Cmd::VolumeSlide, slide)) => ((merged(cmd), slide), none),
        ((Cmd::Offset, offset), (Cmd::S3mEx, 0x9F)) => ((Cmd::ReverseOffset, offset), none),
        ((Cmd::S3mEx, 0x9F), (Cmd::Offset, offset)) => ((Cmd::ReverseOffset, offset), none),
        _ => (first, second),
    }
}

impl Event {
    /// Fits two effects into the cell: one in the volume column if it can
    /// be written there, else the weightier one alone. Returns the effect
    /// that was left out, if any.
    pub(crate) fn fill_two(&mut self, first: (Cmd, u8), second: (Cmd, u8)) -> (Cmd, u8) {
        let (mut first, mut second) = (first, second);
        // Two of the same absolute effect: one is enough.
        if first.0 == second.0
            && matches!(
                first.0,
                Cmd::Arpeggio
                    | Cmd::Panning
                    | Cmd::Offset
                    | Cmd::Jump
                    | Cmd::Volume
                    | Cmd::Break
                    | Cmd::Speed
                    | Cmd::Tempo
                    | Cmd::ChannelVolume
                    | Cmd::GlobalVolume
                    | Cmd::KeyOff
                    | Cmd::EnvelopePosition
                    | Cmd::ReverseOffset
                    | Cmd::Volume8
            )
        {
            second.0 = Cmd::None;
        }
        for attempt in 0..4 {
            let column = volume_command(first.0, first.1, attempt > 1);
            // "Play backwards" would go to a volume column that has no
            // such command here, and is lost.
            let backwards = attempt > 1 && first.0 == Cmd::S3mEx && matches!(first.1, 0x9E | 0x9F);
            if first.0 == Cmd::None || column.is_some() || backwards {
                (self.vol_cmd, self.vol) = column.unwrap_or((VolCmd::None, 0));
                (self.cmd, self.param) = second;
                return (Cmd::None, 0);
            }
            core::mem::swap(&mut first, &mut second);
        }
        if weight(first.0) > weight(second.0) {
            core::mem::swap(&mut first, &mut second);
        }
        (self.vol_cmd, self.vol) = (VolCmd::None, 0);
        (self.cmd, self.param) = second;
        first
    }
}

/// Where an effect goes if its row is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Retry {
    No,
    NextRow,
    PreviousRow,
}

/// A grid of events, to be filled in and turned into a [`Pattern`].
#[derive(Clone, Debug, Default)]
pub(crate) struct Grid {
    pub rows: usize,
    pub channels: usize,
    pub events: Vec<Event>,
}

impl Grid {
    pub(crate) fn new(rows: usize, channels: usize) -> Grid {
        Grid { rows, channels, events: vec![Event::default(); rows * channels] }
    }

    pub(crate) fn get_mut(&mut self, row: usize, channel: usize) -> Option<&mut Event> {
        if row >= self.rows || channel >= self.channels {
            return None;
        }
        self.events.get_mut(row * self.channels + channel)
    }

    fn row_mut(&mut self, row: usize) -> &mut [Event] {
        if row >= self.rows {
            return &mut [];
        }
        self.events.get_mut(row * self.channels..(row + 1) * self.channels).unwrap_or(&mut [])
    }

    /// Puts an effect that concerns the whole song (a break, a speed) on
    /// `row`, in whichever channel has room for it: none is needed if the
    /// row already has that effect; a channel only setting its volume or
    /// panning moves that to its volume column. A full row passes the
    /// effect on as `retry` says. Returns whether the effect found a
    /// place.
    pub(crate) fn write_effect(&mut self, row: usize, cmd: Cmd, param: u8, retry: Retry) -> bool {
        let mut row = row;
        while row < self.rows {
            let events = self.row_mut(row);
            if events.iter().any(|event| event.cmd == cmd) {
                return true;
            }
            if let Some(event) = events.iter_mut().find(|event| event.cmd == Cmd::None) {
                (event.cmd, event.param) = (cmd, param);
                return true;
            }
            for event in events.iter_mut() {
                match event.cmd {
                    Cmd::Volume => (event.vol_cmd, event.vol) = (VolCmd::Volume, event.param.min(64)),
                    Cmd::Panning => {
                        (event.vol_cmd, event.vol) = (VolCmd::Panning, ((event.param as u32 + 2) / 4).min(64) as u8)
                    }
                    _ => continue,
                }
                (event.cmd, event.param) = (cmd, param);
                return true;
            }
            match retry {
                Retry::No => return false,
                Retry::NextRow => row += 1,
                Retry::PreviousRow if row == 0 => return false,
                Retry::PreviousRow => row -= 1,
            }
        }
        false
    }

    pub(crate) fn pattern(&self, rules: &Rules) -> Pattern {
        Pattern { rows: self.rows, cells: self.events.iter().map(|event| event.cell(rules)).collect() }
    }
}

/// A text field padded with spaces, in which a NUL is a blank too.
pub(crate) fn padded_text(bytes: &[u8]) -> String {
    let bytes: Vec<u8> = bytes.iter().map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
    crate::load::reader::decode_text(&bytes)
}

/// A pattern slot the file leaves empty.
pub(crate) fn no_pattern() -> Pattern {
    Pattern { rows: 0, cells: Vec::new() }
}

/// An order list from its bytes, `end` and `skip` being the values of the
/// two markers, if the format has them. Markers ending the list are
/// dropped.
pub(crate) fn orders(bytes: &[u8], end: Option<u8>, skip: Option<u8>) -> Vec<u16> {
    let mut orders: Vec<u16> = bytes
        .iter()
        .map(|entry| match Some(*entry) {
            entry if entry == end => ORDER_END,
            entry if entry == skip => ORDER_SKIP,
            _ => *entry as u16,
        })
        .collect();
    trim_orders(&mut orders);
    orders
}

pub(crate) fn trim_orders(orders: &mut Vec<u16>) {
    while orders.last() == Some(&ORDER_END) {
        orders.pop();
    }
}

/// Decodes a sample of `frames` frames at the reader, which moves past
/// all of it. What the file lacks is silence, as far as `padding` (frames
/// of silence still allowed) stretches; beyond that the sample is cut
/// short.
pub(crate) fn read_sample(reader: &mut Reader, pcm: Pcm, frames: usize, padding: &mut usize) -> (Vec<i16>, Vec<i16>) {
    let present = reader.remaining() / pcm.byte_len(1).max(1);
    let decoded = frames.min(present.saturating_add(*padding));
    *padding -= decoded.saturating_sub(present).min(*padding);
    let bytes = reader.bytes_lenient(pcm.byte_len(frames));
    if pcm.stereo == Some(false) && decoded < frames {
        // The right channel's block starts where the full left one ends.
        let width = pcm.byte_len(1) / 2;
        let mono = Pcm { stereo: None, ..pcm };
        let left = mono.decode(bytes, decoded).0;
        let right = mono.decode(bytes.get(frames * width..).unwrap_or(&[]), decoded).0;
        return (left, right);
    }
    pcm.decode(bytes, decoded)
}

/// ProTracker's effect `command` (0..=15, and FastTracker's letters after
/// them) as a [`Cmd`].
pub(crate) fn mod_effect(command: u8, param: u8) -> (Cmd, u8) {
    const TABLE: [Cmd; 36] = [
        Cmd::Arpeggio,
        Cmd::PortaUp,
        Cmd::PortaDown,
        Cmd::TonePorta,
        Cmd::Vibrato,
        Cmd::TonePortaVol,
        Cmd::VibratoVol,
        Cmd::Tremolo,
        Cmd::Panning,
        Cmd::Offset,
        Cmd::VolumeSlide,
        Cmd::Jump,
        Cmd::Volume,
        Cmd::Break,
        Cmd::ModEx,
        Cmd::Tempo,
        Cmd::GlobalVolume,
        Cmd::GlobalVolSlide,
        Cmd::None,
        Cmd::None,
        Cmd::KeyOff,
        Cmd::EnvelopePosition,
        Cmd::None,
        Cmd::None,
        Cmd::None,
        Cmd::PanSlide,
        Cmd::None,
        Cmd::Retrig,
        Cmd::None,
        Cmd::Tremor,
        Cmd::None,
        Cmd::None,
        Cmd::None,
        Cmd::ExtraFinePorta,
        Cmd::Panbrello,
        Cmd::None,
    ];
    match (command, param) {
        (0, 0) => (Cmd::None, 0),
        (15, 0..=0x1F) => (Cmd::Speed, param),
        (13, _) => (Cmd::Break, (param >> 4).saturating_mul(10).saturating_add(param & 15)),
        _ => match TABLE.get(command as usize) {
            Some(Cmd::None) | None => (Cmd::None, param),
            Some(cmd) => (*cmd, param),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_in_each_numbering() {
        let event = |cmd, param| Event { cmd, param, ..Event::default() };
        let s3m = Rules::new(Format::S3m);
        let it = Rules::new(Format::It);
        let xm = Rules::new(Format::Xm);
        let protracker = Rules::new(Format::Mod);
        let cell = |event: Event, rules: &Rules| {
            let cell = event.cell(rules);
            (cell.effect, cell.param)
        };
        assert_eq!(cell(event(Cmd::Break, 32), &s3m), (3, 0x32));
        assert_eq!(cell(event(Cmd::Break, 32), &it), (3, 32));
        assert_eq!(cell(event(Cmd::Break, 32), &protracker), (13, 0x32));
        assert_eq!(cell(event(Cmd::Panning, 0xFF), &s3m), (24, 0x80));
        assert_eq!(cell(event(Cmd::Panning, 0x80), &Rules { pan7: true, ..it }), (24, 0xFF));
        assert_eq!(cell(event(Cmd::Panning, 0xA4), &Rules { pan7: true, ..it }), (19, 0x91));
        assert_eq!(cell(event(Cmd::GlobalVolume, 0x80), &Rules { global7: true, ..s3m }), (22, 0x40));
        assert_eq!(cell(event(Cmd::GlobalVolume, 0x40), &it), (22, 0x80));
        assert_eq!(cell(event(Cmd::ModEx, 0xA3), &s3m), (4, 0x3F));
        assert_eq!(cell(event(Cmd::ModEx, 0x62), &it), (19, 0xB2));
        assert_eq!(cell(event(Cmd::S3mEx, 0xB2), &xm), (14, 0x62));
        assert_eq!(cell(event(Cmd::Retrig, 0x03), &protracker), (14, 0x93));
        assert_eq!(cell(event(Cmd::Tempo, 0x10), &xm), (15, 0x20));
        // Note slides, in every family but FastTracker's.
        assert_eq!(cell(event(Cmd::NoteSlideUp, 0x32), &it), (EFFECT_NOTE_SLIDE_UP, 0x32));
        assert_eq!(cell(event(Cmd::NoteSlideDownRetrig, 0x11), &protracker), (EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, 0x11));
        assert_eq!(cell(event(Cmd::NoteSlideDown, 0x11), &xm), (0, 0));
        // A volume effect moves to the volume column where there is no such effect.
        let moved = event(Cmd::Volume, 80).cell(&s3m);
        assert_eq!((moved.vol_cmd, moved.vol, moved.effect), (VolCmd::Volume, 64, 0));
        assert_eq!(cell(event(Cmd::Volume, 40), &protracker), (12, 40));
        // Key-off is an effect of its own outside FastTracker's family.
        assert_eq!(cell(event(Cmd::KeyOff, 3), &it), (EFFECT_KEY_OFF, 0));
        assert_eq!(cell(event(Cmd::KeyOff, 3), &xm), (20, 3));
        // A volume column busy with a slide swaps places with a volume effect.
        let swapped = Event { vol_cmd: VolCmd::PortaUp, vol: 4, ..event(Cmd::Volume8, 0x80) }.cell(&it);
        assert_eq!((swapped.vol_cmd, swapped.vol, swapped.effect, swapped.param), (VolCmd::Volume, 32, 6, 0x10));
    }

    #[test]
    fn effect_tables() {
        assert_eq!(mod_effect(0, 0), (Cmd::None, 0));
        assert_eq!(mod_effect(0, 0x37), (Cmd::Arpeggio, 0x37));
        assert_eq!(mod_effect(13, 0x32), (Cmd::Break, 32));
        assert_eq!(mod_effect(15, 0x1F), (Cmd::Speed, 0x1F));
        assert_eq!(mod_effect(15, 0x20), (Cmd::Tempo, 0x20));
        assert_eq!(mod_effect(99, 1), (Cmd::None, 1));
    }

    #[test]
    fn song_effects_find_room() {
        let mut grid = Grid::new(2, 2);
        grid.events[0].cmd = Cmd::Vibrato;
        grid.events[1] = Event { cmd: Cmd::Volume, param: 30, ..Event::default() };
        // The second channel's volume moves to its volume column.
        assert!(grid.write_effect(0, Cmd::Break, 0, Retry::NextRow));
        assert_eq!((grid.events[1].cmd, grid.events[1].vol_cmd, grid.events[1].vol), (Cmd::Break, VolCmd::Volume, 30));
        // Already there.
        assert!(grid.write_effect(0, Cmd::Break, 5, Retry::No));
        assert_eq!(grid.events[1].param, 0);
        // A full row passes it on, or refuses.
        assert!(!grid.write_effect(0, Cmd::Speed, 3, Retry::No));
        assert!(!grid.write_effect(0, Cmd::Speed, 3, Retry::PreviousRow));
        assert!(grid.write_effect(0, Cmd::Speed, 3, Retry::NextRow));
        assert_eq!((grid.events[2].cmd, grid.events[2].param), (Cmd::Speed, 3));
        assert!(!grid.write_effect(5, Cmd::Speed, 3, Retry::NextRow));
        assert!(grid.write_effect(1, Cmd::Tempo, 9, Retry::PreviousRow));
        assert_eq!(grid.events[3].cmd, Cmd::Tempo);
    }

    #[test]
    fn order_lists_and_samples() {
        assert_eq!(orders(&[1, 0xFE, 2, 0xFF, 0xFF], Some(0xFF), Some(0xFE)), vec![1, ORDER_SKIP, 2]);
        assert_eq!(orders(&[1, 0xFF], None, None), vec![1, 0xFF]);

        let data = [0x10u8, 0x20, 0x30];
        let mut padding = 2;
        let mut reader = Reader::new(&data);
        let (left, right) = read_sample(&mut reader, Pcm::default(), 8, &mut padding);
        assert_eq!(left, vec![0x1000, 0x2000, 0x3000, 0, 0]);
        assert!(right.is_empty());
        assert_eq!((padding, reader.remaining()), (0, 0));

        let split = Pcm { stereo: Some(false), ..Pcm::default() };
        let mut reader = Reader::new(&data);
        let (left, right) = read_sample(&mut reader, split, 2, &mut padding);
        assert_eq!((left, right), (vec![0x1000], vec![0x3000]));
    }
}
