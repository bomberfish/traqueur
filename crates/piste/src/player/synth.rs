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
//! Nothing here runs per frame, and a song with no synthetic instrument
//! is turned away at the door of each of the last three.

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
    /// The instrument's silent sample (see [`Synth::rest`]), and whether
    /// the voice is on it.
    rest: u16,
    resting: bool,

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
            resting: false,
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

    /// The scripts' share of the voice's level: 1.0 without a script,
    /// nothing while the voice rests.
    pub(super) fn gain(&self) -> f32 {
        match (self.on, self.resting) {
            (false, _) => 1.0,
            (true, false) => self.volume as f32 / 64.0,
            (true, true) => 0.0,
        }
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
        voice.synth.queued = u16::try_from(target + 1).unwrap_or(0);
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
        if !song.scripted {
            return;
        }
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
        voice.synth.resting = synth.rest != 0 && voice.sample + 1 == synth.rest as usize;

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
        if !song.scripted {
            return frames;
        }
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
        if !song.scripted {
            return;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::Interpolation;
    use crate::module::{
        Cell, EFFECT_RETUNE, EFFECT_SYNTH_PORTA, Format, Instrument, Loop, LoopKind, Module, Pattern, Sample,
    };
    use crate::paula::Amiga;

    /// Frames in a tick at 125 beats a minute and 48 kHz.
    const TICK: usize = 960;
    /// The sample numbers of [`module`].
    const HIGH: u16 = 1;
    const LOW: u16 = 2;
    const ONE_SHOT: u8 = 3;
    const SQUARE: u8 = 4;
    const REST: u16 = 5;

    /// A pitch table of four octaves from period 1712, entry 0 being
    /// pattern note 1.
    fn periods() -> Vec<u16> {
        (0..48).map(|entry| (1712.0 / 2f64.powf(entry as f64 / 12.0)).round() as u16).collect()
    }

    /// One channel playing by ProTracker's rules, with one synthetic
    /// instrument whose notes start on sample `first`. The samples: a
    /// 400-frame loop held high, the same held low, 64 frames held high
    /// that do not loop, a square wave of 32 frames, and silence.
    fn module(tracks: Vec<Vec<Step>>, first: u8, cells: Vec<Cell>) -> Module {
        let mut module = Module::new(Format::Mod);
        module.channels = 1;
        module.channel_settings = vec![Default::default()];
        let sample = |data: Vec<i16>, looped: bool| Sample {
            loop_: if looped { Loop { kind: LoopKind::Forward, start: 0, end: data.len() as u32 } } else { Loop::default() },
            data,
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            ..Sample::default()
        };
        module.samples = vec![
            sample(vec![16000; 400], true),
            sample(vec![-16000; 400], true),
            sample(vec![16000; 64], false),
            sample([vec![16000; 16], vec![-16000; 16]].concat(), true),
            sample(vec![0; 2], true),
        ];
        module.instruments.push(Instrument {
            keymap: (1..=120).map(|note| (note, first)).collect(),
            synth: Some(Synth { tracks, periods: periods(), period_range: (113, 3424), rest: REST }),
            ..Instrument::default()
        });
        module.use_instruments = true;
        let mut cells = cells;
        cells.resize(64, Cell::default());
        module.patterns.push(Pattern { rows: 64, cells });
        module.orders = vec![0];
        module
    }

    /// Pattern note 25 is entry 24 of the table: period 428, at which a
    /// sample moves 0.1726 frames for each one put out.
    fn note() -> Cell {
        Cell { note: 25, instrument: 1, ..Cell::default() }
    }

    fn render(module: Module, frames: usize) -> Vec<f32> {
        let mut player = Player::new(Song::new(module), 48_000);
        player.set_amiga(Amiga::Off);
        player.set_ramping(false);
        player.set_interpolation(Interpolation::Nearest);
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        assert_eq!(player.render(&mut left, &mut right, None), frames);
        left
    }

    /// Upward zero crossings in the `ticks` ticks from tick `from`.
    fn cycles(samples: &[f32], from: usize, ticks: usize) -> usize {
        samples[from * TICK..(from + ticks) * TICK].windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count()
    }

    /// The output in the middle of each of the first `ticks` ticks, as a
    /// level: 64 is that of a script that has set none.
    fn levels(samples: &[f32], ticks: usize) -> Vec<i32> {
        let full = samples[TICK / 2];
        (0..ticks).map(|tick| (samples[tick * TICK + TICK / 2] / full * 64.0).round() as i32).collect()
    }

    #[test]
    fn a_script_changes_waveform_at_once() {
        let track = vec![Step::Transpose(0), Step::Transpose(0), Step::Wave { sample: LOW, when: Change::Now }, Step::End];
        let left = render(module(vec![track], HIGH as u8, vec![note()]), 5 * TICK);
        // Two ticks on the wave the note began with, then the other.
        assert!(left[..2 * TICK].iter().all(|value| *value > 0.01));
        assert!(left[2 * TICK..].iter().all(|value| *value < -0.01));
    }

    #[test]
    fn a_queued_waveform_waits_for_the_wave_to_come_round() {
        let track = vec![Step::Wave { sample: LOW, when: Change::AtWaveEnd }, Step::End];
        let left = render(module(vec![track], HIGH as u8, vec![note()]), 5 * TICK);
        // The 400 frames of the loop take 2317 frames to play, well into
        // the third tick; the new wave takes over on that very frame.
        let change = left.iter().position(|value| *value < 0.0).unwrap();
        let expected = (400.0 * 428.0 * 48_000.0 / 3_546_895.0f64).ceil() as usize;
        assert_eq!(change, expected);
        assert!(left[change..].iter().all(|value| *value < -0.01));
        // Queuing the wave already sounding changes nothing.
        let track = vec![Step::Wave { sample: HIGH, when: Change::AtWaveEnd }, Step::End];
        let left = render(module(vec![track], HIGH as u8, vec![note()]), 5 * TICK);
        assert!(left.iter().all(|value| *value > 0.01));
    }

    #[test]
    fn a_script_transposes_and_fixes_notes_by_the_pitch_table() {
        let play = |step: Step| {
            let left = render(module(vec![vec![step, Step::End]], SQUARE, vec![note()]), 10 * TICK);
            cycles(&left, 0, 10) as f64
        };
        // Period 428 over 32 frames: 259 Hz, 52 cycles in ten ticks.
        let plain = play(Step::Transpose(0));
        assert!((51.0..=53.0).contains(&plain), "{plain}");
        let octave = play(Step::Transpose(12)) / plain;
        assert!((octave - 2.0).abs() < 0.05, "{octave}");
        // Entry 12, whatever the note: an octave below it.
        let fixed = play(Step::Note(12)) / plain;
        assert!((fixed - 0.5).abs() < 0.03, "{fixed}");
        // Offsets wrap round the table.
        let wrapped = play(Step::Transpose(-36)) / plain;
        assert!((wrapped - 2.0).abs() < 0.05, "{wrapped}");
    }

    #[test]
    fn a_script_bends_pitch() {
        // Up by four periods on every other tick, twenty times: 428 to 348.
        let track = vec![Step::Bend { step: 4, ticks: 20 }, Step::Transpose(0), Step::End];
        let left = render(module(vec![track], SQUARE, vec![note()]), 80 * TICK);
        let (start, middle, end, later) = (cycles(&left, 0, 10), cycles(&left, 20, 10), cycles(&left, 45, 10), cycles(&left, 65, 10));
        assert!(start < middle && middle < end, "{start} {middle} {end}");
        // What was bent stays bent.
        assert_eq!(end, later);
        let ratio = end as f64 / 52.0;
        assert!((ratio - 428.0 / 348.0).abs() < 0.04, "{ratio}");
    }

    #[test]
    fn vibrato_swings_about_the_note_after_its_delay() {
        let mut voice = SynthVoice { vibrato_speed: 1, vibrato_depth: 2, vibrato_delay: 2, vibrato_set: true, vibrato_value: 2, ..SynthVoice::default() };
        let swing: Vec<i32> = (0..14)
            .map(|_| {
                voice.sway();
                voice.vibrato_value - voice.vibrato_depth as i32
            })
            .collect();
        assert_eq!(swing, [0, 0, -1, -2, -2, -1, 0, 1, 2, 2, 1, 0, -1, -2]);

        // In a note: the pitch stays put through the delay, then moves.
        let track = vec![Step::Vibrato { speed: 4, depth: 8, delay: 10 }, Step::Transpose(0), Step::End];
        let left = render(module(vec![track], SQUARE, vec![note()]), 40 * TICK);
        let steady: Vec<usize> = (0..10).map(|tick| cycles(&left, tick, 1)).collect();
        let moving: Vec<usize> = (10..40).map(|tick| cycles(&left, tick, 1)).collect();
        assert!(steady.iter().all(|count| count.abs_diff(5) <= 1), "{steady:?}");
        // Entry 24 is two octaves below the table's fifth: the swing of
        // 8 periods is four times as wide, a tenth of the period or so.
        let periods: Vec<f64> = (10..40)
            .map(|tick| {
                let rising: Vec<usize> = (tick * TICK..(tick + 1) * TICK - 1)
                    .filter(|at| left[*at] < 0.0 && left[*at + 1] >= 0.0)
                    .collect();
                (rising[rising.len() - 1] - rising[0]) as f64 / (rising.len() - 1) as f64
            })
            .collect();
        let (shortest, longest) = periods.iter().fold((f64::MAX, 0.0f64), |(low, high), value| (low.min(*value), high.max(*value)));
        let plain = 32.0 * 428.0 * 48_000.0 / 3_546_895.0;
        assert!((shortest / plain - (428.0 - 32.0) / 428.0).abs() < 0.02, "{shortest} {plain} {moving:?}");
        assert!((longest / plain - (428.0 + 32.0) / 428.0).abs() < 0.02, "{longest} {plain}");
    }

    #[test]
    fn a_level_script_sustains_and_loops() {
        let hold = vec![Step::Transpose(0), Step::End];
        let level = vec![Step::Pace(1), Step::Volume(64), Step::Wait(2), Step::Volume(16), Step::Jump(1)];
        let left = render(module(vec![hold.clone(), level], HIGH as u8, vec![note()]), 12 * TICK);
        // (A wait takes its own turn, then sits out as many as it says.)
        assert_eq!(levels(&left, 12), [64, 64, 64, 64, 16, 64, 64, 64, 64, 16, 64, 64]);

        // At two ticks a step, each level lasts two; a restart from the
        // other track starts the script over at once.
        let pitch = vec![
            Step::Transpose(0),
            Step::Wait(5),
            Step::Restart { track: 1, step: 0 },
            Step::Transpose(0),
            Step::End,
        ];
        let level = vec![Step::Pace(2), Step::Volume(48), Step::Volume(32), Step::Volume(8), Step::End];
        let left = render(module(vec![pitch, level], HIGH as u8, vec![note()]), 14 * TICK);
        let heard: Vec<i32> = levels(&left, 14).iter().map(|level| level * 48 / 64).collect();
        assert_eq!(heard, [48, 48, 32, 32, 8, 8, 8, 48, 48, 32, 32, 8, 8, 8]);
    }

    #[test]
    fn a_level_slide_moves_on_every_other_tick_and_holds_the_script_up() {
        let hold = vec![Step::Transpose(0), Step::End];
        let level = vec![Step::Pace(1), Step::Volume(64), Step::VolumeSlide { step: -8, ticks: 4 }, Step::Volume(4), Step::End];
        let left = render(module(vec![hold.clone(), level], HIGH as u8, vec![note()]), 12 * TICK);
        assert_eq!(levels(&left, 12), [64, 56, 56, 48, 48, 40, 40, 32, 4, 4, 4, 4]);
        // A slide that runs off the scale ends there, and the script
        // goes on.
        let level = vec![Step::Pace(1), Step::Volume(10), Step::VolumeSlide { step: -8, ticks: 9 }, Step::Volume(4), Step::End];
        let left = render(module(vec![hold, level], HIGH as u8, vec![note()]), 8 * TICK);
        let heard: Vec<i32> = levels(&left, 8).iter().map(|level| level * 10 / 64).collect();
        assert_eq!(heard, [10, 2, 2, 0, 4, 4, 4, 4]);
    }

    #[test]
    fn a_voice_rests_when_its_wave_runs_out_and_can_start_another() {
        let track = vec![Step::Transpose(0), Step::Wait(4), Step::Wave { sample: LOW, when: Change::Now }, Step::End];
        let cells = vec![note()];
        let left = render(module(vec![track.clone()], ONE_SHOT, cells.clone()), 10 * TICK);
        // 64 frames take 371 to play; then silence until the sixth tick's
        // new wave.
        assert!(left[..370].iter().all(|value| *value > 0.01));
        assert!(left[372..6 * TICK].iter().all(|value| *value == 0.0));
        assert!(left[6 * TICK..].iter().all(|value| *value < -0.01));

        // With nowhere to rest, the voice ends with its wave.
        let mut module = module(vec![track], ONE_SHOT, cells);
        module.instruments[0].synth.as_mut().unwrap().rest = 0;
        let left = render(module, 10 * TICK);
        assert!(left[372..].iter().all(|value| *value == 0.0));
    }

    #[test]
    fn scripts_that_never_end_a_turn_do_not_hang() {
        let spin = vec![Step::Jump(0)];
        let busy = vec![Step::Wave { sample: LOW, when: Change::Now }, Step::Wave { sample: HIGH, when: Change::Now }, Step::Jump(0)];
        let restarts = vec![Step::Restart { track: 2, step: 0 }, Step::Restart { track: 0, step: 0 }, Step::Pace(0)];
        let far = vec![Step::Jump(u16::MAX)];
        let unending: Vec<Step> = std::iter::repeat_n(Step::Pace(1), 5000).chain([Step::Jump(1)]).collect();
        let left = render(module(vec![spin, busy, restarts, far, unending, vec![Step::Volume(1)]], HIGH as u8, vec![note()]), 50 * TICK);
        // The fifth and later tracks are not run.
        assert!(left.iter().any(|value| value.abs() > 0.01));
    }

    #[test]
    fn a_portamento_runs_on_until_the_next_note() {
        // Period down by 2 on every other tick: over three rows of six
        // ticks, 428 falls to 410.
        let hold = vec![Step::Transpose(0), Step::End];
        let mut cells = vec![Cell::default(); 12];
        cells[0] = Cell { effect: EFFECT_SYNTH_PORTA, param: 2, ..note() };
        cells[3] = note();
        let left = render(module(vec![hold], SQUARE, cells), 36 * TICK);
        let (first, third, after) = (cycles(&left, 0, 6), cycles(&left, 12, 6), cycles(&left, 18, 6));
        assert!(third > first, "{first} {third}");
        // The next note plays at its own pitch, and stays there.
        assert_eq!(after, cycles(&left, 30, 6));
        assert!(after.abs_diff(31) <= 1, "{after}");
    }

    #[test]
    fn a_retuned_note_changes_pitch_without_starting_again() {
        let hold = vec![Step::Transpose(0), Step::End];
        let level = vec![Step::Pace(1), Step::Volume(64), Step::Volume(32), Step::End];
        let mut cells = vec![Cell::default(); 4];
        cells[0] = note();
        cells[2] = Cell { note: 37, effect: EFFECT_RETUNE, ..Cell::default() };
        let left = render(module(vec![hold, level], SQUARE, cells), 24 * TICK);
        // An octave up from the third row...
        let ratio = cycles(&left, 12, 12) as f64 / cycles(&left, 0, 12) as f64;
        assert!((ratio - 2.0).abs() < 0.05, "{ratio}");
        // ...with the level script where it was, not started over.
        let peak = |tick: usize| left[tick * TICK..(tick + 1) * TICK].iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!((peak(13) / peak(0) - 0.5).abs() < 0.01);
    }

    #[test]
    fn voices_without_a_script_are_left_alone() {
        let voice = SynthVoice::default();
        assert_eq!(voice.retune(1712.0), 1712.0);
        assert_eq!(voice.retune(-3.5), -3.5);
        assert_eq!(voice.gain(), 1.0);
    }
}
