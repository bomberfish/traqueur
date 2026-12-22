//! The Amiga's sound chip, Paula, and the analogue stage after it.
//!
//! Paula does not interpolate: each sample value, already multiplied by the
//! channel's volume, is held until the next, so its output is a staircase
//! whose hard edges are a large part of how Amiga music sounds. Drawing a
//! staircase at an ordinary output rate folds its high harmonics back down
//! as noise, so every step is laid down band-limited instead: as a
//! minimum-phase "BLEP", the difference between an ideal step and one with
//! nothing above the output's range, which begins at the step itself and
//! adds no delay.
//!
//! What Paula does is followed where it is audible: a new period takes
//! hold only when the channel fetches its next sample, and the volume is
//! read at that moment too, so a change of either is a step in the
//! staircase, not a ramp.
//!
//! After the chip comes the machine's output stage, modelled from the
//! component values on its schematics (as Olav Sørensen's ProTracker 2
//! clone does): on the A500 (rev 6A) a 1-pole RC low-pass near 4.4 kHz;
//! on both machines a 1-pole RC high-pass near 5 Hz, and the "LED" filter,
//! a 2-pole Sallen-Key low-pass near 3.1 kHz that music can switch on and
//! off. The A1200's own low-pass sits far above hearing and is left out.

use std::f64::consts::PI;
use std::sync::OnceLock;

use crate::mixer::{Cursor, FRAC_BITS};
use crate::player::Block;
use crate::wave::{GUARD_BEFORE, Wave};

/// Which machine's output stage to imitate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Amiga {
    /// No emulation: Amiga music goes through the ordinary resampler.
    Off,
    /// Paula with the Amiga 500's fixed low-pass: the darker sound.
    A500,
    /// Paula as the Amiga 1200 lets it through: brighter.
    #[default]
    A1200,
}

/// Zero crossings the step's band-limiting reaches over, and table entries
/// per output sample: the parameters for mixing at 44.1 or 48 kHz without
/// oversampling.
const ZERO_CROSSINGS: usize = 32;
const OVERSAMPLE: usize = 128;
/// Output samples a step's correction lasts.
const SPAN: usize = ZERO_CROSSINGS;
const RING: usize = 64;

/// The correction to add after a unit step, falling from 1 to 0: entry
/// `t * OVERSAMPLE` is for `t` output samples after the step.
fn residual() -> &'static [f32] {
    static TABLE: OnceLock<Vec<f32>> = OnceLock::new();
    TABLE.get_or_init(|| minimum_phase_residual(ZERO_CROSSINGS, OVERSAMPLE, 0.48, 10.0))
}

/// Builds the step tables ahead of time (a few tens of milliseconds, once),
/// so the first Amiga song does not pay for them while it plays.
pub(crate) fn prepare() {
    phases();
}

/// The same laid out by where in an output sample the step falls: for each
/// of `OVERSAMPLE + 1` phases, the values for the `SPAN` samples after it.
fn phases() -> &'static [[f32; SPAN]] {
    static TABLE: OnceLock<Vec<[f32; SPAN]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let table = residual();
        (0..=OVERSAMPLE)
            .map(|phase| std::array::from_fn(|tap| table[(tap * OVERSAMPLE + phase).min(table.len() - 1)]))
            .collect()
    })
}

/// Builds a minimum-phase band-limited step's residual: a Kaiser-windowed
/// sinc is turned minimum-phase by folding its real cepstrum, integrated
/// into a step, and taken from 1.
fn minimum_phase_residual(zero_crossings: usize, oversample: usize, cutoff: f64, beta: f64) -> Vec<f32> {
    let length = zero_crossings * oversample + 1;
    let centre = (length - 1) as f64 / 2.0;
    let bessel = |x: f64| {
        // The modified Bessel function of order zero, by its series.
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > sum * 1e-12 {
            term *= (x / (2.0 * k)) * (x / (2.0 * k));
            sum += term;
            k += 1.0;
        }
        sum
    };
    let prototype: Vec<f64> = (0..length)
        .map(|index| {
            let t = (index as f64 - centre) / oversample as f64;
            let x = 2.0 * cutoff * t;
            let sinc = if x.abs() < 1e-12 { 1.0 } else { (PI * x).sin() / (PI * x) };
            let ratio = (index as f64 - centre) / centre;
            let window = bessel(beta * (1.0 - ratio * ratio).max(0.0).sqrt()) / bessel(beta);
            2.0 * cutoff * sinc * window
        })
        .collect();

    // A transform long enough that the cepstrum does not alias.
    let size = (length * 64).next_power_of_two();
    let mut spectrum: Vec<(f64, f64)> = vec![(0.0, 0.0); size];
    for (slot, value) in spectrum.iter_mut().zip(&prototype) {
        slot.0 = *value;
    }
    fft(&mut spectrum, false);
    let floor = spectrum[0].0.hypot(spectrum[0].1) * 1e-7;
    for slot in spectrum.iter_mut() {
        *slot = (slot.0.hypot(slot.1).max(floor).ln(), 0.0);
    }
    fft(&mut spectrum, true);
    // Fold the cepstrum onto its causal half.
    for (index, slot) in spectrum.iter_mut().enumerate() {
        let factor = if index == 0 || index == size / 2 {
            1.0
        } else if index < size / 2 {
            2.0
        } else {
            0.0
        };
        *slot = (slot.0 * factor, 0.0);
    }
    fft(&mut spectrum, false);
    for slot in spectrum.iter_mut() {
        let magnitude = slot.0.exp();
        *slot = (magnitude * slot.1.cos(), magnitude * slot.1.sin());
    }
    fft(&mut spectrum, true);

    let mut running = 0.0;
    let step: Vec<f64> = spectrum[..zero_crossings * oversample]
        .iter()
        .map(|slot| {
            running += slot.0;
            running
        })
        .collect();
    let last = *step.last().unwrap_or(&1.0);
    let mut table: Vec<f32> = step.iter().map(|value| (1.0 - value / last) as f32).collect();
    // A copy of the last point, for interpolating up to it.
    table.push(*table.last().unwrap_or(&0.0));
    table
}

/// An in-place radix-2 FFT; `inverse` also divides by the length.
fn fft(data: &mut [(f64, f64)], inverse: bool) {
    let size = data.len();
    let mut j = 0;
    for i in 1..size {
        let mut bit = size >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            data.swap(i, j);
        }
    }
    let sign = if inverse { 1.0 } else { -1.0 };
    let mut length = 2;
    while length <= size {
        let angle = sign * 2.0 * PI / length as f64;
        let (step_re, step_im) = (angle.cos(), angle.sin());
        for start in (0..size).step_by(length) {
            let (mut w_re, mut w_im) = (1.0, 0.0);
            for k in 0..length / 2 {
                let (a, b) = (data[start + k], data[start + k + length / 2]);
                let t = (b.0 * w_re - b.1 * w_im, b.0 * w_im + b.1 * w_re);
                data[start + k] = (a.0 + t.0, a.1 + t.1);
                data[start + k + length / 2] = (a.0 - t.0, a.1 - t.1);
                (w_re, w_im) = (w_re * step_re - w_im * step_im, w_re * step_im + w_im * step_re);
            }
        }
        length <<= 1;
    }
    if inverse {
        for slot in data.iter_mut() {
            slot.0 /= size as f64;
            slot.1 /= size as f64;
        }
    }
}

/// A voice's Paula channel: the value being held, the period it steps at
/// (taken up from the voice at each fetch, as Paula does), and the
/// corrections laid down for output still to come.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Channel {
    hold: f32,
    increment: u64,
    started: bool,
    ring: [f32; RING],
    at: usize,
}

impl Default for Channel {
    fn default() -> Self {
        Channel { hold: 0.0, increment: 0, started: false, ring: [0.0; RING], at: 0 }
    }
}

impl Channel {
    /// Renders `wave` from `cursor` as Paula would, each fetched value
    /// multiplied by `level`, into `out`. Returns the frames produced
    /// before the wave ran out.
    pub fn render(&mut self, wave: &Wave, cursor: &mut Cursor, level: f32, out: &mut [f32]) -> usize {
        let table = phases();
        let looping = wave.loops();
        let limit = (if looping { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
        let loop_start = (wave.loop_start as u64) << FRAC_BITS;
        let one = 1u64 << FRAC_BITS;
        let data = wave.data.as_slice();
        let fetch = |position: u64| -> f32 {
            data.get((position >> FRAC_BITS) as usize + GUARD_BEFORE).copied().unwrap_or(0) as f32
        };
        if !self.started {
            // A note's first value sounds at once, its period with it.
            self.started = true;
            self.increment = cursor.increment;
            self.step_to(fetch(cursor.position) * level, 0.0, table);
        }
        let mut produced = 0;
        for slot in out.iter_mut() {
            if !looping && cursor.position >= limit {
                break;
            }
            *slot = self.hold + self.ring[self.at];
            self.ring[self.at] = 0.0;
            self.at = (self.at + 1) % RING;
            produced += 1;

            // Move on an output sample; each sample boundary passed is a
            // fetch, which takes up the period and volume as they now are.
            let start = cursor.position;
            let end = start + self.increment;
            let mut boundary = ((start >> FRAC_BITS) + 1) << FRAC_BITS;
            while boundary <= end && self.increment > 0 {
                let mut position = boundary;
                let value = if position >= limit {
                    if looping {
                        position = loop_start + (position - loop_start) % (limit - loop_start).max(one);
                        fetch(position) * level
                    } else {
                        0.0
                    }
                } else {
                    fetch(position) * level
                };
                // How long ago, in output samples, the fetch happened.
                let ago = (end - boundary) as f64 / self.increment as f64;
                self.step_to(value, ago, table);
                boundary += one;
            }
            let last = boundary - one;
            cursor.position = end;
            if last > start && cursor.increment != self.increment && self.increment > 0 {
                // Paula's period counter starts over at the fetch: the
                // time since it runs at the new period.
                let since = (end - last) as u128 * cursor.increment as u128 / self.increment as u128;
                cursor.position = last + since as u64;
                self.increment = cursor.increment;
            }
            if looping && cursor.position >= limit {
                cursor.position = loop_start + (cursor.position - loop_start) % (limit - loop_start).max(one);
            }
        }
        out[produced..].fill(0.0);
        produced
    }

    /// The next value fetched is a new note's, and sounds at once.
    pub fn restart(&mut self) {
        self.started = false;
    }

    /// As [`render`](Self::render), of a block of sample and then another
    /// over and over, as the chip itself plays: at the end of each it takes
    /// up what it was last told to go on to. `data` gives a sample's values.
    pub fn render_blocks<'a>(
        &mut self,
        data: impl Fn(usize) -> &'a [i16],
        block: &mut Block,
        next: Block,
        cursor: &mut Cursor,
        level: f32,
        out: &mut [f32],
    ) {
        let table = phases();
        let one = 1u64 << FRAC_BITS;
        let of = |block: &Block| block.sample.map_or(&[][..], &data);
        let mut values = of(block);
        let mut limit = block.end();
        let fetch = |values: &[i16], position: u64| -> f32 {
            values.get((position >> FRAC_BITS) as usize + GUARD_BEFORE).copied().unwrap_or(0) as f32
        };
        if !self.started {
            self.started = true;
            self.increment = cursor.increment;
            self.step_to(fetch(values, cursor.position) * level, 0.0, table);
        }
        for slot in out.iter_mut() {
            *slot = self.hold + self.ring[self.at];
            self.ring[self.at] = 0.0;
            self.at = (self.at + 1) % RING;
            let start = cursor.position;
            let mut end = start + self.increment;
            let mut boundary = ((start >> FRAC_BITS) + 1) << FRAC_BITS;
            let mut fetched = None;
            while boundary <= end && self.increment > 0 {
                let ago = (end - boundary) as f64 / self.increment as f64;
                if boundary >= limit {
                    // On to the next block, by as much as is left over.
                    *block = next;
                    let from = (next.start as u64) << FRAC_BITS;
                    end = end - boundary + from;
                    boundary = from;
                    values = of(block);
                    limit = block.end();
                }
                self.step_to(fetch(values, boundary) * level, ago, table);
                fetched = Some(boundary);
                boundary += one;
            }
            cursor.position = end;
            if let Some(last) = fetched.filter(|_| cursor.increment != self.increment) {
                let since = (end - last) as u128 * cursor.increment as u128 / self.increment as u128;
                cursor.position = last + since as u64;
                self.increment = cursor.increment;
            }
        }
    }

    /// Moves `cursor` as far as `frames` of playing would, a new period
    /// waiting for the next fetch as it does there. Ends of samples are the
    /// caller's to see to.
    fn travel(&mut self, cursor: &mut Cursor, mut frames: u64) {
        if !std::mem::replace(&mut self.started, true) {
            self.increment = cursor.increment;
        }
        if self.increment != cursor.increment && self.increment > 0 {
            let boundary = ((cursor.position >> FRAC_BITS) + 1) << FRAC_BITS;
            let until = (boundary - cursor.position).div_ceil(self.increment);
            if until <= frames {
                let end = cursor.position + until * self.increment;
                let last = end >> FRAC_BITS << FRAC_BITS;
                let since = (end - last) as u128 * cursor.increment as u128 / self.increment as u128;
                cursor.position = last + since as u64;
                self.increment = cursor.increment;
                frames -= until;
            }
        }
        cursor.position = cursor.position.saturating_add(self.increment.saturating_mul(frames));
    }

    /// How many frames bring `cursor` to `end` or past it, and where it is
    /// by then.
    pub fn frames_to(&self, cursor: &Cursor, end: u64) -> Option<(u64, u64)> {
        let (mut channel, mut cursor, mut frames) = (*self, *cursor, 0);
        if channel.started && channel.increment != cursor.increment && channel.increment > 0 {
            // As far as the fetch that takes up the new period.
            let boundary = ((cursor.position >> FRAC_BITS) + 1) << FRAC_BITS;
            frames = (boundary - cursor.position).div_ceil(channel.increment);
            channel.travel(&mut cursor, frames);
        }
        let left = end.saturating_sub(cursor.position);
        if left > 0 && cursor.increment == 0 {
            return None;
        }
        let more = left.div_ceil(cursor.increment.max(1));
        channel.travel(&mut cursor, more);
        Some((frames + more, cursor.position))
    }

    /// Moves `frames` on through `wave` without playing. Returns whether
    /// there is any of it left.
    pub fn advance(&mut self, wave: &Wave, cursor: &mut Cursor, frames: u64) -> bool {
        self.travel(cursor, frames);
        crate::mixer::advance(wave, cursor, 0)
    }

    /// Moves `frames` on through a block and those after it without playing.
    pub fn advance_blocks(&mut self, block: &mut Block, next: Block, cursor: &mut Cursor, frames: u64) {
        self.travel(cursor, frames);
        if cursor.position >= block.end() {
            let start = (next.start as u64) << FRAC_BITS;
            cursor.position = start + (cursor.position - block.end()) % (next.end() - start).max(1);
            *block = next;
        }
    }

    /// Steps the held value to `value`, `ago` output samples back.
    fn step_to(&mut self, value: f32, ago: f64, phases: &[[f32; SPAN]]) {
        let size = self.hold - value;
        self.hold = value;
        if size == 0.0 {
            return;
        }
        let phase = (ago.clamp(0.0, 0.999_999) * OVERSAMPLE as f64) as usize;
        let correction = &phases[phase.min(OVERSAMPLE)];
        let (head, tail) = correction.split_at((RING - self.at).min(SPAN));
        for (slot, value) in self.ring[self.at..].iter_mut().zip(head) {
            *slot += size * value;
        }
        for (slot, value) in self.ring.iter_mut().zip(tail) {
            *slot += size * value;
        }
    }
}

/// A 1-pole RC filter's coefficients and state for one channel.
#[derive(Clone, Copy, Debug, Default)]
struct OnePole {
    state: f32,
}

/// A 2-pole low-pass's state for one channel.
#[derive(Clone, Copy, Debug, Default)]
struct TwoPole {
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

/// The analogue stage of the machine being imitated, for both channels.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Output {
    low: [OnePole; 2],
    high: [OnePole; 2],
    led: [TwoPole; 2],
    led_was_on: bool,
}

/// A 1-pole RC filter's feedback coefficient at `cutoff` Hz.
fn one_pole(rate: f32, cutoff: f64) -> f32 {
    let cutoff = cutoff.min(rate as f64 / 2.0 - 1e-4);
    (-2.0 * PI * cutoff / rate as f64).exp() as f32
}

impl Output {
    /// Filters a block in place. `led` is the state of the LED filter,
    /// which the music controls.
    pub fn process(&mut self, model: Amiga, led: bool, rate: u32, left: &mut [f32], right: &mut [f32]) {
        if model == Amiga::Off {
            return;
        }
        let rate = rate as f32;
        // Component values from the schematics.
        let low = (model == Amiga::A500).then(|| one_pole(rate, 1.0 / (2.0 * PI * 360.0 * 1e-7)));
        let (resistance, capacitance) = if model == Amiga::A500 { (1390.0, 2.233e-5) } else { (1360.0, 2.2e-5) };
        let high = one_pole(rate, 1.0 / (2.0 * PI * resistance * capacitance));
        let (r1, r2, c1, c2): (f64, f64, f64, f64) = (10_000.0, 10_000.0, 6.8e-9, 3.9e-9);
        let led_cutoff = (1.0 / (2.0 * PI * (r1 * r2 * c1 * c2).sqrt())).min(rate as f64 / 2.0 - 1e-4);
        let q = (r1 * r2 * c1 * c2).sqrt() / (c2 * (r1 + r2));
        let a = 1.0 / (PI * led_cutoff / rate as f64).tan();
        let r = 1.0 / q;
        let a1 = 1.0 / (1.0 + r * a + a * a);
        let (a1, a2, b1, b2) = (a1 as f32, (2.0 * a1) as f32, (2.0 * (1.0 - a * a) * a1) as f32, ((1.0 - r * a + a * a) * a1) as f32);
        if led != self.led_was_on {
            // Switching the filter starts it afresh.
            self.led = Default::default();
            self.led_was_on = led;
        }

        for (side, samples) in [left, right].into_iter().enumerate() {
            for sample in samples.iter_mut() {
                let mut value = *sample;
                if let Some(feedback) = low {
                    let state = &mut self.low[side].state;
                    *state = value * (1.0 - feedback) + *state * feedback;
                    value = *state;
                }
                if led {
                    let s = &mut self.led[side];
                    let out = value * a1 + s.x1 * a2 + s.x2 * a1 - s.y1 * b1 - s.y2 * b2;
                    s.x2 = s.x1;
                    s.x1 = value;
                    s.y2 = s.y1;
                    s.y1 = if out.abs() < 1e-20 { 0.0 } else { out };
                    value = out;
                }
                let state = &mut self.high[side].state;
                *state = value * (1.0 - high) + *state * high;
                if state.abs() < 1e-20 {
                    *state = 0.0;
                }
                *sample = value - *state;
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
    fn a_new_period_counts_from_the_fetch() {
        // At period 65536 Paula fetches every 18.5 ms. Switched to it at
        // 20 ms and back to 113 at 60 ms, the 113 is taken up at the third
        // fetch, at about 75.4 ms; no part of the last fast step counts
        // towards the slow one.
        let wave = square();
        let mut channel = Channel::default();
        let increment = |period: f64| ((3_546_895.0 / period / 48_000.0) * (1u64 << FRAC_BITS) as f64) as u64;
        let mut cursor = Cursor { position: 0, increment: increment(113.0) };
        let mut out = vec![0.0; 960];
        let mut resumed = None;
        for tick in 0..4 {
            cursor.increment = increment(if tick % 3 == 0 { 113.0 } else { 65536.0 });
            channel.render(&wave, &mut cursor, 1.0, &mut out);
            if tick == 3 {
                resumed = out.windows(2).position(|pair| (pair[1] - pair[0]).abs() > 100.0);
            }
        }
        let at = 60.0 + resumed.unwrap() as f64 / 48.0;
        assert!((75.0..76.0).contains(&at), "{at}");
    }

    #[test]
    fn the_correction_starts_at_the_step_and_dies_away() {
        let table = residual();
        assert!((table[0] - 1.0).abs() < 0.05, "{}", table[0]);
        assert!(table[table.len() - 1].abs() < 1e-3);
        // Minimum phase: the step is all but done within a few samples.
        assert!(table[10 * OVERSAMPLE].abs() < 0.05, "{}", table[10 * OVERSAMPLE]);
    }

    #[test]
    fn levels_are_held_and_edges_stay_within_reach() {
        let wave = square();
        let mut channel = Channel::default();
        // A third of a source frame per output frame: 24 frames a level.
        let mut cursor = Cursor { position: 0, increment: (1u64 << FRAC_BITS) / 3 };
        let mut out = vec![0.0; 480];
        assert_eq!(channel.render(&wave, &mut cursor, 1.0, &mut out), 480);
        // Late in each level the staircase is flat...
        for value in &out[112..118] {
            assert!((value.abs() - 10_000.0).abs() < 200.0, "{value}");
        }
        // ...and the ringing after an edge, larger for a minimum-phase step
        // than a symmetric one, stays within bounds.
        let peak = out.iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak < 15_000.0, "{peak}");
        let cycle: f32 = out[48..96].iter().sum();
        assert!(cycle.abs() < 20_000.0, "{cycle}");
    }

    #[test]
    fn no_lag_behind_the_wave() {
        // The first edge of the square, at frame 24, is under way within a
        // few frames of it: the step is causal, with no fixed delay.
        let wave = square();
        let mut channel = Channel::default();
        let mut cursor = Cursor { position: 0, increment: (1u64 << FRAC_BITS) / 3 };
        let mut out = vec![0.0; 48];
        channel.render(&wave, &mut cursor, 1.0, &mut out);
        assert!(out[22] > 5_000.0 && out[30] < -5_000.0, "{} {}", out[22], out[30]);
    }

    #[test]
    fn passing_over_goes_as_far_as_playing() {
        let wave = square();
        let (mut played, mut passed) = (Channel::default(), Channel::default());
        let (mut a, mut b) = (Cursor::default(), Cursor::default());
        // A vibrato: another period every 960 frames.
        for step in 0..200u64 {
            let increment = (1 << FRAC_BITS) / 7 + (step % 13) * 12_345_678;
            (a.increment, b.increment) = (increment, increment);
            played.render(&wave, &mut a, 1.0, &mut [0.0; 960]);
            assert!(passed.advance(&wave, &mut b, 960));
            assert_eq!(a.position, b.position, "after {step}");
        }
    }

    #[test]
    fn unlooped_waves_end() {
        let mut sample = Sample { data: vec![5_000; 10], ..Sample::default() };
        let wave = Prepared::take(&mut sample).main;
        let mut channel = Channel::default();
        let mut cursor = Cursor { position: 0, increment: 1 << FRAC_BITS };
        let mut out = vec![0.0; 64];
        let produced = channel.render(&wave, &mut cursor, 1.0, &mut out);
        assert_eq!(produced, 10);
        assert_eq!(&out[10..], &[0.0; 54]);
    }

    #[test]
    fn the_led_filter_darkens_the_sound_and_the_high_pass_blocks_dc() {
        let tone = |frequency: f32| -> Vec<f32> {
            (0..9600).map(|i| (i as f32 * std::f32::consts::TAU * frequency / 48_000.0).sin()).collect()
        };
        let level = |samples: &[f32]| samples[4800..].iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        let filtered = |frequency: f32, led: bool, model: Amiga| {
            let (mut left, mut right) = (tone(frequency), tone(frequency));
            Output::default().process(model, led, 48_000, &mut left, &mut right);
            level(&left)
        };
        assert!(filtered(200.0, true, Amiga::A1200) > 0.95);
        assert!(filtered(12_000.0, true, Amiga::A1200) < 0.1);
        assert!(filtered(12_000.0, false, Amiga::A1200) > 0.97);
        // The A500's fixed low-pass takes some top off even with the LED off.
        assert!(filtered(12_000.0, false, Amiga::A500) < 0.5);
        // A constant level drains away.
        let (mut left, mut right) = (vec![1.0f32; 96_000], vec![1.0f32; 96_000]);
        Output::default().process(Amiga::A1200, false, 48_000, &mut left, &mut right);
        assert!(left[95_999].abs() < 0.05, "{}", left[95_999]);
    }
}
