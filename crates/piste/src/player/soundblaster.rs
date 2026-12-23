//! The eight bits a Sound Blaster took, as the trackers that mixed for one
//! made them.
//!
//! Each looks a sample up in a table for its volume, which leaves a quiet
//! voice only a few steps, adds up a side's voices and brings the sum down to
//! a byte. What is lost on the way is a rough hiss that comes and goes with the
//! notes. The arithmetic is the programs' own: Scream Tracker 3's from
//! st3play, the others' read from Scream Tracker 2.3, MultiTracker 1.01b and
//! Composer 669 1.3.
//!
//! It is worked out for a side as the card had it, whatever the song's panning
//! or the listener's stereo separation make of the two after that.

use super::{composer669, multitracker, screamtracker, screamtracker2};
use crate::module::Module;

/// Whose arithmetic to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    ScreamTracker2,
    ScreamTracker3 {
        /// How far the sum is brought down: the song's master volume.
        master: u8,
    },
    MultiTracker {
        /// The song's channels, which the sum is divided by.
        channels: i32,
        /// How many of them each side has.
        sides: [i32; 2],
    },
    Composer669,
}

/// One tracker's mixing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SoundBlaster {
    program: Program,
    /// What the smallest step of a voice comes to in the output, from a
    /// channel all the way to its side.
    step: f32,
    /// Where the channels of the left and the right are, from 0 to 1. The same
    /// where all go to both.
    places: [f32; 2],
}

/// A voice's place in its volume table.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Quiet {
    /// Out of the table's loudest.
    volume: u8,
    /// Undoes what the voice's gains do for its volume, which the table does.
    scale: f32,
}

impl SoundBlaster {
    /// How the song's tracker mixed, if it did for a Sound Blaster in eight
    /// bits.
    pub(super) fn of(module: &Module) -> Option<SoundBlaster> {
        let pans = || module.channel_settings.iter().map(|setting| setting.pan);
        let mono = pans().all(|pan| pan == 128);
        let program = if screamtracker2::made(module) {
            Program::ScreamTracker2
        } else if screamtracker::made(module) && module.ultrasound.is_none() && module.mix_rate.is_some() {
            // (What a mono mix has is doubled, for each side takes half.)
            Program::ScreamTracker3 { master: (if mono { module.mix_volume / 2 } else { module.mix_volume }).max(16) }
        } else if multitracker::made(module) && !multitracker::for_ultrasound(module) {
            let left = pans().filter(|&pan| pan < 128).count() as i32;
            let channels = (module.channels as i32).max(1);
            Program::MultiTracker { channels, sides: [left, channels - left] }
        } else if composer669::made(module) {
            Program::Composer669
        } else {
            return None;
        };
        let place = |right: bool| {
            let pan = pans().find(|&pan| pan != 128 && (pan > 128) == right);
            // (All the way to a side is all the way, where the player has it so.)
            let whole = module.fixed_panning || program == Program::Composer669;
            pan.map_or(if mono { 0.5 } else { right as u8 as f32 }, |pan| {
                (if whole && pan == 255 { 256.0 } else { pan as f32 }) / 256.0
            })
        };
        let mut mixing = SoundBlaster { program, step: 0.0, places: [place(false), place(true)] };
        mixing.step = mixing.unit() * module.mix_volume as f32 / 128.0 / 32768.0;
        Some(mixing)
    }

    /// The smallest step of a voice, in those of a 16-bit sample at full
    /// volume.
    fn unit(&self) -> f32 {
        if self.program == Program::ScreamTracker2 { 1024.0 } else { 256.0 }
    }

    /// A voice at `level`, out of 1. One that is silent has no place.
    pub(super) fn quiet(&self, level: f32) -> Option<Quiet> {
        let loudest = if self.program == Program::Composer669 { 15.0 } else { 64.0 };
        let volume = (level * loudest).round().clamp(0.0, loudest) as u8;
        (volume > 0).then(|| Quiet { volume, scale: self.unit() / level })
    }

    /// A sample as the volume table has it.
    fn looked_up(&self, sample: i32, volume: i32) -> i32 {
        match self.program {
            Program::ScreamTracker2 => (sample * volume) >> 8,
            Program::ScreamTracker3 { .. } => {
                // Four for each step of the volume, and one more from the 21st
                // on and from the 42nd, up to 255.
                let volume = volume.min(63);
                (sample * (volume * 4 + volume / 21)) >> 8
            }
            Program::MultiTracker { .. } => ((sample + 1) * volume) >> 6,
            // (Its middle is lower the quieter the voice, which so pushes its
            // whole side down.)
            Program::Composer669 => ((sample + 128) * volume * 17) / 255 - 8 * volume - 8,
        }
    }

    /// Puts a voice's samples, one after another as they are, through its
    /// volume table.
    pub(super) fn look_up(&self, quiet: Quiet, samples: &mut [f32]) {
        for sample in samples {
            *sample = self.looked_up((*sample / 256.0).floor() as i32, quiet.volume as i32) as f32 * quiet.scale;
        }
    }

    /// What a voice turned all the way down still adds to the left and the
    /// right, if anything.
    pub(super) fn at_rest(&self, pan: u8, separation: f32) -> Option<(f32, f32)> {
        (self.program == Program::Composer669).then(|| {
            let place = (0.5 + (self.places[usize::from(pan > 128)] - 0.5) * separation).clamp(0.0, 1.0);
            let pushed = self.looked_up(0, 0) as f32 * self.step;
            (pushed * (1.0 - place), pushed * place)
        })
    }

    /// A side's sum as the card is given it, in steps of a voice.
    fn brought_down(&self, sum: f32, side: usize) -> f32 {
        // (The sums are whole numbers but for the rounding of floats, or while
        // a volume is smoothed.)
        let whole = (sum + 0.02).floor() as i32;
        match self.program {
            Program::ScreamTracker2 => whole as f32,
            Program::ScreamTracker3 { master } => {
                let master = master as i32;
                let wide = 2048 * 16 / master;
                let (from, step) = ((2048 - wide) / 2, 65536 / wide);
                let byte = |sum: i32| match ((1024 + sum) & 2047) - from {
                    at if at < 0 => -128,
                    at if at < wide => ((at * step) >> 8) - 128,
                    _ => 127,
                };
                (byte(whole) - byte(0)) as f32 * 128.0 / master as f32
            }
            Program::MultiTracker { channels, sides } => {
                let silence = 127 * sides[side];
                ((whole + silence).div_euclid(channels) - silence.div_euclid(channels)) as f32 * channels as f32
            }
            Program::Composer669 => (whole >> 2) as f32 * 4.0,
        }
    }

    /// Brings the mix down to what the card is given. `separation` is how far
    /// apart the sides are heard, 1 being as the song has them.
    pub(super) fn bring_down(&self, separation: f32, left: &mut [f32], right: &mut [f32]) {
        let [a, b] = self.places.map(|place| (0.5 + (place - 0.5) * separation).clamp(0.0, 1.0));
        let apart = b - a;
        for (left, right) in left.iter_mut().zip(right) {
            if apart < 0.01 {
                // Both sides have the same.
                let sum = self.brought_down((*left + *right) / self.step, 0) * self.step;
                (*left, *right) = (sum * (1.0 - a), sum * a);
                continue;
            }
            let first = (b * *left - (1.0 - b) * *right) / apart;
            let second = ((1.0 - a) * *right - a * *left) / apart;
            let first = self.brought_down(first / self.step, 0) * self.step;
            let second = self.brought_down(second / self.step, 1) * self.step;
            (*left, *right) = (first * (1.0 - a) + second * (1.0 - b), first * a + second * b);
        }
    }
}

/// A Sound Blaster Pro's output filter: a Butterworth of the second order at
/// 3.2 kHz, as those who measured one found it.
#[derive(Clone, Copy, Debug)]
pub(super) struct ProFilter {
    pub rate: u32,
    /// What the newest three inputs and the last two outputs count for.
    inputs: [f32; 3],
    outputs: [f32; 2],
    /// Those of the left and the right that are past.
    past: [[f32; 4]; 2],
}

impl ProFilter {
    pub(super) fn new(rate: u32) -> ProFilter {
        let turn = (std::f64::consts::PI * (3_200.0 / rate.max(1) as f64).min(0.49)).tan();
        let scale = 1.0 / (1.0 + std::f64::consts::SQRT_2 * turn + turn * turn);
        let input = turn * turn * scale;
        let outputs = [2.0 * (turn * turn - 1.0) * scale, (1.0 - std::f64::consts::SQRT_2 * turn + turn * turn) * scale];
        ProFilter {
            rate,
            inputs: [input, 2.0 * input, input].map(|share| share as f32),
            outputs: outputs.map(|share| share as f32),
            past: [[0.0; 4]; 2],
        }
    }

    pub(super) fn process(&mut self, left: &mut [f32], right: &mut [f32]) {
        for (side, past) in [left, right].into_iter().zip(&mut self.past) {
            for value in side {
                let input = *value;
                let output = input * self.inputs[0] + past[0] * self.inputs[1] + past[1] * self.inputs[2]
                    - past[2] * self.outputs[0]
                    - past[3] * self.outputs[1];
                *past = [input, past[0], output, past[2]];
                *value = output;
            }
            // (What dies away is not to slow the arithmetic down.)
            for value in past {
                if value.abs() < 1e-15 {
                    *value = 0.0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pro_s_filter_halves_the_power_at_its_corner() {
        let level = |hertz: f32| {
            let mut filter = ProFilter::new(48_000);
            let tone: Vec<f32> = (0..9_600).map(|at| (std::f32::consts::TAU * hertz * at as f32 / 48_000.0).sin()).collect();
            let (mut left, mut right) = (tone.clone(), vec![0.0; tone.len()]);
            // (Block sizes make no difference.)
            for (left, right) in left.chunks_mut(701).zip(right.chunks_mut(701)) {
                filter.process(left, right);
            }
            assert!(right.iter().all(|value| *value == 0.0));
            let power = |sound: &[f32]| sound[4_800..].iter().map(|value| value * value).sum::<f32>();
            10.0 * (power(&left) / power(&tone)).log10()
        };
        assert!(level(300.0).abs() < 0.05);
        assert!((level(3_200.0) + 3.0).abs() < 0.05);
        // Twelve decibels an octave.
        assert!((level(6_400.0) + 12.6).abs() < 0.5, "{}", level(6_400.0));
    }

    fn mixing(program: Program) -> SoundBlaster {
        SoundBlaster { program, step: 1.0, places: [0.0, 1.0] }
    }

    #[test]
    fn volume_tables_are_the_trackers_own() {
        let st3 = mixing(Program::ScreamTracker3 { master: 48 });
        // From Scream Tracker's table: 80, 85 and 255 out of 256.
        assert_eq!([20, 21, 63, 64].map(|volume| st3.looked_up(-128, volume)), [-40, -43, -128, -128]);
        let st2 = mixing(Program::ScreamTracker2);
        assert_eq!([(127, 64), (-1, 1), (127, 2)].map(|(sample, volume)| st2.looked_up(sample, volume)), [31, -1, 0]);
        let multi = mixing(Program::MultiTracker { channels: 4, sides: [2, 2] });
        assert_eq!([(127, 64), (0, 64), (0, 63), (-128, 64)].map(|(sample, volume)| multi.looked_up(sample, volume)), [128, 1, 0, -127]);
        // Composer 669's middle sinks as a voice gets quieter.
        let composer = mixing(Program::Composer669);
        assert_eq!([15, 8, 1, 0].map(|volume| composer.looked_up(0, volume)), [0, -4, -8, -8]);
    }

    #[test]
    fn sums_come_down_to_bytes() {
        let st3 = mixing(Program::ScreamTracker3 { master: 64 });
        // Two steps of the sum to one of the card's; past the ends it clips.
        assert_eq!([0.0, 1.0, 2.0, 255.0, 900.0, -900.0].map(|sum| st3.brought_down(sum, 0)), [0.0, 0.0, 2.0, 254.0, 254.0, -256.0]);
        let composer = mixing(Program::Composer669);
        assert_eq!([3.0, 4.0, -1.0].map(|sum| composer.brought_down(sum, 0)), [0.0, 4.0, -4.0]);
        // MultiTracker's side of two in a song of four: a quarter each.
        let multi = mixing(Program::MultiTracker { channels: 4, sides: [2, 2] });
        assert_eq!([0.0, 1.0, 2.0, -3.0].map(|sum| multi.brought_down(sum, 1)), [0.0, 0.0, 4.0, -4.0]);
    }

    #[test]
    fn sides_are_brought_down_apart() {
        let st3 = SoundBlaster { program: Program::ScreamTracker3 { master: 64 }, step: 1.0, places: [0.0, 1.0] };
        for separation in [1.0, 0.5] {
            let (a, b) = (0.5 - 0.5 * separation, 0.5 + 0.5 * separation);
            // 11 on the left and -5 on the right.
            let (mut left, mut right) = ([11.0 * (1.0 - a) - 5.0 * (1.0 - b)], [11.0 * a - 5.0 * b]);
            st3.bring_down(separation, &mut left, &mut right);
            assert_eq!((left[0], right[0]), (10.0 * (1.0 - a) - 6.0 * (1.0 - b), 10.0 * a - 6.0 * b));
        }
        // Heard in mono the sides are one.
        let (mut left, mut right) = ([5.5], [5.5]);
        st3.bring_down(0.0, &mut left, &mut right);
        assert_eq!((left[0], right[0]), (5.0, 5.0));
    }
}
