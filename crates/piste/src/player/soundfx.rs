//! SoundFX's effects, tick by tick as its own replay routines have them:
//! those of 1.x (15 samples) and of 2.0, or MultiMedia Sound (31), which
//! differ. All of this is from their code.
//!
//! Nothing happens to the pitch on a row's first tick. Whatever a tick does
//! not write stays as it was: a bent pitch is not put back.

use super::effects::Fx;
use super::{Channel, Player};
use crate::module::{
    Cell, EFFECT_SOUNDFX_STEP_DOWN, EFFECT_SOUNDFX_STEP_UP, EFFECT_SOUNDFX_SWING, Format, Module,
};

/// The periods it knows, a semitone apart. Beyond the highest, it goes on.
const PERIODS: [i32; 40] = [
    1076, 1016, 960, 906, 856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320,
    302, 285, 269, 254, 240, 226, 214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113,
];
/// What 1.x keeps before them, from the nearest down; the last goes on. (2.0
/// has only the lowest of the others there, over and over.)
const BELOW: [i32; 23] = [
    0x474, 0x4B8, 0x500, 0x54C, 0x59D, 0x5F2, 0x64C, 0x6AC, 0x712, 0x77E, 0x7F0, 0x869, 0x8E9, 0x971, 0xA01, 0xA99,
    0xB3A, 0xBE5, 0xC9A, 0xD5A, 0xE25, 0xEFC, 0xFE0,
];
/// The vibrato's wave: half a sine.
const WAVE: [u8; 32] = [
    0x00, 0x18, 0x31, 0x4A, 0x61, 0x78, 0x8D, 0xA1, 0xB4, 0xC5, 0xD4, 0xE0, 0xEB, 0xF4, 0xFA, 0xFD, 0xFF, 0xFD, 0xFA,
    0xF4, 0xEB, 0xE0, 0xD4, 0xC5, 0xB4, 0xA1, 0x8D, 0x78, 0x61, 0x4A, 0x31, 0x18,
];

/// A slide of so many semitones under way.
#[derive(Clone, Copy, Debug)]
struct Step {
    now: i32,
    by: i32,
    target: i32,
}

/// 1.x's command 9: to and fro about the note.
#[derive(Clone, Copy, Debug)]
struct Swing {
    note: i32,
    now: i32,
    reach: i32,
    every: u8,
    count: u8,
    falling: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The note's period; in 2.0, with what slides did to it.
    base: i32,
    /// The same on this row, with what its own command 2 did to it.
    bent: i32,
    step: Option<Step>,
    swing: Option<Swing>,
    vibrato: u8,
    vibrato_at: u8,
}

/// Which of the two routines a song is for: whether it is the later one.
fn later(module: &Module) -> Option<bool> {
    match module.type_name.as_str() {
        _ if module.format != Format::Mod => None,
        "sfx" => Some(false),
        "sfx2" => Some(true),
        _ => None,
    }
}

/// Whether the song is SoundFX's, and the effect one that [`tick`] sees to.
///
/// [`tick`]: Player::soundfx_tick
pub(super) fn has_own(module: &Module, effect: u8) -> bool {
    matches!(effect, 0 | 1 | 2 | 4) && later(module).is_some()
}

pub(super) fn made(module: &Module) -> bool {
    later(module).is_some()
}

/// The period so many semitones above another, if it is a note's.
fn above(period: i32, semitones: i32, later: bool) -> Option<i32> {
    let at = PERIODS.iter().position(|&note| note == period)? as i32 + semitones;
    if at < 0 && !later {
        return BELOW.get((-1 - at) as usize).or(BELOW.last()).copied();
    }
    PERIODS.get(at.clamp(0, PERIODS.len() as i32 - 1) as usize).copied()
}

impl State {
    /// The period this tick sets, if it sets one.
    fn tick(&mut self, cell: &Cell, tick: u32, later: bool) -> Option<i32> {
        if let Some(step) = &mut self.step {
            step.now += step.by;
            let there = if step.by < 0 { step.now <= step.target } else { step.now >= step.target };
            if there {
                step.now = step.target;
            }
            let now = step.now;
            if later {
                self.base = now;
                if there {
                    self.step = None;
                }
            }
            // (In 1.x it stays under way until the next note, and nothing
            // else is done meanwhile.)
            return Some(now);
        }
        if let Some(swing) = &mut self.swing {
            swing.count += 1;
            if swing.count < swing.every {
                return None;
            }
            swing.count = 0;
            let way = if swing.falling { -1 } else { 1 };
            swing.now += 8 * way;
            if swing.now == swing.note + swing.reach * way {
                swing.falling = !swing.falling;
            }
            return Some(swing.now);
        }
        let (high, low) = ((cell.param >> 4) as i32, (cell.param & 0x0F) as i32);
        match cell.effect {
            0 if cell.param != 0 => match tick {
                2 | 4 => above(self.base, low, later),
                3 => Some(self.base),
                _ => above(self.base, high, later),
            },
            1 | 2 => {
                self.bent += if cell.effect == 1 { -(cell.param as i32) } else { cell.param as i32 };
                // (1.x forgets it again with the row, and would start from
                // nothing on one without a note. No song seen has that.)
                if later {
                    self.base = self.bent;
                }
                Some(self.bent)
            }
            4 if later => {
                if cell.param != 0 {
                    self.vibrato = cell.param;
                }
                let depth = (self.vibrato & 0x0F) as i32;
                let by = WAVE[(self.vibrato_at >> 2 & 0x1F) as usize] as i32 * depth >> 7;
                let by = if self.vibrato_at & 0x80 != 0 { -by } else { by };
                self.vibrato_at = self.vibrato_at.wrapping_add(self.vibrato >> 2 & 0x3C);
                Some(self.base + by)
            }
            EFFECT_SOUNDFX_STEP_DOWN | EFFECT_SOUNDFX_STEP_UP => {
                // This tick only says where to; the next one moves.
                let (semitones, by) = if cell.effect == EFFECT_SOUNDFX_STEP_UP { (high, -low) } else { (-high, low) };
                let target = above(self.base, semitones, later).unwrap_or(self.base);
                if by != 0 {
                    self.step = Some(Step { now: self.base, by, target });
                }
                None
            }
            EFFECT_SOUNDFX_SWING if !later => {
                // (Without a note there is nothing to swing about.)
                if low != 0 && cell.note != 0 {
                    let note = self.base;
                    self.swing =
                        Some(Swing { note, now: note, reach: high * 8, every: low as u8, count: 0, falling: false });
                }
                None
            }
            _ => None,
        }
    }
}

impl Player {
    pub(super) fn soundfx_tick(&mut self, module: &Module, channel: usize) {
        let Some(later) = later(module) else { return };
        let (tick, first) = (self.tick, self.tick == 0 && self.pass == 0);
        let Channel { cell, period, soundfx, fx, .. } = &mut self.channels[channel];
        if first {
            // A note, or the "stop" that sets the volume to nothing.
            let stops = cell.instrument == 0 && matches!(fx, Fx::SetVolume(0));
            if cell.note != 0 || stops {
                (soundfx.step, soundfx.swing) = (None, None);
            }
            if cell.note != 0 {
                soundfx.base = *period / 4;
            }
            soundfx.bent = soundfx.base;
            soundfx.vibrato_at = 0;
        } else if let Some(set) = soundfx.tick(cell, tick, later) {
            *period = set.max(1) * 4;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The periods a state gives for rows of (note's period, effect,
    /// parameter), six ticks each, a tick that sets nothing being 0.
    fn rows(later: bool, rows: &[(i32, u8, u8)]) -> Vec<[i32; 5]> {
        let mut state = State::default();
        let play = |&(note, effect, param): &(i32, u8, u8)| {
            if note != 0 {
                state = State { base: note, ..State::default() };
            }
            state.bent = state.base;
            let cell = Cell { note: (note != 0) as u8, effect, param, ..Cell::default() };
            std::array::from_fn(|tick| state.tick(&cell, tick as u32 + 1, later).unwrap_or(0))
        };
        rows.iter().map(play).collect()
    }

    #[test]
    fn an_arpeggio_runs_there_and_back() {
        // Up three and seven semitones.
        assert_eq!(rows(false, &[(285, 0, 0x37)]), [[240, 190, 285, 190, 240]]);
        assert_eq!(rows(true, &[(285, 0, 0x37)]), [[240, 190, 285, 190, 240]]);
        // Off the top, the last note goes on.
        assert_eq!(rows(false, &[(120, 0, 0x37)]), [[113, 113, 120, 113, 113]]);
    }

    #[test]
    fn a_step_is_set_on_one_tick_and_taken_on_the_next() {
        // Two semitones up from 428, at 10 a tick: to 381.
        let up = (428, EFFECT_SOUNDFX_STEP_UP, 0x2A);
        let down = (428, EFFECT_SOUNDFX_STEP_DOWN, 0x1A);
        for later in [false, true] {
            assert_eq!(rows(later, &[up, (0, 0, 0)])[0], [0, 418, 408, 398, 388]);
            assert_eq!(rows(later, &[down]), [[0, 438, 448, 453, if later { 0 } else { 453 }]]);
        }
        // Once there, 1.x holds it whatever comes; 2.0 is done.
        let after = [up, (0, 0, 0x37), (0, 0, 0x30)];
        assert_eq!(rows(false, &after)[1..], [[381; 5], [381; 5]]);
        assert_eq!(rows(true, &after)[1..], [[381, 254, 381, 254, 320], [320, 381, 381, 381, 320]]);
    }

    #[test]
    fn a_step_goes_below_the_lowest_note_in_1_x_only() {
        let row = [(1016, EFFECT_SOUNDFX_STEP_DOWN, 0x3F), (0, 0, 0), (0, 0, 0), (0, 0, 0)];
        assert_eq!(rows(false, &row)[3], [1208; 5]);
        assert_eq!(rows(true, &row)[0], [0, 1031, 1046, 1061, 1076]);
    }

    #[test]
    fn a_swing_goes_about_its_note_until_the_next() {
        // One step of 8 either way, on every second tick.
        let swing = rows(false, &[(428, EFFECT_SOUNDFX_SWING, 0x12), (0, 0, 0), (0, 0, 0), (404, 0, 0)]);
        assert_eq!(swing, [[0, 0, 436, 0, 428], [0, 420, 0, 428, 0], [436, 0, 428, 0, 420], [0; 5]]);
        assert_eq!(rows(true, &[(428, EFFECT_SOUNDFX_SWING, 0x12)]), [[0; 5]]);
    }

    #[test]
    fn only_2_0_remembers_a_bend() {
        let bend = [(428, 2, 3), (0, 0, 0x30)];
        assert_eq!(rows(false, &bend), [[431, 434, 437, 440, 443], [360, 428, 428, 428, 360]]);
        // (To no note's period there is nothing so many semitones above.)
        assert_eq!(rows(true, &bend), [[431, 434, 437, 440, 443], [0, 0, 443, 0, 0]]);
    }

    #[test]
    fn only_the_later_one_has_a_vibrato() {
        assert_eq!(rows(true, &[(428, 4, 0x48)]), [[428, 434, 439, 442, 443]]);
        assert_eq!(rows(false, &[(428, 4, 0x48)]), [[0; 5]]);
    }
}
