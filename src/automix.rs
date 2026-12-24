//! Automix: one song flowing into the next, in time and in tune.
//!
//! A tracker's tempo is only how fast it steps through its rows, and its
//! pitch only how fast it plays its samples, so either can be bent without
//! touching the other, and without the artefacts of stretching recorded
//! sound. A transition, worked out by [`Plan::new`] from both songs'
//! [`Analysis`] and played by [`Transition`]:
//!
//!  * starts on a bar line a few bars before the outgoing song's music
//!    ends (before silence, or the last of a fade, at its end);
//!  * starts the incoming song on that bar, its tempo bent to the outgoing
//!    song's (or to half or twice it), its beats held to the outgoing
//!    song's by a gentle phase lock, while the outgoing song's tempo bends
//!    half way towards the incoming one's;
//!  * crossfades at equal power, cutting the outgoing song's lows as it
//!    goes, and evening out the two songs' levels;
//!  * where both songs are clearly in keys that clash, shifts them towards
//!    each other by the semitone or two that brings them together;
//!  * hands over to the incoming song at the crossfade's midpoint;
//!  * then eases the incoming song back to its own tempo, pitch and level
//!    over a few of its bars.
//!
//! Where there is no room for that (the songs were got ready too late, the
//! listener moved to the very end, the song is over in a bar or two), the
//! incoming song simply starts where the outgoing one's music ends, or at
//! once if it already has, while whatever still rings fades under it:
//! silence at the end of a song is never waited out. Nor is silence at the
//! start of the incoming one.

pub mod analysis;

pub use analysis::{Analysis, Key, analyse, key_shift};

use biquad::{Biquad, Coefficients, DirectForm2Transposed, Q_BUTTERWORTH_F32, ToHertz, Type};
use piste::Player;

/// Transitions are never shorter than this many bars.
const SHORTEST: u32 = 2;
/// How far the phase lock may push the incoming song's tempo.
const LOCK_REACH: f64 = 0.04;
/// Where the outgoing song's low cut ends up, in hertz.
const LOW_CUT: f32 = 300.0;
/// Where a song simply follows another, how long what is left of the
/// outgoing one takes to fade, in seconds.
const TAIL: f64 = 3.0;
/// An outgoing beat this many times its proper length is not coming: the
/// song has stopped, or is holding its last row.
const ADRIFT: f64 = 1.5;

/// How one song goes into the next.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// The outgoing song's bar line (in its seconds) the transition starts
    /// on, give or take half a bar.
    pub start: f64,
    /// Where the outgoing song's music ends.
    pub end: f64,
    /// The transition's length, in the outgoing song's bars: 0 if there is
    /// no room for one, and the incoming song just follows at the end.
    pub bars: u32,
    /// Where the incoming song comes in, in its own seconds, past any
    /// silence at its start: on a bar line for a transition, right at its
    /// first sound where it just follows.
    pub in_entry: f64,
    pub in_begin: f64,
    /// The incoming song's bars over which it eases back to itself.
    pub ease_bars: u32,
    pub out_rows_per_beat: u32,
    pub out_rows_per_bar: u32,
    pub in_rows_per_beat: u32,
    pub in_rows_per_bar: u32,
    /// Each song's tempo where they meet: the outgoing song's end and
    /// the incoming song's start.
    pub bpm_out: f64,
    pub bpm_in: f64,
    /// Incoming beats to an outgoing beat: 1, or 2 or 0.5 to mix in
    /// double or half time.
    pub beat_ratio: f64,
    /// The outgoing song's tempo factor by the end of the transition.
    pub meet: f64,
    /// Semitones the incoming song is shifted by, against the outgoing
    /// one, to bring their keys together: 0 if they sit well together.
    pub shift: i32,
    /// Gain that brings the incoming song to the outgoing one's level.
    pub level: f32,
}

impl Plan {
    /// Plans a transition of `bars` bars (fewer, or none, if the outgoing
    /// song is too short). `None` if the songs' tempos make no sense.
    pub fn new(outgoing: &Analysis, incoming: &Analysis, bars: u32) -> Option<Plan> {
        let bar = outgoing.rows_per_bar as f64 / outgoing.rows_per_beat as f64 * 60.0 / outgoing.bpm_end;
        if !(bar.is_finite() && bar > 0.0 && incoming.bpm_start > 0.0) {
            return None;
        }
        // The latest bar line that leaves room for the transition before
        // the music ends.
        let (start, bars) = (SHORTEST..=bars.max(SHORTEST)).rev().find_map(|bars| {
            let latest = outgoing.end - bars as f64 * bar + bar * 0.25;
            outgoing.bars.iter().rev().find(|line| **line <= latest && **line > 0.0).map(|line| (*line, bars))
        }).unwrap_or((outgoing.end, 0));

        let (bpm_out, bpm_in) = (outgoing.bpm_end, incoming.bpm_start);
        let beat_ratio = [1.0, 2.0, 0.5]
            .into_iter()
            .min_by(|a, b| (bpm_in / (a * bpm_out)).ln().abs().total_cmp(&(bpm_in / (b * bpm_out)).ln().abs()))
            .unwrap_or(1.0);
        let meet = (bpm_in / (beat_ratio * bpm_out)).sqrt();

        let shift = match (outgoing.outgoing_key(), incoming.incoming_key()) {
            (Some(out), Some(into)) => key_shift(&out, &into).unwrap_or(0),
            _ => 0,
        };
        // Half way to the outgoing song's level in decibels, and not far:
        // enough to keep the crossfade even, little to ease away after.
        let level = if outgoing.level_end > 1e-4 && incoming.level_start > 1e-4 {
            (outgoing.level_end / incoming.level_start).sqrt().clamp(0.6, 1.6)
        } else {
            1.0
        };

        Some(Plan {
            start,
            end: outgoing.end,
            bars,
            in_entry: incoming.entry,
            in_begin: incoming.begin,
            ease_bars: (bars / 2).max(SHORTEST),
            out_rows_per_beat: outgoing.rows_per_beat,
            out_rows_per_bar: outgoing.rows_per_bar,
            in_rows_per_beat: incoming.rows_per_beat,
            in_rows_per_bar: incoming.rows_per_bar,
            bpm_out,
            bpm_in,
            beat_ratio,
            meet,
            shift,
            level,
        })
    }

    /// An outgoing bar near the end, in its song seconds.
    pub fn bar_seconds(&self) -> f64 {
        self.out_rows_per_bar as f64 / self.out_rows_per_beat as f64 * 60.0 / self.bpm_out
    }

    /// Whether to start now, the outgoing song having just rendered a block
    /// of `frames`: if so, where in the block, and over how many bars. That
    /// is where a bar began in it that has room for a transition; or, once
    /// the music is over, anywhere, over no bars at all.
    pub fn due(&self, outgoing: &Player, frames: usize) -> Option<(usize, u32)> {
        if outgoing.rows_begun() == 0 {
            return None;
        }
        let (now, bar) = (outgoing.position_seconds(), self.bar_seconds());
        if now >= self.end {
            return Some((0, 0));
        }
        let into = outgoing.frames_into_row() as usize;
        // (A row begun on the block's first frame is `frames` into it.)
        if into > frames || !outgoing.row().is_multiple_of(self.out_rows_per_bar as usize) || now < self.start - bar * 0.5 {
            return None;
        }
        let bars = (((self.end - now) / bar + 0.25).floor().max(0.0) as u32).min(self.bars);
        (bars >= SHORTEST).then_some((frames - into, bars))
    }
}

/// Smoothstep: 0 to 1 with no jolt at either end.
fn smooth(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Keeps count of a song's beats from a given row, to the frame.
#[derive(Clone, Debug)]
struct BeatClock {
    rows_per_beat: u64,
    /// The player's `rows_begun` when the row counted as the first began.
    origin: u64,
    rows: u64,
    /// The latest beat: its number, the frame it began on, and how long
    /// the beat before it lasted, in frames.
    beats: u64,
    beat_frame: f64,
    beat_length: f64,
}

impl BeatClock {
    fn new(rows_per_beat: u32, origin: u64, frame: f64, beat_length: f64) -> BeatClock {
        BeatClock { rows_per_beat: rows_per_beat.max(1) as u64, origin, rows: 0, beats: 0, beat_frame: frame, beat_length }
    }

    /// Catches up with a player that has rendered up to `end` (an absolute
    /// frame). Returns the number and frame of a beat that began since.
    fn update(&mut self, player: &Player, end: u64) -> Option<(u64, f64)> {
        let rows = player.rows_begun().saturating_sub(self.origin);
        if rows == self.rows {
            return None;
        }
        self.rows = rows;
        if !rows.is_multiple_of(self.rows_per_beat) {
            return None;
        }
        let beat = rows / self.rows_per_beat;
        let frame = end as f64 - player.frames_into_row() as f64;
        if beat > self.beats {
            self.beat_length = (frame - self.beat_frame) / (beat - self.beats) as f64;
        }
        self.beats = beat;
        self.beat_frame = frame;
        Some((beat, frame))
    }

    /// Beats counted at `frame`. With `free`, carries on at the last
    /// beat's pace past the next beat, should that be late or never come.
    fn position(&self, frame: f64, free: bool) -> f64 {
        let along = (frame - self.beat_frame) / self.beat_length.max(1.0);
        self.beats as f64 + if free { along } else { along.clamp(-1.0, 1.0) }
    }
}

/// What a block of a transition brought about.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Step {
    /// The crossfade passed its midpoint: the incoming song takes over.
    pub handed_over: bool,
    /// The outgoing song is faded out and done with.
    pub outgoing_done: bool,
    /// The incoming song is itself again: the transition is over.
    pub done: bool,
    /// The incoming song ended (a very short one).
    pub incoming_ended: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Overlap,
    Ease,
    /// The incoming song just follows, over what still rings of the
    /// outgoing one.
    Follow,
    Done,
}

/// A transition under way: both songs' tempo, pitch and level, block by
/// block. The players stay with whoever owns them; each block borrows
/// them.
pub struct Transition {
    plan: Plan,
    bars: u32,
    rate: f64,
    /// The listener's own tempo and pitch factors, on top of automix's.
    user_tempo: f64,
    user_pitch: f64,
    stage: Stage,
    out_clock: BeatClock,
    in_clock: BeatClock,
    /// How far through the crossfade, 0.0..=1.0, and through the easing
    /// back afterwards.
    progress: f64,
    eased: f64,
    /// The incoming song's beat count where easing back began, and its
    /// pitch shift then.
    ease_from: f64,
    ease_pitch: f64,
    /// The phase lock's push on the incoming song's tempo.
    correction: f64,
    integral: f64,
    /// Automix's tempo factors and pitch shifts (in semitones) in force:
    /// the incoming song's before the phase lock's push, and with it.
    out_tempo: f64,
    in_tempo: f64,
    in_tempo_now: f64,
    out_pitch: f64,
    in_pitch: f64,
    handed_over: bool,
    outgoing_ended: bool,
    /// The outgoing song no longer gives a beat to go by.
    adrift: bool,
    low_cut: [DirectForm2Transposed<f32>; 2],
    out_left: Vec<f32>,
    out_right: Vec<f32>,
    in_left: Vec<f32>,
    in_right: Vec<f32>,
}

impl Transition {
    /// Starts a transition of `bars` bars at absolute frame `frame`, where
    /// `outgoing` has just begun the bar it starts on. With no bars, the
    /// incoming song just follows.
    pub fn new(plan: Plan, bars: u32, rate: u32, user: (f64, f64), outgoing: &Player, frame: u64) -> Transition {
        let rate = rate as f64;
        let (user_tempo, user_pitch) = user;
        let follows = bars == 0;
        let in_tempo = if follows { 1.0 } else { plan.beat_ratio * plan.bpm_out / plan.bpm_in };
        let beat_out = rate * 60.0 / (plan.bpm_out * user_tempo);
        let out_clock = BeatClock::new(plan.out_rows_per_beat, outgoing.rows_begun(), frame as f64, beat_out);
        // (Its first row is set when it enters.)
        let in_clock = BeatClock::new(plan.in_rows_per_beat, 1, frame as f64, beat_out / plan.beat_ratio);
        let flat = Coefficients::<f32>::from_params(Type::HighPass, (rate as f32).hz(), 20.0.hz(), Q_BUTTERWORTH_F32)
            .unwrap_or(Coefficients { a1: 0.0, a2: 0.0, b0: 1.0, b1: 0.0, b2: 0.0 });
        Transition {
            in_pitch: if follows { 0.0 } else { plan.shift as f64 },
            plan,
            bars,
            rate,
            user_tempo,
            user_pitch,
            stage: if follows { Stage::Follow } else { Stage::Overlap },
            out_clock,
            in_clock,
            progress: 0.0,
            eased: 0.0,
            ease_from: 0.0,
            ease_pitch: 0.0,
            correction: 0.0,
            integral: 0.0,
            out_tempo: 1.0,
            in_tempo,
            in_tempo_now: in_tempo,
            out_pitch: 0.0,
            handed_over: false,
            outgoing_ended: false,
            adrift: false,
            low_cut: [DirectForm2Transposed::new(flat); 2],
            out_left: Vec::new(),
            out_right: Vec::new(),
            in_left: Vec::new(),
            in_right: Vec::new(),
        }
    }

    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// How far through the crossfade, 0.0..=1.0.
    pub fn progress(&self) -> f64 {
        self.progress
    }

    /// The listener changed their own tempo or pitch factor.
    pub fn set_user(&mut self, tempo: f64, pitch: f64) {
        self.user_tempo = tempo;
        self.user_pitch = pitch;
    }

    /// Automix's tempo factor on the outgoing and the incoming song now.
    pub fn tempo_factors(&self) -> (f64, f64) {
        (self.out_tempo, self.in_tempo_now)
    }

    fn apply(&self, player: &mut Player, tempo: f64, semitones: f64) {
        player.set_tempo_factor(self.user_tempo * tempo);
        player.set_pitch_factor(self.user_pitch * 2f64.powf(semitones / 12.0));
    }

    /// Starts the incoming song `from` frames into the block in which the
    /// transition began, adding it into `left` and `right` (silent as yet).
    pub fn enter(&mut self, incoming: &mut Player, from: usize, left: &mut [f32], right: &mut [f32]) -> Step {
        let frames = left.len().min(right.len());
        // Silence at its start is passed over. (In its own time, whatever
        // the listener's tempo, for the times to agree with its analysis.)
        let follows = self.stage == Stage::Follow;
        let entry = if follows { self.plan.in_begin } else { self.plan.in_entry };
        if entry > 0.0 {
            incoming.set_tempo_factor(1.0);
            // (A little early: ticks may be a hair shorter here than where the
            // times were taken, and it goes on to the first to start after.)
            incoming.seek_seconds((entry - 0.004).max(0.0));
        }
        self.in_clock.origin = incoming.rows_begun() + 1;
        self.apply(incoming, self.in_tempo, self.in_pitch);
        let count = frames.saturating_sub(from);
        self.in_left.resize(count, 0.0);
        self.in_right.resize(count, 0.0);
        let produced = incoming.render(&mut self.in_left, &mut self.in_right, None);
        if follows {
            for index in 0..produced {
                left[from + index] += self.in_left[index];
                right[from + index] += self.in_right[index];
            }
            return Step { incoming_ended: produced < count, ..Step::default() };
        }
        // Barely begun: what the crossfade would give these frames is
        // next to nothing, so they ramp up from silence to it.
        let gain = self.crossfade(self.beat_progress(count as f64)).1;
        for index in 0..produced {
            let ramp = gain * (index + 1) as f32 / count.max(1) as f32;
            left[from + index] += self.in_left[index] * ramp;
            right[from + index] += self.in_right[index] * ramp;
        }
        Step { incoming_ended: produced < count, ..Step::default() }
    }

    /// Crossfade progress `frames` after the transition began, by the
    /// outgoing song's tempo at the start.
    fn beat_progress(&self, frames: f64) -> f64 {
        frames / self.out_clock.beat_length / self.total_beats()
    }

    fn total_beats(&self) -> f64 {
        self.bars as f64 * self.plan.out_rows_per_bar as f64 / self.plan.out_rows_per_beat as f64
    }

    /// The gains of the outgoing and incoming songs `progress` through the
    /// crossfade: equal power, the incoming song brought to the outgoing
    /// one's level.
    fn crossfade(&self, progress: f64) -> (f32, f32) {
        let angle = progress.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2;
        (angle.cos() as f32, angle.sin() as f32 * self.plan.level)
    }

    /// Renders one block starting at absolute frame `frame` into `left`
    /// and `right`. `outgoing` is `None` once it is done with; the taps are
    /// each song's channel signals, wanted for whichever one is on show.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        frame: u64,
        outgoing: Option<&mut Player>,
        incoming: &mut Player,
        out_taps: Option<&mut [f32]>,
        in_taps: Option<&mut [f32]>,
        left: &mut [f32],
        right: &mut [f32],
    ) -> Step {
        let frames = left.len().min(right.len());
        let end = frame + frames as u64;
        let mut step = Step::default();
        match self.stage {
            Stage::Overlap => {
                // Tempo and pitch for this block: the outgoing song bends
                // towards the incoming one; the incoming one keeps to its
                // beats and stays the shift above it.
                let bend = smooth(self.progress);
                self.out_tempo = self.plan.meet.powf(bend);
                self.out_pitch = -self.plan.shift as f64 / 2.0 * bend;
                self.in_tempo = self.plan.beat_ratio * self.plan.bpm_out * self.out_tempo / self.plan.bpm_in;
                self.in_pitch = self.plan.shift as f64 + self.out_pitch;

                for buffer in [&mut self.out_left, &mut self.out_right, &mut self.in_left, &mut self.in_right] {
                    buffer.clear();
                    buffer.resize(frames, 0.0);
                }
                if let Some(outgoing) = outgoing.filter(|_| !self.outgoing_ended) {
                    self.apply(outgoing, self.out_tempo, self.out_pitch);
                    let produced = outgoing.render(&mut self.out_left, &mut self.out_right, out_taps);
                    if produced < frames {
                        self.outgoing_ended = true;
                    } else if !self.adrift {
                        self.out_clock.update(outgoing, end);
                        let beat = self.rate * 60.0 / (self.plan.bpm_out * self.user_tempo * self.out_tempo);
                        self.adrift = end as f64 - self.out_clock.beat_frame > beat * ADRIFT;
                    }
                }
                self.in_tempo_now = self.in_tempo * (1.0 + self.correction);
                self.apply(incoming, self.in_tempo_now, self.in_pitch);
                let produced = incoming.render(&mut self.in_left, &mut self.in_right, in_taps);
                step.incoming_ended = produced < frames;
                if let Some((beat, at)) = self.in_clock.update(incoming, end) {
                    self.lock(beat, at);
                }

                let before = self.progress;
                let counted = self.out_clock.position(end as f64, true) / self.total_beats();
                self.progress = counted.clamp(before, 1.0);

                // The low cut rises as the outgoing song fades.
                let cutoff = 20.0 * (LOW_CUT / 20.0).powf(smooth(self.progress) as f32);
                if let Ok(coefficients) =
                    Coefficients::<f32>::from_params(Type::HighPass, (self.rate as f32).hz(), cutoff.hz(), Q_BUTTERWORTH_F32)
                {
                    for filter in &mut self.low_cut {
                        filter.update_coefficients(coefficients);
                    }
                }
                let (from, to) = (self.crossfade(before), self.crossfade(self.progress));
                for index in 0..frames {
                    let along = (index + 1) as f32 / frames as f32;
                    let out_gain = from.0 + (to.0 - from.0) * along;
                    let in_gain = from.1 + (to.1 - from.1) * along;
                    let out_left = self.low_cut[0].run(self.out_left[index]);
                    let out_right = self.low_cut[1].run(self.out_right[index]);
                    left[index] = out_left * out_gain + self.in_left[index] * in_gain;
                    right[index] = out_right * out_gain + self.in_right[index] * in_gain;
                }

                if !self.handed_over && self.progress >= 0.5 {
                    self.handed_over = true;
                    step.handed_over = true;
                }
                if self.progress >= 1.0 {
                    self.stage = Stage::Ease;
                    self.in_tempo *= 1.0 + self.correction;
                    self.correction = 0.0;
                    self.ease_from = self.in_clock.position(end as f64, false);
                    self.ease_pitch = self.in_pitch;
                    step.outgoing_done = true;
                }
            }
            Stage::Ease => {
                // Back to its own tempo, pitch and level, a little a block.
                let span = self.plan.ease_bars as f64 * self.plan.in_rows_per_bar as f64 / self.plan.in_rows_per_beat as f64;
                let level_from = self.plan.level.powf(1.0 - smooth(self.eased) as f32);
                let position = self.in_clock.position(frame as f64, false);
                self.eased = ((position - self.ease_from) / span).clamp(self.eased, 1.0);
                let release = 1.0 - smooth(self.eased);
                let level_to = self.plan.level.powf(release as f32);
                self.in_tempo_now = (self.in_tempo.ln() * release).exp();
                self.in_pitch = self.ease_pitch * release;
                self.apply(incoming, self.in_tempo_now, self.in_pitch);
                let produced = incoming.render(left, right, in_taps);
                step.incoming_ended = produced < frames;
                self.in_clock.update(incoming, end);
                for index in 0..produced {
                    let gain = level_from + (level_to - level_from) * (index + 1) as f32 / frames as f32;
                    left[index] *= gain;
                    right[index] *= gain;
                }
                if self.eased >= 1.0 {
                    self.stage = Stage::Done;
                    self.in_tempo = 1.0;
                    self.in_tempo_now = 1.0;
                    self.in_pitch = 0.0;
                    self.apply(incoming, 1.0, 0.0);
                    step.done = true;
                }
            }
            Stage::Follow => {
                for buffer in [&mut self.out_left, &mut self.out_right] {
                    buffer.clear();
                    buffer.resize(frames, 0.0);
                }
                if let Some(outgoing) = outgoing {
                    // (Once it has ended, it renders nothing.)
                    outgoing.render(&mut self.out_left, &mut self.out_right, out_taps);
                }
                let produced = incoming.render(left, right, in_taps);
                step.incoming_ended = produced < frames;
                let before = self.progress;
                self.progress = (before + frames as f64 / (self.rate * TAIL)).min(1.0);
                let (from, to) = (self.crossfade(before).0, self.crossfade(self.progress).0);
                for index in 0..frames {
                    let gain = from + (to - from) * (index + 1) as f32 / frames as f32;
                    left[index] += self.out_left[index] * gain;
                    right[index] += self.out_right[index] * gain;
                }
                // The outgoing song is over: the other is on show at once.
                step.handed_over = !self.handed_over;
                self.handed_over = true;
                if self.progress >= 1.0 {
                    self.stage = Stage::Done;
                    step.outgoing_done = true;
                    step.done = true;
                }
            }
            Stage::Done => {
                let produced = incoming.render(left, right, in_taps);
                step.incoming_ended = produced < frames;
                step.done = true;
            }
        }
        step
    }

    /// Phase lock: when an incoming beat begins, nudges the incoming
    /// song's tempo so that its beats fall where the outgoing song's do.
    fn lock(&mut self, beat: u64, at: f64) {
        if self.outgoing_ended || self.adrift {
            self.correction = 0.0;
            return;
        }
        let expected = self.plan.beat_ratio * self.out_clock.position(at, false);
        let mut error = beat as f64 - expected;
        // To the nearest beat: a beat behind is as good as on it.
        error -= error.round();
        self.integral = (self.integral + error * 0.1).clamp(-LOCK_REACH / 2.0, LOCK_REACH / 2.0);
        self.correction = (-0.5 * error - self.integral).clamp(-LOCK_REACH, LOCK_REACH);
    }
}

/// Anything that holds a player: the engine's loaded tracks, or a bare
/// player.
pub trait Deck {
    fn player(&mut self) -> &mut Player;
}

impl Deck for Player {
    fn player(&mut self) -> &mut Player {
        self
    }
}

impl<T: Deck> Deck for Box<T> {
    fn player(&mut self) -> &mut Player {
        (**self).player()
    }
}

/// A transition under way, and the song not on show.
struct Mixing<T> {
    /// The incoming song, until it takes over.
    incoming: Option<T>,
    /// The outgoing song, from then until it has faded out.
    outgoing: Option<T>,
    transition: Transition,
    /// Whether the incoming song is still to come next, should the
    /// transition be called off: not once it has been taken out of the queue.
    wanted: bool,
}

/// What a block brought about.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rendered {
    /// Frames rendered: fewer than asked only when the song on show ended.
    pub frames: usize,
    /// A transition began in this block.
    pub started: bool,
    /// The incoming song took over at the end of this block.
    pub handed_over: bool,
    /// A transition finished.
    pub done: bool,
}

/// The song playing, the one queued to follow it, and the transition
/// between them: what the engine plays from, block by block.
pub struct Decks<T: Deck> {
    current: Option<T>,
    queued: Option<(T, Plan)>,
    mixing: Option<Mixing<T>>,
    /// The listener's own tempo and pitch factors.
    user: (f64, f64),
}

impl<T: Deck> Default for Decks<T> {
    fn default() -> Self {
        Decks { current: None, queued: None, mixing: None, user: (1.0, 1.0) }
    }
}

impl<T: Deck> Decks<T> {
    /// The song on show: the outgoing one in a transition until the
    /// crossfade's midpoint, then the incoming one.
    pub fn current(&self) -> Option<&T> {
        self.current.as_ref()
    }

    pub fn current_mut(&mut self) -> Option<&mut T> {
        self.current.as_mut()
    }

    /// Plays a song from now on, dropping any transition or queued song.
    pub fn set_current(&mut self, deck: Option<T>) {
        self.current = deck;
        self.queued = None;
        self.mixing = None;
    }

    /// Queues the song to mix into when the current one nears its end.
    pub fn queue(&mut self, mut deck: T, plan: Plan) {
        self.restore(deck.player());
        self.dequeue();
        self.queued = Some((deck, plan));
    }

    /// Forgets the queued song. One being mixed into already takes over all
    /// the same, but does not come back if the transition is called off.
    pub fn dequeue(&mut self) {
        self.queued = None;
        if let Some(mixing) = &mut self.mixing {
            mixing.wanted = false;
        }
    }

    pub fn is_mixing(&self) -> bool {
        self.mixing.is_some()
    }

    /// Every player held, for settings that apply to them all.
    pub fn for_each(&mut self, mut apply: impl FnMut(&mut Player)) {
        let mixing = self.mixing.iter_mut().flat_map(|mixing| mixing.incoming.iter_mut().chain(mixing.outgoing.iter_mut()));
        for deck in self.current.iter_mut().chain(self.queued.iter_mut().map(|(deck, _)| deck)).chain(mixing) {
            apply(deck.player());
        }
    }

    /// The listener's own tempo and pitch factors, which automix works on
    /// top of. (Settings applied to the players directly must be followed
    /// by this, mid-transition.)
    pub fn set_user(&mut self, tempo: f64, pitch: f64) {
        self.user = (tempo, pitch);
        if let Some(mixing) = &mut self.mixing {
            mixing.transition.set_user(tempo, pitch);
        }
    }

    fn restore(&self, player: &mut Player) {
        player.set_tempo_factor(self.user.0);
        player.set_pitch_factor(self.user.1);
    }

    /// Automix's tempo factor on the song on show.
    pub fn tempo_factor(&self) -> f64 {
        match &self.mixing {
            Some(mixing) if mixing.incoming.is_some() => mixing.transition.tempo_factors().0,
            Some(mixing) => mixing.transition.tempo_factors().1,
            None => 1.0,
        }
    }

    /// Calls off a transition (for a seek, say): the song on show plays on
    /// as itself. Before the handover the incoming song goes back in the
    /// queue, to start again from the top.
    pub fn cancel(&mut self) {
        let Some(mut mixing) = self.mixing.take() else { return };
        if let Some(mut incoming) = mixing.incoming.take() {
            incoming.player().seek(0, 0);
            self.restore(incoming.player());
            if mixing.wanted {
                self.queued = Some((incoming, mixing.transition.plan));
            }
        }
        if let Some(mut current) = self.current.take() {
            self.restore(current.player());
            self.current = Some(current);
        }
    }

    /// Renders a block starting at absolute frame `frame`. `taps` takes
    /// the channel signals of the song on show at the start of the block.
    pub fn render(&mut self, frame: u64, rate: u32, left: &mut [f32], right: &mut [f32], taps: Option<&mut [f32]>) -> Rendered {
        let frames = left.len().min(right.len());
        // The output may have changed its rate (another device, say). A
        // transition is planned in frames of one length, so it starts over.
        if self.mixing.as_ref().is_some_and(|mixing| mixing.transition.rate != rate as f64) {
            self.cancel();
        }
        self.for_each(|player| {
            if player.rate() != rate {
                player.set_rate(rate);
            }
        });
        let Some(current) = self.current.as_mut() else { return Rendered::default() };
        let Some(mixing) = self.mixing.as_mut() else {
            let player = current.player();
            let produced = player.render(left, right, taps);
            let mut rendered = Rendered { frames: produced, ..Rendered::default() };
            let due = self.queued.as_ref().and_then(|(_, plan)| plan.due(player, produced));
            if let (Some((offset, bars)), true) = (due, produced == frames) {
                let Some((mut incoming, plan)) = self.queued.take() else { return rendered };
                let mut transition = Transition::new(plan, bars, rate, self.user, player, frame + offset as u64);
                if !transition.enter(incoming.player(), offset, left, right).incoming_ended {
                    rendered.started = true;
                    self.mixing = Some(Mixing { incoming: Some(incoming), outgoing: None, transition, wanted: true });
                }
            }
            return rendered;
        };

        let (outgoing, incoming, out_taps, in_taps) = match mixing.incoming.as_mut() {
            Some(incoming) => (Some(current.player()), incoming.player(), taps, None),
            None => (mixing.outgoing.as_mut().map(|deck| deck.player()), current.player(), None, taps),
        };
        let step = mixing.transition.render(frame, outgoing, incoming, out_taps, in_taps, left, right);
        let mut rendered = Rendered { frames, ..Rendered::default() };
        if let Some(incoming) = mixing.incoming.take_if(|_| step.handed_over) {
            mixing.outgoing = self.current.replace(incoming);
            rendered.handed_over = true;
            // Whatever was queued meanwhile was to follow the other song.
            self.queued = None;
        }
        if step.outgoing_done {
            mixing.outgoing = None;
        }
        if step.incoming_ended {
            // A song shorter than the transition: before the handover it is
            // dropped, after it it has simply ended.
            if mixing.incoming.is_none() {
                rendered.frames = 0;
            }
            self.mixing = None;
            if let Some(mut current) = self.current.take() {
                self.restore(current.player());
                self.current = Some(current);
            }
            return rendered;
        }
        if step.done {
            self.mixing = None;
            rendered.done = true;
        }
        rendered
    }
}

#[cfg(test)]
mod tests;
