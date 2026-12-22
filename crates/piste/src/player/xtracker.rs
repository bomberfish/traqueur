//! Songs X-Tracker saved, played as version 1.03 plays them on a Gravis
//! Ultrasound, the card its manual advises.
//!
//! It counts pitch in sixteenths of a semitone and time in quarters of a row a
//! second. A row is one interrupt that reads it and a power of two of them that
//! move its effects, fewer the faster the song goes. A track has three
//! effects at once: on its instrument, on its note and on its volume.

use super::{Player, Voice, TEMPO_UNIT};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, Module, XCell, XTracker};
use crate::song::Song;
use crate::wave::Layout;

/// The PC's timer, in counts a second.
const TIMER: u32 = 1_193_180;
/// The row rate it begins with.
const FIRST_SPEED: u16 = 0x21;
/// How many ticks a row has, as a power of two, by the eighth part of its rate.
const TICKS: [u8; 24] = [6, 5, 4, 4, 3, 3, 3, 3, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 0, 0];
/// The highest pitch a slide reaches.
const HIGHEST: u16 = 107 * 16;
/// Its table of pitches ends here.
const LAST_PITCH: u16 = 108 * 16 + 1;
/// The pitch at which a sample plays at its own rate: C-3.
const MIDDLE: f64 = 592.0;

/// Half a wave, for its vibratos and tremolos.
const SINE: [u8; 128] = [
    0, 6, 13, 19, 25, 31, 37, 44, 50, 56, 62, 68, 74, 80, 86, 92, 98, 103, 109, 115, 120, 126, 131, 136, 142, 147, 152,
    157, 162, 167, 171, 176, 180, 185, 189, 193, 197, 201, 205, 208, 212, 215, 219, 222, 225, 228, 231, 233, 236, 238,
    240, 242, 244, 246, 247, 249, 250, 251, 252, 253, 254, 254, 255, 255, 255, 255, 255, 254, 254, 253, 252, 251, 250,
    249, 247, 246, 244, 242, 240, 238, 236, 233, 231, 228, 225, 222, 219, 215, 212, 208, 205, 201, 197, 193, 189, 185,
    180, 176, 171, 167, 162, 157, 152, 147, 142, 136, 131, 126, 120, 115, 109, 103, 98, 92, 86, 80, 74, 68, 62, 56, 50,
    44, 37, 31, 25, 19, 13, 6,
];

/// The rate it takes the card to play at with 14 voices, 15 and so on to 32.
const CARD_RATES: [u16; 19] = [
    44100, 41160, 38587, 36317, 34300, 32494, 30870, 29400, 28063, 26843, 25725, 24696, 23746, 22866, 22050, 21289,
    20580, 19916, 19293,
];
/// The card's volumes are logarithmic, 256 to a doubling. This is where it
/// leaves a voice it has let go, and where a note comes in from.
const CLOSED: u16 = 0x4F;
/// How much of that its ramps go in a frame.
const RAMP: f32 = 15.0;
/// How long a word to the card or from it takes, in seconds: about what the
/// bus such cards were in gives it.
const WORD: f64 = 1e-6;
/// The words it takes to start a sample, and to let the one before it go.
const STARTING: u32 = 23;
const STOPPING: u32 = 34;
/// The volume, out of 255, that it is given by default to play at.
const MASTER: u32 = 200;

/// The place among a cell's effects, and the number, of the one that turns a
/// sample round.
pub(super) const INVERT: (usize, u8) = (0, 10);
/// The same for the one that lets a sample play on past its loop.
pub(super) const LEAVE_LOOP: (usize, u8) = (0, 2);

/// Whether the song has an effect anywhere.
pub(super) fn uses(song: &XTracker, (place, number): (usize, u8)) -> bool {
    let same = |effect: &Option<(u8, u8)>| effect.is_some_and(|(effect, _)| effect & 15 == number);
    song.patterns.iter().flat_map(|pattern| &pattern.cells).any(|cell| same(&cell.effects[place]))
}

/// The song's time.
#[derive(Clone, Debug)]
pub(super) struct Clock {
    /// Quarters of a row a second, and beats a minute if it goes by those.
    speed: u16,
    beats: u16,
    /// Rows to a beat, in the upper four bits.
    beat: u8,
    /// A row's ticks as a power of two, and those left of this one, the
    /// interrupt that begins the next row included.
    shift: u32,
    left: u32,
    /// Interrupts the next row is put off by.
    wait: u32,
    /// How long an interrupt is, by the PC's timer.
    period: u32,
    carry: f64,
    /// Words it has had with the card in this one.
    busy: u32,
}

impl Default for Clock {
    fn default() -> Clock {
        let mut clock = Clock { speed: 0, beats: 0, beat: 0, shift: 0, left: 1, wait: 0, period: 0, carry: 0.0, busy: 0 };
        clock.set_speed(FIRST_SPEED);
        clock
    }
}

impl Clock {
    fn set_speed(&mut self, speed: u16) {
        self.beats = 0;
        self.pace(speed);
    }

    fn pace(&mut self, speed: u16) {
        self.speed = speed;
        let speed = speed.clamp(4, 256) as u32;
        self.shift = TICKS.get(speed as usize / 8).map_or(0, |shift| *shift as u32);
        self.left = (1 << self.shift) + 1;
        self.period = 4 * TIMER / (speed + (speed << self.shift));
    }

    /// Goes by beats a minute, which take the pattern saying how many rows
    /// make a beat.
    fn set_beats(&mut self, beats: u16) {
        let rows = (self.beat >> 4) as u16;
        self.beats = 0;
        if beats != 0 && rows != 0 {
            self.beats = beats;
            self.pace((beats * rows / 15).min(255));
        }
    }

    /// An effect that is no track's.
    fn command(&mut self, number: u8, parameter: u8) {
        let amount = parameter as u16;
        match number & 7 {
            1 => self.set_speed(amount + 1),
            2 => self.set_beats(amount),
            3 => {
                self.beat = parameter;
                self.set_beats(self.beats);
            }
            4 => self.wait = ((parameter as u32) << self.shift & 0xFFFF) >> 4,
            6 if self.beats != 0 => self.set_beats((self.beats + amount).min(255)),
            6 => self.set_speed((self.speed + amount).min(255)),
            7 if self.beats != 0 => self.set_beats(self.beats.saturating_sub(amount).max(1)),
            7 => self.set_speed(self.speed.saturating_sub(amount).max(1)),
            _ => {}
        }
    }
}

/// What an effect does on each tick, and the numbers it goes by.
#[derive(Clone, Copy, Debug, Default)]
struct Effect {
    /// 0 for nothing.
    number: u8,
    a: u16,
    b: u16,
    c: u16,
}

/// What a row does to the sample besides starting it.
#[derive(Clone, Copy, Debug)]
enum Turn {
    Stop,
    LeaveLoop,
    Around,
    To(u32),
}

/// What it keeps for a track.
#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    instrument: u8,
    /// In sixteenths of a semitone; 0 stands still.
    pitch: u16,
    /// The note a portamento goes to.
    target: u8,
    volume: u8,
    balance: u8,
    /// The last effect on the note and on the volume.
    last: [u8; 2],
    effects: [Effect; 3],
    /// What the card is yet to be told.
    start: bool,
    turn: Option<Turn>,
    pitch_set: bool,
    volume_set: bool,
    balance_set: bool,
    /// What it has been: how far to go in a frame, in 1024ths, and the volume
    /// and balance.
    step: u16,
    heard: u8,
    side: u8,
}

impl Default for State {
    fn default() -> State {
        State {
            instrument: 0, pitch: 0, target: 0, volume: 0, balance: 0, last: [0; 2], effects: [Effect::default(); 3],
            start: false, turn: None, pitch_set: false, volume_set: false, balance_set: false,
            step: 0, heard: 0, side: 0,
        }
    }
}

/// Whether the song is one of its own.
pub(super) fn made(module: &Module) -> bool {
    module.xtracker.is_some()
}

/// How many voices the card plays a song with: the more, the lower its rate.
fn card_voices(module: &Module) -> u8 {
    module.xtracker.as_ref().map_or(0, |song| song.tracks).clamp(14, 32)
}

/// The rate the card plays a song at, which has a fraction the program's own
/// table leaves out.
pub(super) fn card_rate(module: &Module) -> f64 {
    617_400.0 / card_voices(module) as f64
}

/// How far to go through a sample in a frame of the card, in 1024ths.
fn step(pitch: u16, middle: u32, rate: u32) -> u16 {
    let factor = match pitch {
        0 => 0,
        1..=15 => 127,
        _ => (1024.0 * ((pitch.min(LAST_PITCH) as f64 - MIDDLE) / 192.0).exp2()).round() as u64,
    };
    ((((middle as u64) << 10) / rate as u64 * factor) >> 10) as u16
}

/// The card's volume for one of the song's.
fn card_volume(volume: u8) -> u16 {
    match (volume as u32 * (MASTER + 1)) >> 7 {
        0 => 0x300,
        1 => 0x400,
        2 => 0x600,
        level => {
            let place = level.ilog2();
            ((place + 7) << 8 | (level << 8 >> place) & 0xFF) as u16
        }
    }
}

/// The gain of a volume of the card's, that of the song's loudest being 1.
fn gain(volume: u16) -> f32 {
    let plain = |volume: u16| (256 + (volume & 0xFF)) as f32 * ((volume >> 8) as f32).exp2();
    plain(volume) / plain(card_volume(255))
}

/// The part of the step it counts to before a delay is over or a sample starts
/// again, all of them being 256.
fn portion(parameter: u8, shift: u32) -> u16 {
    ((255 / ((parameter >> 4) as u16 + 1) + 1) << 4) >> shift
}

/// How much a slide goes in a tick, in 256ths.
fn slide(parameter: u8, shift: u32) -> u16 {
    ((parameter as u16) << 8) >> shift
}

/// How far a vibrato gets through its wave in a tick: all the way in as many
/// rows as the parameter's upper digit has, and one.
fn swing(parameter: u8, shift: u32) -> u16 {
    ((255 / ((parameter >> 4) as u16 + 1)) * 257) >> shift
}

/// The ticks an on-and-off effect stays off and on, in the upper byte and the
/// lower.
fn gate(parameter: u8, shift: u32) -> u16 {
    let ticks = |digit: u8| (((digit as u16 + 1) << shift) >> 4) & 0xFF;
    ticks(parameter >> 4) << 8 | ticks(parameter & 15)
}

/// The swing of a wave so many 65536ths of the way through, times a depth and
/// over 256. (The shapes are a sine, a saw's tooth and a square.)
fn wave(shape: u8, phase: u16, depth: u8) -> i32 {
    let place = (phase >> 8) as u8;
    let size = match shape {
        0 => (SINE[(place & 0x7F) as usize] as i32 * depth as i32) >> 8,
        1 => ((place << 1) as i32 * depth as i32) >> 8,
        _ => depth as i32,
    };
    if place < 0x80 { size } else { -size }
}

impl Effect {
    /// Counts an on-and-off effect on, and returns whether it is on.
    fn on(&mut self) -> bool {
        let (mut count, mut state) = ((self.c >> 8) as u8, self.c as u8);
        let on = state & 1 != 0;
        let ticks = if on { self.b as u8 } else { (self.b >> 8) as u8 };
        count = count.wrapping_add(1);
        if count >= ticks {
            (count, state) = (0, state.wrapping_add(1));
        }
        self.c = (count as u16) << 8 | state as u16;
        on
    }

    /// Counts a slide on, and returns the whole part of the way it has gone.
    fn slid(&mut self) -> u16 {
        let sum = self.b.wrapping_add(self.a);
        self.b = sum & 0xFF;
        sum >> 8
    }

    /// Counts towards the moment it waits for, and returns whether it is here.
    fn due(&mut self) -> bool {
        self.b = self.b.wrapping_add(self.a);
        self.b >= 256
    }
}

impl State {
    /// Takes the track's part of a row.
    fn begin(&mut self, cell: &XCell, volumes: &[u8], shift: u32) {
        (self.start, self.turn, self.pitch_set, self.volume_set, self.balance_set) = (false, None, false, false, false);
        if let Some(instrument) = cell.instrument {
            self.instrument = instrument;
            self.start_over();
            self.effects[0].a = self.volume as u16;
            self.volume = (instrument as usize).checked_sub(1).and_then(|index| volumes.get(index)).map_or(0, |volume| *volume);
            self.last[1] = 0;
        }
        match cell.note {
            Some(255) => (self.pitch, self.pitch_set) = (0, true),
            Some(note) if note >= 128 => self.target = note & 0x7F,
            Some(note) => {
                self.effects[1].a = self.pitch;
                (self.pitch, self.pitch_set) = (note as u16 * 16, true);
                self.last[0] = 0;
            }
            None => {}
        }
        if let Some(volume) = cell.volume {
            (self.volume, self.volume_set) = (volume, true);
            self.last[1] = 0;
        }
        for effect in &mut self.effects {
            effect.number = 0;
        }
        if let Some((number, parameter)) = cell.effects[0] {
            self.instrument_effect(number & 15, parameter, shift);
        }
        if let Some((number, parameter)) = cell.effects[1] {
            let new = self.last[0] != number;
            self.last[0] = number;
            self.note_effect(number & 15, parameter, new, shift);
        }
        if let Some((number, parameter)) = cell.effects[2] {
            let new = self.last[1] != number;
            self.last[1] = number;
            self.volume_effect(number & 15, parameter, new, shift);
        }
    }

    /// Starts the sample, telling the card everything.
    fn start_over(&mut self) {
        (self.start, self.pitch_set, self.volume_set, self.balance_set) = (true, true, true, true);
    }

    fn instrument_effect(&mut self, number: u8, parameter: u8, shift: u32) {
        match number {
            1 => self.turn = Some(Turn::Stop),
            2 => self.turn = Some(Turn::LeaveLoop),
            3 => {
                // (Beside an instrument, that takes back the volume it had.)
                if self.start {
                    self.volume = self.effects[0].a as u8;
                }
                self.start_over();
            }
            4 | 5 => {
                self.effects[0] = Effect { number, a: portion(parameter, shift), ..Effect::default() };
                self.start &= number == 5;
            }
            6..=9 => {
                self.turn = Some(Turn::To((number as u32 - 6) << 16 | (parameter as u32) << 8));
                self.start_over();
            }
            10 => self.turn = Some(Turn::Around),
            _ => {}
        }
    }

    fn note_effect(&mut self, number: u8, parameter: u8, new: bool, shift: u32) {
        let effect = &mut self.effects[1];
        match number {
            1 => {
                self.pitch = self.pitch.wrapping_add_signed(parameter as i8 as i16);
                self.pitch_set = true;
            }
            // The note waits, the last one sounding on.
            2 if self.pitch_set => {
                let last = effect.a;
                *effect = Effect { number, a: portion(parameter, shift), b: 0, c: self.pitch };
                (self.pitch, self.pitch_set) = (last, false);
            }
            3 => (effect.number, effect.a, effect.b) = (number, parameter as u16, self.pitch),
            4 | 5 => {
                let limit = if number == 4 { HIGHEST } else { 1 };
                *effect = Effect { number, a: slide(parameter, shift), b: 0, c: limit };
            }
            6 => {
                let target = self.target as u16 * 16;
                let number = if target < self.pitch { 5 } else { 4 };
                *effect = Effect { number, a: slide(parameter, shift), b: 0, c: target };
            }
            7 => {
                let (target, now) = (parameter.min(0x6B) + 1, (self.pitch >> 4) as u8);
                let number = if target < now { 14 } else { 7 };
                (effect.number, effect.a, effect.b) = (number, slide(target.abs_diff(now), shift), 0);
            }
            8..=10 => {
                let depth = ((parameter & 15) as u16 + 1) * 2;
                if new {
                    (effect.b, effect.c) = (0, (self.pitch >> 4) << 8);
                }
                effect.c = effect.c & 0xFF00 | depth;
                (effect.number, effect.a) = (number, swing(parameter, shift));
            }
            11 => {
                (effect.number, effect.b) = (number, gate(parameter, shift));
                if new {
                    (effect.a, effect.c) = (self.pitch, 0);
                }
            }
            12 => (effect.number, effect.a, effect.b) = (number, portion(parameter, shift), 0),
            _ => {}
        }
    }

    fn volume_effect(&mut self, number: u8, parameter: u8, new: bool, shift: u32) {
        let effect = &mut self.effects[2];
        match number {
            1 | 2 | 8 | 9 => (effect.number, effect.a, effect.b) = (number, slide(parameter, shift), 0),
            3 => {
                (effect.number, effect.b) = (number, gate(parameter, shift));
                if new {
                    (effect.a, effect.c) = (self.volume as u16, 0);
                }
            }
            4..=6 => {
                // It swings down from the volume, by as much as brings it back
                // up there: the middle is kept, and how far to either side.
                if new {
                    (effect.b, effect.c) = (0x4000, (self.volume as u16) << 8);
                }
                let volume = (effect.c >> 8) as u8;
                let volume = volume.wrapping_add(effect.c as u8) as u16;
                let depth = (volume * ((parameter & 15) as u16 + 1)) >> 5;
                effect.c = (volume - depth) << 8 | depth;
                (effect.number, effect.a) = (number, swing(parameter, shift) << 1);
            }
            7 => (self.balance, self.balance_set) = (parameter, true),
            10 => {
                let depth = ((parameter & 15) as u16 + 1) << 3;
                if new {
                    (effect.b, effect.c) = (0, (self.balance as u16) << 8);
                }
                effect.c = effect.c & 0xFF00 | depth;
                (effect.number, effect.a) = (number, swing(parameter, shift));
            }
            _ => {}
        }
    }

    /// A tick of its effects, with so many of them left in the row.
    fn tick(&mut self, left: u32) {
        (self.start, self.turn, self.pitch_set, self.volume_set, self.balance_set) = (false, None, false, false, false);
        let effect = &mut self.effects[0];
        if effect.number != 0 && effect.due() {
            effect.b &= 0xFF;
            if effect.number == 4 {
                (effect.a, effect.b) = (0, 0);
            }
            self.start_over();
        }
        self.note_tick(left);
        self.volume_tick();
    }

    fn note_tick(&mut self, left: u32) {
        let effect = &mut self.effects[1];
        self.pitch_set |= !matches!(effect.number, 0 | 2 | 12);
        match effect.number {
            2 | 12 => {
                if effect.due() {
                    (effect.a, effect.b) = (0, 0);
                    self.pitch = if effect.number == 2 { effect.c } else { 0 };
                    self.pitch_set = true;
                }
            }
            3 => {
                let above = [0, effect.a & 0xF0, (effect.a & 15) << 4][(left % 3) as usize];
                self.pitch = effect.b.wrapping_add(above);
            }
            4 => {
                self.pitch = self.pitch.wrapping_add(effect.slid());
                if self.pitch >= effect.c {
                    // (What is left of the way it had gone stays.)
                    (self.pitch, effect.a) = (effect.c, 0);
                }
            }
            5 => {
                let way = effect.slid();
                match self.pitch.checked_sub(way) {
                    Some(pitch) if pitch > effect.c => self.pitch = pitch,
                    // Going past nothing, it lands on the way it was to go.
                    past => {
                        self.pitch = if past.is_none() { way } else { effect.c };
                        (effect.a, effect.b) = (0, 0);
                    }
                }
            }
            7 => self.pitch = self.pitch.wrapping_add(effect.slid() << 4) & 0xFFF0,
            14 => self.pitch = self.pitch.wrapping_sub(effect.slid() << 4) & 0xFFF0,
            8..=10 => {
                effect.b = effect.b.wrapping_add(effect.a);
                let middle = (effect.c >> 8) as i32 * 16;
                if let Ok(pitch) = u16::try_from(middle + wave(effect.number - 8, effect.b, effect.c as u8)) {
                    self.pitch = pitch;
                }
            }
            11 => self.pitch = if effect.on() { effect.a } else { 0 },
            _ => {}
        }
    }

    fn volume_tick(&mut self) {
        let effect = &mut self.effects[2];
        match effect.number {
            0 => {}
            1 | 9 => {
                let value = if effect.number == 1 { &mut self.volume } else { &mut self.balance };
                match value.checked_add(effect.slid() as u8) {
                    Some(sum) => *value = sum,
                    None => (*value, effect.a) = (255, 0xFFFF),
                }
            }
            2 | 8 => {
                let (value, least) = if effect.number == 2 { (&mut self.volume, 1) } else { (&mut self.balance, 0) };
                match value.checked_sub(effect.slid() as u8) {
                    Some(rest) => *value = rest,
                    None => (*value, effect.a) = (least, 0),
                }
            }
            3 => self.volume = if effect.on() { effect.a as u8 } else { 1 },
            number => {
                effect.b = effect.b.wrapping_add(effect.a);
                let middle = (effect.c >> 8) as i32;
                let shape = if number == 10 { 0 } else { number - 4 };
                let value = middle + wave(shape, effect.b, effect.c as u8);
                if number == 10 {
                    self.balance = value.clamp(0, 255) as u8;
                } else if value >= 0 {
                    self.volume = value as u8;
                }
            }
        }
        match effect.number {
            0 => {}
            8..=10 => self.balance_set = true,
            _ => self.volume_set = true,
        }
    }
}

impl Player {
    /// Plays an interrupt and returns how many frames it is.
    pub(super) fn xt_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        self.xt.busy = 0;
        if self.row_started {
            if self.xt.left > 1 {
                self.xt.left -= 1;
                let left = self.xt.left - 1;
                for channel in 0..self.xt_tracks(module) {
                    self.channels[channel].xt.tick(left);
                    self.xt_settle(song, channel);
                }
            } else {
                // The next row is put off, all standing as it is.
                self.xt.wait = self.xt.wait.saturating_sub(1);
            }
        } else {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            self.speed = self.xt.left;
            let tempo = (2.5 * TIMER as f64 * TEMPO_UNIT as f64 / self.xt.period as f64) as u32;
            (self.tempo, self.tempo_fraction) = (tempo / TEMPO_UNIT, tempo % TEMPO_UNIT);
        }
        self.update_voices(song);

        self.tick_heard = self.tick;
        self.tick += 1;
        let exact = self.xt.period as f64 / TIMER as f64 * self.rate as f64 / self.tempo_factor + self.xt.carry;
        let whole = exact.floor().max(1.0);
        self.xt.carry = exact - whole;
        self.row_done = self.xt.left == 1 && self.xt.wait == 0;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        whole as u32
    }

    /// How many tracks the pattern playing has.
    fn xt_tracks(&self, module: &Module) -> usize {
        let pattern = module.xtracker.as_ref().and_then(|song| song.patterns.get(self.pattern));
        pattern.map_or(0, |pattern| pattern.tracks as usize).min(self.channels.len())
    }

    /// Takes a track's part of a row, and with the first what is no track's.
    pub(super) fn xt_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        let Some(own) = &song.module.xtracker else { return };
        let Some(pattern) = own.patterns.get(self.pattern) else { return };
        if channel == 0 {
            self.xt.left = (1 << self.xt.shift) + 1;
            if self.row == 0 {
                self.xt.beat = pattern.beat;
                self.xt.set_beats(self.xt.beats);
            }
            if let Some(&(number, parameter)) = pattern.global.get(self.row) {
                self.xt.command(number, parameter);
            }
        }
        let shown = &mut self.channels[channel];
        shown.cell = cell;
        if cell.instrument != 0 {
            shown.instrument = cell.instrument as usize;
            shown.sample = shown.instrument - 1;
        }
        if self.rows_begun <= 1 {
            shown.xt.balance = if channel.is_multiple_of(2) { 255 } else { 0 };
        }
        let tracks = pattern.tracks as usize;
        if channel >= tracks {
            return self.xt_stop(song, channel);
        }
        let cell = pattern.cells.get(self.row * tracks + channel).copied().unwrap_or_default();
        shown.xt.begin(&cell, &own.volumes, self.xt.shift);
        if let Some(note) = cell.note.filter(|note| *note < 128) {
            shown.pattern_note = note.saturating_add(24);
        }
        self.xt_settle(song, channel);
    }

    /// Lets a track's voice go: it stands still while it fades.
    fn xt_stop(&mut self, song: &Song, channel: usize) {
        self.displace(&song.module, channel);
        self.voices[channel] = Voice::default();
    }

    /// Tells the card what has changed.
    fn xt_settle(&mut self, song: &Song, channel: usize) {
        let state = &mut self.channels[channel];
        let now = &mut state.xt;
        let sample = (now.instrument as usize).wrapping_sub(1);
        if now.pitch_set {
            let middle = song.module.samples.get(sample).map_or(0, |sample| sample.c5_speed).min(65535);
            now.step = step(now.pitch, middle, CARD_RATES[card_voices(&song.module) as usize - 14] as u32);
        }
        if now.volume_set {
            now.heard = now.volume;
        }
        if now.balance_set {
            now.side = now.balance;
        }
        let (start, turn) = (now.start, now.turn);
        // (Only for show: the voice goes by the state itself.)
        state.volume = (now.volume as i32 + 2) / 4;
        state.pan = now.balance as i32;
        state.period = 1;
        let note = state.pattern_note;
        // Telling the card takes it a while, so that a track's sample starts a
        // little after those of the tracks before it.
        if start {
            self.xt.busy += STARTING + if self.voices[channel].active { STOPPING } else { 0 };
        }
        let late = self.xt.busy as f64 * WORD * self.rate as f64;
        for (told, words) in [(now.pitch_set, 3), (now.volume_set, 23), (now.balance_set, 11)] {
            self.xt.busy += if told { words } else { 0 };
        }
        if start {
            self.xt_stop(song, channel);
            if song.sample_frames(sample) > 0 {
                self.voices[channel] = Voice {
                    active: true,
                    foreground: true,
                    channel,
                    sample,
                    pattern_note: note,
                    fade: 65536,
                    fresh: true,
                    in_sustain: song.waves[sample].sustain.is_some(),
                    cutoff: 127,
                    ..Voice::default()
                };
            }
        }
        let voice = &mut self.voices[channel];
        let Some(wave) = song.waves.get(voice.sample).filter(|_| voice.active) else { return };
        let wave = wave.wave(voice.in_sustain, voice.layout);
        match turn {
            None => {}
            Some(Turn::Stop) => self.xt_stop(song, channel),
            Some(Turn::LeaveLoop) => voice.in_sustain = false,
            // At its beginning there is nothing the other way.
            Some(Turn::Around) if voice.cursor.position == 0 && !wave.loops() => self.xt_stop(song, channel),
            Some(Turn::Around) => {
                let forwards = voice.layout == Layout::Forwards;
                // Short of its loop and going away from it, it is brought in
                // at the other end, by as much as it was short.
                let (start, end) = ((wave.loop_start as u64) << FRAC_BITS, (wave.loop_end as u64) << FRAC_BITS);
                if forwards && wave.loops() && voice.cursor.position <= start {
                    voice.cursor.position = end - (start - voice.cursor.position) % (end - start);
                }
                self.play_backwards(song, channel, forwards);
            }
            Some(Turn::To(mut frame)) => {
                if wave.loops() && frame >= wave.loop_end {
                    frame = wave.loop_start + (frame - wave.loop_end) % (wave.loop_end - wave.loop_start);
                }
                voice.cursor.position = (frame as u64) << FRAC_BITS;
                if frame >= wave.end {
                    self.xt_stop(song, channel);
                }
            }
        }
        if start && self.voices[channel].active {
            let ahead = (late.ceil() - late) * self.xt_increment(&self.voices[channel]) as f64;
            self.voices[channel].late = late.ceil() as u32;
            self.voices[channel].cursor.position += ahead as u64;
        }
    }

    /// How far a track's voice goes through its sample in a frame. The card
    /// takes 512ths, and holds a voice it has let go where it is.
    pub(super) fn xt_increment(&self, voice: &Voice) -> u64 {
        let step = if voice.foreground { self.channels[voice.channel].xt.step >> 1 } else { 0 };
        let rate = card_rate(&self.song.module) / self.rate as f64 * self.pitch_factor;
        (step as f64 * rate * (1u64 << (FRAC_BITS - 9)) as f64) as u64
    }

    /// How loud a track is, 1 being the loudest.
    pub(super) fn xt_level(&self, channel: usize) -> f32 {
        gain(card_volume(self.channels[channel].xt.heard))
    }

    /// Sends a voice's volume towards where it belongs, as the card's ramps
    /// do, and returns the gains it will come to on either side.
    pub(super) fn xt_gains(&self, voice: &mut Voice, silenced: bool, separation: f32, scale: f32) -> (f32, f32) {
        let state = self.channels[voice.channel].xt;
        let volume = if silenced || !voice.foreground { CLOSED } else { card_volume(state.heard) };
        let balance = if voice.foreground { state.side >> 4 } else { voice.balance.unwrap_or(state.side >> 4) };
        voice.balance = Some(balance);
        let sides = |volume: u16| {
            let side = |balance: u8| {
                let volume = volume.saturating_sub(super::ultrasound::PAN_OFFSETS[balance as usize] as u16);
                gain(volume) * scale
            };
            let (left, right) = (side(balance), side(15 - balance));
            let (middle, apart) = ((left + right) / 2.0, (left - right) / 2.0 * separation);
            ((middle + apart).max(0.0), (middle - apart).max(0.0))
        };
        let gains = if volume == CLOSED { (0.0, 0.0) } else { sides(volume) };
        let speed = RAMP * card_rate(&self.song.module) as f32 / self.rate as f32;
        // Where the last ramp has got to, if it is not there yet.
        let left = if voice.gains.ratio > 0.0 { (voice.gains.ramp as f32 * speed) as u16 } else { 0 };
        let last = voice.card_volume;
        let from = match voice.fresh {
            true => CLOSED,
            false if voice.gains.ratio >= 1.0 => last.saturating_sub(left).max(CLOSED),
            false => last.saturating_add(left).min(0xFFF),
        };
        voice.card_volume = volume;
        // (A voice at the same sixteenth of a doubling is set at once.)
        if self.ramping && (from >> 4 != volume >> 4) && (voice.fresh || last != volume) {
            let distance = volume as f32 - from as f32;
            let ratio = (speed * distance.signum() / 256.0).exp2();
            voice.gains.slide(sides(from), gains, ratio, (distance.abs() / speed).ceil() as u32);
        }
        gains
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Loop, LoopKind, Pattern, Sample, XPattern};

    const RATE: u32 = 48_000;
    /// The effects' places in a cell.
    const ON_INSTRUMENT: usize = 0;
    const ON_NOTE: usize = 1;
    const ON_VOLUME: usize = 2;

    fn note(note: u8) -> XCell {
        XCell { instrument: Some(1), note: Some(note), ..XCell::default() }
    }

    fn with(mut cell: XCell, place: usize, number: u8, parameter: u8) -> XCell {
        cell.effects[place] = Some((number, parameter));
        cell
    }

    /// A song of one track, or of more with the first alone in use.
    fn player(cells: &[XCell], global: &[(u8, u8)], tracks: u8) -> Player {
        let rows = cells.len();
        let mut module = Module::new(Format::S3m);
        module.channels = tracks as usize;
        module.channel_settings = vec![ChannelSetting::default(); tracks as usize];
        let loop_ = Loop { kind: LoopKind::Forward, start: 1000, end: 3000 };
        module.samples =
            vec![Sample { c5_speed: 16384, global_volume: 64, data: vec![8000; 3000], loop_, ..Sample::default() }];
        module.patterns = vec![Pattern { rows, cells: vec![Cell::default(); rows * tracks as usize] }];
        module.orders = vec![0];
        let mut global = global.to_vec();
        global.resize(rows, (0, 0));
        let mut all = vec![XCell::default(); rows * tracks as usize];
        for (row, cell) in cells.iter().enumerate() {
            all[row * tracks as usize] = *cell;
        }
        let pattern = XPattern { tracks, beat: 0x40, global, cells: all };
        module.xtracker = Some(Box::new(XTracker { patterns: vec![pattern], volumes: vec![200], tracks }));
        Player::new(Song::new(module), RATE)
    }

    /// The pitch and the volume after each interrupt.
    fn heard(cells: &[XCell]) -> Vec<(u16, u8)> {
        let mut player = player(cells, &[], 1);
        let mut heard = Vec::new();
        while player.skip_tick() != 0 {
            let state = player.channels[0].xt;
            heard.push((state.pitch, state.volume));
        }
        heard
    }

    /// How long each row is, in frames.
    fn lengths(rows: usize, global: &[(u8, u8)]) -> Vec<u32> {
        let mut player = player(&vec![XCell::default(); rows], global, 1);
        let mut lengths = vec![0; rows];
        loop {
            let frames = player.skip_tick();
            if frames == 0 {
                return lengths;
            }
            lengths[player.row()] += frames;
        }
    }

    /// Whole rows of these speeds were timed from recordings.
    #[test]
    fn a_row_is_four_over_the_speed() {
        // (33 quarter rows a second to begin with, then 60 and 180.)
        let rows = lengths(3, &[(0, 0), (1, 59), (1, 179)]);
        assert!(rows[0].abs_diff(48_000 * 4 / 33) < 6, "{rows:?}");
        assert!(rows[1].abs_diff(48_000 * 4 / 60) < 6, "{rows:?}");
        assert!(rows[2].abs_diff(48_000 * 4 / 180) < 6, "{rows:?}");
        // 120 beats a minute with four rows to each are 8 rows a second.
        assert!(lengths(1, &[(2, 120)])[0].abs_diff(6000) < 6);
        // A row put off by half of one, in sixteenths.
        let rows = lengths(2, &[(4, 8), (0, 0)]);
        assert!(rows[0] > rows[1] * 14 / 10 && rows[0] < rows[1] * 16 / 10, "{rows:?}");
    }

    #[test]
    fn slides_go_their_whole_way_in_a_row() {
        let ticks = heard(&[note(37), with(XCell::default(), ON_NOTE, 4, 32), with(XCell::default(), ON_VOLUME, 2, 40), XCell::default()]);
        let row = ticks.len() / 4;
        assert_eq!(ticks[0], (592, 200));
        assert_eq!(ticks[2 * row - 1], (592 + 32, 200));
        // (Volumes and pitches stay where a slide took them.)
        assert_eq!(ticks[4 * row - 1], (592 + 32, 160));
    }

    #[test]
    fn a_portamento_stops_at_its_note() {
        let to = XCell { note: Some(128 + 39), ..XCell::default() };
        let ticks = heard(&[note(37), with(to, ON_NOTE, 6, 255)]);
        assert_eq!(ticks.last().unwrap().0, 39 * 16);
        assert!(ticks.iter().all(|tick| tick.0 <= 39 * 16));
    }

    #[test]
    fn a_delayed_note_leaves_the_last_one_sounding() {
        let ticks = heard(&[note(37), with(XCell { instrument: None, ..note(49) }, ON_NOTE, 2, 0x10)]);
        let row = ticks.len() / 2;
        assert_eq!((ticks[row].0, ticks[2 * row - 1].0), (37 * 16, 49 * 16));
    }

    #[test]
    fn a_pitch_is_as_coarse_as_the_card() {
        // At 44,100 a second: 16384 * 1024 / 44100 is 380.4, and half of
        // the 380 are 512ths of a frame.
        assert_eq!(step(592, 16384, 44100), 380);
        assert_eq!(step(592 + 192, 16384, 44100), 760);
        assert_eq!(step(0, 16384, 44100), 0);
        // More tracks take the card slower, and so further each time.
        let increment = |tracks| {
            let mut player = player(&[note(37)], &[], tracks);
            player.skip_tick();
            player.voices[0].cursor.increment as f64 / (1u64 << FRAC_BITS) as f64 * RATE as f64
        };
        assert!((increment(1) - 190.0 / 512.0 * 44100.0).abs() < 0.1);
        assert!((increment(32) - (step(592, 16384, 19293) >> 1) as f64 / 512.0 * 617_400.0 / 32.0).abs() < 0.1);
    }

    #[test]
    fn a_sample_turns_around_and_leaves_its_loop() {
        let turned = |number| {
            let mut player = player(&[note(37), with(XCell::default(), ON_INSTRUMENT, number, 0)], &[], 1);
            while player.row() < 1 {
                player.skip_tick();
            }
            player
        };
        assert_eq!(turned(10).voices[0].layout, Layout::Backwards);
        assert_eq!(turned(0).voices[0].layout, Layout::Forwards);
        assert!(!turned(1).voices[0].active);
    }

    #[test]
    fn a_seek_lands_where_playing_would() {
        let cells = [
            with(note(37), ON_NOTE, 8, 0x37), with(note(60), ON_VOLUME, 4, 0x2F),
            with(XCell::default(), ON_INSTRUMENT, 10, 0), with(note(30), ON_INSTRUMENT, 5, 0x20),
        ];
        for frames in [1usize, 777, 6001, 17_500, 20_001] {
            let mut player = self::player(&cells, &[], 3);
            player.set_ramping(false);
            player.seek_exact(frames as f64 / RATE as f64);
            let mut straight = self::player(&cells, &[], 3);
            straight.set_ramping(false);
            straight.render_interleaved(&mut vec![0.0; frames * 2]);
            let (mut a, mut b) = (vec![0.0; 4000], vec![0.0; 4000]);
            player.render_interleaved(&mut a);
            straight.render_interleaved(&mut b);
            assert!(a == b, "{frames}");
        }
    }
}
