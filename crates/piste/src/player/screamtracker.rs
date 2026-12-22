//! Scream Tracker 3's own oscillator, as its songs were heard in it.
//!
//! A channel has one position for vibrato and tremolo alike, and what they
//! do to the pitch and volume stays until something else sets them: a row's
//! first tick plays on at the last tick's pitch.

use super::Player;
use super::effects::Fx;
use crate::module::{Format, Module};

/// A channel's oscillator.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// 0..=126 in twos; with `RESTART`, a wave that starts over with its
    /// note does so.
    pub position: u8,
    /// The vibrato's parameter.
    vibrato: u8,
    /// The volume the channel was last given, which a tremolo swings about
    /// and slides do not change.
    pub volume: i32,
    /// The generator behind the random waves.
    random: u16,
}

const RESTART: u8 = 128;

/// Half a turn of the sine, which goes on in the negative.
const SINE: [i32; 32] = [
    0x00, 0x18, 0x31, 0x4A, 0x61, 0x78, 0x8D, 0xA1, 0xB4, 0xC5, 0xD4, 0xE0, 0xEB, 0xF4, 0xFA, 0xFD, 0xFF, 0xFD, 0xFA,
    0xF4, 0xEB, 0xE0, 0xD4, 0xC5, 0xB4, 0xA1, 0x8D, 0x78, 0x61, 0x4A, 0x31, 0x18,
];

/// Whether Scream Tracker itself saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.format == Format::S3m && module.tracker.starts_with("Scream Tracker")
}

/// A note's period at a sample's speed, in whole numbers. Scream Tracker
/// halves its table for each octave, dropping what is left over, and only
/// then fits it to the sample; others who write S3M round once.
pub(super) fn period(module: &Module, key: i32, c5_speed: u32) -> i32 {
    let base = (crate::tables::OCTAVE_PERIODS[(key % 12) as usize] as u64) << 5;
    let (octave, speed) = (key / 12, c5_speed.max(1) as u64);
    let period = if made(module) { 8363 * (base >> octave) / speed } else { 8363 * base / (speed << octave) };
    period.clamp(1, 1 << 30) as i32
}

impl State {
    /// A row's effect comes: any but a vibrato, a tremolo or a volume
    /// slide has the next wave start over.
    pub fn row(&mut self, effect: u8) {
        if !matches!(effect, 0 | 4 | 8 | 11 | 18 | 21) {
            self.position |= RESTART;
        }
    }

    /// Takes up a vibrato's parameter: 0 is the last one again, and a speed
    /// of 0 the last speed, but a depth of 0 is none.
    pub fn vibrato_memory(&mut self, parameter: u8) {
        if parameter & 0xF0 != 0 {
            self.vibrato = parameter;
        } else if parameter != 0 {
            self.vibrato = self.vibrato & 0xF0 | parameter;
        }
    }

    /// The wave where it stands, 255 at its fullest, then moved on.
    fn swing(&mut self, wave: u8, speed: u8) -> i32 {
        if self.position & RESTART != 0 {
            self.position = if wave & 4 != 0 { self.position & 127 } else { 0 };
        }
        let step = (self.position >> 1) as usize;
        let value = match wave & 3 {
            1 if step == 0 => 0,
            1 => step as i32 * 8 - 256,
            2 => if step < 32 { 255 } else { 0 },
            _ => if step < 32 { SINE[step] } else { -SINE[step - 32] },
        };
        let mut next = self.position;
        if wave & 3 == 3 {
            self.random = ((self.random as u32 * 0xCDEF) >> 16).wrapping_add(0x1727) as u16;
            next = next.wrapping_add(self.random as u8 & 0x1E);
        }
        self.position = next.wrapping_add(speed << 1) & 126;
        value
    }
}

impl Player {
    /// `Hxy`, `Uxy` and `Kxy`: the pitch swings about the channel's own.
    pub(super) fn vibrato_scream(&mut self, channel: usize, fine: bool) {
        let state = &mut self.channels[channel];
        let own = state.st3_original.unwrap_or(state.period);
        if own == 0 {
            return;
        }
        let (speed, depth) = (state.scream.vibrato >> 4, (state.scream.vibrato & 15) as i32);
        let swing = state.scream.swing(state.vibrato_wave, speed) * depth;
        state.st3_original = Some(own);
        state.period = own + (swing >> if fine { 7 } else { 5 });
    }

    /// `Rxy`: the volume swings about the one the channel was given.
    pub(super) fn tremolo_scream(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        let Fx::Tremolo(parameter) = state.fx else { return };
        if state.scream.volume <= 0 {
            return;
        }
        let swing = state.scream.swing(state.tremolo_wave, parameter >> 4) * (parameter & 15) as i32;
        state.volume = (state.scream.volume + (swing >> 7)).clamp(0, 63);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn octaves_are_halved_before_the_sample_is_fitted() {
        // B-5: 907 * 16 >> 5 is 453, and 453 * 8363 / 8183 is 462.
        let mut module = Module::new(Format::S3m);
        module.tracker = "Scream Tracker 3.20 - 3.21 (SB)".into();
        assert_eq!(period(&module, 83, 8183), 462);
        module.tracker = "OpenMPT 1.31".into();
        assert_eq!(period(&module, 83, 8183), 463);
    }
}
