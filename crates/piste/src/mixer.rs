//! The mixing inner loops.
//!
//! A voice is mixed in two passes. The first resamples the wave into a mono
//! scratch buffer: a gather loop, one kernel per interpolation mode. The
//! second scales the scratch into the output with the voice's left and
//! right gains, ramping them when they change: a plain multiply-accumulate
//! that the compiler vectorises.

use crate::tables::{SINC_PHASES, SINC_TAPS, sinc};
use crate::wave::{GUARD_BEFORE, Wave};

/// How samples are read between frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Interpolation {
    /// The nearest frame: crisp, aliased, how the hardware of the day did it.
    Nearest,
    Linear,
    /// Four-point cubic (Catmull-Rom).
    Cubic,
    /// Eight-tap windowed sinc, band-limited when pitching up.
    #[default]
    Sinc,
}

/// Positions are frames with 32 fractional bits.
pub(crate) const FRAC_BITS: u32 = 32;
const FRAC_SCALE: f32 = 1.0 / 4_294_967_296.0;

/// Where a voice is in its wave and how fast it moves.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cursor {
    pub position: u64,
    pub increment: u64,
}

/// Brings a position that has reached the end of the wave back into range.
/// Returns `false` when the wave does not loop and has run out.
#[inline]
fn wrap(wave: &Wave, position: &mut u64) -> bool {
    if wave.loops() {
        let start = (wave.loop_start as u64) << FRAC_BITS;
        let end = (wave.loop_end as u64) << FRAC_BITS;
        if *position >= end {
            *position = start + (*position - start) % (end - start);
        }
        true
    } else {
        *position < (wave.end as u64) << FRAC_BITS
    }
}

/// Resamples `wave` from `cursor` into `out`, in units of 16-bit sample
/// values. Returns how many frames were produced before the wave ran out;
/// the rest of `out` is zeroed.
pub(crate) fn resample(wave: &Wave, cursor: &mut Cursor, interpolation: Interpolation, out: &mut [f32]) -> usize {
    resample_channel(wave, &wave.data, cursor, interpolation, out)
}

/// Resamples both channels of a stereo wave from the same cursor.
pub(crate) fn resample_stereo(
    wave: &Wave,
    cursor: &mut Cursor,
    interpolation: Interpolation,
    left: &mut [f32],
    right: &mut [f32],
) -> usize {
    let mut twin = *cursor;
    resample_channel(wave, &wave.right, &mut twin, interpolation, right);
    resample_channel(wave, &wave.data, cursor, interpolation, left)
}

fn resample_channel(
    wave: &Wave,
    data: &[i16],
    cursor: &mut Cursor,
    interpolation: Interpolation,
    out: &mut [f32],
) -> usize {
    let mut produced = 0;
    let limit = (if wave.loops() { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
    let increment = cursor.increment;

    while produced < out.len() {
        if cursor.position >= limit && !wrap(wave, &mut cursor.position) {
            break;
        }
        // How many frames fit before the position reaches the limit.
        let room = if increment == 0 {
            out.len() - produced
        } else {
            (((limit - cursor.position - 1) / increment) + 1).min((out.len() - produced) as u64) as usize
        };
        let segment = &mut out[produced..produced + room];
        let mut position = cursor.position;

        match interpolation {
            Interpolation::Nearest => {
                for slot in segment.iter_mut() {
                    let index = (position >> FRAC_BITS) as usize + GUARD_BEFORE;
                    *slot = data.get(index).copied().unwrap_or(0) as f32;
                    position += increment;
                }
            }
            Interpolation::Linear => {
                for slot in segment.iter_mut() {
                    let index = (position >> FRAC_BITS) as usize + GUARD_BEFORE;
                    let fraction = (position as u32) as f32 * FRAC_SCALE;
                    if let Some(&[a, b]) = data.get(index..index + 2).and_then(|pair| pair.first_chunk::<2>()) {
                        let (a, b) = (a as f32, b as f32);
                        *slot = a + (b - a) * fraction;
                    } else {
                        *slot = 0.0;
                    }
                    position += increment;
                }
            }
            Interpolation::Cubic => {
                for slot in segment.iter_mut() {
                    let index = (position >> FRAC_BITS) as usize + GUARD_BEFORE - 1;
                    let t = (position as u32) as f32 * FRAC_SCALE;
                    if let Some(&[p0, p1, p2, p3]) = data.get(index..index + 4).and_then(|taps| taps.first_chunk::<4>()) {
                        let (p0, p1, p2, p3) = (p0 as f32, p1 as f32, p2 as f32, p3 as f32);
                        // Catmull-Rom spline through p1..p2.
                        let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
                        let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
                        let c = -0.5 * p0 + 0.5 * p2;
                        *slot = ((a * t + b) * t + c) * t + p1;
                    } else {
                        *slot = 0.0;
                    }
                    position += increment;
                }
            }
            Interpolation::Sinc => {
                // Narrow the kernel when stepping more than a frame at a
                // time, so content above the output's range is attenuated.
                let ratio = increment >> (FRAC_BITS - 8);
                let table = &sinc().tables[if ratio > 0x180 { 2 } else if ratio > 0x130 { 1 } else { 0 }];
                for slot in segment.iter_mut() {
                    let index = (position >> FRAC_BITS) as usize + GUARD_BEFORE - 3;
                    let phase = ((position >> (FRAC_BITS - 9)) as usize) & (SINC_PHASES - 1);
                    let taps = &table[phase];
                    if let Some(frames) = data.get(index..index + SINC_TAPS).and_then(|taps| taps.first_chunk::<SINC_TAPS>()) {
                        let mut sum = 0.0f32;
                        for tap in 0..SINC_TAPS {
                            sum += frames[tap] as f32 * taps[tap];
                        }
                        *slot = sum;
                    } else {
                        *slot = 0.0;
                    }
                    position += increment;
                }
            }
        }
        cursor.position = position;
        produced += room;
    }

    out[produced..].fill(0.0);
    produced
}

/// Moves a cursor on by `frames` output frames without producing audio, for
/// seeking. Returns `false` when the wave ran out.
pub(crate) fn advance(wave: &Wave, cursor: &mut Cursor, frames: u64) -> bool {
    cursor.position = cursor.position.saturating_add(cursor.increment.saturating_mul(frames));
    wrap(wave, &mut cursor.position)
}

/// Left and right gains of a voice, moving towards targets: in even steps,
/// by an even ratio, or by an even share of what is left to go.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Gains {
    pub left: f32,
    pub right: f32,
    pub target_left: f32,
    pub target_right: f32,
    /// Frames left until the targets are reached.
    pub ramp: u32,
    /// What a frame of the ramp multiplies the gains by, or 0 for a ramp of
    /// even steps.
    pub ratio: f32,
    /// The share of the way left that each frame of the ramp goes, or 0.
    pub share: f32,
}

impl Gains {
    pub fn is_silent(&self) -> bool {
        self.ramp == 0 && self.left == 0.0 && self.right == 0.0
    }

    /// -1 if one side is against the other, as in surround, or else 1.
    fn alike(&self) -> f32 {
        if self.target_left * self.target_right < 0.0 || self.left * self.right < 0.0 { -1.0 } else { 1.0 }
    }

    /// Aims for new gains, reaching them over `frames`.
    pub fn aim(&mut self, left: f32, right: f32, frames: u32) {
        if left == self.target_left && right == self.target_right && self.ramp > 0 {
            return;
        }
        self.target_left = left;
        self.target_right = right;
        (self.ratio, self.share) = (0.0, 0.0);
        if frames == 0 || (left == self.left && right == self.right) {
            self.left = left;
            self.right = right;
            self.ramp = 0;
        } else {
            self.ramp = frames;
        }
    }

    /// Goes from one pair of gains to another by an even ratio, which comes
    /// near them in `frames`; they are then taken exactly.
    pub fn slide(&mut self, from: (f32, f32), to: (f32, f32), ratio: f32, frames: u32) {
        (self.left, self.right) = from;
        (self.target_left, self.target_right) = to;
        (self.ratio, self.share, self.ramp) = (ratio, 0.0, frames);
        if frames == 0 {
            (self.left, self.right) = to;
        }
    }

    /// Goes so many frames along a ramp of even ratio.
    pub fn skip(&mut self, frames: u32) {
        if frames >= self.ramp {
            (self.left, self.right, self.ramp) = (self.target_left, self.target_right, 0);
        } else {
            let gone = self.ratio.powi(frames as i32);
            (self.left, self.right, self.ramp) = (self.left * gone, self.right * gone, self.ramp - frames);
        }
    }

    /// Aims for new gains, each frame going 1/128 of the way left, as in
    /// Impulse Tracker's Sound Blaster 16 MMX driver.
    pub fn close_in(&mut self, left: f32, right: f32) {
        // (After this many frames it is all but there.)
        self.aim(left, right, 1024);
        if self.ramp > 0 {
            (self.ratio, self.share) = (1.0 - 1.0 / 128.0, 1.0 / 128.0);
        }
    }

    /// What each frame of the ramp multiplies the gains by and adds to them.
    fn step(&self) -> (f32, f32, f32) {
        if self.ramp == 0 {
            (1.0, 0.0, 0.0)
        } else if self.ratio > 0.0 {
            (self.ratio, self.target_left * self.share, self.target_right * self.share)
        } else {
            let steps = self.ramp as f32;
            (1.0, (self.target_left - self.left) / steps, (self.target_right - self.right) / steps)
        }
    }
}

/// Where a voice's own signal goes besides the mix, for its channel's
/// oscilloscope.
pub(crate) enum Tap<'a> {
    None,
    /// Both sides together, at half their sum; of a voice in surround, which
    /// has one side against the other, at half their difference.
    Mono(&'a mut [f32]),
    /// Each side as it goes into the mix.
    Stereo(&'a mut [f32], &'a mut [f32]),
}

impl Tap<'_> {
    #[inline(always)]
    fn add(&mut self, index: usize, from_left: f32, from_right: f32, alike: f32) {
        match self {
            Tap::None => {}
            Tap::Mono(both) => both[index] += (from_left + from_right * alike) * 0.5,
            Tap::Stereo(left, right) => {
                left[index] += from_left;
                right[index] += from_right;
            }
        }
    }
}

/// Adds `source` into the stereo output with `gains`, and into `tap`.
pub(crate) fn accumulate(source: &[f32], gains: &mut Gains, left: &mut [f32], right: &mut [f32], tap: Tap) {
    // Even steps are by far the commoner ramp, and quicker without the
    // multiplication.
    if gains.ratio > 0.0 {
        accumulate_ramped::<true>(source, gains, left, right, tap)
    } else {
        accumulate_ramped::<false>(source, gains, left, right, tap)
    }
}

#[inline(always)]
fn accumulate_ramped<const RATIO: bool>(
    source: &[f32],
    gains: &mut Gains,
    left: &mut [f32],
    right: &mut [f32],
    mut tap: Tap,
) {
    let frames = source.len().min(left.len()).min(right.len());
    let ramped = (gains.ramp as usize).min(frames);
    let alike = gains.alike();

    if ramped > 0 {
        let (ratio, step_left, step_right) = gains.step();
        let (mut gain_left, mut gain_right) = (gains.left, gains.right);
        for index in 0..ramped {
            let sample = source[index];
            let (from_left, from_right) = (sample * gain_left, sample * gain_right);
            left[index] += from_left;
            right[index] += from_right;
            tap.add(index, from_left, from_right, alike);
            if RATIO {
                gain_left = gain_left * ratio + step_left;
                gain_right = gain_right * ratio + step_right;
            } else {
                gain_left += step_left;
                gain_right += step_right;
            }
        }
        gains.ramp -= ramped as u32;
        if gains.ramp == 0 {
            gains.left = gains.target_left;
            gains.right = gains.target_right;
        } else {
            gains.left = gain_left;
            gains.right = gain_right;
        }
    }

    if ramped < frames {
        let (gain_left, gain_right) = (gains.left, gains.right);
        if gain_left == 0.0 && gain_right == 0.0 {
            return;
        }
        let source = &source[ramped..frames];
        let add = |out: &mut [f32], gain: f32| {
            for (out, sample) in out[ramped..frames].iter_mut().zip(source) {
                *out += sample * gain;
            }
        };
        add(left, gain_left);
        add(right, gain_right);
        match tap {
            Tap::None => {}
            Tap::Mono(both) => add(both, (gain_left + gain_right * alike) * 0.5),
            Tap::Stereo(left, right) => {
                add(left, gain_left);
                add(right, gain_right);
            }
        }
    }
}

/// Brings the two sides of a stereo source together, to `separation` of
/// their difference.
pub(crate) fn narrow(left: &mut [f32], right: &mut [f32], separation: f32) {
    for (left, right) in left.iter_mut().zip(right) {
        let (middle, apart) = ((*left + *right) * 0.5, (*left - *right) * 0.5 * separation);
        (*left, *right) = (middle + apart, middle - apart);
    }
}

/// Adds a stereo source into the output: each side of the sample goes to
/// its own side of the mix, scaled by that side's gain.
pub(crate) fn accumulate_stereo(
    source_left: &[f32],
    source_right: &[f32],
    gains: &mut Gains,
    left: &mut [f32],
    right: &mut [f32],
    mut tap: Tap,
) {
    let frames = source_left.len().min(source_right.len()).min(left.len()).min(right.len());
    let ramped = (gains.ramp as usize).min(frames);
    let alike = gains.alike();
    let (ratio, step_left, step_right) = gains.step();
    let (mut gain_left, mut gain_right) = (gains.left, gains.right);
    for index in 0..frames {
        let (from_left, from_right) = (source_left[index] * gain_left, source_right[index] * gain_right);
        left[index] += from_left;
        right[index] += from_right;
        tap.add(index, from_left, from_right, alike);
        if index < ramped {
            gain_left = gain_left * ratio + step_left;
            gain_right = gain_right * ratio + step_right;
            if index as u32 + 1 == gains.ramp {
                // There: exactly, from the next frame on.
                (gain_left, gain_right) = (gains.target_left, gains.target_right);
            }
        }
    }
    if ramped > 0 {
        gains.ramp -= ramped as u32;
        if gains.ramp == 0 {
            gains.left = gains.target_left;
            gains.right = gains.target_right;
        } else {
            gains.left = gain_left;
            gains.right = gain_right;
        }
    }
}

/// Impulse Tracker's resonant low-pass filter: a two-pole IIR.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Filter {
    pub enabled: bool,
    a0: f32,
    b0: f32,
    b1: f32,
    y1: f32,
    y2: f32,
    /// History for the right channel of a stereo sample.
    right_y1: f32,
    right_y2: f32,
    /// The response in 16384ths for [`Filter::set_whole`], or zeroes.
    whole: [i32; 3],
}

impl Filter {
    /// Sets the response. `cutoff` is 0.0..=127.0 on IT's scale (already
    /// scaled by any filter envelope), `resonance` 0..=127.
    pub fn set(&mut self, cutoff: f32, resonance: u8, rate: u32) {
        let frequency = (110.0 * 2f32.powf(0.25 + cutoff / 24.0)).clamp(120.0, rate as f32 * 0.45);
        let damping = 10f32.powf(-(resonance as f32) * (24.0 / 128.0) / 20.0);
        let r = rate as f32 / (std::f32::consts::TAU * frequency);
        let d = damping * r + damping - 1.0;
        let e = r * r;
        let scale = 1.0 / (1.0 + d + e);
        self.a0 = scale;
        self.b0 = (d + e + e) * scale;
        self.b1 = -e * scale;
        self.enabled = true;
    }

    /// The same as Impulse Tracker's Sound Blaster 16 MMX driver has it: in
    /// whole numbers, always rounded down, which gives low cutoffs an offset
    /// and a grain of their own. `cutoff` is up to 127 times 255, in the
    /// driver's order of single-precision steps.
    pub fn set_whole(&mut self, cutoff: u32, resonance: u8, rate: u32) {
        let open = (rate as f64 / (std::f64::consts::TAU * 110.0 * 2f64.powf(0.25))) as f32;
        let r = 2f32.powf(cutoff as f32 * (-1.0 / (24.0 * 256.0))) * open;
        let damping = 10f64.powf(-(resonance as f64) * 24.0 / (128.0 * 20.0)) as f32;
        let d = damping * r + (damping - 1.0);
        let e = r * r;
        let a = 16384.0 / (1.0 + d + e);
        let round = |value: f32| value.round_ties_even() as i32;
        self.whole = [round(a).max(1), round((d + e + e) * a), round(-(e * a))];
        self.enabled = true;
    }

    pub fn disable(&mut self) {
        self.enabled = false;
    }

    /// Starts afresh, but with `sample` for the last output but one.
    pub fn remember(&mut self, sample: f32) {
        (self.y1, self.y2, self.right_y1, self.right_y2) = (0.0, sample, 0.0, sample);
    }

    #[cfg(test)]
    pub fn reset(&mut self) {
        self.y1 = 0.0;
        self.y2 = 0.0;
    }

    /// The driver's filter takes samples of fifteen bits and gives out up to
    /// sixteen.
    fn process_whole(&mut self, samples: &mut [f32]) {
        let [a, b, c] = self.whole.map(i64::from);
        let (mut y1, mut y2) = ((self.y1 * 0.5) as i64, (self.y2 * 0.5) as i64);
        for sample in samples {
            let x = (*sample * 0.5).floor() as i64;
            let y = ((x * a + y1 * b + y2 * c) >> 14).clamp(i16::MIN as i64, i16::MAX as i64);
            (y1, y2) = (y, y1);
            *sample = y as f32 * 2.0;
        }
        (self.y1, self.y2) = (y1 as f32 * 2.0, y2 as f32 * 2.0);
    }

    /// Filters the right channel of a stereo sample with its own history.
    pub fn process_right(&mut self, samples: &mut [f32]) {
        std::mem::swap(&mut self.y1, &mut self.right_y1);
        std::mem::swap(&mut self.y2, &mut self.right_y2);
        self.process(samples);
        std::mem::swap(&mut self.y1, &mut self.right_y1);
        std::mem::swap(&mut self.y2, &mut self.right_y2);
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        if self.whole != [0; 3] {
            return self.process_whole(samples);
        }
        let (a0, b0, b1) = (self.a0, self.b0, self.b1);
        let (mut y1, mut y2) = (self.y1, self.y2);
        // What the filter gives out, and so remembers, is at most twice
        // full scale, as in Impulse Tracker's mixers: with the resonance
        // right up it rings, but does not run away.
        const LIMIT: f32 = 65536.0;
        for sample in samples {
            let y = (*sample * a0 + y1 * b0 + y2 * b1).clamp(-LIMIT, LIMIT);
            y2 = y1;
            y1 = y;
            *sample = y;
        }
        // Keep denormals out of the feedback path.
        self.y1 = if y1.abs() < 1e-20 { 0.0 } else { y1 };
        self.y2 = if y2.abs() < 1e-20 { 0.0 } else { y2 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind, Sample};
    use crate::wave::Prepared;

    fn wave(frames: Vec<i16>, loop_: Loop) -> Wave {
        let mut sample = Sample { data: frames, loop_, ..Sample::default() };
        Prepared::take(&mut sample).main
    }

    #[test]
    fn unit_speed_reproduces_the_sample_in_every_mode() {
        let frames: Vec<i16> = (0..32).map(|i| (i * 1000) as i16).collect();
        let wave = wave(frames.clone(), Loop::default());
        for mode in [Interpolation::Nearest, Interpolation::Linear, Interpolation::Cubic, Interpolation::Sinc] {
            let mut cursor = Cursor { position: 0, increment: 1 << FRAC_BITS };
            let mut out = vec![0.0; 40];
            let produced = resample(&wave, &mut cursor, mode, &mut out);
            assert_eq!(produced, 32, "{mode:?}");
            for (index, frame) in frames.iter().enumerate().take(24).skip(4) {
                assert!((out[index] - *frame as f32).abs() < 40.0, "{mode:?} frame {index}: {}", out[index]);
            }
            assert_eq!(&out[32..], &[0.0; 8]);
        }
    }

    #[test]
    fn loops_wrap_and_never_end() {
        let wave = wave(vec![0, 100, 200, 300], Loop { kind: LoopKind::Forward, start: 1, end: 4 });
        let mut cursor = Cursor { position: 0, increment: 1 << FRAC_BITS };
        let mut out = vec![0.0; 10];
        assert_eq!(resample(&wave, &mut cursor, Interpolation::Nearest, &mut out), 10);
        assert_eq!(out, [0.0, 100.0, 200.0, 300.0, 100.0, 200.0, 300.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn half_speed_interpolates_linearly() {
        let wave = wave(vec![0, 1000, 2000], Loop::default());
        let mut cursor = Cursor { position: 0, increment: 1 << (FRAC_BITS - 1) };
        let mut out = vec![0.0; 4];
        resample(&wave, &mut cursor, Interpolation::Linear, &mut out);
        assert_eq!(out, [0.0, 500.0, 1000.0, 1500.0]);
    }

    #[test]
    fn advancing_matches_resampling() {
        let wave = wave((0..100).collect(), Loop { kind: LoopKind::PingPong, start: 10, end: 30 });
        let increment = (3u64 << FRAC_BITS) / 2;
        let mut played = Cursor { position: 0, increment };
        let mut out = vec![0.0; 333];
        resample(&wave, &mut played, Interpolation::Linear, &mut out);
        let mut skipped = Cursor { position: 0, increment };
        assert!(advance(&wave, &mut skipped, 333));
        assert_eq!(played.position, skipped.position);
    }

    #[test]
    fn stereo_waves_keep_their_sides_apart() {
        let mut sample = Sample {
            data: vec![1000; 16],
            right: vec![-3000; 16],
            ..Sample::default()
        };
        let wave = Prepared::take(&mut sample).main;
        let mut cursor = Cursor { position: 0, increment: 1 << FRAC_BITS };
        let (mut from_left, mut from_right) = (vec![0.0; 8], vec![0.0; 8]);
        let produced = resample_stereo(&wave, &mut cursor, Interpolation::Linear, &mut from_left, &mut from_right);
        assert_eq!(produced, 8);
        assert_eq!(cursor.position, 8 << FRAC_BITS);
        assert_eq!(from_left[4], 1000.0);
        assert_eq!(from_right[4], -3000.0);

        let mut gains = Gains { left: 1.0, right: 0.5, target_left: 1.0, target_right: 0.5, ramp: 0, ..Gains::default() };
        let (mut left, mut right, mut tap) = (vec![0.0; 8], vec![0.0; 8], vec![0.0; 8]);
        accumulate_stereo(&from_left, &from_right, &mut gains, &mut left, &mut right, Tap::Mono(&mut tap));
        assert_eq!(left[4], 1000.0);
        assert_eq!(right[4], -1500.0);
        assert_eq!(tap[4], -250.0);

        // A ramp that ends part of the way through is at its end from there.
        let mut sliding = Gains::default();
        sliding.slide((0.1, 0.1), (1.0, 1.0), 1.5, 4);
        let (mut ramp_left, mut ramp_right) = (vec![0.0; 8], vec![0.0; 8]);
        accumulate_stereo(&[1.0; 8], &[1.0; 8], &mut sliding, &mut ramp_left, &mut ramp_right, Tap::None);
        assert_eq!((ramp_left[4], ramp_right[7]), (1.0, 1.0));

        // Tapped in stereo, each side is what went into the mix.
        let (mut tap_left, mut tap_right) = (vec![0.0; 8], vec![0.0; 8]);
        let tap = Tap::Stereo(&mut tap_left, &mut tap_right);
        accumulate_stereo(&from_left, &from_right, &mut gains, &mut [0.0; 8], &mut [0.0; 8], tap);
        assert_eq!((tap_left, tap_right), (left, right));
    }

    #[test]
    fn gains_ramp_then_hold() {
        let source = vec![1.0; 8];
        let mut gains = Gains::default();
        gains.aim(1.0, 0.0, 4);
        let (mut left, mut right, mut tap) = (vec![0.0; 8], vec![0.0; 8], vec![0.0; 8]);
        accumulate(&source, &mut gains, &mut left, &mut right, Tap::Mono(&mut tap));
        assert_eq!(left, [0.0, 0.25, 0.5, 0.75, 1.0, 1.0, 1.0, 1.0]);
        assert_eq!(right, [0.0; 8]);
        assert_eq!(tap[7], 0.5);

        let mut gains = Gains::default();
        gains.aim(1.0, 0.0, 4);
        let (mut tap_left, mut tap_right) = (vec![0.0; 8], vec![0.0; 8]);
        accumulate(&source, &mut gains, &mut [0.0; 8], &mut [0.0; 8], Tap::Stereo(&mut tap_left, &mut tap_right));
        assert_eq!((tap_left, tap_right), (left, right));
        assert_eq!(gains.ramp, 0);
    }

    #[test]
    fn the_filter_passes_dc_and_cuts_highs() {
        let mut filter = Filter::default();
        filter.set(60.0, 0, 48_000);
        let mut dc = vec![1.0f32; 4000];
        filter.process(&mut dc);
        assert!((dc[3999] - 1.0).abs() < 0.01);
        filter.reset();
        let mut alternating: Vec<f32> = (0..4000).map(|i| if i % 2 == 0 { 1.0 } else { -1.0 }).collect();
        filter.process(&mut alternating);
        assert!(alternating[3999].abs() < 0.01);
    }

    #[test]
    fn the_whole_number_filter_rounds_down() {
        // Closed all the way, silence settles below zero: each step loses
        // what is left of a whole number, and that adds up.
        let mut filter = Filter::default();
        filter.set_whole(0, 0, 48_000);
        let mut silence = vec![0.0; 4096];
        filter.process(&mut silence);
        assert_eq!(silence, vec![0.0; 4096]);
        let mut pulse = vec![0.0; 40_000];
        pulse[0] = -20_000.0;
        filter.process(&mut pulse);
        assert!(pulse[39_999] < 0.0 && pulse[39_999] == pulse[39_000]);

        // Half open it does as the other one does.
        let tone: Vec<f32> = (0..4096).map(|i| (i as f32 * 0.02).sin() * 20_000.0).collect();
        let (mut whole, mut real) = (tone.clone(), tone);
        let mut exact = Filter::default();
        filter.set_whole(64 * 255, 40, 48_000);
        filter.remember(0.0);
        exact.set(64.0 * 255.0 / 256.0, 40, 48_000);
        filter.process(&mut whole);
        exact.process(&mut real);
        assert!(whole.iter().zip(&real).all(|(a, b)| (a - b).abs() < 400.0));
    }

    #[test]
    fn a_ringing_filter_does_not_run_away() {
        // Full resonance, driven hard at its own frequency for a second.
        let mut filter = Filter::default();
        filter.set(80.0, 127, 48_000);
        let mut peak = 0.0f32;
        for block in 0..100 {
            let mut samples: Vec<f32> =
                (0..480).map(|i| if ((block * 480 + i) / 18) % 2 == 0 { 32000.0 } else { -32000.0 }).collect();
            filter.process(&mut samples);
            peak = samples.iter().fold(peak, |peak, sample| peak.max(sample.abs()));
        }
        assert!(peak.is_finite() && peak < 2.0 * 65536.0, "{peak}");
    }
}
