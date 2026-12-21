//! Synthetic instruments at play: running the scripts of
//! [`Synth`](crate::synth::Synth), tick by tick, for every voice whose
//! instrument has one.
//!
//! The player calls in here at four moments:
//!
//! - once a tick, before voices are brought up to date, for the slides
//!   that carry on from row to row ([`Player::auto_slides`]);
//! - once a tick for each voice ([`Player::run_synth`]): the scripts take
//!   their turns, and what they decide is kept in the voice's
//!   [`SynthVoice`], from which the player takes the pitch
//!   ([`SynthVoice::retune`]) and level ([`SynthVoice::gain`]);
//! - before and after each chunk is mixed
//!   ([`Player::frames_to_wave_change`], [`Player::change_waves`]), so
//!   that a waveform waiting for the present one to come round takes
//!   over on the very frame it does.
//!
//! Nothing here runs per frame, and a voice without a script costs one
//! test at each of these moments.

use super::Player;
use super::effects::Fx;
use super::voice::Voice;
use crate::mixer::FRAC_BITS;
use crate::song::Song;
use crate::synth::{Change, Step, Synth};
use crate::wave::Wave;

/// Tracks of a script that are run; any beyond are ignored.
const MAX_TRACKS: usize = 4;
/// The most steps a track runs in one turn, whatever the script says.
const STEPS_PER_TURN: usize = 512;
/// The most jumps a track takes in one turn.
const JUMPS_PER_TURN: usize = 12;
/// The periods (in the player's quarter units) a row-to-row slide keeps
/// within: the reach of the Amiga formats that have such slides.
const SLIDE_RANGE: (i32, i32) = (113 * 4, 3424 * 4);

/// A channel's slide that carries on from row to row.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct AutoSlide {
    /// Periods to fall by on every other tick; 0 when there is none.
    amount: i8,
    /// This tick is one of those it moves on.
    moving: bool,
}

/// Where one track of a script has got to.
#[derive(Clone, Copy, Debug)]
struct Track {
    /// The step to run next.
    next: u32,
    /// Turns still to sit out.
    wait: u16,
    /// A turn every so many ticks, and ticks until the next.
    pace: u8,
    countdown: u8,
    /// A level slide in progress: its step, how many are left, and
    /// whether this tick is one of those it moves on.
    slide: i8,
    slides_left: u8,
    sliding: bool,
}

impl Default for Track {
    fn default() -> Self {
        Track { next: 0, wait: 0, pace: 1, countdown: 0, slide: 0, slides_left: 0, sliding: false }
    }
}

impl Track {
    /// One tick of a level slide. The count wraps as the original's does:
    /// a slide of no steps that falls on a moving tick runs 255.
    fn slide_on(&mut self, volume: &mut u8) {
        self.sliding = !self.sliding;
        if self.sliding {
            self.slides_left = self.slides_left.wrapping_sub(1);
            let target = *volume as i32 + self.slide as i32;
            // Sliding off the scale ends the slide.
            if !(0..128).contains(&target) {
                self.slides_left = 0;
            }
            *volume = target.clamp(0, 64) as u8;
        }
    }
}

/// What a script has asked of the pitch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pitch {
    /// The note played, moved this many entries along the pitch table.
    Offset(i8),
    /// This entry of the table.
    Fixed(u8),
}

/// A voice's part in its instrument's script.
#[derive(Clone, Debug)]
pub(super) struct SynthVoice {
    /// The voice's instrument has a script; everything else here is in
    /// use only then.
    on: bool,
    tracks: [Track; MAX_TRACKS],
    /// 0..=64.
    volume: u8,
    pitch: Pitch,

    vibrato_speed: u8,
    vibrato_depth: u8,
    /// Ticks until the vibrato starts; counted once the first vibrato
    /// step has set it.
    vibrato_delay: u8,
    vibrato_set: bool,
    /// The swing, from 0 to twice the depth; the note is at the middle.
    vibrato_value: i32,
    vibrato_rising: bool,

    bend_step: i8,
    bends_left: u8,
    bending: bool,
    /// What the bends so far have added to the period, in quarter units.
    bend: i32,

    /// One-based number of the sample to change to when the present wave
    /// ends; 0 for none.
    queued: u16,
    /// The instrument's silent sample (see [`Synth::rest`]).
    rest: u16,

    // What the scripts came to on this tick.
    /// Added to the period, in quarter units.
    shift: i32,
    /// The period is kept within `longest` (it is always kept above
    /// `shortest`).
    limited: bool,
    shortest: i32,
    longest: i32,

    // For the chunk being mixed.
    /// Frames until the present wave ends, when it does within the
    /// chunk; else 0.
    due: u32,
    /// How far past the end the play position will be by then, as a
    /// fraction of a frame.
    fraction: u32,
}

impl Default for SynthVoice {
    fn default() -> Self {
        SynthVoice {
            on: false,
            tracks: [Track::default(); MAX_TRACKS],
            volume: 64,
            pitch: Pitch::Offset(0),
            vibrato_speed: 0,
            vibrato_depth: 0,
            vibrato_delay: 0,
            vibrato_set: false,
            vibrato_value: 0,
            vibrato_rising: false,
            bend_step: 0,
            bends_left: 0,
            bending: false,
            bend: 0,
            queued: 0,
            rest: 0,
            shift: 0,
            limited: false,
            shortest: 0,
            longest: 0,
            due: 0,
            fraction: 0,
        }
    }
}

impl SynthVoice {
    /// The voice's period (in the player's units) as the scripts have it
    /// this tick. A voice without a script keeps its own.
    pub(super) fn retune(&self, period: f64) -> f64 {
        if !self.on {
            return period;
        }
        let mut period = period + self.shift as f64;
        if self.limited && self.longest > 0 {
            period = period.min(self.longest as f64);
        }
        period.max(self.shortest as f64)
    }

    /// The scripts' share of the voice's level: 1.0 without a script.
    pub(super) fn gain(&self) -> f32 {
        if self.on { self.volume as f32 / 64.0 } else { 1.0 }
    }

    /// A tick of the vibrato and the pitch bend, which run on by
    /// themselves between the steps that set them.
    fn sway(&mut self) {
        if self.vibrato_set && self.vibrato_delay > 0 {
            self.vibrato_delay -= 1;
        } else if self.vibrato_depth != 0 {
            let top = self.vibrato_depth as i32 * 2;
            if self.vibrato_rising {
                self.vibrato_value += self.vibrato_speed as i32;
                if self.vibrato_value > top {
                    self.vibrato_value = top;
                    self.vibrato_rising = false;
                }
            } else {
                self.vibrato_value -= self.vibrato_speed as i32;
                if self.vibrato_value < 0 {
                    self.vibrato_value = 0;
                    self.vibrato_rising = true;
                }
            }
        }
        if self.bends_left != 0 {
            self.bending = !self.bending;
            if self.bending {
                self.bends_left -= 1;
                self.bend = (self.bend - self.bend_step as i32 * 4).clamp(-(1 << 20), 1 << 20);
            }
        }
    }
}

/// The wave a voice is playing, as the mixer chooses it.
fn playing<'a>(song: &'a Song, voice: &Voice) -> Option<&'a Wave> {
    let prepared = song.waves.get(voice.sample)?;
    Some(match (&prepared.sustain, voice.in_sustain) {
        (Some(sustain), true) => sustain,
        _ => &prepared.main,
    })
}

fn playable(song: &Song, sample: usize) -> bool {
    song.waves.get(sample).is_some_and(|wave| !wave.main.is_empty())
}

/// A script's change of waveform.
fn change_wave(song: &Song, voice: &mut Voice, sample: u16, when: Change) {
    let Some(mut target) = (sample as usize).checked_sub(1) else { return };
    let rest = (voice.synth.rest as usize).checked_sub(1).filter(|rest| playable(song, *rest));
    // A sample with nothing in it is silence, if there is silence to be had.
    if !playable(song, target) {
        let Some(rest) = rest else { return };
        target = rest;
    }
    // A voice at rest has no wave to wait for the end of.
    let resting = rest == Some(voice.sample);
    if when == Change::AtWaveEnd && !resting {
        voice.synth.queued = target as u16 + 1;
        return;
    }
    if voice.sample == target {
        return;
    }
    voice.sample = target;
    let end = playing(song, voice).map_or(0, |wave| if wave.loops() { wave.loop_end } else { wave.end });
    if resting || (voice.cursor.position >> FRAC_BITS) >= end as u64 {
        voice.cursor.position = 0;
    }
}

/// The present wave has ended: the voice moves on to the waveform that was
/// waiting for that, or to rest.
fn next_wave(song: &Song, voice: &mut Voice) {
    let rest = (voice.synth.rest as usize).checked_sub(1);
    let mut target = None;
    let queued = voice.synth.queued as usize;
    if queued != 0 && queued - 1 != voice.sample {
        voice.synth.queued = 0;
        // What takes over is the new wave's loop; of one that does not
        // loop, that is the silence after it.
        if song.waves.get(queued - 1).is_some_and(|wave| wave.main.loops()) {
            target = Some(queued - 1);
        }
    }
    let Some(target) = target.or(rest).filter(|target| playable(song, *target)) else { return };
    voice.sample = target;
    let start = playing(song, voice).map_or(0, |wave| wave.loop_start);
    voice.cursor.position = ((start as u64) << FRAC_BITS) | voice.synth.fraction as u64;
}

/// One track's turn on this tick.
fn turn(song: &Song, synth: &Synth, voice: &mut Voice, index: usize) {
    let mut track = voice.synth.tracks[index];
    'turn: {
        // A level slide holds its track up until it is done.
        if track.slides_left != 0 {
            track.slide_on(&mut voice.synth.volume);
            break 'turn;
        }
        if track.pace == 0 {
            break 'turn;
        }
        if track.countdown != 0 {
            track.countdown -= 1;
            break 'turn;
        }
        track.countdown = track.pace - 1;
        if track.wait != 0 {
            track.wait -= 1;
            break 'turn;
        }
        let steps = &synth.tracks[index];
        let mut jumps = 0;
        for _ in 0..STEPS_PER_TURN {
            // Off the end, the track is over.
            let Some(step) = steps.get(track.next as usize).copied() else { break };
            track.next = track.next.saturating_add(1);
            match step {
                Step::End => {
                    track.next = u32::MAX;
                    break;
                }
                Step::Jump(to) => {
                    track.next = to as u32;
                    jumps += 1;
                    if jumps >= JUMPS_PER_TURN {
                        break;
                    }
                }
                Step::Wait(turns) => {
                    track.wait = turns;
                    break;
                }
                Step::Pace(ticks) => {
                    track.pace = ticks;
                    track.countdown = ticks.wrapping_sub(1);
                }
                Step::Restart { track: other, step } => {
                    let other = other as usize;
                    if other == index {
                        (track.next, track.wait, track.countdown) = (step as u32, 0, 0);
                    } else if other < synth.tracks.len().min(MAX_TRACKS) {
                        let other = &mut voice.synth.tracks[other];
                        (other.next, other.wait, other.countdown) = (step as u32, 0, 0);
                    }
                }
                Step::Wave { sample, when } => change_wave(song, voice, sample, when),
                Step::Transpose(entries) => {
                    voice.synth.pitch = Pitch::Offset(entries);
                    break;
                }
                Step::Note(entry) => {
                    voice.synth.pitch = Pitch::Fixed(entry);
                    break;
                }
                Step::Vibrato { speed, depth, delay } => {
                    let state = &mut voice.synth;
                    state.vibrato_speed = speed;
                    state.vibrato_depth = depth;
                    if !state.vibrato_set {
                        state.vibrato_set = true;
                        state.vibrato_delay = delay;
                        state.vibrato_value = depth as i32;
                    }
                }
                Step::Bend { step, ticks } => {
                    voice.synth.bend_step = step;
                    voice.synth.bends_left = ticks;
                }
                Step::Volume(level) => {
                    voice.synth.volume = level.min(64);
                    break;
                }
                Step::VolumeSlide { step, ticks } => {
                    track.slide = step;
                    track.slides_left = ticks;
                    track.slide_on(&mut voice.synth.volume);
                    break;
                }
            }
        }
    }
    voice.synth.tracks[index] = track;
}

impl Player {
    /// The slides that carry on from row to row by themselves: taken up
    /// or dropped on a row's first tick, and moved on every tick. Also
    /// the instant change of pitch that goes with them.
    pub(super) fn auto_slides(&mut self) {
        let row_start = self.tick == 0;
        for state in &mut self.channels {
            if row_start {
                let has_note = (1..=120).contains(&state.cell.note);
                // A note ends the slide, unless it brings its own.
                if has_note {
                    state.auto_slide.amount = 0;
                }
                match state.fx {
                    Fx::SynthPorta(amount) => state.auto_slide.amount = amount as i8,
                    Fx::Retune(_) if has_note => state.period = state.target_period,
                    _ => {}
                }
            }
            let slide = &mut state.auto_slide;
            if slide.amount != 0 {
                slide.moving = !slide.moving;
                if slide.moving {
                    state.period = (state.period - slide.amount as i32 * 4).clamp(SLIDE_RANGE.0, SLIDE_RANGE.1);
                }
            }
        }
    }

    /// Runs a voice's scripts for this tick, if its instrument has any:
    /// each track takes its turn, which may change the voice's sample;
    /// then the pitch and level they have come to are worked out.
    pub(super) fn run_synth(&self, song: &Song, voice: &mut Voice) {
        let module = &song.module;
        let Some(instrument) = voice.instrument.checked_sub(1).and_then(|index| module.instruments.get(index)) else {
            return;
        };
        let Some(synth) = &instrument.synth else { return };
        voice.synth.on = true;
        voice.synth.rest = synth.rest;
        for index in 0..synth.tracks.len().min(MAX_TRACKS) {
            turn(song, synth, voice, index);
        }
        voice.synth.sway();

        // The note the scripts' pitches are relative to: the channel's
        // latest, which a glide may have changed since the voice began.
        let channel = self.channels.get(voice.channel).filter(|_| voice.foreground);
        let played = channel.map_or(voice.pattern_note, |channel| channel.pattern_note);
        let state = &mut voice.synth;
        state.shortest = synth.period_range.0 as i32 * 4;
        state.longest = synth.period_range.1 as i32 * 4;
        state.limited = state.bend != 0;
        state.shift = state.bend;
        let table = &synth.periods;
        if table.is_empty() || !(1..=120).contains(&played) {
            return;
        }
        let entry = match state.pitch {
            Pitch::Offset(entries) => played as i32 - 1 + entries as i32,
            Pitch::Fixed(entry) => entry as i32,
        }
        .rem_euclid(table.len() as i32);
        // The table's period takes the place of the one the note was
        // given when it began; what slides have added since stays.
        let own = instrument.keymap.get(played as usize - 1).and_then(|(note, _)| {
            let sample = module.samples.get(voice.sample)?;
            let finetune = channel.map_or(sample.finetune, |channel| channel.finetune);
            self.note_period(module, *note, sample, voice.c5_speed, finetune)
        });
        if let Some(own) = own {
            state.shift += table[entry as usize] as i32 * 4 - own;
        }
        let mut swing = state.vibrato_value - state.vibrato_depth as i32;
        if swing != 0 && state.vibrato_delay == 0 {
            // Twice as wide for each octave below the table's fifth.
            let mut reach = entry * 2 + 160;
            while reach < 256 {
                swing *= 2;
                reach += 24;
            }
            state.shift += swing * 4;
        }
    }

    /// How many of the next `frames` frames can be mixed before some voice
    /// must change waveform: because one its script has queued is due
    /// when the present wave comes round, or because a wave that does not
    /// loop runs out and the voice goes to rest. The voices concerned are
    /// marked for [`Player::change_waves`].
    pub(super) fn frames_to_wave_change(&mut self, song: &Song, frames: usize) -> usize {
        let mut frames = frames;
        for voice in self.voices.iter_mut().filter(|voice| voice.synth.on) {
            voice.synth.due = 0;
            if !voice.active || voice.dying {
                continue;
            }
            let Some(wave) = playing(song, voice) else { continue };
            let looping = wave.loops();
            // (A change to the sample already playing stays queued.)
            let change = voice.synth.queued != 0 && voice.synth.queued as usize != voice.sample + 1;
            if !change && (looping || voice.synth.rest == 0) {
                continue;
            }
            let end = (if looping { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
            let (position, increment) = (voice.cursor.position, voice.cursor.increment);
            if position >= end {
                // The wave came round as the last chunk ended.
                voice.synth.fraction = position as u32;
                next_wave(song, voice);
                continue;
            }
            if increment == 0 {
                continue;
            }
            let left = (end - position - 1) / increment + 1;
            if left <= frames as u64 {
                frames = left as usize;
                voice.synth.due = left as u32;
                voice.synth.fraction = position.wrapping_add(left.wrapping_mul(increment)) as u32;
            }
        }
        frames
    }

    /// Carries out the changes of waveform that fell due at the end of a
    /// chunk of `frames` frames.
    pub(super) fn change_waves(&mut self, song: &Song, frames: usize) {
        for voice in self.voices.iter_mut().filter(|voice| voice.synth.on) {
            if voice.synth.due != 0 && voice.synth.due as usize == frames {
                // (The mixer has taken a wave that ran out for finished.)
                voice.active = true;
                next_wave(song, voice);
            }
            voice.synth.due = 0;
        }
    }
}
