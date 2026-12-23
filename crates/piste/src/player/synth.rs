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

use crate::module::VolCmd;
use super::Player;
use super::effects::Fx;
use super::voice::Voice;
use crate::mixer::FRAC_BITS;
use crate::module::EFFECT_SYNTH_JUMP;
use crate::song::Song;
use crate::synth::{Change, Replay, Step, Synth};
use crate::wave::{GUARD_BEFORE, Wave};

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
    /// What it has moved the pitch by since the last note.
    slid: i32,
}

/// Where one track of a script has got to.
#[derive(Clone, Copy, Debug)]
struct Track {
    /// The step to run next.
    next: u32,
    /// Turns still to sit out.
    wait: u16,
    /// Ticks still to sit out, whatever the pace ([`Step::Sustain`]).
    sustain: u8,
    /// A turn every so many ticks, and ticks until the next.
    pace: u8,
    countdown: u8,
    /// A level slide in progress: its step, how many are left, and
    /// whether this tick is one of those it moves on.
    slide: i8,
    slides_left: u8,
    sliding: bool,

    // What moves on by itself on each turn (OctaMED).
    /// Added to the level, in 256ths.
    level_step: i16,
    /// Taken from the period, in quarter units.
    pitch_step: i16,
    /// The one-based sample the level is read from, 0 for none; whether
    /// it starts over after its 128th value, and the next to read.
    envelope: u16,
    envelope_loops: bool,
    envelope_at: u8,
}

impl Default for Track {
    fn default() -> Self {
        Track {
            next: 0,
            wait: 0,
            sustain: 0,
            pace: 1,
            countdown: 0,
            slide: 0,
            slides_left: 0,
            sliding: false,
            level_step: 0,
            pitch_step: 0,
            envelope: 0,
            envelope_loops: false,
            envelope_at: 0,
        }
    }
}

impl Track {
    /// One tick of a level slide. The count wraps as the original's does:
    /// a slide of no steps that falls on a moving tick runs 255.
    fn slide_on(&mut self, volume: &mut u16, replay: Replay) {
        self.sliding = !self.sliding;
        if self.sliding {
            self.slides_left = self.slides_left.wrapping_sub(1);
            let target = *volume as i32 + self.slide as i32 * 256;
            // Sliding off the scale ends the slide.
            let ended = !(0..128 * 256).contains(&target);
            if ended {
                self.slides_left = 0;
            }
            *volume = match replay {
                // Future Composer keeps a level past 64, which the sound
                // chip plays as full; one past 127 or below 0 is 0.
                Replay::FutureComposer if ended => 0,
                Replay::FutureComposer => target as u16,
                Replay::Plain => target.clamp(0, FULL as i32) as u16,
            };
        }
    }
}

/// The level of a voice whose script sets none, in the 256ths it is kept in.
const FULL: u16 = 64 * 256;

/// Frame `at` of a sample, as the 8-bit original has it; 0 where there is
/// none (or none kept: frames after a loop are not).
fn sample_byte(song: &Song, sample: u16, at: usize) -> i32 {
    let Some(prepared) = (sample as usize).checked_sub(1).and_then(|index| song.waves.get(index)) else { return 0 };
    if at >= prepared.frames as usize || at >= prepared.main.end as usize {
        return 0;
    }
    prepared.main.data.get(GUARD_BEFORE + at).map_or(0, |value| (*value >> 8) as i32)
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
    replay: Replay,
    tracks: [Track; MAX_TRACKS],
    /// In 256ths of the 0..=64 scale.
    volume: u16,
    pitch: Pitch,

    vibrato_speed: u8,
    vibrato_depth: u8,
    /// Ticks until the vibrato starts; counted once the first vibrato
    /// step has set it.
    vibrato_delay: u8,
    vibrato_set: bool,
    /// The swing, from 0 to twice the depth; the note is at the middle.
    vibrato_value: i32,
    /// This tick's pitch has the vibrato in it.
    swinging: bool,
    vibrato_rising: bool,

    bend_step: i8,
    bends_left: u8,
    bending: bool,
    /// What the bends so far have added to the period, in quarter units.
    bend: i32,

    /// An arpeggio running (OctaMED): the track and step of its first
    /// note, how many notes, and the one to play next.
    arpeggio: Option<(u8, u16, u8)>,
    arpeggio_at: u8,
    /// The arpeggio's note of this tick, in semitones up.
    semitones: u8,
    /// OctaMED's vibrato: speed, depth, waveform (0 for a sine) and
    /// position (in 512ths of a cycle), and where it has the period
    /// this tick, in quarter units.
    wobble_speed: u8,
    wobble_depth: u8,
    wobble_wave: u16,
    wobble_at: u16,
    wobble: i32,

    /// One-based number of the sample to change to when the present wave
    /// ends; 0 for none.
    queued: u16,
    /// The instrument's silent sample (see [`Synth::rest`]), and whether
    /// the voice is on it.
    rest: u16,
    resting: bool,
    /// Future Composer: a note has switched the channel's DMA off, and no
    /// script has started a wave since. Silent till one does.
    stopped: bool,

    // What the scripts came to on this tick.
    /// Added to the period, in quarter units: in all, and of that what
    /// takes the note to the pitch table's.
    shift: i32,
    note_shift: i32,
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
            replay: Replay::Plain,
            tracks: [Track::default(); MAX_TRACKS],
            volume: FULL,
            pitch: Pitch::Offset(0),
            vibrato_speed: 0,
            vibrato_depth: 0,
            vibrato_delay: 0,
            vibrato_set: false,
            vibrato_value: 0,
            swinging: false,
            vibrato_rising: false,
            bend_step: 0,
            bends_left: 0,
            bending: false,
            bend: 0,
            arpeggio: None,
            arpeggio_at: 0,
            semitones: 0,
            wobble_speed: 0,
            wobble_depth: 0,
            wobble_wave: 0,
            wobble_at: 0,
            wobble: 0,
            queued: 0,
            rest: 0,
            resting: false,
            stopped: false,
            shift: 0,
            note_shift: 0,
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
        // An arpeggio's interval is a ratio, taken of the note's period
        // before anything else is added.
        let mut period = if self.semitones != 0 {
            let note = period + self.note_shift as f64;
            note * (-(self.semitones as f64) / 12.0).exp2() + (self.shift - self.note_shift) as f64
        } else {
            period + self.shift as f64
        };
        if self.limited && self.longest > 0 {
            // Future Composer compares a word of periods unsigned: one slid
            // below nothing counts as too long.
            if period < 0.0 && self.replay == Replay::FutureComposer {
                return self.longest as f64;
            }
            period = period.min(self.longest as f64);
        }
        period.max(self.shortest as f64)
    }

    /// The scripts' share of the voice's level: 1.0 without a script,
    /// nothing while the voice rests.
    pub(super) fn gain(&self) -> f32 {
        match (self.on, self.resting) {
            (false, _) => 1.0,
            (true, false) => self.volume.min(FULL) as f32 / FULL as f32,
            (true, true) => 0.0,
        }
    }

    /// A tick of the vibrato and the pitch bend, which run on by
    /// themselves between the steps that set them.
    ///
    /// `other_tick` is whether this is one of the song's every other ticks,
    /// by which Future Composer bends.
    fn sway(&mut self, other_tick: bool) {
        // (The delay's last tick still plays the note as it is.)
        self.swinging = self.vibrato_delay == 0;
        if self.vibrato_set && self.vibrato_delay > 0 {
            self.vibrato_delay -= 1;
        } else if self.vibrato_set {
            // The swing turns on reaching the top, but stays a second tick
            // at the bottom. (A depth of 0 brings it back to the middle.)
            // The routine does it all in bytes: depths past 127 wrap.
            let top = self.vibrato_depth.wrapping_mul(2) as i32;
            if self.vibrato_rising {
                self.vibrato_value = (self.vibrato_value + self.vibrato_speed as i32) & 0xFF;
                if self.vibrato_value >= top {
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
            self.bending = match self.replay {
                Replay::FutureComposer => other_tick,
                Replay::Plain => !self.bending,
            };
            if self.bending {
                self.bends_left -= 1;
                self.bend = (self.bend - self.bend_step as i32 * 4).clamp(-(1 << 20), 1 << 20);
            }
        }
    }

    /// A tick of OctaMED's arpeggio and vibrato, which run on every tick
    /// whatever the scripts' pace.
    fn wobble_on(&mut self, song: &Song, synth: &Synth) {
        if let Some((track, first, notes)) = self.arpeggio {
            let step = synth.tracks.get(track as usize).and_then(|steps| steps.get(first as usize + self.arpeggio_at as usize));
            self.semitones = match step {
                Some(Step::ArpeggioNote(note)) => *note,
                _ => 0,
            };
            self.arpeggio_at = (self.arpeggio_at + 1) % notes.max(1);
        }
        if self.wobble_depth != 0 {
            let at = self.wobble_at / 16;
            let value = match self.wobble_wave {
                // A sine of 64 steps, read at every other one.
                0 => crate::tables::sine(((at * 2) % 64 * 4) as u8),
                wave => sample_byte(song, wave, at as usize),
            };
            self.wobble = value * self.wobble_depth as i32 / 64;
            self.wobble_at = (self.wobble_at + self.wobble_speed as u16) % 512;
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

/// Whether a sample is nothing but its loop, as a synthetic waveform is.
fn whole_loop(song: &Song, sample: usize) -> bool {
    song.waves.get(sample).is_some_and(|wave| wave.main.loops() && wave.main.loop_start == 0)
}

/// A script's change of waveform.
fn change_wave(song: &Song, voice: &mut Voice, sample: u16, when: Change) {
    let Some(mut target) = (sample as usize).checked_sub(1) else { return };
    match when {
        Change::Now => voice.synth.stopped = false,
        // Naming another wave does not switch the channel on.
        Change::AtWaveEnd if voice.synth.stopped => return,
        Change::AtWaveEnd => {}
    }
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
    // Future Composer stops the channel's DMA to start a wave, which starts
    // a recording again. (The one-cycle waves go round too fast to tell, and
    // keep their place.)
    let again = voice.synth.replay == Replay::FutureComposer
        && !(whole_loop(song, voice.sample) && whole_loop(song, target));
    if voice.sample == target && !again {
        return;
    }
    voice.sample = target;
    let end = playing(song, voice).map_or(0, |wave| if wave.loops() { wave.loop_end } else { wave.end });
    if resting || again || (voice.cursor.position >> FRAC_BITS) >= end as u64 {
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

/// OctaMED's synth jump: the second track carries on at the first mark
/// numbered `to` or more, leaving off any wait. A track that has yet to
/// start takes its pace first, and its first turn at once.
fn synth_jump(synth: &Synth, state: &mut SynthVoice, to: u8) {
    let Some(steps) = synth.tracks.get(1) else { return };
    let Some(target) = steps.iter().position(|step| matches!(step, Step::Mark(mark) if *mark >= to as u16)) else { return };
    let track = &mut state.tracks[1];
    if let (0, Some(Step::Pace(ticks))) = (track.next, steps.first()) {
        (track.pace, track.countdown) = (*ticks, 0);
    }
    (track.next, track.wait) = (target as u32, 0);
}

/// OctaMED's decay of a synthetic note: the level's track carries on at the
/// first mark numbered `to` or more, or not at all, leaving off any wait.
pub(super) fn synth_decay(song: &Song, voice: &mut Voice, to: u8) {
    let instrument = song.module.instruments.get(voice.instrument.wrapping_sub(1));
    let Some(steps) = instrument.and_then(|instrument| instrument.synth.as_ref()?.tracks.first()) else { return };
    let target = steps.iter().position(|step| matches!(step, Step::Mark(mark) if *mark >= to as u16));
    let track = &mut voice.synth.tracks[0];
    (track.next, track.wait) = (target.map_or(u32::MAX, |target| target as u32), 0);
}

/// One track's turn on this tick.
fn turn(song: &Song, synth: &Synth, voice: &mut Voice, index: usize) {
    let mut track = voice.synth.tracks[index];
    let replay = voice.synth.replay;
    'turn: {
        if track.sustain != 0 {
            track.sustain -= 1;
            break 'turn;
        }
        // A level slide holds its track up until it is done.
        if track.slides_left != 0 {
            track.slide_on(&mut voice.synth.volume, replay);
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
        // What moves on by itself does so on every turn, waits included.
        let state = &mut voice.synth;
        if track.level_step != 0 {
            state.volume = (state.volume as i32 + track.level_step as i32).clamp(0, FULL as i32) as u16;
        }
        if track.pitch_step != 0 {
            state.bend = (state.bend - track.pitch_step as i32).clamp(i16::MIN as i32, i16::MAX as i32);
        }
        if track.envelope != 0 {
            let value = sample_byte(song, track.envelope, track.envelope_at as usize);
            state.volume = ((value + 128) * 64).clamp(0, FULL as i32) as u16;
            if track.envelope_at < 127 {
                track.envelope_at += 1;
            } else if track.envelope_loops {
                track.envelope_at = 0;
            }
        }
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
                Step::Sustain(ticks) => {
                    track.sustain = ticks;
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
                    voice.synth.volume = level.min(64) as u16 * 256;
                    break;
                }
                Step::VolumeSlide { step, ticks } => {
                    track.slide = step;
                    track.slides_left = ticks;
                    track.slide_on(&mut voice.synth.volume, replay);
                    break;
                }
                Step::Mark(_) | Step::ArpeggioNote(_) => {}
                Step::Repace(ticks) => track.pace = ticks,
                Step::VolumeStep(step) => track.level_step = (step as i32 * 256) as i16,
                Step::PitchStep(step) => track.pitch_step = step.saturating_mul(4),
                Step::ResetPitch => {
                    voice.synth.bend = 0;
                    voice.synth.semitones = 0;
                    break;
                }
                Step::VolumeEnvelope { sample, looped } => {
                    (track.envelope, track.envelope_loops, track.envelope_at) = (sample, looped, 0);
                }
                Step::Arpeggio(notes) => {
                    if notes != 0 {
                        let first = track.next;
                        track.next = first.saturating_add(notes as u32);
                        let first = u16::try_from(first).unwrap_or(u16::MAX);
                        (voice.synth.arpeggio, voice.synth.arpeggio_at) = (Some((index as u8, first, notes)), 0);
                        break;
                    }
                }
                Step::VibratoSpeed(speed) => voice.synth.wobble_speed = speed,
                Step::VibratoDepth(depth) => voice.synth.wobble_depth = depth,
                Step::VibratoWave(sample) => voice.synth.wobble_wave = sample,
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
        // Future Composer counts off every other tick from the song's start.
        // Its first row comes a row less one tick after that.
        let module = &self.song.module;
        self.other_tick = (self.script_ticks + module.initial_speed as u64) & 1 == 1;
        self.script_ticks += 1;
        // Version 1.4 slides on those ticks; the older ones on every tick.
        let porta_on = match module.type_name.as_str() {
            "smod" => Some(true),
            "fc" => Some(self.other_tick),
            _ => None,
        };
        for state in &mut self.channels {
            if row_start {
                let has_note = (1..=120).contains(&state.cell.note);
                // (Future Composer's change of transpose under a held note
                // is written as a note, but is none: what has been slid
                // stays.)
                let retune = has_note
                    && (matches!(state.fx, Fx::Retune(_)) || porta_on.is_some() && state.cell.vol_cmd == VolCmd::TonePorta);
                // A note ends the slide, unless it brings its own.
                if has_note && !retune {
                    state.auto_slide = AutoSlide::default();
                }
                if retune {
                    state.target_period += state.auto_slide.slid;
                    state.period = state.target_period;
                }
                if let Fx::SynthPorta(amount) = state.fx {
                    state.auto_slide.amount = amount as i8;
                }
            }
            let slide = &mut state.auto_slide;
            if slide.amount != 0 {
                slide.moving = porta_on.unwrap_or(!slide.moving);
                if slide.moving {
                    // Future Composer keeps what it has slid apart from the
                    // note, and limits only the sum: the channel's share
                    // may go anywhere a word of periods can.
                    let range = if porta_on.is_some() { (i16::MIN as i32 * 4, i16::MAX as i32 * 4) } else { SLIDE_RANGE };
                    let before = state.period;
                    state.period = (before - slide.amount as i32 * 4).clamp(range.0, range.1);
                    slide.slid += state.period - before;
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
        voice.synth.replay = synth.replay;
        let channel = self.channels.get(voice.channel).filter(|_| voice.foreground);
        // A synth jump on the row's first tick.
        if let Some(channel) = channel.filter(|channel| channel.cell.effect == EFFECT_SYNTH_JUMP && self.tick == 0 && self.pass == 0) {
            synth_jump(synth, &mut voice.synth, channel.cell.param);
        }
        for index in 0..synth.tracks.len().min(MAX_TRACKS) {
            turn(song, synth, voice, index);
        }
        voice.synth.sway(self.other_tick);
        voice.synth.wobble_on(song, synth);
        voice.synth.resting = synth.rest != 0 && voice.sample + 1 == synth.rest as usize;

        // The note the scripts' pitches are relative to: the channel's
        // latest, which a glide may have changed since the voice began.
        let played = channel.map_or(voice.pattern_note, |channel| channel.pattern_note);
        let state = &mut voice.synth;
        state.shortest = synth.period_range.0 as i32 * 4;
        state.longest = synth.period_range.1 as i32 * 4;
        state.limited = state.bend != 0 || synth.replay == Replay::FutureComposer;
        state.shift = state.bend;
        state.note_shift = 0;
        if state.wobble_depth != 0 {
            state.shift += state.wobble;
        }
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
            state.note_shift = table[entry as usize] as i32 * 4 - own;
            state.shift += state.note_shift;
        }
        let mut swing = state.vibrato_value - (state.vibrato_depth & 0x7F) as i32;
        if swing != 0 && state.swinging {
            // Twice as wide for each octave below the table's fifth.
            let mut reach = entry * 2 + 160;
            while reach < 256 {
                swing *= 2;
                reach += 24;
            }
            state.shift += swing * 4;
        }
    }

    /// What a note on a channel takes over from the one before it there,
    /// `before` (its voice, if any). `voice` is the new note's, not yet run.
    pub(super) fn carry_synth(&self, song: &Song, voice: &mut Voice, before: SynthVoice) {
        let module = &song.module;
        let synth = voice.instrument.checked_sub(1).and_then(|index| module.instruments.get(index)?.synth.as_ref());
        let Some(synth) = synth.filter(|synth| synth.replay == Replay::FutureComposer) else { return };
        let old = before;
        let state = &mut voice.synth;
        state.volume = if old.on { old.volume } else { 0 };
        state.pitch = old.pitch;
        (state.bend_step, state.bends_left) = (old.bend_step, old.bends_left);
        let pace = match synth.tracks.get(1).and_then(|steps| steps.first()) {
            Some(Step::Pace(ticks)) => *ticks,
            _ => return,
        };
        let level = old.tracks[1];
        state.tracks[1] = Track {
            next: 1,
            pace,
            countdown: pace.saturating_sub(1),
            slide: level.slide,
            slides_left: level.slides_left,
            sliding: level.sliding,
            ..Track::default()
        };
        // Every note switches the channel's DMA off, and only a script that
        // starts a wave switches it on again: a note on a sound that starts
        // none is a rest.
        state.stopped = true;
        if let Some(rest) = (synth.rest as usize).checked_sub(1) {
            voice.sample = rest;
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
        let paula = self.amiga != crate::paula::Amiga::Off && song.module.amiga;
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
            let (left, reached) = if paula && !wave.is_stereo() {
                let Some(ahead) = voice.paula.frames_to(&voice.cursor, end, frames as u64) else { continue };
                ahead
            } else {
                let left = (end - position - 1) / increment + 1;
                (left, position.wrapping_add(left.wrapping_mul(increment)))
            };
            if left <= frames as u64 {
                frames = left as usize;
                voice.synth.due = left as u32;
                voice.synth.fraction = reached as u32;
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
            synth: Some(Synth { tracks, periods: periods(), period_range: (113, 3424), rest: REST, ..Synth::default() }),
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
                voice.sway(false);
                voice.vibrato_value - voice.vibrato_depth as i32
            })
            .collect();
        assert_eq!(swing, [0, 0, -1, -2, -2, -1, 0, 1, 2, 1, 0, -1, -2, -2]);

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
    fn future_composer_slides_a_level_past_full_and_drops_it_to_nothing_off_the_scale() {
        let slide = |from: u16, step: i8| {
            let mut track = Track { slide: step, slides_left: 1, ..Track::default() };
            let mut volume = from * 256;
            track.slide_on(&mut volume, Replay::FutureComposer);
            (volume / 256, track.slides_left)
        };
        assert_eq!(slide(60, 8), (68, 0));
        assert_eq!(slide(124, 8), (0, 0));
        assert_eq!(slide(4, -8), (0, 0));
    }

    #[test]
    fn future_composer_bends_on_the_songs_every_other_tick() {
        let mut voice = SynthVoice { replay: Replay::FutureComposer, bend_step: 1, bends_left: 3, ..SynthVoice::default() };
        let bends: Vec<i32> = [false, false, true, false, true, true]
            .into_iter()
            .map(|other_tick| {
                voice.sway(other_tick);
                -voice.bend / 4
            })
            .collect();
        assert_eq!(bends, [0, 0, 1, 1, 2, 3]);
    }

    #[test]
    fn a_sustain_counts_ticks_whatever_the_pace() {
        let hold = vec![Step::Transpose(0), Step::End];
        let level = vec![Step::Pace(3), Step::Volume(48), Step::Sustain(2), Step::Volume(32), Step::End];
        let left = render(module(vec![hold, level], HIGH as u8, vec![note()]), 9 * TICK);
        let heard: Vec<i32> = levels(&left, 9).iter().map(|level| level * 48 / 64).collect();
        assert_eq!(heard[..4], [48, 48, 48, 48]);
        assert_eq!(heard[8], 32);
    }

    #[test]
    fn a_future_composer_note_takes_over_the_level_of_the_one_before() {
        let play = |replay: Replay| {
            let hold = vec![Step::Transpose(0), Step::End];
            // The level script waits a whole pace before it first moves.
            let level = vec![Step::Pace(4), Step::Volume(16), Step::End];
            let mut cells = vec![note()];
            cells.resize(2, Cell::default());
            cells[1] = note();
            let mut module = module(vec![hold, level], HIGH as u8, cells);
            module.instruments[0].synth.as_mut().unwrap().replay = replay;
            let mut player = Player::new(Song::new(module), 48_000);
            let mut heard = Vec::new();
            for _ in 0..8 {
                player.next_tick();
                heard.push(player.voices[0].synth.volume / 256);
            }
            heard
        };
        // (The second note comes on tick 6.)
        assert_eq!(play(Replay::Plain)[5..], [16, 16, 16]);
        assert_eq!(play(Replay::FutureComposer)[..3], [0, 0, 0]);
        assert_eq!(play(Replay::FutureComposer)[5..], [16, 16, 16]);
    }

    #[test]
    fn a_future_composer_note_is_silent_until_a_wave_is_started() {
        let play = |step: Option<Step>| {
            let tracks = |first: Option<Step>| {
                let pitch = first.into_iter().chain([Step::Transpose(0), Step::End]).collect();
                vec![pitch, vec![Step::Pace(1), Step::Volume(64), Step::End]]
            };
            let start = Step::Wave { sample: HIGH, when: Change::Now };
            let second = Cell { instrument: 2, ..note() };
            let mut module = module(tracks(Some(start)), HIGH as u8, vec![note(), second]);
            let mut other = module.instruments[0].clone();
            other.synth.as_mut().unwrap().tracks = tracks(step);
            module.instruments.push(other);
            for instrument in &mut module.instruments {
                instrument.synth.as_mut().unwrap().replay = Replay::FutureComposer;
            }
            let left = render(module, 12 * TICK);
            // (The level comes a tick after the note.)
            assert!(left[2 * TICK..6 * TICK].iter().all(|value| *value > 0.01));
            left[6 * TICK..].iter().any(|value| *value != 0.0)
        };
        // The note has switched the channel off. Only starting a wave
        // switches it on: not leaving it be, nor naming the next wave.
        assert!(!play(None));
        assert!(!play(Some(Step::Wave { sample: LOW, when: Change::AtWaveEnd })));
        assert!(play(Some(Step::Wave { sample: LOW, when: Change::Now })));
    }

    #[test]
    fn a_vibrato_deeper_than_127_wraps_as_a_byte() {
        // Depth 178 swings up to 2 * 178 - 256 = 100.
        let mut voice = SynthVoice { vibrato_speed: 60, vibrato_depth: 178, vibrato_set: true, vibrato_value: 178, ..SynthVoice::default() };
        let values: Vec<i32> = (0..6)
            .map(|_| {
                voice.sway(false);
                voice.vibrato_value
            })
            .collect();
        assert_eq!(values, [118, 58, 0, 60, 100, 40]);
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
    fn a_retune_keeps_what_a_portamento_has_slid() {
        let hold = vec![Step::Transpose(0), Step::End];
        let mut cells = vec![Cell::default(); 8];
        cells[0] = Cell { effect: EFFECT_SYNTH_PORTA, param: 2, ..note() };
        cells[2] = Cell { effect: EFFECT_SYNTH_PORTA, param: 0, ..Cell::default() };
        let mut plain = module(vec![hold], SQUARE, cells.clone());
        cells[4] = Cell { note: cells[0].note, effect: EFFECT_RETUNE, ..Cell::default() };
        let mut retuned = plain.clone();
        retuned.patterns[0].cells = cells;
        plain.type_name = "fc".into();
        retuned.type_name = "fc".into();
        // To the note it already has: nothing changes.
        assert!(render(plain, 48 * TICK) == render(retuned, 48 * TICK));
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

    /// The level of each of the first `ticks` ticks of a note on the
    /// high sample, in 256ths of the 0..=64 scale.
    fn fine_levels(module: Module, ticks: usize) -> Vec<i32> {
        let full = render(super::tests::module(vec![vec![Step::End]], HIGH as u8, vec![note()]), TICK)[TICK / 2];
        let left = render(module, ticks * TICK);
        (0..ticks).map(|tick| (left[tick * TICK + TICK / 2] / full * FULL as f32).round() as i32).collect()
    }

    /// The same in whole levels, for a script on the first track.
    fn med_levels(track: Vec<Step>, ticks: usize) -> Vec<i32> {
        fine_levels(module(vec![track], HIGH as u8, vec![note()]), ticks).iter().map(|level| level / 256).collect()
    }

    /// The average length of a cycle in each of `ticks` ticks from `from`.
    fn cycle_lengths(samples: &[f32], from: usize, ticks: usize) -> Vec<f64> {
        (from..from + ticks)
            .map(|tick| {
                let rising: Vec<usize> =
                    (tick * TICK..(tick + 1) * TICK - 1).filter(|at| samples[*at] < 0.0 && samples[*at + 1] >= 0.0).collect();
                (rising[rising.len() - 1] - rising[0]) as f64 / (rising.len() - 1) as f64
            })
            .collect()
    }

    #[test]
    fn a_new_pace_can_wait_for_the_next_turn() {
        // A pace from the turn after: the count under way is kept.
        let track = vec![Step::Pace(2), Step::Volume(40), Step::Repace(1), Step::Volume(20), Step::Volume(10), Step::End];
        assert_eq!(med_levels(track, 6), [40, 40, 20, 20, 10, 10]);
        // A pace from now on.
        let track = vec![Step::Pace(2), Step::Volume(40), Step::Pace(1), Step::Volume(20), Step::Volume(10), Step::End];
        assert_eq!(med_levels(track, 6), [40, 40, 20, 10, 10, 10]);
    }

    #[test]
    fn the_level_steps_on_every_turn() {
        // Waits and all, and after the track has ended, as far as the
        // scale goes.
        let track = vec![Step::Pace(1), Step::Volume(10), Step::VolumeStep(4), Step::Wait(2), Step::Volume(40), Step::End];
        assert_eq!(med_levels(track, 12), [10, 10, 14, 18, 40, 44, 48, 52, 56, 60, 64, 64]);
        // Every other tick, at a pace of two.
        let track = vec![Step::Pace(2), Step::Volume(0), Step::VolumeStep(8), Step::End];
        assert_eq!(med_levels(track, 8), [0, 0, 0, 0, 8, 8, 16, 16]);
        // A step of 192 is -64, as the original has it.
        assert_eq!(med_levels(vec![Step::VolumeStep(192), Step::End], 3), [64, 0, 0]);
        assert_eq!(med_levels(vec![Step::Volume(4), Step::VolumeStep(-3), Step::End], 4), [4, 4, 1, 0]);
    }

    #[test]
    fn the_pitch_steps_on_every_turn_until_reset() {
        let plain = render(module(vec![vec![Step::End]], SQUARE, vec![note()]), 30 * TICK);
        // Down by 8 periods a tick from the second, for nine ticks, then
        // back where it began on the tenth.
        let track = vec![Step::Pace(1), Step::PitchStep(8), Step::Wait(9), Step::PitchStep(0), Step::ResetPitch, Step::End];
        let left = render(module(vec![track], SQUARE, vec![note()]), 30 * TICK);
        let lengths = cycle_lengths(&left, 1, 9);
        let expected = |tick: usize| 32.0 * (428.0 - 8.0 * tick as f64) * 48_000.0 / 3_546_895.0;
        for (tick, length) in (1..).zip(&lengths) {
            assert!((length / expected(tick) - 1.0).abs() < 0.04, "{tick}: {length} {}", expected(tick));
        }
        assert_eq!(cycles(&left, 11, 19), cycles(&plain, 11, 19));
        // Upwards for a negative step.
        let left = render(module(vec![vec![Step::PitchStep(-8), Step::End]], SQUARE, vec![note()]), 30 * TICK);
        assert!(cycles(&left, 10, 10) < cycles(&plain, 10, 10));
    }

    /// The module with a sixth sample, 128 frames rising from -128 by
    /// 2 a frame, as an 8-bit sample would be loaded.
    fn with_ramp(mut module: Module) -> Module {
        let data: Vec<i16> = (0..128).map(|frame| (frame * 2 - 128) << 8).collect();
        module.samples.push(Sample { data, c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() });
        module
    }

    #[test]
    fn the_level_can_follow_a_waveform() {
        // Read from the second tick: (value + 128) / 4, a level of half the
        // frame number.
        let envelope = |looped| vec![Step::VolumeEnvelope { sample: 6, looped }, Step::End];
        let levels = fine_levels(with_ramp(module(vec![envelope(false)], HIGH as u8, vec![note()])), 132);
        assert_eq!(&levels[..5], [FULL as i32, 0, 128, 256, 384]);
        assert_eq!(levels[100], 99 * 128);
        // It stays at the last value...
        assert_eq!(&levels[127..], [126 * 128, 127 * 128, 127 * 128, 127 * 128, 127 * 128]);
        // ...or starts over.
        let levels = fine_levels(with_ramp(module(vec![envelope(true)], HIGH as u8, vec![note()])), 132);
        assert_eq!(&levels[127..], [126 * 128, 127 * 128, 0, 128, 256]);
        // A sample that is not there reads as the middle of the scale.
        let track = vec![Step::VolumeEnvelope { sample: 99, looped: false }, Step::End];
        assert_eq!(med_levels(track, 3), [64, 32, 32]);
    }

    #[test]
    fn an_arpeggio_runs_on_every_tick() {
        let track = vec![
            Step::Pace(1),
            Step::Arpeggio(3),
            Step::ArpeggioNote(0),
            Step::ArpeggioNote(12),
            Step::ArpeggioNote(7),
            Step::Volume(32),
            Step::End,
        ];
        let left = render(module(vec![track], SQUARE, vec![note()]), 12 * TICK);
        let plain = 32.0 * 428.0 * 48_000.0 / 3_546_895.0;
        let ratios: Vec<f64> = cycle_lengths(&left, 0, 9).iter().map(|length| length / plain).collect();
        let expected = [1.0, 0.5, 2f64.powf(-7.0 / 12.0)];
        for (tick, ratio) in ratios.iter().enumerate() {
            assert!((ratio - expected[tick % 3]).abs() < 0.03, "{tick}: {ratios:?}");
        }
        // The track carries on after the notes, a turn later.
        let peak = |tick: usize| left[tick * TICK..(tick + 1) * TICK].iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!((peak(1) / peak(0) - 0.5).abs() < 0.01);
        // A step of the arpeggio run as a step does nothing, nor one of
        // no notes, nor a mark.
        let track = vec![Step::ArpeggioNote(12), Step::Arpeggio(0), Step::Mark(3), Step::Volume(16), Step::End];
        assert_eq!(med_levels(track, 2), [16, 16]);
    }

    #[test]
    fn octamed_vibrato_follows_a_sine_or_a_waveform() {
        let song = Song::new(with_ramp(module(vec![], SQUARE, vec![])));
        let synth = Synth::default();
        let swing = |wave: u16, depth: u8, ticks: usize| {
            let mut voice = SynthVoice { wobble_speed: 16, wobble_depth: depth, wobble_wave: wave, ..SynthVoice::default() };
            (0..ticks)
                .map(|_| {
                    voice.wobble_on(&song, &synth);
                    voice.wobble
                })
                .collect::<Vec<i32>>()
        };
        // A 64-step sine at every other step, 16 positions to the step.
        assert_eq!(swing(0, 64, 10), [0, 25, 49, 71, 90, 106, 117, 125, 127, 125]);
        assert_eq!(swing(0, 64, 40)[16..20], [0, -25, -49, -71]);
        // Smaller, rounded towards zero.
        assert_eq!(swing(0, 32, 20)[16..20], [0, -12, -24, -35]);
        // The waveform's first 32 frames; one that is not there is flat.
        assert_eq!(swing(6, 64, 34)[..4], [-128, -126, -124, -122]);
        assert_eq!(swing(6, 64, 34)[31..], [-66, -128, -126]);
        assert_eq!(swing(99, 64, 4), [0, 0, 0, 0]);

        // In a note: depth 255 swings the period by up to 126 either way.
        let track = vec![Step::VibratoSpeed(64), Step::VibratoDepth(255), Step::End];
        let left = render(module(vec![track], SQUARE, vec![note()]), 24 * TICK);
        let lengths = cycle_lengths(&left, 0, 24);
        let plain = 32.0 * 428.0 * 48_000.0 / 3_546_895.0;
        let (shortest, longest) = lengths.iter().fold((f64::MAX, 0.0f64), |(low, high), value| (low.min(*value), high.max(*value)));
        assert!(shortest / plain < 0.8 && longest / plain > 1.2, "{lengths:?}");
    }

    #[test]
    fn a_synthetic_note_decays_by_its_script() {
        let levels = |hold: (u8, u8), track: Vec<Step>, cells: Vec<Cell>| {
            let mut module = module(vec![track], HIGH as u8, cells);
            module.type_name = "med".into();
            module.med_holds = vec![hold];
            fine_levels(module, 7).iter().map(|level| level / 256).collect::<Vec<_>>()
        };
        // Out of a loop...
        let track = vec![Step::Pace(1), Step::Mark(0), Step::Volume(64), Step::Wait(1), Step::Jump(1), Step::Mark(6), Step::Volume(16), Step::End];
        assert_eq!(levels((3, 6), track.clone(), vec![note()]), [64, 64, 64, 16, 16, 16, 16]);
        // ...as command 08 has it, if it is there...
        let short = Cell { effect: crate::module::EFFECT_HOLD, param: 0x62, ..note() };
        assert_eq!(levels((3, 6), track, vec![short]), [64, 64, 16, 16, 16, 16, 16]);
        // ...and out of a wait.
        let track = vec![Step::Pace(1), Step::Mark(0), Step::Volume(48), Step::Wait(90), Step::Mark(3), Step::Volume(16), Step::End];
        assert_eq!(levels((4, 3), track, vec![note()]), [48, 48, 48, 48, 16, 16, 16]);
    }

    #[test]
    fn a_synth_jump_moves_the_second_track() {
        let jump = |row: usize, param: u8| {
            let mut cells = vec![Cell::default(); row + 1];
            cells[0] = note();
            cells[row] = Cell { effect: EFFECT_SYNTH_JUMP, param, ..cells[row] };
            cells
        };
        let second = vec![
            Step::Pace(6),
            Step::Mark(0),
            Step::Volume(48),
            Step::Wait(100),
            Step::Mark(4),
            Step::Volume(16),
            Step::Volume(8),
            Step::End,
        ];
        let levels = |cells: Vec<Cell>| fine_levels(module(vec![vec![], second.clone()], HIGH as u8, cells), 20);
        // On the third row (tick 12), out of a wait.
        let heard: Vec<i32> = levels(jump(2, 1)).iter().map(|level| level / 256).collect();
        assert_eq!(heard, [&[48; 12][..], &[16; 6], &[8; 2]].concat());
        // On the note's own row, before the track has started: it takes
        // its pace first.
        let heard: Vec<i32> = levels(jump(0, 3)).iter().map(|level| level / 256).collect();
        assert_eq!(heard, [&[16; 6][..], &[8; 14]].concat());
        // Past the last mark, nothing.
        let heard: Vec<i32> = levels(jump(2, 5)).iter().map(|level| level / 256).collect();
        assert_eq!(heard, [48; 20]);
    }

    #[test]
    fn a_retriggered_note_starts_its_scripts_over() {
        let track = vec![Step::Volume(48), Step::Volume(16), Step::End];
        let cells = vec![Cell { effect: 14, param: 0x93, ..note() }];
        let heard: Vec<i32> = fine_levels(module(vec![track], HIGH as u8, cells), 6).iter().map(|level| level / 256).collect();
        assert_eq!(heard, [48, 16, 16, 48, 16, 16]);
    }

    #[test]
    fn voices_without_a_script_are_left_alone() {
        let voice = SynthVoice::default();
        assert_eq!(voice.retune(1712.0), 1712.0);
        assert_eq!(voice.retune(-3.5), -3.5);
        assert_eq!(voice.gain(), 1.0);
    }
}
