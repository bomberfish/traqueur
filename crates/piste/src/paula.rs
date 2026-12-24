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
//! staircase, not a ramp. A note is heard only once its first two words have
//! been read, a scan line or two after it is asked for, and at periods under
//! about 124 a word may not come in time, and the last is played again: see
//! [`Requests`].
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

/// When Paula's channels are given their data. The chip asks for a word (two
/// samples) as it starts on the one before, the machine looks at what was
/// asked for once a scan line, and each channel has its own place early in
/// the line at which its word is read. All in units of 2^-20 colour clocks,
/// of which a PAL machine has 3,546,895 a second.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Requests {
    /// The time now, at the voice's next output sample.
    pub now: u64,
    /// How long an output sample lasts, or 0 to have every word come in time.
    pub step: u64,
    /// The channel's place in the line.
    pub slot: u64,
}

/// A colour clock, and a scan line.
pub(crate) const COLOUR_CLOCK: u64 = 1 << 20;
const LINE: u64 = 227 * COLOUR_CLOCK;

impl Requests {
    /// For Paula's channel `channel` at `now`, mixing at `rate`. `pitch` is
    /// how much faster the whole machine is to run.
    pub fn new(now: u64, rate: u32, pitch: f64, channel: usize) -> Requests {
        let step = (3_546_895.0 * pitch / rate.max(1) as f64 * COLOUR_CLOCK as f64) as u64;
        Requests { now, step, slot: (13 + 2 * (channel as u64 % 4)) * COLOUR_CLOCK }
    }

    /// When a word asked for at `time` is there.
    fn arrival(&self, time: u64) -> u64 {
        (time / LINE + 1) * LINE + self.slot
    }

    /// How long ago, at `increment` a step, `distance` of sample was.
    fn since(&self, distance: u64, increment: u64) -> u64 {
        (distance as u128 * self.step as u128 / increment.max(1) as u128) as u64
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
    /// Output samples until the last correction is over.
    settling: usize,
    pub requests: Requests,
    /// When a note just started will be heard, or 0 once it is.
    starts: u64,
    /// When the words asked for and not yet played arrive, 0 for none.
    coming: [u64; 2],
}

impl Default for Channel {
    fn default() -> Self {
        Channel {
            hold: 0.0,
            increment: 0,
            started: false,
            ring: [0.0; RING],
            at: 0,
            settling: 0,
            requests: Requests::default(),
            starts: 0,
            coming: [0; 2],
        }
    }
}

const ONE: u64 = 1 << FRAC_BITS;

impl Channel {
    /// A note begins: its first word has to be asked for, and is not played
    /// before the second has been read as well.
    fn begin(&mut self, increment: u64) {
        if !std::mem::replace(&mut self.started, true) {
            self.increment = increment;
            self.coming = [0; 2];
            self.starts = match self.requests.step {
                0 => 0,
                _ => self.requests.arrival(self.requests.now) + LINE,
            };
        }
    }

    /// Whether a note just begun starts within the next output sample. If it
    /// does, `cursor` is moved to where the sample's end finds it, and how
    /// long before that end it started is returned, in output samples.
    #[cold]
    #[inline(never)]
    fn start(&mut self, cursor: &mut Cursor) -> Option<f64> {
        let end = self.requests.now + self.requests.step;
        if self.starts > end {
            return None;
        }
        let ago = end - self.starts;
        self.increment = cursor.increment;
        cursor.position += (ago as u128 * self.increment as u128 / self.requests.step as u128) as u64;
        self.coming = [self.requests.arrival(self.starts), 0];
        self.starts = 0;
        Some(ago as f64 / self.requests.step as f64)
    }

    /// Paula gets to the end of a word, at `time`, and asks for another. What
    /// it plays now is the last word to have come: the next, as a rule, but
    /// the same again if that is not there yet, or the one after it if two
    /// have come since. Returns the distance from the next one.
    fn word(&mut self, time: u64) -> i64 {
        if self.requests.step == 0 {
            return 0;
        }
        let come = self.coming.iter().filter(|&&at| at != 0 && at <= time).count();
        self.coming.rotate_left(come);
        self.coming[2 - come..].fill(0);
        let next = self.requests.arrival(time);
        if self.coming[0] == 0 {
            self.coming[0] = next;
        } else if self.coming[0] != next {
            self.coming[1] = next;
        }
        come as i64 - 1
    }

    /// Where Paula goes on from `boundary`, a sample's end that it reached
    /// with `end - boundary` left of the output sample.
    #[cold]
    #[inline(never)]
    fn go_on(&mut self, boundary: &mut u64, end: &mut u64) {
        if self.requests.step == 0 || *boundary & ONE != 0 {
            return;
        }
        let time = self.requests.now + self.requests.step - self.requests.since(*end - *boundary, self.increment);
        let moved = self.word(time).wrapping_mul(2 * ONE as i64);
        *boundary = boundary.wrapping_add_signed(moved);
        *end = end.wrapping_add_signed(moved);
    }

    /// The last word asked for, when all come in time: `left` of the output
    /// sample that ended at `now`, at `increment` a step, ago.
    fn asked(&mut self, last: Option<(u64, u64, u64)>) {
        if let Some((now, left, increment)) = last.filter(|_| self.requests.step > 0) {
            self.coming = [self.requests.arrival(now - self.requests.since(left, increment)), 0];
        }
    }

    /// Renders `wave` from `cursor` as Paula would, each fetched value
    /// multiplied by `level`, into `out`. Returns the frames produced
    /// before the wave ran out and the output settled.
    pub fn render(&mut self, wave: &Wave, cursor: &mut Cursor, level: f32, out: &mut [f32]) -> usize {
        if self.easy(cursor) {
            self.render_wave::<true>(wave, cursor, level, out)
        } else {
            self.render_wave::<false>(wave, cursor, level, out)
        }
    }

    /// `EASY`: every word is there in time.
    fn render_wave<const EASY: bool>(&mut self, wave: &Wave, cursor: &mut Cursor, level: f32, out: &mut [f32]) -> usize {
        let table = phases();
        let looping = wave.loops();
        let limit = (if looping { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
        let loop_start = (wave.loop_start as u64) << FRAC_BITS;
        let data = wave.data.as_slice();
        let fetch = |position: u64| -> f32 {
            data.get((position >> FRAC_BITS) as usize + GUARD_BEFORE).copied().unwrap_or(0) as f32
        };
        if !self.started {
            self.begin(cursor.increment);
            if self.starts == 0 {
                // A note's first value sounds at once, its period with it.
                self.step_to(fetch(cursor.position) * level, 0.0, table);
            }
        }
        let mut produced = 0;
        let mut asked = None;
        let Requests { mut now, step, .. } = self.requests;
        for slot in out.iter_mut() {
            if !looping && cursor.position >= limit && self.settling == 0 {
                break;
            }
            *slot = self.hold + self.ring[self.at];
            self.ring[self.at] = 0.0;
            self.at = (self.at + 1) % RING;
            self.settling = self.settling.saturating_sub(1);
            produced += 1;
            if !EASY && self.starts != 0 {
                let first = cursor.position;
                if let Some(ago) = self.start(cursor) {
                    self.step_to(fetch(first) * level, ago, table);
                }
                now += step;
                self.requests.now = now;
                continue;
            }

            // Move on an output sample; each sample boundary passed is a
            // fetch, which takes up the period and volume as they now are.
            let start = cursor.position;
            let mut end = start + self.increment;
            let mut boundary = ((start >> FRAC_BITS) + 1) << FRAC_BITS;
            let mut fetched = None;
            while boundary <= end && self.increment > 0 {
                if !EASY {
                    self.go_on(&mut boundary, &mut end);
                } else if boundary & ONE == 0 {
                    asked = Some((now + step, end - boundary, self.increment));
                }
                let mut position = boundary;
                let value = if position >= limit {
                    if looping {
                        position = loop_start + (position - loop_start) % (limit - loop_start).max(ONE);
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
                fetched = Some(boundary);
                boundary += ONE;
            }
            now += step;
            if !EASY {
                self.requests.now = now;
            }
            cursor.position = end;
            self.take_up(fetched, cursor);
            if looping && cursor.position >= limit {
                cursor.position = loop_start + (cursor.position - loop_start) % (limit - loop_start).max(ONE);
            }
        }
        self.requests.now = now;
        self.asked(asked);
        out[produced..].fill(0.0);
        produced
    }

    /// Takes up a new period at the last of the samples fetched. Paula's
    /// period counter starts over at the fetch: the time since it runs at the
    /// new period.
    fn take_up(&mut self, fetched: Option<u64>, cursor: &mut Cursor) {
        if let Some(last) = fetched.filter(|_| cursor.increment != self.increment) {
            let since = (cursor.position - last) as u128 * cursor.increment as u128 / self.increment as u128;
            cursor.position = last + since as u64;
            self.increment = cursor.increment;
        }
    }

    /// Whether it has come to rest at nothing: until then a voice at no volume
    /// is still to be heard, for the few samples it takes.
    pub fn settled(&self) -> bool {
        self.hold == 0.0 && self.settling == 0
    }

    /// The next value fetched is a new note's, and sounds as soon as its
    /// data has come.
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
        if self.easy(cursor) {
            self.run_blocks::<true>(data, block, next, cursor, level, out);
        } else {
            self.run_blocks::<false>(data, block, next, cursor, level, out);
        }
    }

    fn run_blocks<'a, const EASY: bool>(
        &mut self,
        data: impl Fn(usize) -> &'a [i16],
        block: &mut Block,
        next: Block,
        cursor: &mut Cursor,
        level: f32,
        out: &mut [f32],
    ) {
        let table = phases();
        let of = |block: &Block| block.sample.map_or(&[][..], &data);
        let mut values = of(block);
        let mut limit = block.end();
        let fetch = |values: &[i16], position: u64| -> f32 {
            values.get((position >> FRAC_BITS) as usize + GUARD_BEFORE).copied().unwrap_or(0) as f32
        };
        if !self.started {
            self.begin(cursor.increment);
            if self.starts == 0 {
                self.step_to(fetch(values, cursor.position) * level, 0.0, table);
            }
        }
        let mut asked = None;
        let Requests { mut now, step, .. } = self.requests;
        for slot in out.iter_mut() {
            *slot = self.hold + self.ring[self.at];
            self.ring[self.at] = 0.0;
            self.at = (self.at + 1) % RING;
            self.settling = self.settling.saturating_sub(1);
            if !EASY && self.starts != 0 {
                let first = cursor.position;
                if let Some(ago) = self.start(cursor) {
                    self.step_to(fetch(values, first) * level, ago, table);
                }
                now += step;
                self.requests.now = now;
                continue;
            }
            let start = cursor.position;
            let mut end = start + self.increment;
            let mut boundary = ((start >> FRAC_BITS) + 1) << FRAC_BITS;
            let mut fetched = None;
            while boundary <= end && self.increment > 0 {
                if !EASY {
                    self.go_on(&mut boundary, &mut end);
                } else if boundary & ONE == 0 {
                    asked = Some((now + step, end - boundary, self.increment));
                }
                let ago = (end - boundary) as f64 / self.increment as f64;
                if boundary >= limit {
                    // On to the next block, by as much as is left over.
                    let from = ((next.start as u64) << FRAC_BITS) + (boundary - limit);
                    *block = next;
                    end = end - boundary + from;
                    boundary = from;
                    values = of(block);
                    limit = block.end();
                }
                self.step_to(fetch(values, boundary) * level, ago, table);
                fetched = Some(boundary);
                boundary += ONE;
            }
            now += step;
            if !EASY {
                self.requests.now = now;
            }
            cursor.position = end;
            self.take_up(fetched, cursor);
        }
        self.requests.now = now;
        self.asked(asked);
    }

    /// Whether every word from here on is sure to come in time, whatever
    /// `cursor`'s period or the one before it is in force: with both of them
    /// longer than the longest wait takes, once the next word's is over.
    fn in_time(&self, cursor: &Cursor) -> bool {
        let Requests { now, step, slot } = self.requests;
        if step == 0 {
            return true;
        }
        let fastest = self.increment.max(cursor.increment);
        let left = 2 * ONE - (cursor.position & (2 * ONE - 1));
        self.coming[1] == 0
            && self.requests.since(2 * ONE, fastest) > LINE + slot
            && now + self.requests.since(left, fastest) > self.coming[0]
    }

    /// The same for a voice about to be played, which may not have begun.
    fn easy(&self, cursor: &Cursor) -> bool {
        (self.started || self.requests.step == 0) && self.starts == 0 && self.in_time(cursor)
    }

    /// Moves `cursor` on by `frames` at the period in force. (For when every
    /// word comes in time.)
    fn glide(&mut self, cursor: &mut Cursor, frames: u64) {
        let start = cursor.position;
        cursor.position = start.saturating_add(self.increment.saturating_mul(frames));
        self.requests.now += self.requests.step * frames;
        let word = cursor.position & !(2 * ONE - 1);
        self.asked((word > start).then_some((self.requests.now, cursor.position - word, self.increment)));
    }

    /// Moves `cursor` as far as playing would, a new period waiting for the
    /// next fetch as it does there, until `frames` have gone by or it is at
    /// `end` or past it. Returns the frames it took. Ends of samples are
    /// the caller's to see to.
    fn travel(&mut self, cursor: &mut Cursor, frames: u64, end: u64) -> u64 {
        self.begin(cursor.increment);
        let mut left = frames;
        while left > 0 && cursor.position < end {
            if self.starts != 0 {
                // As far as the output sample the note starts in.
                let wait = ((self.starts - self.requests.now).div_ceil(self.requests.step) - 1).min(left - 1);
                self.requests.now += wait * self.requests.step;
                self.start(cursor);
                self.requests.now += self.requests.step;
                left -= wait + 1;
            } else if self.in_time(cursor) {
                let changes = self.increment != cursor.increment && self.increment > 0;
                let to = if changes { ((cursor.position >> FRAC_BITS) + 1) << FRAC_BITS } else { end };
                let count = (to - cursor.position).div_ceil(self.increment.max(1)).min(left);
                let count = if self.increment == 0 { left } else { count };
                self.glide(cursor, count);
                if changes && cursor.position >= to {
                    self.take_up(Some(cursor.position >> FRAC_BITS << FRAC_BITS), cursor);
                }
                left -= count;
            } else {
                let mut boundary = ((cursor.position >> FRAC_BITS) + 1) << FRAC_BITS;
                cursor.position += self.increment;
                let mut fetched = None;
                while boundary <= cursor.position && self.increment > 0 {
                    self.go_on(&mut boundary, &mut cursor.position);
                    fetched = Some(boundary);
                    boundary += ONE;
                }
                self.requests.now += self.requests.step;
                self.take_up(fetched, cursor);
                left -= 1;
            }
        }
        frames - left
    }

    /// How many frames bring `cursor` to `end` or past it, and where it is
    /// by then; nothing if it takes more than `most`.
    pub fn frames_to(&self, cursor: &Cursor, end: u64, most: u64) -> Option<(u64, u64)> {
        let (mut channel, mut cursor) = (*self, *cursor);
        let frames = channel.travel(&mut cursor, most, end);
        (cursor.position >= end).then_some((frames, cursor.position))
    }

    /// Moves `frames` on through `wave` without playing. Returns whether
    /// there is any of it left.
    pub fn advance(&mut self, wave: &Wave, cursor: &mut Cursor, frames: u64) -> bool {
        self.travel(cursor, frames, u64::MAX);
        crate::mixer::advance(wave, cursor, 0)
    }

    /// Moves `frames` on through a block and those after it without playing.
    pub fn advance_blocks(&mut self, block: &mut Block, next: Block, cursor: &mut Cursor, frames: u64) {
        self.travel(cursor, frames, u64::MAX);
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
        self.settling = SPAN;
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
    fn passing_over_goes_as_far_as_playing_when_words_come_late() {
        let data = (0..4000).map(|i| (i % 251) as i16).collect();
        let mut sample =
            Sample { data, loop_: Loop { kind: LoopKind::Forward, start: 0, end: 4000 }, ..Sample::default() };
        let wave = Prepared::take(&mut sample).main;
        let (mut played, mut passed) = (Channel::default(), Channel::default());
        let (mut a, mut b) = (Cursor::default(), Cursor::default());
        for step in 0..600u64 {
            if step % 50 == 0 {
                played.restart();
                passed.restart();
                (a.position, b.position) = (0, 0);
            }
            let period = [428, 118, 113, 60, 124, 200, 123][step as usize % 7] as f64;
            let increment = (3_546_895.0 / period / 48_000.0 * ONE as f64) as u64;
            (a.increment, b.increment) = (increment, increment);
            let requests = Requests::new(step * 161 * Requests::new(0, 48_000, 1.0, 0).step, 48_000, 1.0, step as usize / 50);
            (played.requests, passed.requests) = (requests, requests);
            // (Through the player's own way of asking, on the way.)
            let half = passed.frames_to(&b, b.position + 40 * ONE, 161);
            played.render(&wave, &mut a, 1.0, &mut [0.0; 161]);
            if let Some((frames, at)) = half {
                passed.travel(&mut b, frames, u64::MAX);
                assert_eq!(b.position, at);
                passed.advance(&wave, &mut b, 161 - frames);
            } else {
                passed.advance(&wave, &mut b, 161);
            }
            assert_eq!((a.position, played.coming, played.starts), (b.position, passed.coming, passed.starts), "after {step}");
        }
    }

    /// How many samples of a long one are got through in a second.
    fn pace(period: f64) -> f64 {
        let mut sample = Sample { data: vec![1; 400_000], ..Sample::default() };
        let wave = Prepared::take(&mut sample).main;
        let mut channel = Channel { requests: Requests::new(0, 48_000, 1.0, 0), ..Channel::default() };
        let mut cursor = Cursor { position: 0, increment: (3_546_895.0 / period / 48_000.0 * ONE as f64) as u64 };
        channel.advance(&wave, &mut cursor, 48_000);
        cursor.position as f64 / ONE as f64
    }

    #[test]
    fn paula_gets_no_more_than_a_word_a_line() {
        // Slow enough, every word comes in time...
        assert!((pace(200.0) - 3_546_895.0 / 200.0).abs() < 5.0, "{}", pace(200.0));
        assert!((pace(114.0) - 3_546_895.0 / 114.0).abs() < 5.0, "{}", pace(114.0));
        // ...and no faster than two samples to a line of 227.
        for period in [113.0, 80.0, 40.0] {
            assert!((pace(period) - 3_546_895.0 / 113.5).abs() < 8.0, "{period}: {}", pace(period));
        }
    }

    #[test]
    fn a_note_waits_for_two_words() {
        let wave = square();
        for now in [0, 100, 226] {
            let mut channel = Channel { requests: Requests::new(now * COLOUR_CLOCK, 48_000, 1.0, 1), ..Channel::default() };
            let mut cursor = Cursor { position: 0, increment: ONE / 100 };
            let mut out = [0.0; 16];
            channel.render(&wave, &mut cursor, 1.0, &mut out);
            // The next line but one, at the channel's place in it.
            let wait = (2 * 227 + 15 - now) as f64 / (3_546_895.0 / 48_000.0);
            let heard = out.iter().position(|value| *value != 0.0).unwrap();
            assert_eq!(heard, wait.ceil() as usize, "{now}");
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
        // Ten samples, and then as long as the last step takes to settle.
        assert_eq!(produced, 10 + SPAN);
        assert!(channel.settled() && out[24..].iter().all(|value| value.abs() < 5_000.0 * 0.1));
        assert_eq!(&out[produced..], &vec![0.0; 64 - produced]);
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
