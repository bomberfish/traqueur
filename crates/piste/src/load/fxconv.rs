//! Effect translation shared by the loaders of later formats.
//!
//! These formats have their own effect sets, which libopenmpt maps on load
//! to one internal command set and then plays by the rules of the nearest
//! of the four big trackers. The loaders here do the same: they build
//! cells as [`Cmd`], whose effect is an [`Fx`] (libopenmpt's `CMD_*`), and
//! [`Cmd::to_cell`] stores it in the numbering of the module's [`Format`].
//!
//! [`Cmd::fill_in_two`] is libopenmpt's way of fitting two effects into
//! one cell: one moves into the volume column if it can, else the more
//! important one (by [`Fx::weight`]) is kept.

use crate::module::{Cell, Format, NOTE_CUT, NOTE_NONE, NOTE_OFF, Pattern, VolCmd};

/// Volume-column commands as numbered by libopenmpt. 1..=13 are
/// [`VolCmd`]'s discriminants; these two have no equivalent there.
pub(crate) const VOL_PLAY_CONTROL: u8 = 14;
pub(crate) const VOL_OFFSET: u8 = 15;

/// libopenmpt's internal effect commands, as far as these loaders use them.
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
    Panning8,
    Offset,
    VolumeSlide,
    PositionJump,
    Volume,
    PatternBreak,
    Retrig,
    Speed,
    Tempo,
    Tremor,
    ModCmdEx,
    S3mCmdEx,
    ChannelVolume,
    ChannelVolSlide,
    GlobalVolume,
    GlobalVolSlide,
    KeyOff,
    Panbrello,
    XFinePorta,
    PanningSlide,
    SetEnvPosition,
    Midi,
    Finetune,
    ReverseOffset,
}

impl Fx {
    /// How much an effect matters when only one of two can be kept:
    /// libopenmpt's `GetEffectWeight`, higher is more important.
    pub(crate) fn weight(self) -> u8 {
        match self {
            Fx::None => 0,
            Fx::SetEnvPosition => 3,
            Fx::KeyOff => 5,
            Fx::Tremolo => 6,
            Fx::Vibrato => 8,
            Fx::XFinePorta => 9,
            Fx::Finetune => 10,
            Fx::Panbrello => 12,
            Fx::S3mCmdEx => 13,
            Fx::ModCmdEx => 14,
            Fx::Midi => 16,
            Fx::PanningSlide => 18,
            Fx::Panning8 => 19,
            Fx::PortaUp => 24,
            Fx::PortaDown => 28,
            Fx::VolumeSlide => 31,
            Fx::VibratoVol => 33,
            Fx::Volume => 34,
            Fx::ReverseOffset => 37,
            Fx::Offset => 39,
            Fx::Tremor => 40,
            Fx::Retrig => 41,
            Fx::Arpeggio => 43,
            Fx::TonePorta => 45,
            Fx::TonePortaVol => 46,
            Fx::ChannelVolSlide => 50,
            Fx::ChannelVolume => 51,
            Fx::GlobalVolSlide => 52,
            Fx::GlobalVolume => 53,
            Fx::Tempo => 54,
            Fx::Speed => 55,
            Fx::PositionJump => 56,
            Fx::PatternBreak => 57,
        }
    }

    /// The effect's letter `A`..=`Z` as 1..=26 in Scream Tracker and
    /// Impulse Tracker patterns, or 0 if those have no such effect.
    pub(crate) fn letter(self) -> u8 {
        let letter = match self {
            Fx::Speed => b'A',
            Fx::PositionJump => b'B',
            Fx::PatternBreak => b'C',
            Fx::VolumeSlide => b'D',
            Fx::PortaDown => b'E',
            Fx::PortaUp => b'F',
            Fx::TonePorta => b'G',
            Fx::Vibrato => b'H',
            Fx::Tremor => b'I',
            Fx::Arpeggio => b'J',
            Fx::VibratoVol => b'K',
            Fx::TonePortaVol => b'L',
            Fx::ChannelVolume => b'M',
            Fx::ChannelVolSlide => b'N',
            Fx::Offset => b'O',
            Fx::PanningSlide => b'P',
            Fx::Retrig => b'Q',
            Fx::Tremolo => b'R',
            Fx::S3mCmdEx => b'S',
            Fx::Tempo => b'T',
            Fx::GlobalVolume => b'V',
            Fx::GlobalVolSlide => b'W',
            Fx::Panning8 => b'X',
            Fx::Panbrello => b'Y',
            Fx::Midi => b'Z',
            _ => return 0,
        };
        letter - b'@'
    }

    /// The effect's number 0..=35 (`0-9A-Z`) in ProTracker and FastTracker
    /// patterns, if those have such an effect.
    pub(crate) fn number(self) -> Option<u8> {
        Some(match self {
            Fx::Arpeggio => 0,
            Fx::PortaUp => 1,
            Fx::PortaDown => 2,
            Fx::TonePorta => 3,
            Fx::Vibrato => 4,
            Fx::TonePortaVol => 5,
            Fx::VibratoVol => 6,
            Fx::Tremolo => 7,
            Fx::Panning8 => 8,
            Fx::Offset => 9,
            Fx::VolumeSlide => 10,
            Fx::PositionJump => 11,
            Fx::Volume => 12,
            Fx::PatternBreak => 13,
            Fx::ModCmdEx => 14,
            Fx::Speed | Fx::Tempo => 15,
            Fx::GlobalVolume => 16,
            Fx::GlobalVolSlide => 17,
            Fx::KeyOff => 20,
            Fx::SetEnvPosition => 21,
            Fx::PanningSlide => 25,
            Fx::Retrig => 27,
            Fx::Tremor => 29,
            Fx::XFinePorta => 33,
            Fx::Panbrello => 34,
            Fx::Midi => 35,
            _ => return None,
        })
    }
}

/// The tone portamento speeds of Impulse Tracker's volume column `G0`..`G9`.
const VOLUME_PORTA: [u8; 10] = [0x00, 0x01, 0x04, 0x08, 0x10, 0x20, 0x40, 0x60, 0x80, 0xFF];

/// Tries to express an effect as a volume-column command (libopenmpt's
/// `ConvertToVolCommand`). With `force`, precision may be lost. The result
/// is a libopenmpt volume command number and its value.
pub(crate) fn to_vol_command(fx: Fx, param: u8, force: bool) -> Option<(u8, u8)> {
    let vol = |cmd: VolCmd, value: u8| Some((cmd as u8, value));
    match fx {
        Fx::Volume => vol(VolCmd::Volume, param.min(64)),
        Fx::PortaUp if force || (param & 3 == 0 && param < 0xE0) => vol(VolCmd::PortaUp, param / 4),
        Fx::PortaDown if force || (param & 3 == 0 && param < 0xE0) => vol(VolCmd::PortaDown, param / 4),
        Fx::TonePorta => {
            if param >= 0xF0 {
                return vol(VolCmd::TonePorta, 9);
            }
            let index = VOLUME_PORTA.iter().position(|speed| if force { param <= *speed } else { param == *speed })?;
            vol(VolCmd::TonePorta, index as u8)
        }
        Fx::Vibrato => {
            if force {
                vol(VolCmd::VibratoDepth, (param & 0x0F).min(9))
            } else if param & 0x0F > 9 || param & 0xF0 != 0 {
                None
            } else {
                vol(VolCmd::VibratoDepth, param & 0x0F)
            }
        }
        Fx::Panning8 => vol(VolCmd::Panning, if param == 255 { 64 } else { param / 4 }),
        Fx::VolumeSlide => {
            if param == 0 {
                None
            } else if param & 0x0F == 0 {
                vol(VolCmd::SlideUp, param >> 4)
            } else if param & 0xF0 == 0 {
                vol(VolCmd::SlideDown, param)
            } else if param & 0x0F == 0x0F {
                vol(VolCmd::FineUp, param >> 4)
            } else if param & 0xF0 == 0xF0 {
                vol(VolCmd::FineDown, param & 0x0F)
            } else {
                None
            }
        }
        Fx::S3mCmdEx => match param & 0xF0 {
            0x80 => vol(VolCmd::Panning, ((param & 0x0F) << 2) + 2),
            0x90 if param >= 0x9E && force => Some((VOL_PLAY_CONTROL, param - 0x9E + 2)),
            _ => None,
        },
        Fx::ModCmdEx => match param & 0xF0 {
            0x80 => vol(VolCmd::Panning, ((param & 0x0F) << 2) + 2),
            0xA0 => vol(VolCmd::FineUp, param & 0x0F),
            0xB0 => vol(VolCmd::FineDown, param & 0x0F),
            _ => None,
        },
        _ => None,
    }
}

/// Merges a volume slide with a parameterless vibrato or tone portamento
/// into the combined effect, and an offset with "play backwards" into a
/// reverse offset (libopenmpt's `CombineEffects`). On success the result is
/// in the first pair and the second is cleared.
pub(crate) fn combine_effects(e1: &mut Fx, p1: &mut u8, e2: &mut Fx, p2: &mut u8) -> bool {
    let merged = |other: Fx| if other == Fx::Vibrato { Fx::VibratoVol } else { Fx::TonePortaVol };
    if *e1 == Fx::VolumeSlide && matches!(*e2, Fx::Vibrato | Fx::TonePortaVol) && *p2 == 0 {
        *e1 = merged(*e2);
    } else if *e2 == Fx::VolumeSlide && matches!(*e1, Fx::Vibrato | Fx::TonePortaVol) && *p1 == 0 {
        *e1 = merged(*e1);
        *p1 = *p2;
    } else if *e1 == Fx::Offset && *e2 == Fx::S3mCmdEx && *p2 == 0x9F {
        *e1 = Fx::ReverseOffset;
    } else if *e1 == Fx::S3mCmdEx && *p1 == 0x9F && *e2 == Fx::Offset {
        *e1 = Fx::ReverseOffset;
        *p1 = *p2;
    } else {
        return false;
    }
    *e2 = Fx::None;
    true
}

/// A pattern cell in libopenmpt's terms, before it is stored in the
/// module's own numbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Cmd {
    pub note: u8,
    pub instrument: u8,
    /// A libopenmpt volume command number: a [`VolCmd`] discriminant,
    /// [`VOL_PLAY_CONTROL`] or [`VOL_OFFSET`].
    pub vol_cmd: u8,
    pub vol: u8,
    pub fx: Fx,
    pub param: u8,
}

impl Cmd {
    pub(crate) fn set_vol(&mut self, cmd: VolCmd, value: u8) {
        self.vol_cmd = cmd as u8;
        self.vol = value;
    }

    pub(crate) fn set_fx(&mut self, fx: Fx, param: u8) {
        self.fx = fx;
        self.param = param;
    }

    /// Sets the effect from a ProTracker or FastTracker effect number
    /// (0..=35 for `0-9A-Z`) and parameter, as libopenmpt's
    /// `ConvertModCommand` does: `Fxx` below 0x20 is the speed, a pattern
    /// break's parameter is read as decimal, and the letters FastTracker
    /// does not use are no effect.
    pub(crate) fn set_mod_command(&mut self, command: u8, param: u8) {
        const EFFECTS: [Fx; 36] = [
            Fx::Arpeggio,
            Fx::PortaUp,
            Fx::PortaDown,
            Fx::TonePorta,
            Fx::Vibrato,
            Fx::TonePortaVol,
            Fx::VibratoVol,
            Fx::Tremolo,
            Fx::Panning8,
            Fx::Offset,
            Fx::VolumeSlide,
            Fx::PositionJump,
            Fx::Volume,
            Fx::PatternBreak,
            Fx::ModCmdEx,
            Fx::Tempo,
            Fx::GlobalVolume,
            Fx::GlobalVolSlide,
            Fx::None,
            Fx::None,
            Fx::KeyOff,
            Fx::SetEnvPosition,
            Fx::None,
            Fx::None,
            Fx::None,
            Fx::PanningSlide,
            Fx::None,
            Fx::Retrig,
            Fx::None,
            Fx::Tremor,
            Fx::None,
            Fx::None,
            Fx::None,
            Fx::XFinePorta,
            Fx::Panbrello,
            Fx::Midi,
        ];
        self.fx = Fx::None;
        self.param = param;
        if command == 0 && param == 0 {
        } else if command == 0x0F && param < 0x20 {
            self.fx = Fx::Speed;
        } else if let Some(fx) = EFFECTS.get(command as usize) {
            self.fx = *fx;
            if self.fx == Fx::PatternBreak {
                self.param = (param >> 4).wrapping_mul(10).wrapping_add(param & 0x0F);
            }
        }
    }

    /// Rewrites a cell holding a FastTracker effect as Impulse Tracker's
    /// equivalent, the way libopenmpt converts XM cells to IT. Effects
    /// without an equivalent are dropped. The note and volume column can
    /// change too: `ECx` and `Kxx` become notes, `Cxx` a volume.
    pub(crate) fn xm_to_it(&mut self) {
        match self.fx {
            Fx::Arpeggio if self.param == 0 => self.fx = Fx::None,
            Fx::ModCmdEx => {
                let low = self.param & 0x0F;
                (self.fx, self.param) = match self.param >> 4 {
                    0x0 => (Fx::None, self.param),
                    0x1 => (Fx::PortaUp, self.param | 0xF0),
                    0x2 => (Fx::PortaDown, self.param | 0xF0),
                    0x3 => (Fx::S3mCmdEx, low | 0x10),
                    0x4 => (Fx::S3mCmdEx, (low & 0x03) | 0x30),
                    0x5 => (Fx::S3mCmdEx, (self.param ^ 0x58) | 0x20),
                    0x6 => (Fx::S3mCmdEx, low | 0xB0),
                    0x7 => (Fx::S3mCmdEx, (low & 0x03) | 0x40),
                    0x9 => (Fx::Retrig, low),
                    0xA if low != 0 => (Fx::VolumeSlide, (low << 4) | 0x0F),
                    0xB if low != 0 => (Fx::VolumeSlide, 0xF0 | low.min(0x0E)),
                    0xA | 0xB => (Fx::None, self.param),
                    0xC if low == 0 => {
                        self.note = NOTE_CUT;
                        (Fx::None, self.param)
                    }
                    0xD if low == 0 => (Fx::None, self.param),
                    _ => (Fx::S3mCmdEx, self.param),
                };
            }
            Fx::Volume => {
                // The effect overrides a volume in the volume column.
                if self.vol_cmd == VolCmd::None as u8 || self.vol_cmd == VolCmd::Volume as u8 {
                    self.set_vol(VolCmd::Volume, self.param.min(64));
                    self.set_fx(Fx::None, 0);
                } else if self.vol_cmd == VolCmd::Panning as u8 {
                    let panning = self.vol;
                    self.set_vol(VolCmd::Volume, self.param.min(64));
                    self.set_fx(Fx::S3mCmdEx, 0x80 | (panning / 4));
                }
            }
            Fx::PortaUp | Fx::PortaDown => self.param = self.param.min(0xDF),
            Fx::XFinePorta => match self.param & 0xF0 {
                0x10 => self.set_fx(Fx::PortaUp, (self.param & 0x0F) | 0xE0),
                0x20 => self.set_fx(Fx::PortaDown, (self.param & 0x0F) | 0xE0),
                0x50 | 0x60 | 0x70 | 0x90 | 0xA0 => self.fx = Fx::S3mCmdEx,
                _ => {}
            },
            Fx::KeyOff if self.note == NOTE_NONE => {
                self.note = NOTE_OFF;
                if self.param == 0 {
                    self.instrument = 0;
                }
                self.set_fx(Fx::S3mCmdEx, 0xD0 | self.param.min(0x0F));
            }
            // Left and right swap, and the slide becomes a fine one.
            Fx::PanningSlide => {
                self.param = if self.param & 0xF0 != 0 {
                    0xF0 | (self.param >> 4).min(0x0E)
                } else {
                    0x0F | ((self.param & 0x0F).min(0x0E) << 4)
                };
            }
            // With linear slides FastTracker's vibrato is half as deep.
            Fx::Vibrato => self.param = (self.param & 0xF0) | ((self.param & 0x0F) * 2).min(15),
            Fx::GlobalVolume => self.param = self.param.min(0x40) * 2,
            _ => {}
        }
        // FastTracker remembers an offset only next to a note.
        if self.fx == Fx::Offset && !(1..=120).contains(&self.note) {
            self.fx = Fx::None;
        }
        if self.fx.letter() == 0 {
            self.fx = Fx::None;
        }
    }

    /// Fits two effects into the cell, overwriting its volume and effect
    /// columns (libopenmpt's `FillInTwoCommands`). Returns the effect that
    /// had to be dropped, if any.
    pub(crate) fn fill_in_two(&mut self, mut e1: Fx, mut p1: u8, mut e2: Fx, mut p2: u8, low_res_offset: bool) -> Option<(Fx, u8)> {
        // Of two identical absolute effects only the first matters.
        if e1 == e2
            && matches!(
                e1,
                Fx::Arpeggio
                    | Fx::Panning8
                    | Fx::Offset
                    | Fx::PositionJump
                    | Fx::Volume
                    | Fx::PatternBreak
                    | Fx::Speed
                    | Fx::Tempo
                    | Fx::ChannelVolume
                    | Fx::GlobalVolume
                    | Fx::KeyOff
                    | Fx::SetEnvPosition
                    | Fx::Midi
                    | Fx::Finetune
                    | Fx::ReverseOffset
            )
        {
            e2 = Fx::None;
        }

        for attempt in 0..4 {
            let converted = to_vol_command(e1, p1, attempt > 1);
            if e1 == Fx::None || converted.is_some() {
                let (cmd, value) = converted.unwrap_or((0, 0));
                self.vol_cmd = cmd;
                self.vol = value;
                self.set_fx(e2, p2);
                return None;
            }
            core::mem::swap(&mut e1, &mut e2);
            core::mem::swap(&mut p1, &mut p2);
        }

        // Only one can stay: the weightier, as the second.
        if e1.weight() > e2.weight() {
            core::mem::swap(&mut e1, &mut e2);
            core::mem::swap(&mut p1, &mut p2);
        }
        if e2 == Fx::Offset && (low_res_offset || p2 == 0) {
            self.vol_cmd = VOL_OFFSET;
            self.vol = if p2 != 0 { ((p2 as u32 * 9 / 255) as u8).max(1) } else { 0 };
            self.set_fx(e1, p1);
            return None;
        }
        self.vol_cmd = 0;
        self.vol = 0;
        self.set_fx(e2, p2);
        Some((e1, p1))
    }

    /// The cell as stored in a module of the given format. Effects the
    /// format's numbering cannot name are dropped, except a plain "set
    /// volume", which moves to a free volume column; so are the two volume
    /// commands [`VolCmd`] lacks. Parameters are libopenmpt's, except
    /// where the format writes them differently in its files.
    pub(crate) fn to_cell(self, format: Format) -> Cell {
        let (mut vol_cmd, mut vol) = match self.vol_cmd {
            1 => (VolCmd::Volume, self.vol),
            2 => (VolCmd::Panning, self.vol),
            3 => (VolCmd::SlideUp, self.vol),
            4 => (VolCmd::SlideDown, self.vol),
            5 => (VolCmd::FineUp, self.vol),
            6 => (VolCmd::FineDown, self.vol),
            7 => (VolCmd::VibratoSpeed, self.vol),
            8 => (VolCmd::VibratoDepth, self.vol),
            9 => (VolCmd::PanSlideLeft, self.vol),
            10 => (VolCmd::PanSlideRight, self.vol),
            11 => (VolCmd::TonePorta, self.vol),
            12 => (VolCmd::PortaUp, self.vol),
            13 => (VolCmd::PortaDown, self.vol),
            VOL_OFFSET if format != Format::Xm => (VolCmd::Offset, self.vol),
            _ => (VolCmd::None, 0),
        };
        // In files of the three older trackers a pattern break's row is
        // written in decimal digits, and ProTracker's `Fxx` is a speed
        // below 0x20 and a tempo from there on.
        let param = match (format, self.fx) {
            (Format::Mod | Format::Xm | Format::S3m, Fx::PatternBreak) => ((self.param / 10).min(15) << 4) | (self.param % 10),
            (Format::Mod | Format::Xm, Fx::Speed) => self.param.min(0x1F),
            (Format::Mod | Format::Xm, Fx::Tempo) => self.param.max(0x20),
            _ => self.param,
        };
        let stored = match format {
            Format::S3m | Format::It => match self.fx.letter() {
                0 => None,
                letter => Some((letter, param)),
            },
            Format::Mod | Format::Xm => self.fx.number().map(|number| (number, param)),
        };
        // Key-off is only FastTracker's letter; elsewhere it is an effect
        // of its own, on the first tick whatever its parameter. Playing
        // backwards has effects of its own too.
        let stored = match (format, self.fx) {
            (Format::Mod | Format::S3m | Format::It, Fx::KeyOff) => Some((crate::module::EFFECT_KEY_OFF, 0)),
            (Format::Mod | Format::S3m | Format::It, Fx::S3mCmdEx) if matches!(param, 0x9E | 0x9F) => {
                Some((crate::module::EFFECT_PLAY_BACKWARDS, param & 1))
            }
            (Format::Mod | Format::S3m | Format::It, Fx::ReverseOffset) => Some((crate::module::EFFECT_REVERSE_OFFSET, param)),
            _ => stored,
        };
        let (effect, param) = match stored {
            Some(pair) => pair,
            None => {
                if self.fx == Fx::Volume && vol_cmd == VolCmd::None {
                    vol_cmd = VolCmd::Volume;
                    vol = self.param.min(64);
                }
                (0, 0)
            }
        };
        Cell { note: self.note, instrument: self.instrument, vol_cmd, vol, effect, param }
    }
}

/// Stores a grid of `rows * channels` cells as a pattern.
pub(crate) fn pattern_from(cmds: &[Cmd], rows: usize, format: Format) -> Pattern {
    Pattern { rows, cells: cmds.iter().map(|cmd| cmd.to_cell(format)).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_column_conversion() {
        assert_eq!(to_vol_command(Fx::Volume, 80, false), Some((1, 64)));
        assert_eq!(to_vol_command(Fx::PortaUp, 0x10, false), Some((12, 4)));
        assert_eq!(to_vol_command(Fx::PortaUp, 0x11, false), None);
        assert_eq!(to_vol_command(Fx::PortaUp, 0x11, true), Some((12, 4)));
        assert_eq!(to_vol_command(Fx::TonePorta, 0x20, false), Some((11, 5)));
        assert_eq!(to_vol_command(Fx::TonePorta, 0x21, false), None);
        assert_eq!(to_vol_command(Fx::TonePorta, 0x21, true), Some((11, 6)));
        assert_eq!(to_vol_command(Fx::Panning8, 255, false), Some((2, 64)));
        assert_eq!(to_vol_command(Fx::VolumeSlide, 0x30, false), Some((3, 3)));
        assert_eq!(to_vol_command(Fx::VolumeSlide, 0xF2, false), Some((6, 2)));
        assert_eq!(to_vol_command(Fx::VolumeSlide, 0x23, false), None);
        assert_eq!(to_vol_command(Fx::S3mCmdEx, 0x9F, true), Some((VOL_PLAY_CONTROL, 3)));
        assert_eq!(to_vol_command(Fx::Speed, 6, true), None);
    }

    #[test]
    fn two_effects_in_one_cell() {
        // One moves to the volume column.
        let mut cmd = Cmd::default();
        assert_eq!(cmd.fill_in_two(Fx::Speed, 3, Fx::Panning8, 0x80, false), None);
        assert_eq!((cmd.vol_cmd, cmd.vol, cmd.fx, cmd.param), (2, 0x20, Fx::Speed, 3));
        // Neither fits: the weightier stays, the other is reported lost.
        let mut cmd = Cmd::default();
        assert_eq!(cmd.fill_in_two(Fx::Tremor, 0x11, Fx::PatternBreak, 2, false), Some((Fx::Tremor, 0x11)));
        assert_eq!((cmd.vol_cmd, cmd.fx, cmd.param), (0, Fx::PatternBreak, 2));
        // A duplicate absolute effect is dropped.
        let mut cmd = Cmd::default();
        assert_eq!(cmd.fill_in_two(Fx::Speed, 3, Fx::Speed, 4, false), None);
        assert_eq!((cmd.vol_cmd, cmd.fx, cmd.param), (0, Fx::Speed, 3));
    }

    #[test]
    fn fasttracker_effects_to_impulse_tracker() {
        let convert = |command: u8, param: u8, note: u8| {
            let mut cmd = Cmd { note, ..Cmd::default() };
            cmd.set_mod_command(command, param);
            cmd.xm_to_it();
            cmd
        };
        assert_eq!(convert(0x0F, 0x06, 0).fx, Fx::Speed);
        assert_eq!(convert(0x0F, 0x7D, 0).fx, Fx::Tempo);
        assert_eq!((convert(0x0D, 0x32, 0).fx, convert(0x0D, 0x32, 0).param), (Fx::PatternBreak, 32));
        assert_eq!(convert(0, 0, 0).fx, Fx::None);
        assert_eq!((convert(0, 0x37, 0).fx, convert(0, 0x37, 0).param), (Fx::Arpeggio, 0x37));
        // Extended effects.
        let fine = convert(0x0E, 0x13, 0);
        assert_eq!((fine.fx, fine.param), (Fx::PortaUp, 0xF3));
        let slide = convert(0x0E, 0xA2, 0);
        assert_eq!((slide.fx, slide.param), (Fx::VolumeSlide, 0x2F));
        let cut = convert(0x0E, 0xC0, 0);
        assert_eq!((cut.fx, cut.note), (Fx::None, NOTE_CUT));
        let delay = convert(0x0E, 0xD3, 0);
        assert_eq!((delay.fx, delay.param), (Fx::S3mCmdEx, 0xD3));
        // A volume moves to the volume column.
        let volume = convert(0x0C, 0x50, 0);
        assert_eq!((volume.fx, volume.vol_cmd, volume.vol), (Fx::None, 1, 64));
        // Key off without a note becomes a delayed note-off.
        let off = convert(20, 3, 0);
        assert_eq!((off.fx, off.param, off.note), (Fx::S3mCmdEx, 0xD3, NOTE_OFF));
        assert_eq!(convert(20, 3, 61).fx, Fx::None);
        // Vibrato depth doubles; the global volume too.
        assert_eq!(convert(4, 0x39, 0).param, 0x3F);
        assert_eq!(convert(16, 0x30, 0).param, 0x60);
        // Offsets need a note; envelope positions do not exist.
        assert_eq!(convert(9, 0x10, 0).fx, Fx::None);
        assert_eq!(convert(9, 0x10, 61).fx, Fx::Offset);
        assert_eq!(convert(21, 5, 61).fx, Fx::None);
        let pan = convert(25, 0x30, 0);
        assert_eq!((pan.fx, pan.param), (Fx::PanningSlide, 0xF3));
    }

    #[test]
    fn combining() {
        let (mut e1, mut p1, mut e2, mut p2) = (Fx::Vibrato, 0, Fx::VolumeSlide, 0x20);
        assert!(combine_effects(&mut e1, &mut p1, &mut e2, &mut p2));
        assert_eq!((e1, p1, e2), (Fx::VibratoVol, 0x20, Fx::None));
        let (mut e1, mut p1, mut e2, mut p2) = (Fx::Vibrato, 0x41, Fx::VolumeSlide, 0x20);
        assert!(!combine_effects(&mut e1, &mut p1, &mut e2, &mut p2));
    }

    #[test]
    fn storing() {
        let cmd = Cmd { note: 61, instrument: 2, vol_cmd: 1, vol: 40, fx: Fx::Tempo, param: 0x80 };
        let it = cmd.to_cell(Format::It);
        assert_eq!((it.vol_cmd, it.vol, it.effect, it.param), (VolCmd::Volume, 40, 20, 0x80));
        let xm = cmd.to_cell(Format::Xm);
        assert_eq!((xm.effect, xm.param), (15, 0x80));
        // What a format cannot name is dropped; a volume moves over.
        let cmd = Cmd { fx: Fx::Volume, param: 70, ..Cmd::default() };
        let it = cmd.to_cell(Format::It);
        assert_eq!((it.vol_cmd, it.vol, it.effect, it.param), (VolCmd::Volume, 64, 0, 0));
        let cmd = Cmd { vol_cmd: VOL_OFFSET, vol: 3, fx: Fx::Finetune, param: 0x90, ..Cmd::default() };
        assert!(cmd.to_cell(Format::Xm).is_empty());
        // The volume column's offset, outside FastTracker's family.
        let it = cmd.to_cell(Format::It);
        assert_eq!((it.vol_cmd, it.vol, it.effect, it.param), (VolCmd::Offset, 3, 0, 0));
        // A pattern break to row 32, as each family writes it.
        let cmd = Cmd { fx: Fx::PatternBreak, param: 32, ..Cmd::default() };
        assert_eq!((cmd.to_cell(Format::It).effect, cmd.to_cell(Format::It).param), (3, 32));
        assert_eq!((cmd.to_cell(Format::S3m).effect, cmd.to_cell(Format::S3m).param), (3, 0x32));
        assert_eq!((cmd.to_cell(Format::Mod).effect, cmd.to_cell(Format::Mod).param), (13, 0x32));
        // ProTracker cannot say "speed 40" or "tempo 20".
        let cmd = Cmd { fx: Fx::Speed, param: 40, ..Cmd::default() };
        assert_eq!((cmd.to_cell(Format::Mod).effect, cmd.to_cell(Format::Mod).param), (15, 0x1F));
        let cmd = Cmd { fx: Fx::Tempo, param: 20, ..Cmd::default() };
        assert_eq!((cmd.to_cell(Format::Xm).effect, cmd.to_cell(Format::Xm).param), (15, 0x20));
    }
}
