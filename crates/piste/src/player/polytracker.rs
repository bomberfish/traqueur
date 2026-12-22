//! Songs PolyTracker saved, played as PolyTracker 2.03 did.
//!
//! It played on a Gravis Ultrasound alone. Its effects are ProTracker's and
//! Scream Tracker's with a few more, but what a row leaves behind, and what
//! wins where two meet, is its own. All of this is from its code.

use super::screamtracker::letter;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{
    Cell, EFFECT_NOTE_SLIDE_DOWN, EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, EFFECT_NOTE_SLIDE_UP, EFFECT_NOTE_SLIDE_UP_RETRIGGER,
    EFFECT_REVERSE_OFFSET, Module, NOTE_CUT, VolCmd,
};
use crate::song::Song;
use crate::wave::Layout;

/// A period times the rate it plays at.
const CLOCK: u32 = 14_317_056;
/// The bottom octave's periods, times the rate of a sample's middle C, over
/// sixteen.
const PERIODS: [u32; 12] = [
    14_317_456, 13_514_608, 12_745_212, 12_042_720, 11_340_228, 10_704_640,
    10_102_504, 9_533_820, 8_998_588, 8_496_808, 8_028_480, 7_576_878,
];
/// The rates `E5x` picks from.
const TUNINGS: [u32; 16] = [
    7895, 7941, 7985, 8046, 8107, 8169, 8232, 8280, 8363, 8413, 8463, 8529, 8581, 8651, 8723, 8757,
];
/// The card's rates for up to 14 voices, and for 15, 16 and so on.
const CARD_RATES: [u32; 19] = [
    44_100, 41_160, 38_587, 36_317, 34_300, 32_494, 30_870, 29_400, 28_063, 26_843,
    25_725, 24_696, 23_746, 22_866, 22_050, 21_289, 20_580, 19_916, 19_293,
];
const FEWEST_VOICES: usize = 14;

/// The card's volume for each of its own: four bits of exponent and four of
/// mantissa, all that is left once the ramp that sets them ends.
const VOLUMES: [u8; 65] = [
    0x4E, 0x9E, 0xAB, 0xB3, 0xB8, 0xBD, 0xC0, 0xC4, 0xC6, 0xC9, 0xCB, 0xCD, 0xCE, 0xD0, 0xD2, 0xD3,
    0xD4, 0xD5, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDC, 0xDD, 0xDE, 0xDF, 0xE0, 0xE0, 0xE1, 0xE2,
    0xE2, 0xE3, 0xE3, 0xE4, 0xE5, 0xE5, 0xE6, 0xE6, 0xE7, 0xE7, 0xE8, 0xE8, 0xE9, 0xE9, 0xEA, 0xEA,
    0xEA, 0xEB, 0xEB, 0xEC, 0xEC, 0xEC, 0xED, 0xED, 0xEE, 0xEE, 0xEE, 0xEF, 0xEF, 0xEF, 0xF0, 0xF0,
    0xF0,
];
/// How much of that a ramp goes through in a frame of the card's, in 16ths.
const RAMP: f32 = 63.0;
/// What the PC takes to start a voice, in seconds, but for the ramp: some
/// fifty visits to the card's ports. (Fitted to recordings.)
const START: f64 = 30e-6;
const LOUDEST: u8 = 64;
const ROWS: usize = 64;

/// The PC's timer interrupts it 150 times a second, and a tick begins with
/// the first interrupt after it is due.
const INTERRUPTS: f64 = 1_193_182.0 / 7954.0;

const SINE: [i16; 64] = [
    0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253,
    255, 253, 250, 244, 235, 224, 212, 197, 180, 161, 141, 120, 97, 74, 49, 24,
    0, -25, -50, -75, -98, -121, -142, -162, -181, -198, -213, -225, -236, -245, -251, -254,
    -255, -254, -251, -245, -236, -225, -213, -198, -181, -162, -142, -121, -98, -75, -50, -25,
];
const RANDOM: [i16; 64] = [
    195, 10, -221, -22, 191, 166, 33, 253, -30, 174, 51, 198, -247, 44, -161, 212,
    174, 82, 43, -207, -49, 198, -56, -17, -169, -151, 181, -210, 5, 155, -21, -90,
    212, 11, 130, -85, -27, -8, -36, 185, -28, 252, 75, -133, -13, 84, 57, 81,
    15, 166, -46, 91, -6, -180, -217, 254, 163, 27, 223, -17, 13, -88, -172, -72,
];

/// Where the song is, and what all channels share.
#[derive(Clone, Debug)]
pub(super) struct Clock {
    /// How far into the next tick it is, in 65536ths.
    phase: u32,
    /// The part of a frame left over.
    carry: f64,
    /// The main volume, and that of the tick before.
    main: u8,
    main_before: u8,
    /// How often the row is to be played again.
    again: u8,
    repeated: bool,
    /// The row after this one, 0 at the pattern's end or after a break.
    coming: usize,
    /// All channels share one pattern loop.
    loop_row: usize,
    loop_left: u8,
    looping: bool,
    /// Frames spent on the tick so far, and whether any voice waits for them.
    spent: f64,
    waiting: bool,
}

impl Default for Clock {
    fn default() -> Clock {
        Clock {
            phase: 0, carry: 0.0, main: LOUDEST, main_before: LOUDEST, again: 0, repeated: false, coming: 0,
            loop_row: 0, loop_left: 0, looping: false, spent: 0.0, waiting: false,
        }
    }
}

/// The two digits of a vibrato or tremolo, and its place in its wave.
#[derive(Clone, Copy, Debug, Default)]
struct Swing {
    speed: u8,
    depth: u8,
    place: u8,
    wave: u8,
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The note, counting from 1, and the one a portamento goes to.
    note: u8,
    target: u8,
    /// The rate the instrument plays at for a C-4.
    rate: u32,
    period: u16,
    /// The period a vibrato swings about.
    base: u16,
    volume: u8,
    /// The volume a tremolo swings about.
    level: u8,
    /// Where in the sample a note starts, in bytes.
    offset: u32,
    backwards: bool,
    effect: u8,
    argument: u8,
    slide: u8,
    glide: u16,
    volume_slide: u8,
    vibrato: Swing,
    tremolo: Swing,
    /// An arpeggio's notes, counting from 0, and which is next.
    chord: [u8; 3],
    step: u8,
    /// Ticks between retriggers, those left, and what each does to the volume.
    every: u8,
    left: u8,
    change: u8,
    cut: u8,
    delayed: bool,
    delay: u8,
    /// A note slide's ticks to a step, those left, and semitones to a step.
    pace: u8,
    wait: u8,
    stride: u8,
    pan: u8,
    pan_before: u8,
    /// What the card is to be told at the end of the tick.
    tell_volume: bool,
    tell_pitch: bool,
    start: bool,
    stop: bool,
    /// What the card was told last.
    card_volume: u8,
    /// (0 only before its first note.)
    register: u8,
    card_period: u16,
    card_pan: u8,
}

/// Whether PolyTracker saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.type_name == "ptm"
}

/// A note's period, counting from 0, for a sample that plays its C-4 at `rate`.
fn period(note: u8, rate: u32) -> u16 {
    ((PERIODS[(note % 12) as usize] << 4) >> (note / 12)).checked_div(rate).unwrap_or(0) as u16
}

/// How far a note goes through its sample to a frame of the card's, in 512ths.
fn card_step(period: u16, card_rate: u32) -> u32 {
    let hertz = ((CLOCK / period.max(1) as u32) as u64) << 9;
    let (whole, rest) = (hertz / card_rate as u64, hertz % card_rate as u64);
    // (Meant to round, it only does for the very lowest.)
    (whole + (rest >= hertz >> 1) as u64) as u32 & 0x7FFF
}

fn card_level(volume: u8) -> f32 {
    if volume == 0 {
        return 0.0;
    }
    let register = VOLUMES[volume.min(LOUDEST) as usize];
    (16 + (register & 15)) as f32 / 16.0 * ((register >> 4) as f32 - 15.0).exp2()
}

/// How far a tempo goes towards a tick with each interrupt, in 65536ths.
fn pace(tempo: u32) -> u32 {
    ((0x00AE_C33E * tempo as u64) >> 16) as u32
}

/// Digits left at 0 keep the ones before.
fn digits(argument: u8, high: &mut u8, low: &mut u8) {
    if argument >> 4 != 0 {
        *high = argument >> 4;
    }
    if argument & 15 != 0 {
        *low = argument & 15;
    }
}

impl Swing {
    /// Moves on and returns the wave there times the depth and `scale`.
    fn step(&mut self, scale: i32) -> i32 {
        self.place = (self.place + self.speed) & 63;
        let at = self.place as usize;
        let wave = match self.wave {
            0 => SINE[at] as i32,
            1 => at as i32 * 8 - 256,
            2 => if at < 32 { 256 } else { 0 },
            _ => RANDOM[at] as i32,
        };
        (wave * self.depth as i32 * scale) >> 7
    }
}

impl State {
    fn pitch(&mut self, period: u16) {
        self.period = period;
        self.tell_pitch = true;
    }

    fn move_to(&mut self, period: u16) {
        self.base = period;
        self.pitch(period);
    }

    fn set_volume(&mut self, volume: u8) {
        (self.volume, self.level) = (volume, volume);
        self.tell_volume = true;
    }

    fn portamento(&mut self, first: bool, up: bool) {
        if self.argument != 0 {
            self.slide = self.argument;
        }
        // From 0xE0 they are for the first tick alone.
        let (on_first, amount) = match self.slide {
            0xF0.. => (true, (self.slide & 15) as u16 * 4),
            0xE0.. => (true, (self.slide & 15) as u16),
            slide => (false, slide as u16 * 4),
        };
        if first == on_first {
            self.move_to(if up { self.period.wrapping_sub(amount) } else { self.period.wrapping_add(amount) });
        }
    }

    fn glide(&mut self, first: bool) {
        if first {
            return;
        }
        let target = period(self.target.wrapping_sub(1), self.rate);
        let now = self.period;
        if target < now {
            self.move_to(now.saturating_sub(self.glide).max(target));
        } else if target > now {
            self.move_to(now.saturating_add(self.glide).min(target));
        }
    }

    fn vibrate(&mut self, scale: i32) {
        let swing = self.vibrato.step(scale);
        self.pitch(self.base.wrapping_add(swing as u16));
    }

    /// A volume slide. Returns whether what goes with it, a portamento or a
    /// vibrato, has its turn too.
    fn slide_volume(&mut self, first: bool) -> bool {
        if self.argument != 0 {
            self.volume_slide = self.argument;
        }
        let (up, down) = (self.volume_slide >> 4, self.volume_slide & 15);
        let fine = (down == 15 && up != 0) || (up == 15 && down != 0);
        if fine && !first {
            return true;
        }
        if !fine && first {
            return false;
        }
        let rises = if fine { down == 15 } else { up != 0 };
        self.set_volume(if rises { self.volume.saturating_add(up).min(LOUDEST) } else { self.volume.saturating_sub(down) });
        true
    }

    fn arpeggiate(&mut self, first: bool) {
        if first {
            let base = self.note.wrapping_sub(1);
            self.chord = [base, base.wrapping_add(self.argument >> 4), base.wrapping_add(self.argument & 15)];
            self.step = 0;
        }
        self.pitch(period(self.chord[self.step as usize % 3], self.rate));
        self.step = (self.step + 1) % 3;
    }

    /// A retrigger every so many ticks, counted over rows. Returns whether
    /// one is due.
    fn retrigger(&mut self) -> bool {
        self.left = self.left.wrapping_sub(1);
        if self.left != 0 {
            return false;
        }
        self.left = self.every;
        self.offset = 0;
        self.start = true;
        true
    }

    fn change_volume(&mut self) {
        let volume = self.volume;
        self.volume = match self.change {
            0 | 8 => return,
            6 => (volume << 1) / 3,
            7 => volume >> 1,
            14 => volume.wrapping_mul(3) >> 1,
            15 => volume << 1,
            // (Not in doubling steps, as elsewhere.)
            less @ 1..=5 => volume.wrapping_sub(less),
            more => volume.wrapping_add(more & 7),
        };
        self.tell_volume = true;
    }

    fn slide_note(&mut self, first: bool, up: bool, again: bool) {
        if first {
            digits(self.argument, &mut self.pace, &mut self.stride);
            self.wait = self.pace;
        }
        self.wait = self.wait.wrapping_sub(1);
        if self.wait != 0 {
            return;
        }
        self.wait = self.pace;
        self.note = if up { self.note.wrapping_add(self.stride) } else { self.note.wrapping_sub(self.stride) };
        // (It forgets that its notes count from 1, and plays the one above.)
        self.pitch(period(self.note, self.rate));
        self.start |= again;
    }
}

impl Player {
    /// Plays a tick and returns how many frames it is.
    pub(super) fn poly_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            self.poly.repeated = false;
            self.poly.coming = if self.next_order == self.order { self.next_row } else { 0 };
        }
        for state in &mut self.channels {
            let now = &mut state.poly;
            if now.pan != now.pan_before {
                now.pan_before = now.pan;
                now.card_pan = now.pan & 15;
            }
        }
        self.poly.spent = 0.0;
        // A voice that goes on changes its pitch when the card is told of its
        // channel, after the notes of those before it.
        let mut turns = Vec::with_capacity(self.channels.len());
        for channel in 0..self.channels.len() {
            self.poly_effect(song, channel);
            turns.push(self.poly.spent as u32);
            self.poly_tell(song, channel);
        }
        self.poly.main_before = self.poly.main;
        self.update_voices_by_turns(song, &turns);
        self.poly_wait();

        let step = pace(self.tempo).max(1);
        let interrupts = (65_536 - self.poly.phase).div_ceil(step).max(1);
        self.poly.phase = (self.poly.phase + interrupts * step) & 0xFFFF;
        let exact = interrupts as f64 / INTERRUPTS * self.rate as f64 / self.tempo_factor + self.poly.carry;
        let whole = exact.floor().max(1.0);
        self.poly.carry = exact - whole;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;

        self.tick_heard = self.tick;
        self.tick += 1;
        if self.tick >= self.speed {
            self.tick = 0;
            self.poly.repeated = self.poly.again > 0;
            self.poly.again = self.poly.again.saturating_sub(1);
            self.row_done = !self.poly.repeated;
        }
        whole as u32
    }

    pub(super) fn poly_reset(&mut self, module: &Module) {
        // (The first tick is played with a step already counted.)
        self.poly = Clock { phase: pace(module.initial_tempo), ..Clock::default() };
        for (state, setting) in self.channels.iter_mut().zip(&module.channel_settings) {
            let pan = setting.pan / 17;
            state.poly = State { pan, pan_before: pan, card_pan: pan, ..State::default() };
        }
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn poly_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        let state = &mut self.channels[channel];
        state.cell = cell;
        let now = &mut state.poly;
        (now.tell_volume, now.tell_pitch, now.start, now.stop) = (false, false, false, false);
        if cell.instrument != 0 {
            state.instrument = cell.instrument as usize;
            state.sample = state.instrument - 1;
            let sample = song.module.samples.get(state.sample);
            now.offset = 0;
            now.set_volume(sample.map_or(0, |sample| sample.volume));
            now.rate = sample.map_or(0, |sample| sample.c5_speed / 2);
            if now.note == 0 {
                now.period = period(1, now.rate);
            }
        }
        if cell.effect == letter(b'G') || cell.effect == letter(b'L') {
            if cell.note != 0 {
                now.target = cell.note;
            }
        } else if cell.note == NOTE_CUT {
            now.stop = true;
        } else if cell.note != 0 {
            (now.note, now.target) = (cell.note, cell.note);
            state.pattern_note = cell.note;
            now.period = period(cell.note - 1, now.rate);
            now.base = now.period;
            now.offset = 0;
            now.start = true;
        }
        if cell.vol_cmd == VolCmd::Volume {
            now.set_volume(cell.vol.min(LOUDEST));
        }
        // The row after a vibrato starts from the pitch before it.
        let vibrates = |effect: u8| effect == letter(b'H') || effect == letter(b'K');
        if vibrates(now.effect) && !vibrates(cell.effect) {
            now.pitch(now.base);
        }
        (now.effect, now.argument) = (cell.effect, cell.param);
        if cell.effect == letter(b'S') && cell.param >> 4 == 0xD {
            // A note that is to come silences the one before at once.
            (now.tell_volume, now.tell_pitch, now.start, now.stop) = (false, false, false, true);
        }
    }

    /// A tick of a channel's effect.
    fn poly_effect(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let first = self.tick == 0;
        let state = &mut self.channels[channel];
        let now = &mut state.poly;
        if !first || self.poly.repeated {
            (now.tell_volume, now.tell_pitch, now.start, now.stop) = (false, false, false, false);
        }
        let argument = now.argument;
        const BESIDE: u8 = b'@';
        match now.effect {
            EFFECT_NOTE_SLIDE_UP => now.slide_note(first, true, false),
            EFFECT_NOTE_SLIDE_DOWN => now.slide_note(first, false, false),
            EFFECT_NOTE_SLIDE_UP_RETRIGGER => now.slide_note(first, true, true),
            EFFECT_NOTE_SLIDE_DOWN_RETRIGGER => now.slide_note(first, false, true),
            EFFECT_REVERSE_OFFSET => {
                // (Bytes, as offsets are.)
                let wide = module.samples.get(state.sample).is_some_and(|sample| sample.bits16);
                let length = song.sample_frames(state.sample).saturating_mul(1 + wide as u32);
                let now = &mut state.poly;
                now.offset = length.saturating_sub(argument as u32 * 256);
                (now.backwards, now.start) = (true, true);
            }
            effect => match effect.wrapping_add(BESIDE) {
                b'J' if argument != 0 => now.arpeggiate(first),
                b'F' => now.portamento(first, true),
                b'E' => now.portamento(first, false),
                b'G' => {
                    if argument != 0 {
                        now.glide = argument as u16 * 4;
                    }
                    now.glide(first);
                }
                b'H' => {
                    digits(argument, &mut now.vibrato.speed, &mut now.vibrato.depth);
                    now.vibrate(4);
                }
                b'U' => {
                    digits(argument, &mut now.vibrato.speed, &mut now.vibrato.depth);
                    now.vibrate(1);
                }
                b'D' => {
                    now.slide_volume(first);
                }
                b'L' => {
                    if now.slide_volume(first) {
                        now.glide(first);
                    }
                }
                b'K' => {
                    if now.slide_volume(first) {
                        now.vibrate(4);
                    }
                }
                b'R' => {
                    digits(argument, &mut now.tremolo.speed, &mut now.tremolo.depth);
                    let swing = now.tremolo.step(1);
                    now.volume = now.level.wrapping_add(swing as u8);
                    now.tell_volume = true;
                }
                b'O' if first => {
                    now.offset = argument as u32 * 256;
                    now.start = true;
                }
                b'Q' => {
                    if first && argument != 0 {
                        (now.every, now.left, now.change) = (argument & 15, argument & 15, argument >> 4);
                    }
                    if now.retrigger() {
                        now.change_volume();
                    }
                }
                b'S' => self.poly_extended(channel, first, argument),
                b'V' => self.poly.main = (argument / 2).min(LOUDEST),
                b'A' if first && argument != 0 => self.speed = argument as u32,
                b'T' if first => self.tempo = argument as u32,
                b'B' if (argument as usize) < module.orders.len() => self.poly_go(argument as usize, 0),
                // (Nowhere to go from the pattern's last row, or after
                // another break.)
                b'C' if first && self.poly.coming != 0 => {
                    self.poly.coming = 0;
                    let order = self.order + 1;
                    self.poly_go(if order < module.orders.len() { order } else { 0 }, argument as usize);
                }
                _ => {}
            },
        }
    }

    fn poly_go(&mut self, order: usize, row: usize) {
        (self.next_order, self.next_row, self.broke) = (order, row, true);
    }

    /// What were ProTracker's `E` effects.
    fn poly_extended(&mut self, channel: usize, first: bool, argument: u8) {
        let now = &mut self.channels[channel].poly;
        let low = argument & 15;
        match argument >> 4 {
            2 => {
                now.rate = TUNINGS[(low ^ 8) as usize];
                // (The note above, for the same reason as a note slide's.)
                now.pitch(period(now.note, now.rate));
            }
            3 => now.vibrato.wave = low & 3,
            4 => now.tremolo.wave = low & 3,
            8 if first => (now.pan, now.card_pan) = (low, low),
            0xB if first => {
                if low == 0 {
                    self.poly.loop_row = self.row;
                    return;
                }
                if self.poly.looping {
                    self.poly.loop_left = self.poly.loop_left.wrapping_sub(1);
                    self.poly.looping = self.poly.loop_left != 0;
                } else {
                    (self.poly.loop_left, self.poly.looping) = (low, true);
                }
                // (Kept where the search for the song's end looks for it.)
                self.channels[0].loop_count = self.poly.loop_left as u32;
                if self.poly.looping {
                    // On the pattern's last row, it goes to the next one's.
                    let next = self.order + (self.row + 1 >= ROWS) as usize;
                    self.poly_go(if next < self.song.module.orders.len() { next } else { 0 }, self.poly.loop_row);
                }
            }
            0xC if first => now.cut = low,
            0xC if now.cut != 0 => {
                now.cut -= 1;
                if now.cut == 0 {
                    now.volume = 0;
                    now.tell_volume = true;
                }
            }
            0xD => {
                if first {
                    (now.delayed, now.delay) = (true, low);
                    (now.tell_volume, now.tell_pitch, now.start, now.stop) = (false, false, false, true);
                }
                // (The first tick counts, so 0 and 1 are no delay at all.)
                if now.delayed {
                    now.delay = now.delay.saturating_sub(1);
                    if now.delay == 0 {
                        (now.delayed, now.start, now.stop) = (false, true, false);
                    }
                }
            }
            0xE if first && !self.poly.repeated => self.poly.again = low,
            _ => {}
        }
    }

    /// Tells the card what has changed, or starts a voice.
    fn poly_tell(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let state = &mut self.channels[channel];
        let wide = module.samples.get(state.sample).is_some_and(|sample| sample.bits16);
        let now = &mut state.poly;
        // (A volume below nothing has come round to 0xC0 or more.)
        if now.volume > LOUDEST {
            now.volume = if now.volume < 0xC0 { LOUDEST } else { 0 };
        }
        let heard = ((now.volume as u32 * self.poly.main as u32) >> 6) as u8;
        let backwards = std::mem::take(&mut now.backwards);
        if now.stop {
            self.voices[channel].wait = self.poly.spent as u32;
            self.displace(module, channel);
            return;
        }
        if now.start {
            // (With no sample to start, the last one goes on.)
            if song.sample_frames(state.sample) > 0 && state.instrument != 0 {
                // It ramps the last note down and waits for that before
                // it goes on, so the more notes start in a tick, the later
                // is the last of them.
                self.voices[channel].wait = self.poly.spent as u32;
                let far = now.register.abs_diff(VOLUMES[0]) as f64 * 16.0 / RAMP as f64;
                // (It is over in the frame after it gets there.)
                self.poly.spent += ((far.ceil() + 1.0) / self.poly_card_rate() + START) * self.rate as f64;
                let now = &mut self.channels[channel].poly;
                now.card_volume = heard;
                now.register = VOLUMES[heard as usize];
                if now.period != 0 {
                    now.card_period = now.period;
                }
                let start = if wide { now.offset / 2 } else { now.offset };
                self.poly_start(song, channel, start, backwards);
            }
        } else if now.tell_volume || self.poly.main != self.poly.main_before {
            // (So a channel to the left of a change of main volume keeps its
            // own until it next changes.)
            now.card_volume = heard;
            now.register = VOLUMES[heard as usize];
        }
        let state = &mut self.channels[channel];
        let now = &mut state.poly;
        if now.tell_pitch && now.period != 0 {
            now.card_period = now.period;
        }
        state.volume = now.volume as i32;
        state.pan = now.card_pan as i32 * 17;
        // (Only for show: the voice steps by the period itself.)
        state.period = -((CLOCK / now.card_period.max(1) as u32) as i32);
    }

    fn poly_start(&mut self, song: &Song, channel: usize, start: u32, backwards: bool) {
        self.displace(&song.module, channel);
        let state = &self.channels[channel];
        let Some(prepared) = song.waves.get(state.sample) else { return };
        let length = song.sample_frames(state.sample) as u32;
        let layout = if backwards && prepared.has_reversed() { Layout::Whole } else { Layout::default() };
        let position = if backwards {
            length.saturating_sub(start).saturating_sub(1)
        } else {
            let wave = &prepared.main;
            match start.checked_sub(wave.loop_end) {
                Some(past) if wave.loops() => wave.loop_start + past % (wave.loop_end - wave.loop_start),
                _ if !wave.loops() && start >= wave.end => return,
                _ => start,
            }
        };
        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample: state.sample,
            pattern_note: state.pattern_note,
            layout,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            ..Voice::default()
        };
        voice.cursor.position = (position as u64) << FRAC_BITS;
        voice.wait = self.poly.spent as u32;
        self.voices[channel] = voice;
    }

    fn poly_voices(&self) -> usize {
        self.song.module.channels.clamp(FEWEST_VOICES, 32)
    }

    fn poly_card_rate(&self) -> f64 {
        44_100.0 * FEWEST_VOICES as f64 / self.poly_voices() as f64
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn poly_increment(&self, voice: &Voice) -> u64 {
        let counted = CARD_RATES[self.poly_voices() - FEWEST_VOICES];
        let step = card_step(self.channels[voice.channel].poly.card_period, counted) as f64 / 512.0;
        (step * self.poly_card_rate() / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// Takes a voice to its new gains the way the card does.
    pub(super) fn poly_ramp(&self, voice: &mut Voice, silenced: bool, gains: (f32, f32)) {
        let to = match self.channels.get(voice.channel) {
            Some(state) if !silenced => VOLUMES[state.poly.card_volume.min(LOUDEST) as usize],
            _ => VOLUMES[0],
        };
        let from = if voice.fresh { VOLUMES[0] } else { voice.volume_set };
        voice.volume_set = to;
        if from == to {
            return;
        }
        // Volumes are 16 of these to a doubling.
        let far = (to as f32 - from as f32) * 16.0;
        let pace = RAMP * (self.poly_card_rate() / self.rate as f64) as f32;
        let quietest = (from as f32 - to as f32) / 16.0;
        let start = if voice.fresh { (gains.0 * quietest.exp2(), gains.1 * quietest.exp2()) } else { (voice.gains.left, voice.gains.right) };
        voice.gains.slide(start, gains, (pace * far.signum() / 256.0).exp2(), (far.abs() / pace).ceil() as u32);
    }

    /// Brings the voices up to date, each channel's pitch some frames into the
    /// tick.
    pub(super) fn update_voices_by_turns(&mut self, song: &Song, turns: &[u32]) {
        let before: Vec<u64> = self.voices.iter_mut().map(|voice| {
            voice.turn = 0;
            voice.coming.take().unwrap_or(voice.cursor.increment)
        }).collect();
        self.update_voices(song);
        for (voice, before) in self.voices.iter_mut().zip(before).take(turns.len()) {
            if voice.active && voice.wait == 0 && voice.late == 0 {
                voice.turn_after(turns[voice.channel], before);
            }
        }
    }

    /// Notes whether any voice waits for its turn.
    pub(super) fn poly_wait(&mut self) {
        // (Many notes at once can take longer than a tick.)
        self.poly.waiting = self.voices.iter().any(|voice| voice.active && (voice.wait > 0 || voice.turn > 0));
    }

    /// How many of some frames there are before a waiting voice's turn.
    pub(super) fn poly_frames_to_start(&self, frames: usize) -> usize {
        if !self.poly.waiting {
            return frames;
        }
        let voices = self.voices.iter().filter(|voice| voice.active);
        let waits = voices.flat_map(|voice| [voice.wait, voice.turn]).filter(|&wait| wait > 0);
        waits.min().map_or(frames, |wait| frames.min(wait as usize))
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn poly_level(&self, channel: usize) -> f32 {
        card_level(self.channels[channel].poly.card_volume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Pattern, Sample};

    const C4: u8 = 49;

    fn cell(note: u8, instrument: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument, effect, param, ..Cell::default() }
    }

    /// A song whose rows are given for each channel, in one pattern or more,
    /// with a sample, a quieter one, an empty one and one in 16 bits.
    fn player(patterns: &[&[&[Cell]]]) -> Player {
        let channels = patterns[0][0].len();
        let mut module = Module::new(Format::It);
        module.type_name = "ptm".into();
        module.channels = channels;
        module.channel_settings = vec![ChannelSetting { pan: 7 * 17, ..ChannelSetting::default() }; channels];
        let sample = Sample { volume: 64, global_volume: 64, c5_speed: 16_726, data: vec![8000; 20_000], ..Sample::default() };
        module.samples = vec![
            sample.clone(),
            Sample { volume: 48, ..sample.clone() },
            Sample { data: Vec::new(), ..sample.clone() },
            Sample { bits16: true, ..sample },
        ];
        module.patterns = patterns
            .iter()
            .map(|rows| {
                let mut cells = rows.concat();
                cells.resize(ROWS * channels, Cell::default());
                Pattern { rows: ROWS, cells }
            })
            .collect();
        module.orders = (0..patterns.len()).map(|order| order as _).collect();
        Player::new(Song::new(module), 48_000)
    }

    /// The first channel after each tick of the first rows.
    fn states(rows: &[Cell]) -> Vec<State> {
        let rows: Vec<&[Cell]> = rows.iter().map(std::slice::from_ref).collect();
        let mut player = player(&[&rows]);
        let mut states = Vec::new();
        for _ in 0..rows.len() * 6 {
            player.skip_tick();
            states.push(player.channels[0].poly);
        }
        states
    }

    /// The orders and rows played, for as long as `most`.
    fn path(patterns: &[&[&[Cell]]], most: usize) -> Vec<(usize, usize)> {
        let mut player = player(patterns);
        let mut path = Vec::new();
        while path.len() < most && player.skip_tick() != 0 {
            let at = (player.order(), player.row());
            if path.last() != Some(&at) {
                path.push(at);
            }
        }
        path
    }

    fn special(param: u8) -> Cell {
        cell(0, 0, letter(b'S'), param)
    }

    #[test]
    fn a_pitch_changes_after_the_notes_before_it() {
        // The second channel's arpeggio goes back to its first note as the
        // first starts another.
        let mut player = player(&[&[
            &[cell(C4, 1, 0, 0), cell(C4, 1, letter(b'J'), 0x37)],
            &[cell(C4, 1, 0, 0), cell(0, 0, letter(b'J'), 0x37)],
        ]]);
        for _ in 0..player.speed {
            assert_ne!(player.skip_tick(), 0);
        }
        player.next_tick();
        let voice = &mut player.voices[1];
        let (now, turn) = (voice.cursor.increment, voice.turn);
        assert!(turn > 0 && voice.coming.is_some_and(|coming| coming < now), "{now} {turn}");
        voice.turn_for(turn as usize);
        assert_eq!(voice.cursor.increment, now);
        voice.turn_for(1);
        assert!(voice.cursor.increment < now);
    }

    #[test]
    fn ticks_wait_for_an_interrupt() {
        // At 125 a tick is three interrupts of 7954 / 1193182 s, bar one in
        // a few hundred; at 200, two or one.
        let mut player = player(&[&[&[cell(C4, 1, 0, 0)], &[cell(0, 0, letter(b'T'), 200)]]]);
        let interrupt = 48_000.0 / INTERRUPTS;
        for tick in 0..12 {
            let frames = player.next_tick() as f64;
            let counted = (frames / interrupt).round();
            assert!((frames - counted * interrupt).abs() <= 1.0, "{frames}");
            assert!(if tick < 6 { counted == 3.0 } else { counted == 1.0 || counted == 2.0 }, "{tick}: {counted}");
        }
    }

    #[test]
    fn periods_are_whole_and_steps_are_512ths() {
        assert_eq!(period(C4 - 1, 8363), 1712);
        assert_eq!(period(C4 - 1, 0), 0);
        assert_eq!(card_step(1712, 44_100), 97);
        assert_eq!(card_level(64), 1.0);
        assert_eq!(card_level(0), 0.0);
        assert!((card_level(32) - 0.5 * 18.0 / 16.0).abs() < 0.07);
    }

    #[test]
    fn a_portamento_s_memory_is_for_both_ways() {
        let states = states(&[cell(C4, 1, letter(b'F'), 2), cell(0, 0, letter(b'E'), 0), cell(0, 0, letter(b'F'), 0xF1)]);
        assert_eq!(states[0].period, 1712);
        assert_eq!(states[5].period, 1712 - 5 * 8);
        assert_eq!(states[11].period, 1712);
        assert_eq!((states[12].period, states[17].period), (1708, 1708));
    }

    #[test]
    fn tunings_and_note_slides_land_a_semitone_high() {
        let states = states(&[cell(C4, 1, letter(b'S'), 0x20), cell(C4, 1, EFFECT_NOTE_SLIDE_UP, 0x32)]);
        assert_eq!(states[0].period, period(C4, 8363));
        assert_eq!(states[6].period, period(C4 - 1, 8363));
        assert_eq!(states[8].period, period(C4 + 2, 8363));
        assert_eq!(states[11].period, period(C4 + 4, 8363));
        assert!(!states[8].start);
    }

    #[test]
    fn retriggers_change_the_volume_in_even_steps() {
        // Less 3, then half as loud again, counted on across rows.
        let states = states(&[cell(C4, 1, letter(b'Q'), 0x34), cell(0, 0, letter(b'Q'), 0xE4)]);
        let volumes: Vec<u8> = states.iter().map(|state| state.volume).collect();
        assert_eq!(volumes, [64, 64, 64, 61, 61, 61, 61, 61, 61, 64, 64, 64]);
        // The volume a tremolo swings about is as it was.
        assert_eq!(states[11].level, 64);
    }

    #[test]
    fn a_delay_s_first_tick_counts() {
        let starts = |param: u8| {
            let states = states(&[cell(C4, 1, letter(b'S'), 0xD0 | param)]);
            states.iter().position(|state| state.start)
        };
        assert_eq!([starts(0), starts(1), starts(3), starts(6), starts(7)], [Some(0), Some(0), Some(2), Some(5), None]);
        // And what sounded stops at once.
        assert!(states(&[cell(C4, 1, letter(b'S'), 0xD3)])[0].stop);
    }

    #[test]
    fn a_change_of_main_volume_misses_the_channels_before_it() {
        let quiet = cell(0, 0, letter(b'V'), 64);
        let note = cell(C4, 1, 0, 0);
        let none = Cell::default();
        let mut player = player(&[&[&[note, none, note], &[none, quiet, none], &[cell(C4, 1, 0, 0), none, none]]]);
        for _ in 0..12 {
            player.skip_tick();
        }
        let volumes = |player: &Player| [0, 2].map(|channel| player.channels[channel].poly.card_volume);
        assert_eq!(volumes(&player), [64, 32]);
        player.skip_tick();
        assert_eq!(volumes(&player), [32, 32]);
    }

    #[test]
    fn an_empty_sample_leaves_the_last_one_sounding() {
        let note = |instrument| cell(C4, instrument, 0, 0);
        let mut player = player(&[&[&[note(1)], &[note(3)], &[cell(NOTE_CUT, 0, 0, 0)]]]);
        for _ in 0..12 {
            player.skip_tick();
        }
        assert!(player.voices[0].active && player.voices[0].sample == 0);
        player.skip_tick();
        assert!(!player.voices[0].active);
    }

    #[test]
    fn offsets_are_in_bytes_and_backwards_from_the_end() {
        let position = |instrument: u8, effect: u8| {
            let mut player = player(&[&[&[cell(C4, instrument, effect, 0x10)]]]);
            player.next_tick();
            (player.voices[0].layout, player.voices[0].cursor.position >> FRAC_BITS)
        };
        assert_eq!(position(1, letter(b'O')), (Layout::Forwards, 4096));
        assert_eq!(position(4, letter(b'O')), (Layout::Forwards, 2048));
        // (The one at that address is the first to play: 4096 from the end.)
        assert_eq!(position(1, EFFECT_REVERSE_OFFSET), (Layout::Whole, 4095));
        assert_eq!(position(4, EFFECT_REVERSE_OFFSET), (Layout::Whole, 2047));
    }

    #[test]
    fn breaks_and_loops_go_where_polytracker_s_go() {
        let (none, note) = (Cell::default(), cell(C4, 1, 0, 0));
        let break_to = |row| cell(0, 0, letter(b'C'), row);
        // In hexadecimal, as it is.
        let one: &[&[Cell]] = &[&[note], &[break_to(0x3E)]];
        assert_eq!(path(&[one, &[&[note]]], 4), [(0, 0), (0, 1), (1, 62), (1, 63)]);
        // None from the last row.
        let mut rows: Vec<&[Cell]> = vec![std::slice::from_ref(&none); ROWS];
        let last = [break_to(9)];
        rows[63] = &last;
        assert_eq!(path(&[&rows, &[&[note]]], 65)[64], (1, 0));
        // A loop on the last row is of the next order.
        let last = [special(0xB1)];
        rows[63] = &last;
        let way = path(&[&rows, &[&[note]]], 66);
        assert_eq!((way[63], way[64], way[65]), ((0, 63), (1, 0), (1, 1)));
        // Two times round, from the row that was marked.
        let (mark, back) = ([special(0xB0)], [special(0xB2)]);
        let looped: &[&[Cell]] = &[&[note], &mark, &back, &[none]];
        let rows: Vec<usize> = path(&[looped], 8).into_iter().map(|(_, row)| row).collect();
        assert_eq!(rows, [0, 1, 2, 1, 2, 1, 2, 3]);
    }

    #[test]
    fn many_notes_at_once_sound_the_same_however_they_are_asked_for() {
        // Their starts take longer than the tick they are on.
        let row = |note: u8| vec![cell(note, 1, 0, 0); 32];
        let rows: Vec<Vec<Cell>> = (0..8).map(|index| row(C4 + index)).collect();
        let mut rows: Vec<&[Cell]> = rows.iter().map(|row| &row[..]).collect();
        let mut fast = vec![Cell::default(); 32];
        fast[0] = cell(0, 0, letter(b'A'), 1);
        rows.insert(0, &fast);
        let mut whole = vec![0.0; 48_000];
        player(&[&rows]).render_interleaved(&mut whole);
        let (mut parts, mut other) = (vec![0.0; 48_000], player(&[&rows]));
        for part in parts.chunks_mut(2 * 37) {
            other.render_interleaved(part);
        }
        assert!(whole.iter().zip(&parts).all(|(one, other)| (one - other).abs() < 1e-3));
    }

    #[test]
    fn seeking_lands_where_playing_would() {
        let rows: Vec<[Cell; 2]> = (0..ROWS as u8)
            .map(|row| {
                let first = match row % 6 {
                    0 => cell(C4 + row % 12, 1 + row % 2, letter(b'H'), 0x48),
                    1 => cell(C4, 4, EFFECT_REVERSE_OFFSET, 0x20),
                    2 => cell(C4 + 3, 1, letter(b'Q'), 0x23),
                    3 => cell(C4 + 5, 2, letter(b'S'), 0xD3),
                    4 => special(0xE1),
                    _ => cell(0, 0, letter(b'T'), 90 + row),
                };
                [first, cell(C4 + row % 7, 1, letter(b'R'), 0x37)]
            })
            .collect();
        let rows: Vec<&[Cell]> = rows.iter().map(|row| &row[..]).collect();
        let mut straight = player(&[&rows]);
        let mut all = vec![0.0; 48_000 * 2 * 4];
        straight.render_interleaved(&mut all);
        for at in [4_801, 31_234, 77_777, 100_003, 150_000] {
            let mut sought = player(&[&rows]);
            sought.seek_exact(at as f64 / 48_000.0);
            let mut part = vec![0.0; 9600];
            sought.render_interleaved(&mut part);
            // (Ramps under way are taken as done, so not the first moments.)
            for index in 400..part.len() {
                let there = all[at * 2 + index];
                assert!((part[index] - there).abs() < 1e-3, "{at} + {}: {} for {there}", index / 2, part[index]);
            }
        }
    }
}
