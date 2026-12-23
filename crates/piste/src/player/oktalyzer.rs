//! Oktalyzer's commands that move a note by semitones, tick by tick as its
//! own replay routine has them (OKPlay, by the tracker's author), which has
//! them twice: for a channel to itself and for one of a pair mixed in
//! software.
//!
//! All act from a row's first tick, and what a tick sets stays until
//! something else is set.

use super::{Player, protracker_period};
use crate::module::{EFFECT_OKTALYZER, Module};

/// The commands, in the order of [`EFFECT_OKTALYZER`]: `a`, `b`, `c`, `d`,
/// `u`, `l` and `h`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    DownBaseUp,
    BaseUpBaseDown,
    UpUpBase,
    Down,
    Up,
    DownOnce,
    UpOnce,
}

const COMMANDS: [Command; 7] = [
    Command::DownBaseUp,
    Command::BaseUpBaseDown,
    Command::UpUpBase,
    Command::Down,
    Command::Up,
    Command::DownOnce,
    Command::UpOnce,
];

/// The number of a pair's volume, set by its first channel. (The next is the
/// second's.)
const PAIR_VOLUME: usize = 2 * COMMANDS.len();

/// What a pair's volume is after a tick of command `v`.
fn pair_volume(volume: i32, parameter: u8, tick: u32) -> i32 {
    let by = (parameter & 0x0F) as i32;
    let to = match parameter {
        0..=0x40 => parameter as i32,
        0x41..=0x4F => volume - by,
        0x50..=0x5F => volume + by,
        0x60..=0x6F if tick == 0 => volume - by,
        0x70..=0x7F if tick == 0 => volume + by,
        _ => volume,
    };
    to.clamp(0, 64)
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The note, in semitones from the lowest, with what slides did to it.
    note: i32,
    /// In a pair: what is played, which a slide moves too.
    now: i32,
    /// In a pair's first channel: the part of a word that the last buffers
    /// left over.
    carry: f64,
}

/// Paula's clock over a frame of the screen: what a tick lasts.
const FRAME: f64 = 313.0 * 227.0;

/// How much of the lower note's sample a buffer of so many words takes, over
/// what it is due. The buffer is played at the higher note's period; the
/// routine steps through the lower one's sample from its start each time, and
/// takes a whole number of words of it, never fewer than are due.
fn lower_takes(words: u32, higher: i32, lower: i32) -> f64 {
    let ratio = ((higher as u64) << 16) / lower.max(1) as u64;
    let bytes = 2 * words as u64;
    let taken = (bytes * ratio).div_ceil(1 << 16).next_multiple_of(2);
    taken as f64 * lower as f64 / (bytes as f64 * higher as f64)
}

impl State {
    fn play(&mut self, note: i32) {
        (self.note, self.now) = (note, note);
    }

    /// What this tick sets, in semitones from the lowest note.
    fn tick(&mut self, command: Command, paired: bool, parameter: u8, tick: u32) -> Option<i32> {
        let (high, low) = ((parameter >> 4) as i32, (parameter & 0x0F) as i32);
        let by = match (command, tick) {
            (Command::DownBaseUp, _) => [-high, 0, low][tick as usize % 3],
            (Command::BaseUpBaseDown, _) => [0, low, 0, -high][tick as usize % 4],
            (Command::UpUpBase, 0) => return None,
            (Command::UpUpBase, _) => [high, low, 0][(tick as usize - 1) % 3],
            (Command::Down, _) | (Command::DownOnce, 0) => {
                return Some(self.slide(paired, -(parameter as i32)));
            }
            (Command::Up, _) | (Command::UpOnce, 0) => {
                return Some(self.slide(paired, parameter as i32));
            }
            _ => return None,
        };
        self.now = self.note + by;
        Some(self.held(paired))
    }

    fn slide(&mut self, paired: bool, by: i32) -> i32 {
        self.note += by;
        self.now = if paired { self.now + by } else { self.note };
        self.held(paired)
    }

    /// The highest note is lower in a pair. There, what is played is itself
    /// brought back; the note never is.
    fn held(&mut self, paired: bool) -> i32 {
        if paired {
            self.now = self.now.clamp(0, 33);
            self.now
        } else {
            self.now.clamp(0, 35)
        }
    }
}

pub(super) fn made(module: &Module) -> bool {
    module.type_name == "okt"
}

impl Player {
    pub(super) fn oktalyzer_tick(&mut self, module: &Module, channel: usize) {
        let first = self.tick == 0 && self.pass == 0;
        let tick = self.tick;
        let state = &mut self.channels[channel];
        let cell = state.cell;
        if first && (49..=84).contains(&cell.note) && module.samples.get(state.sample).is_some() {
            state.oktalyzer.play(cell.note as i32 - 49);
        }
        let Some(at) = cell.effect.checked_sub(EFFECT_OKTALYZER).map(usize::from) else { return };
        if at > PAIR_VOLUME + 1 {
            return;
        }
        let Some(&command) = COMMANDS.get(at % COMMANDS.len()) else { return };
        if at >= 2 * COMMANDS.len() {
            let volume = pair_volume(state.channel_volume, cell.param, tick);
            state.channel_volume = volume;
            let other = if at == PAIR_VOLUME { channel.checked_add(1) } else { channel.checked_sub(1) };
            if let Some(other) = other.and_then(|other| self.channels.get_mut(other)) {
                other.channel_volume = volume;
            }
            return;
        }
        if let Some(note) = state.oktalyzer.tick(command, at >= COMMANDS.len(), cell.param, tick) {
            state.period = protracker_period(48 + note, 0, false);
        }
    }

    /// Sets the lower note of each mixed pair to the pitch the mixing gives
    /// it, a little sharp.
    pub(super) fn oktalyzer_mix(&mut self, module: &Module) {
        for first in (0..7).filter(|first| module.mixed_pairs >> first & 1 != 0) {
            let sounds = |channel: usize| {
                let voice = self.voices.get(channel)?;
                (voice.active && !voice.dying && !self.is_over(voice)).then_some(voice.period / 4)
            };
            let (Some(a), Some(b)) = (sounds(first), sounds(first + 1)) else { continue };
            if a == b || a.min(b) < 1 {
                continue;
            }
            let state = &mut self.channels[first].oktalyzer;
            let due = FRAME / (2.0 * a.min(b) as f64) + state.carry;
            let words = due.floor().max(1.0);
            state.carry = due - words;
            let lower = &mut self.voices[if a > b { first } else { first + 1 }].cursor;
            lower.increment = (lower.increment as f64 * lower_takes(words as u32, a.min(b), a.max(b))) as _;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notes four ticks of each row set after a note, 99 for none.
    fn rows(note: i32, paired: bool, rows: &[(Command, u8)]) -> Vec<[i32; 4]> {
        let mut state = State::default();
        state.play(note);
        let row = |&(command, parameter): &(Command, u8)| {
            std::array::from_fn(|tick| state.tick(command, paired, parameter, tick as u32).unwrap_or(99))
        };
        rows.iter().map(row).collect()
    }

    #[test]
    fn each_arpeggio_has_its_order() {
        for paired in [false, true] {
            assert_eq!(rows(12, paired, &[(Command::DownBaseUp, 0x37)]), [[9, 12, 19, 9]]);
            assert_eq!(rows(12, paired, &[(Command::BaseUpBaseDown, 0x37)]), [[12, 19, 12, 9]]);
            assert_eq!(rows(12, paired, &[(Command::UpUpBase, 0x37)]), [[99, 15, 19, 12]]);
        }
    }

    #[test]
    fn slides_move_the_note_for_good() {
        let slides = [(Command::Down, 1), (Command::UpOnce, 5), (Command::DownBaseUp, 0x11)];
        assert_eq!(rows(12, false, &slides), [[11, 10, 9, 8], [13, 99, 99, 99], [12, 13, 14, 12]]);
        // In a pair a slide goes on from what an arpeggio left.
        let after = [(Command::DownBaseUp, 0x37), (Command::Up, 1)];
        assert_eq!(rows(12, false, &after)[1], [13, 14, 15, 16]);
        assert_eq!(rows(12, true, &after)[1], [10, 11, 12, 13]);
    }

    #[test]
    fn a_pairs_volume_slides_from_the_first_tick() {
        let ticks = |parameter| [0, 1].map(|tick| pair_volume(40, parameter, tick));
        assert_eq!(ticks(0x10), [16, 16]);
        assert_eq!(ticks(0x43), [37, 37]);
        assert_eq!(ticks(0x53), [43, 43]);
        assert_eq!(ticks(0x63), [37, 40]);
        assert_eq!(ticks(0x73), [43, 40]);
        assert_eq!(ticks(0x83), [40, 40]);
        assert_eq!((pair_volume(2, 0x4F, 1), pair_volume(60, 0x5F, 1)), (0, 64));
    }

    #[test]
    fn a_pairs_lower_note_is_sharp() {
        // 339 over 404: of 174.5 bytes due, 176; of 176.2, 178.
        assert!((lower_takes(104, 339, 404) - 1.0084).abs() < 1e-4);
        assert!((lower_takes(105, 339, 404) - 1.0101).abs() < 1e-4);
        // An octave is exact.
        assert_eq!(lower_takes(104, 214, 428), 1.0);
    }

    #[test]
    fn notes_stop_at_the_ends() {
        assert_eq!(rows(34, false, &[(Command::Up, 1), (Command::DownOnce, 1)]), [[35, 35, 35, 35], [35, 99, 99, 99]]);
        assert_eq!(rows(32, true, &[(Command::Up, 1), (Command::DownOnce, 1)]), [[33, 33, 33, 33], [32, 99, 99, 99]]);
        assert_eq!(rows(1, false, &[(Command::Down, 1)]), [[0, 0, 0, 0]]);
    }
}
