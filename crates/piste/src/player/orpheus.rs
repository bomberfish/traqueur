//! Songs Imago Orpheus saved, played as its version 1.00 did.
//!
//! It counts periods in 16 bits, with two effects to a cell, each column
//! with a memory all its effects share. Some of what it does is plainly not
//! what it meant to, but it is what its users heard. It mixed by itself for
//! a Sound Blaster, and left that to an AWE32 where it had one. All of this
//! is from its code.

use super::screamtracker2::distance;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{LoopKind, Module, Orpheus, OrpheusCell, OrpheusEnvelope, Sample};
use crate::song::Song;

/// Scream Tracker's periods for the notes of an octave, and for a few more
/// that an arpeggio can reach.
const PERIODS: [u16; 16] = [
    0x6B00, 0x6500, 0x5F40, 0x5A00, 0x54C0, 0x5000, 0x4B80, 0x4740,
    0x4340, 0x3F80, 0x3C00, 0x38B0, 0x3580, 0x3280, 0x2FA0, 0x2D00,
];
const MIDDLE_C: u32 = 8363;
const PERIOD_CLOCK: u32 = 0xDA_7790;
/// Its linear periods: 64 to a semitone, down from this.
const TOP_PERIOD: u32 = 7680;
const LONGEST_PERIOD: u32 = 0x7FFF;
/// The highest note its slides from note to note reach.
const HIGHEST: u8 = 83;

/// Fractions of an octave, by one hexadecimal digit after another, over
/// 65536.
#[rustfmt::skip]
const OCTAVE: [[u32; 16]; 4] = [
    [0, 0xB55, 0x172B, 0x2387, 0x306F, 0x3DEA, 0x4BFD, 0x5AB0, 0x6A09, 0x7A11, 0x8ACE, 0x9C49, 0xAE89, 0xC199, 0xD581, 0xEA4A],
    [0, 0xB1, 0x163, 0x216, 0x2C9, 0x37D, 0x431, 0x4E5, 0x59B, 0x650, 0x706, 0x7BD, 0x874, 0x92B, 0x9E3, 0xA9C],
    [0, 0xB, 0x16, 0x21, 0x2C, 0x37, 0x42, 0x4D, 0x58, 0x63, 0x6F, 0x7A, 0x85, 0x90, 0x9B, 0xA6],
    [0, 0, 1, 2, 2, 3, 4, 4, 5, 6, 6, 7, 8, 9, 9, 0xA],
];

/// Half a sine; the other half is the same below zero.
const SINE: [i16; 32] = [
    0, 25, 50, 74, 98, 120, 142, 162, 180, 197, 212, 225, 236, 244, 250, 254,
    255, 254, 250, 244, 236, 225, 212, 197, 180, 162, 142, 120, 98, 74, 50, 25,
];

/// What `Rxy` does to the volume: adds, or multiplies by sixteenths.
const RETRIG_ADD: [i8; 16] = [0, -1, -2, -4, -8, -16, 0, 0, 0, 1, 2, 4, 8, 16, 0, 0];
const RETRIG_MULTIPLY: [u16; 16] = [0, 0, 0, 0, 0, 0, 10, 8, 0, 0, 0, 0, 0, 0, 24, 32];
/// How far `Nxy` slides the filter.
const FILTER_SLIDES: [i16; 16] = [0, 1, 2, 4, 8, 12, 16, 24, -32, -24, -16, -12, -8, -4, -2, -1];

/// The rate it mixes at, which is the AWE32's as well.
const MIX_RATE: u32 = 44_100;
/// The PC's timer, which calls it for an AWE32.
const TIMER: f64 = 1_193_182.0;
const LOUDEST: u8 = 64;
/// A vibrato that is to start over.
const RESTART: u8 = 0x80;

const KEY_OFF: u8 = 0xA0;
/// Notes past this one leave an instrument number to the note before.
const LAST_NOTE: u8 = 0x80;

const SPEED: u8 = 0x01;
const TEMPO: u8 = 0x02;
const GLIDE: u8 = 0x03;
const GLIDE_VOLUME: u8 = 0x04;
const VIBRATO: u8 = 0x05;
const VIBRATO_VOLUME: u8 = 0x06;
const FINE_VIBRATO: u8 = 0x07;
const TREMOLO: u8 = 0x08;
const ARPEGGIO: u8 = 0x09;
const PAN: u8 = 0x0A;
const PAN_SLIDE: u8 = 0x0B;
const VOLUME: u8 = 0x0C;
const VOLUME_SLIDE: u8 = 0x0D;
const FINE_VOLUME_SLIDE: u8 = 0x0E;
const FINETUNE: u8 = 0x0F;
const NOTE_UP: u8 = 0x10;
const NOTE_DOWN: u8 = 0x11;
const PITCH_UP: u8 = 0x12;
const PITCH_DOWN: u8 = 0x13;
const FINE_PITCH_UP: u8 = 0x14;
const FINE_PITCH_DOWN: u8 = 0x15;
const CUTOFF: u8 = 0x16;
const FILTER_SLIDE: u8 = 0x17;
const OFFSET: u8 = 0x18;
const FINE_OFFSET: u8 = 0x19;
const RELEASE: u8 = 0x1A;
const RETRIG: u8 = 0x1B;
const TREMOR: u8 = 0x1C;
const JUMP: u8 = 0x1D;
const BREAK: u8 = 0x1E;
const MASTER: u8 = 0x1F;
const MASTER_SLIDE: u8 = 0x20;
const EXTENDED: u8 = 0x21;
// (After these come the AWE32's chorus and reverb, which piste lacks.)

/// Where the song is to go after a row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Way {
    #[default]
    On,
    /// To the place given.
    There,
    /// To the row given, of the next pattern.
    Next,
}

/// What all channels share.
#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    master: u8,
    random: u16,
    /// How often the row is yet to play again.
    again: u8,
    order: usize,
    row: usize,
    broken_to: usize,
    way: Way,
    /// Off the end of the song: it starts over as it first did.
    over: bool,
    /// `100`: that is all.
    stopped: bool,
    /// The part of a frame left over.
    carry: f64,
}

/// An envelope as it is under way.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    on: bool,
    sustained: bool,
    at: u16,
    value: i32,
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    cell: OrpheusCell,
    /// The last number each column had, whatever for.
    memory: [u8; 2],
    note: u8,
    /// Its instrument's number, and what of it is in force.
    instrument: u8,
    definition: Option<usize>,
    sample: Option<usize>,
    /// Let go, without an envelope: nothing plays until the next instrument.
    silent: bool,
    middle: u32,
    /// The period heard, and the one it goes back to.
    period: u16,
    base: u16,
    hertz: u32,
    finetune: u8,
    target: u16,
    glide: u8,
    glissando: bool,
    vibrato: u8,
    vibrato_place: u8,
    vibrato_wave: u8,
    tremolo: u8,
    tremolo_place: u8,
    tremolo_wave: u8,
    /// The volume, and what tremolo and the like have made of it.
    volume: u8,
    level: u8,
    /// The channel's place, and the note's.
    channel_pan: u8,
    pan: u8,
    envelopes: [Place; 3],
    fading: bool,
    fade: u16,
    fade_step: u16,
    /// How much of the filter is shut, and its resonance.
    cutoff: u8,
    resonance: u8,
    /// Ticks to go, between, and semitones, of slides from note to note.
    note_slide: (u8, u8, u8),
    tremor: u8,
    retrig: u8,
    delay: u8,
    cut: u8,
    release: u8,
    loop_row: u8,
    loop_left: u8,
    /// Where in the sample notes start, in bytes, and where this one has or
    /// is about to.
    offset: u16,
    start: u32,
    starts: bool,
    /// The level the mixer gets, 0..=63, and that of the sides.
    heard: u8,
    /// It was silent for the last tick.
    rested: bool,
    sides: (u8, u8),
}

impl Default for State {
    fn default() -> State {
        State {
            cell: OrpheusCell::default(),
            memory: [0; 2],
            note: 0x40,
            instrument: 0,
            definition: None,
            sample: None,
            silent: false,
            middle: 0,
            period: 0,
            base: 0,
            hertz: 0,
            finetune: 0,
            target: 0,
            glide: 0,
            glissando: false,
            vibrato: 0,
            vibrato_place: 0,
            vibrato_wave: 0,
            tremolo: 0,
            tremolo_place: 0,
            tremolo_wave: 0,
            volume: 0,
            level: 0,
            channel_pan: 0x80,
            pan: 0x80,
            envelopes: [Place::default(); 3],
            fading: false,
            fade: 0,
            fade_step: 0,
            cutoff: 0,
            resonance: 0,
            note_slide: (0, 0, 0),
            tremor: 0,
            retrig: 0,
            delay: 0,
            cut: 0,
            release: 0,
            loop_row: 0,
            loop_left: 0,
            offset: 0,
            start: 0,
            starts: false,
            heard: 0,
            rested: false,
            sides: (0, 0),
        }
    }
}

/// Whether Imago Orpheus saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.orpheus.is_some()
}

/// Whether some cells use the filter, which only an AWE32 has.
pub(crate) fn needs_awe32<'a>(mut cells: impl Iterator<Item = &'a OrpheusCell>) -> bool {
    cells.any(|cell| cell.effects.iter().any(|(effect, _)| matches!(*effect, CUTOFF | FILTER_SLIDE)))
}

/// A note as it has them, the octave in the upper four bits, counted in
/// semitones.
fn semitone(note: u8) -> u8 {
    (note >> 4) * 12 + (note & 15)
}

fn note(semitone: u8) -> u8 {
    (semitone / 12) << 4 | semitone % 12
}

fn period(linear: bool, note: u8, middle: u32) -> u16 {
    let period = if linear {
        TOP_PERIOD.wrapping_sub(semitone(note) as u32 * 64)
    } else {
        ((PERIODS[(note & 15) as usize] as u32 >> (note >> 4)) * MIDDLE_C).checked_div(middle).unwrap_or(0)
    };
    period.min(LONGEST_PERIOD) as u16
}

/// The note at a period, or the next below it.
fn note_at(linear: bool, period: u16, middle: u32) -> u8 {
    if linear {
        return note(((TOP_PERIOD as u16).wrapping_sub(period) >> 6) as u8);
    }
    let period = (period as u64 * middle as u64 / MIDDLE_C as u64) as u16;
    let mut octave = 0u8;
    while period < PERIODS[11] >> octave {
        octave += 1;
    }
    match PERIODS[..11].iter().position(|note| period >= note >> octave) {
        Some(key) => octave << 4 | key as u8,
        // (It means a B, and takes the C above.)
        None => (octave + 1) << 4,
    }
}

/// What a period plays a sample at, in whole hertz.
fn hertz(linear: bool, period: u16, finetune: u8, middle: u32) -> u32 {
    let finetune = finetune as i8 as i32;
    if !linear {
        let tuning = (0x82AC as f64 * (finetune as f64 / 1536.0).exp2()).round() as u64;
        return ((PERIOD_CLOCK / period.max(1) as u32) as u64 * tuning / 0x82AC) as u32;
    }
    // (Here a finetune goes the other way.)
    let pitch = (((4608 - period as i64 - (finetune >> 1) as i64) << 16) / 768) as i32;
    let mut way = 0x10000u64;
    for (digit, parts) in OCTAVE.iter().enumerate() {
        way = (way * (0x10000 + parts[(pitch >> (12 - 4 * digit) & 15) as usize] as u64)) >> 16;
    }
    let octave = ((pitch >> 16) + 4) as u32;
    (((middle.wrapping_shl(octave) >> 4) as u64 * way) >> 16) as u32
}

/// What `Mxx` and the envelope leave of the filter: how far it is open, as
/// Impulse Tracker counts it, or `None` if it is so all the way.
fn openness(shut: i32) -> Option<f32> {
    let register = 255 - shut.clamp(0, 255);
    // The card's goes from 100 Hz to 8000 Hz.
    let hertz = 100.0 * 80f32.powf(register as f32 / 255.0);
    (register < 255).then(|| ((hertz / 110.0).log2() - 0.25) * 24.0)
}

/// A wave's value, and where it has gone to by the next tick.
fn wave(place: u8, wave: u8, random: u16, speed: u8) -> (i16, u8) {
    // (Waves 4 to 7 do not start over.)
    let place = if wave < 4 && place & RESTART != 0 { 0 } else { place & 0x7F };
    let at = (place / 2) as i16;
    let sine = SINE[(at & 31) as usize] * if at < 32 { 1 } else { -1 };
    let (value, skipped) = match wave & 3 {
        0 => (sine, 0),
        1 => (if at == 0 { 0 } else { at * 8 - 256 }, 0),
        2 => (if at < 32 { 255 } else { 0 }, 0),
        // Which is a sine that jumps about.
        _ => (sine, (sine as u16).wrapping_add(random) as u8 & 0x1E),
    };
    (value, (place + skipped).wrapping_add(speed) & 0x7E)
}

/// The upper four bits less the lower.
fn difference(parameter: u8) -> i32 {
    (parameter >> 4) as i32 - (parameter & 15) as i32
}

/// Each half of a number, or if it is 0 that of another.
fn halves(parameter: u8, before: u8) -> u8 {
    let half = |mask: u8| if parameter & mask != 0 { parameter & mask } else { before & mask };
    half(0xF0) | half(0x0F)
}

impl Place {
    fn begin(envelope: &OrpheusEnvelope) -> Place {
        Place { on: envelope.on, sustained: envelope.sustained, ..Place::default() }
    }

    /// Reads the envelope where it is.
    fn read(&mut self, envelope: &OrpheusEnvelope, highest: i32) {
        let points = &envelope.points;
        let Some(last) = points.last() else { return };
        let tick = |index: u8| points.get(index as usize).unwrap_or(last).0;
        if self.sustained {
            self.at = self.at.min(tick(envelope.sustain));
        }
        if let Some((start, end)) = envelope.loop_ {
            let (start, end) = (tick(start), tick(end));
            if self.at > end {
                // (A loop of no length hangs it.)
                self.at = match end.saturating_sub(start) {
                    0 => end,
                    length => end - (length - (self.at - end - 1) % length - 1),
                };
            }
        }
        let at = self.at.min(last.0);
        let next = points.iter().position(|point| at < point.0);
        let (from, to) = match next {
            Some(0) => (points[0], points[0]),
            Some(next) => (points[next - 1], points[next]),
            None => (*last, *last),
        };
        let (way, length) = (at as i32 - from.0 as i32, to.0 as i32 - from.0 as i32);
        let climb = (way * (to.1 as i32 - from.1 as i32)).checked_div(length).unwrap_or(0);
        self.value = (from.1 as i32 + climb).clamp(0, highest);
    }
}

impl State {
    fn has(&self, effects: std::ops::RangeInclusive<u8>) -> bool {
        self.cell.effects.iter().any(|(effect, _)| effects.contains(effect))
    }

    fn delayed(&self) -> bool {
        self.cell.effects.iter().any(|(effect, parameter)| *effect == EXTENDED && parameter >> 4 == 0xD)
    }

    fn retune(&mut self, linear: bool) {
        if self.period != 0 {
            self.hertz = hertz(linear, self.period, self.finetune, self.middle);
        }
    }

    fn set_volume(&mut self, volume: u8) {
        if volume <= LOUDEST {
            (self.volume, self.level) = (volume, volume);
        }
    }

    fn slide_volume(&mut self, parameter: u8) {
        self.set_volume((self.volume as i32 + difference(parameter)).clamp(0, LOUDEST as i32) as u8);
    }

    fn set_pan(&mut self, pan: u8) {
        (self.channel_pan, self.pan) = (pan, pan);
    }

    fn slide_pitch(&mut self, amount: i32, linear: bool) {
        self.period = self.period.wrapping_add(amount as u16);
        self.base = self.base.wrapping_add(amount as u16);
        self.retune(linear);
    }

    fn slide_to_note(&mut self, linear: bool) {
        if self.base == 0 || self.base == self.target {
            return;
        }
        let amount = self.glide as u16 * 4;
        self.base = if self.base < self.target {
            self.base.saturating_add(amount).min(self.target)
        } else {
            self.base.saturating_sub(amount).max(self.target)
        };
        self.period = self.base;
        if self.glissando {
            self.period = period(linear, note_at(linear, self.base, self.middle), self.middle);
        }
        self.retune(linear);
    }

    fn vibrate(&mut self, shift: u8, random: u16, linear: bool) {
        let (value, place) = wave(self.vibrato_place, self.vibrato_wave, random, (self.vibrato >> 4) * 2);
        self.vibrato_place = place;
        self.period = self.base.wrapping_add((value * (self.vibrato & 15) as i16 >> shift) as u16);
        self.retune(linear);
    }

    fn tremble(&mut self, random: u16) {
        let (value, place) = wave(self.tremolo_place, self.tremolo_wave, random, (self.tremolo >> 4) * 2);
        self.tremolo_place = place;
        self.level = ((value * (self.tremolo & 15) as i16 >> 7) + self.volume as i16).clamp(0, LOUDEST as i16) as u8;
    }

    /// Plays one of two notes above, or the note itself. (It counts in
    /// Amiga periods whatever the song's are, so in a song with linear ones
    /// they come out far too high.)
    fn arpeggio(&mut self, parameter: u8, tick: u32, linear: bool) {
        let above = match tick % 3 {
            0 => 0,
            1 => parameter >> 4,
            _ => parameter & 15,
        };
        self.period = (self.base as u32 * PERIODS[above as usize] as u32 / PERIODS[0] as u32) as u16;
        self.retune(linear);
    }

    /// Goes some semitones up or down from the note, once so often.
    fn step_note(&mut self, up: bool, linear: bool) {
        let (left, between, semitones) = self.note_slide;
        if left == 0 {
            return;
        }
        self.note_slide.0 = left - 1;
        if left > 1 {
            return;
        }
        self.note_slide.0 = between;
        let now = semitone(self.note);
        self.note = note(if up { now.saturating_add(semitones).min(HIGHEST) } else { now.saturating_sub(semitones) });
        self.base = period(linear, self.note, self.middle);
        self.period = self.base;
        self.retune(linear);
    }

    fn slide_filter(&mut self, parameter: u8) {
        self.resonance = parameter & 15;
        self.cutoff = (self.cutoff as i16 + FILTER_SLIDES[(parameter >> 4) as usize]).clamp(0, 255) as u8;
    }

    fn retrigger(&mut self, parameter: u8) {
        let (way, gap) = ((parameter >> 4) as usize, parameter & 15);
        if gap != 0 && gap <= self.retrig {
            (self.starts, self.start, self.retrig) = (true, 0, 0);
            let level = match RETRIG_MULTIPLY[way] {
                0 => self.level.wrapping_add_signed(RETRIG_ADD[way]),
                by => (self.level as u16 * by >> 4) as u8,
            };
            // (A volume taken below 0 comes round to the loudest.)
            self.level = level.min(LOUDEST);
        }
        self.retrig = self.retrig.wrapping_add(1);
    }

    fn tremor(&mut self, parameter: u8) {
        const ON: u8 = 0x10;
        let (mut left, mut on) = (self.tremor & 15, self.tremor & ON);
        if left == 0 {
            (self.level, left) = if on != 0 { (self.volume, parameter >> 4) } else { (0, parameter & 15) };
            on ^= ON;
        } else {
            left -= 1;
        }
        self.tremor = on | left;
    }

    fn let_go(&mut self) {
        if self.envelopes[0].on {
            self.fading = true;
            for envelope in &mut self.envelopes {
                envelope.sustained = false;
            }
        } else {
            (self.silent, self.starts, self.start, self.level) = (true, true, 0, 0);
        }
    }

    /// What the tick comes to, once its effects are done.
    fn settle(&mut self, own: &Orpheus, master: u8) {
        for (place, value) in self.envelopes.iter_mut().zip([LOUDEST as i32, 128, 0]) {
            place.value = value;
        }
        if let Some(instrument) = self.definition.and_then(|at| own.instruments.get(at)) {
            for (kind, (place, envelope)) in self.envelopes.iter_mut().zip(&instrument.envelopes).enumerate() {
                if place.on {
                    place.read(envelope, if kind == 0 { LOUDEST as i32 } else { 255 });
                }
            }
            if self.envelopes[0].on && self.fading {
                self.fade = self.fade.saturating_sub(self.fade_step);
            }
        }
        for place in &mut self.envelopes {
            place.at = place.at.wrapping_add(1);
        }
        let level = (self.level as u32 * self.envelopes[0].value as u32 * self.fade as u32) >> 21;
        self.rested = self.heard == 0;
        self.heard = (level.saturating_sub(1) * master as u32 >> 6) as u8;
        let right = self.balance() as u32 * 64 / 255;
        let side = |part: u32| (part * self.heard as u32 >> 6) as u8;
        self.sides = (side(64 - right), side(right));
    }

    /// Where the note is, its envelope and all.
    fn balance(&self) -> u8 {
        (self.pan as i32 + self.envelopes[1].value - 128).clamp(0, 255) as u8
    }
}

impl Player {
    pub(super) fn orph_reset(&mut self, module: &Module) {
        let Some(own) = module.orpheus.as_deref() else { return };
        self.orph = Clock { master: own.master, ..Clock::default() };
        for (state, setting) in self.channels.iter_mut().zip(&module.channel_settings) {
            state.orph = State { channel_pan: setting.pan, pan: setting.pan, ..State::default() };
        }
    }

    /// Plays a tick and returns how many frames it is.
    pub(super) fn orph_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        let Some(own) = module.orpheus.as_deref() else { return 0 };
        self.orph.random = ((self.orph.random as u32 * 0xCDEF) >> 16).wrapping_add(0x1727) as u16;
        self.orph_places(song, own);
        if !self.row_started {
            if std::mem::take(&mut self.orph.over) {
                (self.speed, self.tempo, self.orph.master) = (module.initial_speed, module.initial_tempo, own.master);
            }
            self.orph.stopped = false;
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            (self.orph.order, self.orph.row, self.orph.way) = (self.order, self.row, Way::On);
            self.orph_row(song, own);
            self.orph_next(module);
        } else if self.tick != 0 {
            self.orph_effects(song, own);
        }
        for channel in 0..self.channels.len() {
            let state = &mut self.channels[channel];
            state.orph.settle(own, self.orph.master);
            let now = &state.orph;
            (state.volume, state.pan) = (now.level as i32, now.balance() as i32);
            // (Only for show: the voice goes by the hertz.)
            state.period = -(now.hertz.min(1 << 24) as i32);
            if now.starts {
                self.orph_start(song, channel);
            }
        }
        self.global_volume = self.orph.master as i32 * 2;
        self.update_voices(song);

        self.tick_heard = self.tick;
        self.tick += 1;
        if self.tick >= self.speed {
            self.tick = 0;
            self.pass += 1;
            self.row_done = self.orph.again == 0;
            self.orph.again = self.orph.again.saturating_sub(1);
        }
        if self.orph.stopped {
            (self.next_order, self.next_row, self.broke, self.row_done) = (module.orders.len(), 0, true, true);
        }
        let exact = tick_seconds(own, self.tempo) * self.rate as f64 / self.tempo_factor + self.orph.carry;
        let whole = exact.floor().max(1.0);
        self.orph.carry = exact - whole;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        whole as u32
    }

    /// Takes note of where in its sample each channel is. (With an AWE32 it
    /// only knows where the last note started.)
    fn orph_places(&mut self, song: &Song, own: &Orpheus) {
        if own.awe32 {
            return;
        }
        for (state, voice) in self.channels.iter_mut().zip(&self.voices) {
            let now = &mut state.orph;
            if now.silent || now.sample.is_none() {
                continue;
            }
            let place = (voice.cursor.position >> FRAC_BITS) as u32;
            let sounding = voice.active && voice.foreground && place < song.sample_frames(voice.sample);
            now.start = if sounding { place } else { u32::MAX };
        }
    }

    /// Reads a row: every channel's note, and then every channel's effects.
    fn orph_row(&mut self, song: &Song, own: &Orpheus) {
        let module = &song.module;
        let linear = module.linear_slides;
        let cells = own.patterns.get(self.pattern).map_or(&[][..], |cells| cells);
        let first = self.row * module.channels;
        for channel in 0..self.channels.len() {
            let state = &mut self.channels[channel];
            state.orph.cell = cells.get(first + channel).copied().unwrap_or_default();
            if !state.orph.delayed() {
                self.orph_note(song, own, channel);
            }
        }
        for channel in 0..self.channels.len() {
            let now = &mut self.channels[channel].orph;
            for (memory, (_, parameter)) in now.memory.iter_mut().zip(now.cell.effects) {
                if parameter != 0 {
                    *memory = parameter;
                }
            }
            if !now.has(GLIDE..=FINE_VIBRATO) && !now.has(ARPEGGIO..=ARPEGGIO) && now.period != now.base {
                now.period = now.base;
                now.retune(linear);
            }
            if !now.has(VIBRATO..=VIBRATO_VOLUME) {
                now.vibrato_place |= RESTART;
            }
            if !now.has(TREMOLO..=TREMOLO) {
                now.tremolo_place |= RESTART;
            }
            if !now.has(TREMOR..=TREMOR) {
                now.tremor = 0;
            }
            for (column, (effect, parameter)) in now.cell.effects.into_iter().enumerate() {
                self.orph_row_effect(song, own, channel, column, effect, parameter);
            }
            self.channels[channel].loop_count = self.channels[channel].orph.loop_left as u32;
        }
    }

    /// Takes a channel's cell but for its effects, now or when its delay is
    /// over.
    fn orph_note(&mut self, song: &Song, own: &Orpheus, channel: usize) {
        let module = &song.module;
        let linear = module.linear_slides;
        let state = &mut self.channels[channel];
        let now = &mut state.orph;
        let cell = now.cell;
        if cell.instrument != 0 {
            // Without a note, it is the last instrument that starts over.
            let (number, note) = if cell.note <= LAST_NOTE {
                (cell.instrument, cell.note)
            } else if now.instrument != 0 {
                (now.instrument, now.note)
            } else {
                (cell.instrument, now.note)
            };
            (now.instrument, now.pan) = (number, now.channel_pan);
            if let Some(instrument) = own.instruments.get(number as usize - 1) {
                now.definition = Some(number as usize - 1);
                for (place, envelope) in now.envelopes.iter_mut().zip(&instrument.envelopes) {
                    *place = Place::begin(envelope);
                }
                // (It marks the fade as begun in the upper byte of its rate,
                // which makes it 256 faster, and never slower than that.)
                (now.fade, now.fade_step, now.fading) = (0x8000, 0x100 | instrument.fade as u16, false);
                let sample = instrument.map.get(semitone(note) as usize).and_then(|at| instrument.samples.get(*at as usize));
                if let Some(index) = sample {
                    let sample = &module.samples[*index];
                    (now.sample, now.silent, now.offset, now.middle) = (Some(*index), false, 0, sample.c5_speed);
                    now.pan = sample.panning.unwrap_or(now.pan);
                    now.set_volume(sample.volume.min(LOUDEST));
                    (state.instrument, state.sample) = (number as usize, *index);
                    if !own.awe32 {
                        // Its mixer goes on from the same place in the new one.
                        self.orph_swap(song, channel, *index);
                    }
                }
            }
        }
        let state = &mut self.channels[channel];
        let now = &mut state.orph;
        if cell.note < KEY_OFF {
            now.note = cell.note;
            let period = period(linear, cell.note, now.middle);
            if now.period == 0 || !now.has(GLIDE..=GLIDE_VOLUME) {
                (now.finetune, now.period, now.base) = (0, period, period);
                now.retune(linear);
                (now.starts, now.start) = (true, now.offset as u32);
                state.pattern_note = semitone(cell.note) + 13;
            }
            now.target = period;
        } else if cell.note == KEY_OFF {
            now.let_go();
        }
        for (effect, parameter) in cell.effects {
            if effect == VOLUME {
                now.set_volume(parameter);
            }
        }
    }

    fn orph_swap(&mut self, song: &Song, channel: usize, sample: usize) {
        let voice = &mut self.voices[channel];
        if !voice.active || !voice.foreground || voice.sample == sample {
            return;
        }
        let new = song.module.samples[sample].loop_;
        let end = if new.kind == LoopKind::None { song.sample_frames(sample) } else { new.end };
        if voice.cursor.position >> FRAC_BITS >= end as u64 {
            self.displace(&song.module, channel);
        } else {
            voice.sample = sample;
        }
    }

    /// An effect as its row begins.
    fn orph_row_effect(&mut self, song: &Song, own: &Orpheus, channel: usize, column: usize, effect: u8, parameter: u8) {
        let module = &song.module;
        let linear = module.linear_slides;
        let (clock, now) = (&mut self.orph, &mut self.channels[channel].orph);
        let recalled = if parameter != 0 { parameter } else { now.memory[column] };
        match effect {
            SPEED if parameter == 0 => clock.stopped = true,
            SPEED => self.speed = parameter as u32,
            TEMPO if parameter >= 32 => self.tempo = parameter as u32,
            GLIDE if parameter != 0 => now.glide = parameter,
            VIBRATO | FINE_VIBRATO => {
                // (As a row starts a fine one is as deep as the other.)
                now.vibrato = halves(parameter, now.vibrato);
                now.vibrate(5, clock.random, linear);
            }
            TREMOLO => now.tremolo = halves(parameter, now.tremolo),
            PAN => now.set_pan(parameter),
            FINE_VOLUME_SLIDE => now.slide_volume(recalled),
            FINETUNE => {
                now.finetune = parameter;
                now.retune(linear);
            }
            NOTE_UP | NOTE_DOWN => {
                let (_, between, semitones) = now.note_slide;
                let both = halves(parameter, between << 4 | semitones);
                now.note_slide = (both >> 4, both >> 4, both & 15);
            }
            FINE_PITCH_UP => now.slide_pitch(-(recalled as i32 >> 2), linear),
            FINE_PITCH_DOWN => now.slide_pitch(recalled as i32 >> 2, linear),
            CUTOFF => now.cutoff = parameter,
            FILTER_SLIDE => now.slide_filter(parameter),
            // Only as a note starts, and only from the sample's start.
            OFFSET | FINE_OFFSET if now.start == 0 => {
                let [low, high] = now.offset.to_le_bytes();
                let part = |before: u8| if parameter != 0 { parameter } else { before };
                now.offset = u16::from_le_bytes(if effect == OFFSET { [low, part(high)] } else { [part(low), high] });
                if let Some(sample) = now.sample.filter(|_| !now.silent) {
                    now.start = place(&module.samples[sample], song.sample_frames(sample), now.offset as u32);
                }
            }
            RELEASE => now.release = parameter,
            RETRIG => {
                now.retrig = 0;
                now.retrigger(recalled);
            }
            JUMP if (parameter as usize) < module.orders.len() => {
                (clock.order, clock.row, clock.way) = (parameter as usize, 0, Way::There);
            }
            BREAK => (clock.broken_to, clock.way) = ((parameter >> 4) as usize * 10 + (parameter & 15) as usize, Way::Next),
            MASTER if parameter <= LOUDEST => clock.master = parameter,
            EXTENDED => {
                let (kind, parameter) = (parameter >> 4, parameter & 15);
                match kind {
                    3 => now.glissando = parameter & 1 != 0,
                    5 if parameter < 8 => now.vibrato_wave = parameter,
                    8 if parameter < 8 => now.tremolo_wave = parameter,
                    0xA if parameter == 0 => now.loop_row = clock.row as u8,
                    0xA => {
                        now.loop_left = if now.loop_left == 0 { parameter } else { now.loop_left - 1 };
                        if now.loop_left != 0 {
                            (clock.row, clock.way) = (now.loop_row as usize, Way::There);
                        }
                    }
                    0xB if clock.again == 0 => clock.again = parameter,
                    0xC => now.cut = parameter,
                    0xD => {
                        now.delay = parameter;
                        if parameter == 0 {
                            self.orph_note(song, own, channel);
                        }
                    }
                    0xE => {
                        for (kind, envelope) in now.envelopes.iter_mut().enumerate() {
                            envelope.on &= parameter != 0 && parameter as usize != kind + 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The effects of every tick but a row's first.
    fn orph_effects(&mut self, song: &Song, own: &Orpheus) {
        let linear = song.module.linear_slides;
        for channel in 0..self.channels.len() {
            for column in 0..2 {
                let (tick, random) = (self.tick, self.orph.random);
                let now = &mut self.channels[channel].orph;
                let (effect, parameter) = now.cell.effects[column];
                let recalled = if parameter != 0 { parameter } else { now.memory[column] };
                match effect {
                    GLIDE => now.slide_to_note(linear),
                    GLIDE_VOLUME => {
                        now.slide_volume(recalled);
                        now.slide_to_note(linear);
                    }
                    VIBRATO => now.vibrate(5, random, linear),
                    VIBRATO_VOLUME => {
                        now.slide_volume(recalled);
                        now.vibrate(5, random, linear);
                    }
                    FINE_VIBRATO => now.vibrate(7, random, linear),
                    TREMOLO => now.tremble(random),
                    ARPEGGIO => now.arpeggio(recalled, tick, linear),
                    PAN_SLIDE => now.set_pan((now.pan as i32 + difference(recalled)).clamp(0, 255) as u8),
                    VOLUME_SLIDE => now.slide_volume(recalled),
                    NOTE_UP | NOTE_DOWN => now.step_note(effect == NOTE_UP, linear),
                    PITCH_UP => now.slide_pitch(-(recalled as i32 * 4), linear),
                    PITCH_DOWN => now.slide_pitch(recalled as i32 * 4, linear),
                    FILTER_SLIDE => now.slide_filter(parameter),
                    RELEASE if now.release > 0 => {
                        now.release -= 1;
                        if now.release == 0 {
                            now.let_go();
                        }
                    }
                    RETRIG => now.retrigger(recalled),
                    TREMOR => now.tremor(recalled),
                    MASTER_SLIDE => {
                        self.orph.master = (self.orph.master as i32 + difference(recalled)).clamp(0, LOUDEST as i32) as u8;
                    }
                    EXTENDED if parameter >> 4 == 0xC && now.cut > 0 => {
                        now.cut -= 1;
                        if now.cut == 0 {
                            now.set_volume(0);
                        }
                    }
                    EXTENDED if parameter >> 4 == 0xD && now.delay > 0 => {
                        now.delay -= 1;
                        if now.delay == 0 {
                            self.orph_note(song, own, channel);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Finds the row after this one.
    fn orph_next(&mut self, module: &Module) {
        let clock = &mut self.orph;
        let rows = |order: usize| {
            let pattern = module.orders.get(order).and_then(|pattern| module.patterns.get(*pattern as usize));
            pattern.map_or(0, |pattern| pattern.rows)
        };
        clock.row += (clock.way == Way::On) as usize;
        let mut to = if clock.way == Way::Next { clock.broken_to } else { 0 };
        if clock.way == Way::Next || clock.row >= rows(clock.order) {
            for channel in &mut self.channels {
                (channel.orph.loop_row, channel.orph.loop_left, channel.loop_count) = (0, 0, 0);
            }
            // A break past the end of its pattern goes on to the next one.
            for _ in 0..=module.orders.len() {
                clock.order += 1;
                if clock.order >= module.orders.len() {
                    (clock.order, clock.over) = (0, true);
                }
                if to < rows(clock.order) {
                    break;
                }
                if rows(clock.order) > 0 {
                    to = 0;
                }
            }
            clock.row = to;
        }
        (self.next_order, self.next_row) = (clock.order, clock.row);
        self.broke = clock.way != Way::On;
    }

    fn orph_start(&mut self, song: &Song, channel: usize) {
        self.displace(&song.module, channel);
        let state = &mut self.channels[channel];
        state.orph.starts = false;
        let Some(sample) = state.orph.sample.filter(|_| !state.orph.silent) else { return };
        if state.orph.start >= song.sample_frames(sample) {
            return;
        }
        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample,
            pattern_note: state.pattern_note,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            ..Voice::default()
        };
        voice.cursor.position = (state.orph.start as u64) << FRAC_BITS;
        self.voices[channel] = voice;
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn orph_increment(&self, song: &Song, voice: &Voice) -> u64 {
        let hertz = self.channels[voice.channel].orph.hertz as u64;
        let own = song.module.orpheus.as_deref();
        let step = if own.is_some_and(|own| own.awe32) {
            // The card has 14 bits for the fraction.
            ((hertz << 14) / MIX_RATE as u64) as f64 / 16384.0
        } else {
            // Its mixer starts a loop again exactly at its start, which puts
            // short ones out of tune.
            let step = (hertz << 16) / MIX_RATE as u64;
            let wave = &song.waves[voice.sample].main;
            let mut place = voice.cursor.position >> (FRAC_BITS - 16);
            // (piste's may not have gone back there yet.)
            let (start, end) = ((wave.loop_start as u64) << 16, (wave.loop_end as u64) << 16);
            if wave.loops() && place >= end {
                place = start + (place - start) % (end - start);
            }
            let frames = (MIX_RATE as u64 * 5 / (self.tempo.max(1) as u64 * 2)).max(1);
            distance(wave, place, step, frames) as f64 / frames as f64 / 65536.0
        };
        // (The hair more is for a step that is whole.)
        (step * (1.0 + 1e-12) * MIX_RATE as f64 / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest there is.
    pub(super) fn orph_level(&self, channel: usize) -> f32 {
        self.channels[channel].orph.heard as f32 / LOUDEST as f32
    }

    /// The gains of a channel's two sides, each a whole number.
    pub(super) fn orph_gains(&self, channel: usize, separation: f32, scale: f32) -> (f32, f32) {
        let (left, right) = self.channels[channel].orph.sides;
        let (middle, side) = ((left as f32 + right as f32) / 2.0, (left as f32 - right as f32) / 2.0 * separation);
        ((middle + side) / LOUDEST as f32 * scale, (middle - side) / LOUDEST as f32 * scale)
    }

    /// Sets a channel's filter, if it plays on a card that has one.
    pub(super) fn orph_filter(&self, module: &Module, voice: &mut Voice) {
        let state = self.channels.get(voice.channel).filter(|_| voice.foreground);
        let (Some(state), true) = (state, module.orpheus.as_deref().is_some_and(|own| own.awe32)) else { return };
        let now = &state.orph;
        // (Silence is not mixed, so what the filter had of before is old.)
        if now.rested || !voice.filter.enabled {
            voice.filter.remember(0.0);
        }
        match openness(now.cutoff as i32 + now.envelopes[2].value) {
            None if now.resonance == 0 => voice.filter.disable(),
            // (A step of the card's resonance is about a decibel and a half.)
            open => voice.filter.set(open.unwrap_or(142.0), now.resonance * 8, self.rate),
        }
    }
}

/// Where a note with an offset starts. One past the end is taken back by the
/// loop's length, or by a byte more than the sample's.
fn place(sample: &Sample, frames: u32, offset: u32) -> u32 {
    // (It counts bytes.)
    let width = 1 + sample.bits16 as u32;
    let (start, end) = (sample.loop_.start * width, sample.loop_.end * width);
    let mut at = offset;
    if sample.loop_.kind != LoopKind::None && end > start {
        at = if at < end { at } else { start + (at - start) % (end - start) };
        return at / width;
    }
    let end = frames * width;
    for _ in 0..4 {
        if at < end {
            return at / width;
        }
        at %= end + 1;
        if at == end {
            at = u32::MAX;
        }
    }
    0
}

fn tick_seconds(own: &Orpheus, tempo: u32) -> f64 {
    let tempo = tempo.max(1);
    if !own.awe32 {
        return (MIX_RATE * 5 / (tempo * 2)) as f64 / MIX_RATE as f64;
    }
    // Slow tempos take two of the timer's calls, which counts no further.
    let calls = if tempo * 50 <= 3000 { 2 } else { 1 };
    (149_147_500 / (tempo * 50 * calls) * calls) as f64 / TIMER
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Loop, OrpheusInstrument, Pattern};

    const RATE: u32 = 44_100;
    const NONE: u8 = 0xFF;

    fn cell(note: u8, instrument: u8, first: (u8, u8), second: (u8, u8)) -> OrpheusCell {
        OrpheusCell { note, instrument, effects: [first, second] }
    }

    fn effect(number: u8, parameter: u8) -> OrpheusCell {
        cell(NONE, 0, (number, parameter), (0, 0))
    }

    fn middle() -> OrpheusCell {
        cell(0x40, 1, (0, 0), (0, 0))
    }

    /// A song at speed 4 with two instruments and one looped sample, one
    /// channel wide, a pattern after another.
    fn song(patterns: &[&[OrpheusCell]], envelope: OrpheusEnvelope) -> Module {
        let mut module = Module::new(Format::It);
        module.type_name = "imf".into();
        module.channels = 1;
        module.initial_speed = 4;
        module.initial_tempo = 125;
        module.channel_settings = vec![ChannelSetting { pan: 0x80, ..ChannelSetting::default() }];
        module.samples = vec![Sample {
            volume: 60,
            global_volume: 64,
            c5_speed: MIDDLE_C,
            data: vec![8000; 20_000],
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 20_000 },
            ..Sample::default()
        }];
        module.patterns = patterns
            .iter()
            .map(|cells| Pattern { rows: cells.len(), cells: vec![Default::default(); cells.len()] })
            .collect();
        let plain = OrpheusInstrument { map: vec![0; 120], samples: vec![0], ..OrpheusInstrument::default() };
        let shaped = OrpheusInstrument { envelopes: [envelope, OrpheusEnvelope::default(), OrpheusEnvelope::default()], ..plain.clone() };
        module.orpheus = Some(Box::new(Orpheus {
            master: 64,
            patterns: patterns.iter().map(|cells| cells.to_vec()).collect(),
            instruments: vec![plain, shaped],
            ..Orpheus::default()
        }));
        module.orders = (0..patterns.len() as _).collect();
        module
    }

    fn player(cells: &[OrpheusCell]) -> Player {
        Player::new(Song::new(song(&[cells], OrpheusEnvelope::default())), RATE)
    }

    /// Something of the channel after each of some ticks.
    fn watch<T>(player: &mut Player, ticks: usize, of: impl Fn(&State) -> T) -> Vec<T> {
        (0..ticks).map(|_| (player.next_tick(), of(&player.channels[0].orph)).1).collect()
    }

    /// The rows it plays, as (order, row).
    fn way(module: Module, rows: usize) -> Vec<(usize, usize)> {
        let mut player = Player::new(Song::new(module), RATE);
        player.set_repeat(true);
        let mut way = Vec::new();
        while way.len() < rows && !player.ended {
            player.next_tick();
            if player.tick_heard == 0 {
                way.push((player.order, player.row));
            }
        }
        way
    }

    #[test]
    fn pitches() {
        // A C-4 is its sample's rate, or as near as whole numbers get.
        assert_eq!(period(false, 0x40, 8363), 1712);
        assert_eq!((hertz(false, 1712, 0, 8363), hertz(true, 4608, 0, 8363)), (8363, 8363));
        assert_eq!(period(true, 0x40, 0), 4608);
        // An octave up, and a semitone.
        assert_eq!((hertz(true, period(true, 0x50, 1), 0, 8363), hertz(true, period(true, 0x41, 1), 0, 8000)), (16726, 8475));
        // Finetunes go one way with Amiga slides and the other without.
        assert!(hertz(false, 1712, 64, 8363) > 8363 && hertz(true, 4608, 64, 8363) < 8363);
        // No song's sample rate or note is too much for it.
        for middle in [0, 1, 8363, u32::MAX] {
            for note in 0..=255 {
                for linear in [false, true] {
                    hertz(linear, period(linear, note, middle), note, middle);
                }
            }
        }
        // Slides that sound in semitones find their note again.
        for linear in [false, true] {
            for note in (0x20..0x60).filter(|note| note & 15 < 11) {
                assert_eq!(note_at(linear, period(linear, note, 8363), 8363), note);
            }
        }
    }

    #[test]
    fn waves() {
        assert_eq!((wave(0, 0, 0, 8), wave(32, 0, 0, 8), wave(64 + 32, 0, 0, 0).0), ((0, 8), (255, 40), -255));
        assert_eq!((wave(0, 1, 0, 0).0, wave(2, 1, 0, 0).0, wave(126, 1, 0, 0).0), (0, -248, 248));
        assert_eq!((wave(62, 2, 0, 0).0, wave(64, 2, 0, 0).0), (255, 0));
        // It starts over, unless told not to.
        assert_eq!((wave(RESTART | 32, 0, 0, 8), wave(RESTART | 32, 4, 0, 8)), ((0, 8), (255, 40)));
    }

    #[test]
    fn envelopes() {
        let points = vec![(0, 20), (6, 64), (20, 30), (40, 0)];
        let read = |envelope: &OrpheusEnvelope, ticks: usize| {
            let mut place = Place::begin(envelope);
            let mut values = Vec::new();
            for _ in 0..ticks {
                place.read(envelope, 64);
                place.at += 1;
                values.push(place.value);
            }
            values
        };
        let plain = OrpheusEnvelope { on: true, points, ..OrpheusEnvelope::default() };
        assert_eq!(read(&plain, 8), [20, 27, 34, 42, 49, 56, 64, 62]);
        assert_eq!(read(&plain, 60)[59], 0);
        let sustained = OrpheusEnvelope { sustained: true, sustain: 1, ..plain.clone() };
        assert_eq!(read(&sustained, 60)[59], 64);
        // The loop's last tick is played, its first then is not.
        let looped = OrpheusEnvelope { loop_: Some((0, 1)), ..plain.clone() };
        assert_eq!(read(&looped, 9), [20, 27, 34, 42, 49, 56, 64, 27, 34]);
        // Damaged ones do no harm.
        for loop_ in [(1, 1), (2, 1), (200, 0), (0, 200)] {
            read(&OrpheusEnvelope { loop_: Some(loop_), sustain: 200, sustained: true, ..plain.clone() }, 100);
        }
        read(&OrpheusEnvelope { points: vec![(9, 1), (3, 2), (3, 900)], ..plain }, 100);
    }

    #[test]
    fn a_key_off_fades_or_cuts() {
        let envelope = OrpheusEnvelope { on: true, points: vec![(0, 64), (100, 64)], ..OrpheusEnvelope::default() };
        let cells = [cell(0x40, 2, (0, 0), (0, 0)), cell(KEY_OFF, 0, (0, 0), (0, 0))];
        let mut faded = Player::new(Song::new(song(&[&cells], envelope)), RATE);
        // Never slower than 256 a tick, whatever the instrument says.
        assert_eq!(watch(&mut faded, 6, |state| state.fade), [32768, 32768, 32768, 32768, 32512, 32256]);

        let mut cut = player(&[middle(), cell(KEY_OFF, 0, (0, 0), (0, 0)), cell(0x40, 0, (0, 0), (0, 0)), middle()]);
        watch(&mut cut, 4, |_| ());
        assert!(cut.voices[0].active);
        // A note alone does not bring it back.
        for _ in 0..8 {
            cut.next_tick();
            assert!(!cut.voices[0].active);
        }
        cut.next_tick();
        assert!(cut.voices[0].active);
    }

    #[test]
    fn the_volume_loses_one() {
        let mut player = player(&[middle(), effect(MASTER, 32), effect(PAN, 0)]);
        assert_eq!(watch(&mut player, 9, |state| (state.heard, state.sides)).into_iter().step_by(4).collect::<Vec<_>>(), [
            (59, (29, 29)),
            (29, (14, 14)),
            (29, (29, 0)),
        ]);
    }

    #[test]
    fn a_column_has_one_memory() {
        let cells = [
            middle(),
            effect(PITCH_DOWN, 2),
            // The second column has had nothing, the first a 2.
            cell(NONE, 0, (VOLUME_SLIDE, 0), (PITCH_DOWN, 0)),
        ];
        let mut player = player(&cells);
        let seen = watch(&mut player, 12, |state| (state.period, state.volume));
        assert_eq!(seen[3..], [(1712, 60), (1712, 60), (1720, 60), (1728, 60), (1736, 60), (1736, 60), (1736, 58), (1736, 56), (1736, 54)]);
    }

    #[test]
    fn slides_to_a_note_arrive() {
        let mut player = player(&[middle(), cell(0x42, 0, (GLIDE, 20), (0, 0)), effect(GLIDE, 0)]);
        let target = period(false, 0x42, MIDDLE_C);
        assert_eq!(target, 1524);
        assert_eq!(watch(&mut player, 9, |state| state.period)[4..], [1712, 1632, 1552, 1524, 1524]);
    }

    #[test]
    fn vibrato_and_arpeggio_go_back() {
        let mut player = player(&[middle(), effect(VIBRATO, 0x84), effect(0, 0), effect(ARPEGGIO, 0x47), effect(ARPEGGIO, 0)]);
        // (It starts with the row, at the wave's start.)
        assert_eq!(watch(&mut player, 9, |state| state.period)[4..], [1712, 1734, 1743, 1734, 1712]);
        watch(&mut player, 3, |_| ());
        let third = (1712 * 0x54C0 / 0x6B00) as u16;
        let fifth = (1712 * 0x4740 / 0x6B00) as u16;
        // What is heard last stays for the next row's first tick.
        assert_eq!(watch(&mut player, 6, |state| state.period), [1712, third, fifth, 1712, 1712, third]);
    }

    #[test]
    fn notes_step_by_semitones() {
        let mut player = player(&[middle(), effect(NOTE_UP, 0x22), effect(NOTE_DOWN, 0)]);
        assert_eq!(watch(&mut player, 12, |state| state.note)[4..], [0x40, 0x40, 0x42, 0x42, 0x42, 0x42, 0x40, 0x40]);
    }

    #[test]
    fn retriggers_and_tremors() {
        let mut player = player(&[middle(), effect(RETRIG, 0x22), effect(TREMOR, 0x11), effect(0, 0)]);
        let seen = watch(&mut player, 12, |state| state.level);
        assert_eq!(seen[4..], [60, 60, 58, 58, 58, 0, 0, 60]);
        // Taken below nothing, it is as loud as can be.
        let mut state = State { level: 3, retrig: 1, ..State::default() };
        state.retrigger(0x51);
        assert_eq!((state.level, state.starts), (64, true));
    }

    #[test]
    fn cuts_and_delays() {
        let cells = [middle(), effect(EXTENDED, 0xC2), cell(0x44, 1, (EXTENDED, 0xD2), (0, 0)), effect(RELEASE, 1)];
        let mut player = player(&cells);
        let seen = watch(&mut player, 14, |state| (state.volume, state.note, state.silent));
        assert_eq!((seen[5].0, seen[6].0), (60, 0));
        assert_eq!((seen[9], seen[10]), ((0, 0x40, false), (60, 0x44, false)));
        assert_eq!((seen[12].2, seen[13].2), (false, true));
    }

    #[test]
    fn offsets_are_kept_for_the_next_note() {
        let cells = [cell(0x40, 1, (OFFSET, 2), (0, 0)), cell(0x40, 0, (0, 0), (0, 0)), middle()];
        let mut player = player(&cells);
        let mut starts = Vec::new();
        for _ in 0..3 {
            player.next_tick();
            starts.push(player.voices[0].cursor.position >> FRAC_BITS);
            watch(&mut player, 3, |_| ());
        }
        assert_eq!(starts, [512, 512, 0]);
        // Past the end, back by the loop's length.
        let mut sample = Sample { loop_: Loop { kind: LoopKind::Forward, start: 200, end: 500 }, ..Sample::default() };
        assert_eq!([499, 500, 1150].map(|offset| place(&sample, 1000, offset)), [499, 200, 250]);
        sample.loop_ = Loop::default();
        assert_eq!([999, 1000, 1001, 2002].map(|offset| place(&sample, 1000, offset)), [999, 619, 0, 0]);
    }

    #[test]
    fn jumps_breaks_and_loops() {
        let blank = effect(0, 0);
        let plain = [blank; 3];
        let orders = |cells: &[OrpheusCell]| song(&[cells, &plain, &plain], OrpheusEnvelope::default());
        assert_eq!(way(orders(&[effect(BREAK, 2)]), 3), [(0, 0), (1, 2), (2, 0)]);
        // Past the end of the pattern, on to the one after it.
        assert_eq!(way(orders(&[effect(BREAK, 0x10)]), 2), [(0, 0), (2, 0)]);
        assert_eq!(way(orders(&[effect(JUMP, 2), blank]), 2), [(0, 0), (2, 0)]);
        // A break goes on from where a jump leads.
        assert_eq!(way(orders(&[cell(NONE, 0, (JUMP, 1), (BREAK, 1))]), 2), [(0, 0), (2, 1)]);
        assert_eq!(way(orders(&[effect(EXTENDED, 0xA0), blank, effect(EXTENDED, 0xA2)]), 10), [
            (0, 0), (0, 1), (0, 2), (0, 0), (0, 1), (0, 2), (0, 0), (0, 1), (0, 2), (1, 0),
        ]);
    }

    #[test]
    fn a_row_repeats_without_its_note() {
        let mut player = player(&[cell(0x40, 1, (EXTENDED, 0xB1), (VOLUME_SLIDE, 1)), effect(0, 0)]);
        assert_eq!(watch(&mut player, 9, |state| state.volume), [60, 59, 58, 57, 57, 56, 55, 54, 54]);
        assert_eq!((player.row, player.tick_heard), (1, 0));
    }

    #[test]
    fn speed_0_stops_and_the_end_starts_over() {
        assert_eq!(way(song(&[&[middle(), effect(SPEED, 0), middle()]], OrpheusEnvelope::default()), 4)[..2], [(0, 0), (0, 1)]);
        let mut player = player(&[effect(SPEED, 2), effect(MASTER, 9)]);
        player.set_repeat(true);
        watch(&mut player, 4, |_| ());
        assert_eq!((player.speed, player.orph.master), (2, 9));
        player.channels[0].orph.cell = OrpheusCell::default();
        player.next_tick();
        assert_eq!((player.order, player.row, player.orph.master), (0, 0, 64));
    }

    #[test]
    fn ticks_are_whole() {
        let own = Orpheus::default();
        assert_eq!(tick_seconds(&own, 125) * 44100.0, 882.0);
        assert_eq!((tick_seconds(&own, 128) * 44100.0).round(), 861.0);
        let card = Orpheus { awe32: true, ..own };
        assert_eq!(tick_seconds(&card, 125), 23863.0 / TIMER);
        assert_eq!(tick_seconds(&card, 50), 2.0 * 29829.0 / TIMER);
    }

    #[test]
    fn the_filter_is_the_awe32s() {
        assert_eq!(openness(0), None);
        assert!(openness(1).unwrap() > 130.0 && openness(255).unwrap() < 0.0 && openness(999) == openness(255));
        assert!(needs_awe32([effect(CUTOFF, 0)].iter()) && !needs_awe32([middle(), effect(TREMOR, 1)].iter()));
        let mut state = State { cutoff: 20, ..State::default() };
        state.slide_filter(0x8A);
        assert_eq!((state.cutoff, state.resonance), (0, 10));
    }
}
