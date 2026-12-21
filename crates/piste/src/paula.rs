//! The Amiga's sound chip, Paula, for MOD files.
//!
//! Paula does not interpolate: each sample value is held until the next,
//! so its output is a staircase, whose hard edges are a large part of how
//! Amiga music sounds. Reproducing that at an ordinary output rate needs
//! care, because a staircase has energy far above half the output rate
//! and drawing it naively folds that back down as noise. Here every step
//! is laid down band-limited (a "BLEP": the difference between an ideal
//! step and one with nothing above the output's range), which keeps the
//! edges and loses the fold-back.
//!
//! After the chip came analogue filters, which differed by machine: the
//! A500 had a fixed gentle low-pass, both it and the A1200 a steeper one
//! tied to the power LED that music could switch on and off.

use std::sync::OnceLock;

use crate::mixer::{Cursor, FRAC_BITS};
use crate::wave::{GUARD_BEFORE, Wave};

/// Which machine's output stage to imitate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Amiga {
    /// No emulation: MODs go through the ordinary resampler.
    Off,
    /// Paula with the Amiga 500's fixed low-pass: the darker sound.
    A500,
    /// Paula as the Amiga 1200 lets it through: brighter.
    #[default]
    A1200,
}

/// Output samples a step's correction spreads over on either side.
const HALF: usize = 8;
/// Table entries per output sample.
const OVERSAMPLE: usize = 32;
const RING: usize = 32;

/// The correction to add around a unit step, sampled every 1/32 of an
/// output sample from `-HALF` to `+HALF` samples around it.
fn residual() -> &'static [f32] {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        // A windowed sinc with a little room left below half the rate.
        let cutoff = 0.92;
        let points = 2 * HALF * OVERSAMPLE;
        let kernel: Vec<f64> = (0..=points)
            .map(|index| {
                let x = index as f64 / OVERSAMPLE as f64 - HALF as f64;
                let ideal = if x.abs() < 1e-9 {
                    cutoff
                } else {
                    (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
                };
                // Blackman window.
                let phase = index as f64 / points as f64 * std::f64::consts::TAU;
                let window = 0.42 - 0.5 * phase.cos() + 0.08 * (2.0 * phase).cos();
                ideal * window
            })
            .collect();
        // Integrate into a step response, normalise it to rise from 0 to 1,
        // and take away the ideal step.
        let total: f64 = kernel.iter().sum();
        let mut running = 0.0;
        kernel
            .iter()
            .enumerate()
            .map(|(index, value)| {
                running += value;
                let x = index as f64 / OVERSAMPLE as f64 - HALF as f64;
                let ideal = if x >= 0.0 { 1.0 } else { 0.0 };
                (running / total - ideal) as f32
            })
            .collect()
    })
}

/// The correction laid out by where in an output frame the step falls:
/// for each of `OVERSAMPLE + 1` phases, the `2 * HALF` values the frames
/// after it take, in order.
fn phases() -> &'static [[f32; 2 * HALF]] {
    static TABLE: OnceLock<Vec<[f32; 2 * HALF]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let table = residual();
        (0..=OVERSAMPLE)
            .map(|phase| std::array::from_fn(|tap| table[(tap * OVERSAMPLE + phase).min(table.len() - 1)]))
            .collect()
    })
}

/// A voice's Paula channel: the value being held and the corrections
/// already laid down for output still to come.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Channel {
    hold: f32,
    ring: [f32; RING],
    at: usize,
}

impl Channel {
    /// Renders `wave` from `cursor` as Paula would, into `out` in units of
    /// 16-bit sample values. Returns the frames produced before the wave
    /// ran out; the output lags the position by `HALF` frames.
    pub fn render(&mut self, wave: &Wave, cursor: &mut Cursor, out: &mut [f32]) -> usize {
        let phases = phases();
        let looping = wave.loops();
        let limit = (if looping { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
        let loop_start = (wave.loop_start as u64) << FRAC_BITS;
        let increment = cursor.increment;
        let data = wave.data.as_slice();
        let mut produced = 0;

        for slot in out.iter_mut() {
            if !looping && cursor.position >= limit {
                break;
            }
            // The naive staircase: this frame holds the current value.
            self.ring[(self.at + HALF) % RING] += self.hold;

            // Every source frame boundary crossed during this output frame
            // is a step to the next value.
            let start = cursor.position;
            let end = start + increment;
            let mut boundary = ((start >> FRAC_BITS) + 1) << FRAC_BITS;
            while boundary <= end && increment > 0 {
                let mut position = boundary;
                if position >= limit {
                    if !looping {
                        // Running off the end is a step down to silence.
                        position = u64::MAX;
                    } else {
                        position = loop_start + (position - loop_start) % (limit - loop_start);
                    }
                }
                let value = if position == u64::MAX {
                    0.0
                } else {
                    data.get((position >> FRAC_BITS) as usize + GUARD_BEFORE).copied().unwrap_or(0) as f32
                };
                let step = value - self.hold;
                if step != 0.0 {
                    // How far into this output frame the step falls.
                    let offset = (boundary - start) as f64 / increment as f64;
                    let phase = ((1.0 - offset) * OVERSAMPLE as f64) as usize;
                    // The step lands between frames `at` and `at + 1`; the
                    // next frames take the ideal step through `hold`.
                    let correction = &phases[phase.min(OVERSAMPLE)];
                    let first = (self.at + 1) % RING;
                    let (head, tail) = correction.split_at((RING - first).min(2 * HALF));
                    for (slot, value) in self.ring[first..].iter_mut().zip(head) {
                        *slot += step * value;
                    }
                    for (slot, value) in self.ring.iter_mut().zip(tail) {
                        *slot += step * value;
                    }
                    self.hold = value;
                }
                boundary += 1 << FRAC_BITS;
            }

            cursor.position = end;
            if cursor.position >= limit && looping {
                cursor.position = loop_start + (cursor.position - loop_start) % (limit - loop_start);
            }

            *slot = self.ring[self.at];
            self.ring[self.at] = 0.0;
            self.at = (self.at + 1) % RING;
            produced += 1;
        }
        out[produced..].fill(0.0);
        produced
    }
}

/// The analogue stage after Paula, for one output channel.
#[derive(Clone, Copy, Debug, Default)]
struct Stage {
    /// One-pole low-pass state (the A500's fixed filter).
    fixed: f32,
    /// Two-pole Butterworth state (the LED filter).
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

/// The output filters of the machine being imitated, for both channels.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Output {
    left: Stage,
    right: Stage,
}

impl Output {
    /// Filters a block in place. `led` is the state of the LED filter,
    /// which the music controls.
    pub fn process(&mut self, model: Amiga, led: bool, rate: u32, left: &mut [f32], right: &mut [f32]) {
        if model == Amiga::Off {
            return;
        }
        let rate = rate as f32;
        // The A500's fixed RC low-pass sits near 4.9 kHz; the A1200's is
        // far above anything audible, so it is left out.
        let fixed = (model == Amiga::A500).then(|| 1.0 - (-std::f32::consts::TAU * 4900.0 / rate).exp());
        // The LED filter: 12 dB an octave from about 3.2 kHz.
        let led = led.then(|| {
            let cutoff = if model == Amiga::A500 { 3275.0 } else { 3091.0 };
            let k = (std::f32::consts::PI * (cutoff / rate).min(0.45)).tan();
            let norm = 1.0 / (1.0 + std::f32::consts::SQRT_2 * k + k * k);
            let b0 = k * k * norm;
            (b0, 2.0 * b0, b0, 2.0 * (k * k - 1.0) * norm, (1.0 - std::f32::consts::SQRT_2 * k + k * k) * norm)
        });
        for (stage, samples) in [(&mut self.left, left), (&mut self.right, right)] {
            for sample in samples.iter_mut() {
                let mut value = *sample;
                if let Some(alpha) = fixed {
                    stage.fixed += (value - stage.fixed) * alpha;
                    value = stage.fixed;
                }
                if let Some((b0, b1, b2, a1, a2)) = led {
                    let out = b0 * value + b1 * stage.x1 + b2 * stage.x2 - a1 * stage.y1 - a2 * stage.y2;
                    stage.x2 = stage.x1;
                    stage.x1 = value;
                    stage.y2 = stage.y1;
                    stage.y1 = if out.abs() < 1e-20 { 0.0 } else { out };
                    value = out;
                }
                *sample = value;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind, Sample};
    use crate::wave::Prepared;

    fn square() -> Wave {
        let mut sample = Sample {
            data: [vec![10_000; 8], vec![-10_000; 8]].concat(),
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 16 },
            ..Sample::default()
        };
        Prepared::take(&mut sample).main
    }

    #[test]
    fn the_correction_fades_out_and_sums_with_the_step_to_a_smooth_rise() {
        let table = residual();
        assert!(table[0].abs() < 1e-3);
        assert!(table[table.len() - 1].abs() < 1e-3);
        // Just before the step the band-limited edge has already begun to
        // rise; just after, it has not yet arrived.
        let middle = HALF * OVERSAMPLE;
        assert!(table[middle - 1] > 0.3 && table[middle - 1] < 0.7);
        assert!(table[middle] < -0.3 && table[middle] > -0.7);
    }

    #[test]
    fn levels_are_held_and_edges_stay_within_reach() {
        let wave = square();
        let mut channel = Channel::default();
        // A third of a source frame per output frame: 24 frames a level.
        let mut cursor = Cursor { position: 0, increment: (1u64 << FRAC_BITS) / 3 };
        let mut out = vec![0.0; 480];
        assert_eq!(channel.render(&wave, &mut cursor, &mut out), 480);
        // Mid-level, well away from the edges, the staircase is flat.
        let settled = &out[HALF + 100..HALF + 110];
        for value in settled {
            assert!((value.abs() - 10_000.0).abs() < 60.0, "{value}");
        }
        // Band-limiting overshoots a little (Gibbs), but only a little.
        let peak = out.iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak < 12_500.0, "{peak}");
        // And the mean of a full cycle of a symmetric square is zero.
        let cycle: f32 = out[HALF + 48..HALF + 48 + 48].iter().sum();
        assert!(cycle.abs() < 2_000.0, "{cycle}");
    }

    #[test]
    fn unlooped_waves_end() {
        let mut sample = Sample { data: vec![5_000; 10], ..Sample::default() };
        let wave = Prepared::take(&mut sample).main;
        let mut channel = Channel::default();
        let mut cursor = Cursor { position: 0, increment: 1 << FRAC_BITS };
        let mut out = vec![0.0; 64];
        let produced = channel.render(&wave, &mut cursor, &mut out);
        assert_eq!(produced, 10);
        assert_eq!(&out[10..], &[0.0; 54]);
    }

    #[test]
    fn the_led_filter_darkens_the_sound() {
        let mut output = Output::default();
        let tone = |frequency: f32| -> Vec<f32> {
            (0..4800).map(|i| (i as f32 * std::f32::consts::TAU * frequency / 48_000.0).sin()).collect()
        };
        let level = |samples: &[f32]| samples[2400..].iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        let (mut low, mut scratch) = (tone(200.0), tone(200.0));
        output.process(Amiga::A1200, true, 48_000, &mut low, &mut scratch);
        let (mut high, mut scratch) = (tone(12_000.0), tone(12_000.0));
        Output::default().process(Amiga::A1200, true, 48_000, &mut high, &mut scratch);
        assert!(level(&low) > 0.95, "{}", level(&low));
        assert!(level(&high) < 0.1, "{}", level(&high));
        // With the LED off an A1200 passes everything.
        let mut bright = tone(12_000.0);
        let mut other = tone(12_000.0);
        Output::default().process(Amiga::A1200, false, 48_000, &mut bright, &mut other);
        assert!(level(&bright) > 0.99);
    }
}
