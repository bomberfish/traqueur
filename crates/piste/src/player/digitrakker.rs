//! Songs DigiTrakker saved, played as version 3.2 plays them on a Gravis
//! Ultrasound, the only card its versions before 3.0 knew.
//!
//! A cell has two effects at once, each with a memory of its own, and every
//! sample of an instrument its envelopes, fade and vibrato. All of this is
//! from its code.

use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, DCell, DEnvelope, DZone, DigiTrakker, Module};
use crate::song::Song;
use crate::wave::Layout;

/// The notes' periods, from C-0 on. A sample's own rate is a C-4.
const PERIODS: [u16; 120] = [
    54730, 51658, 48759, 46022, 43439, 41001, 38700, 36528, 34477, 32542, 30716, 28992, 27365, 25829, 24379,
    23011, 21719, 20500, 19350, 18264, 17239, 16271, 15358, 14496, 13682, 12914, 12190, 11505, 10860, 10250,
    9675, 9132, 8619, 8136, 7679, 7248, 6841, 6457, 6095, 5753, 5430, 5125, 4837, 4566, 4310, 4068, 3839, 3624,
    3421, 3229, 3047, 2876, 2715, 2563, 2419, 2283, 2155, 2034, 1920, 1812, 1710, 1614, 1524, 1438, 1357, 1281,
    1209, 1141, 1077, 1017, 960, 906, 855, 807, 762, 719, 679, 641, 605, 571, 539, 508, 480, 453, 428, 404,
    381, 360, 339, 320, 302, 285, 269, 254, 240, 226, 214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120,
    113, 107, 101, 95, 90, 85, 80, 76, 71, 67, 64, 60, 57,
];
/// A period times the card's rate over that of its sample, in 1024ths.
const CLOCK: u64 = 0x0035_7400;
/// What an arpeggio makes of a period, for 1 to 15 semitones, in 65536ths.
const ARPEGGIO: [u16; 15] = [
    61852, 58375, 55094, 51997, 49074, 46315, 43712, 41255, 38936, 36747, 34682, 32732, 30892, 29156, 27517,
];
/// What `E5x` makes of a sample's rate, from 8 round to 7, in 65536ths.
const TUNINGS: [u32; 16] = [
    61868, 62229, 62573, 63051, 63529, 64015, 64509, 64885, 65536, 65927, 66319, 66836, 67244, 67792, 68357, 68623,
];
/// Half a wave for vibrato and tremolo, and half of a finer one for an
/// instrument's vibrato.
const SINE: [u8; 32] = [
    0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253,
    255, 253, 250, 244, 235, 224, 212, 197, 180, 161, 141, 120, 97, 74, 49, 24,
];
const FINE_SINE: [u8; 128] = [
    0, 6, 12, 18, 24, 31, 37, 43, 49, 55, 61, 68, 74, 79, 85, 91, 97, 103, 109, 114, 120, 125, 131, 136, 141,
    146, 151, 156, 161, 166, 171, 175, 180, 184, 188, 193, 197, 201, 204, 208, 212, 215, 218, 221, 224, 227,
    230, 233, 235, 237, 240, 242, 244, 245, 247, 248, 250, 251, 252, 253, 253, 254, 254, 254, 254, 254, 254,
    254, 253, 253, 252, 251, 250, 248, 247, 245, 244, 242, 240, 237, 235, 233, 230, 227, 224, 221, 218, 215,
    212, 208, 204, 201, 197, 193, 188, 184, 180, 175, 171, 166, 161, 156, 151, 146, 141, 136, 131, 125, 120,
    114, 109, 103, 97, 91, 85, 79, 74, 68, 61, 55, 49, 43, 37, 31, 24, 18, 12, 6,
];
/// The card's rates for up to 14 voices, and for 15, 16 and so on, as its
/// table has them.
const CARD_RATES: [u32; 19] = [
    44_100, 41_160, 38_587, 36_317, 34_300, 32_494, 30_870, 29_400, 28_063, 26_843,
    25_725, 24_696, 23_746, 22_866, 22_050, 21_289, 20_580, 19_916, 19_293,
];
const FEWEST_VOICES: usize = 14;

/// The PC's timer interrupts it 500 times a second. The first interrupt
/// after a tick is due works it out, the next lets go of the notes that are
/// to start again, and the one after that tells the card the rest.
const INTERRUPTS: f64 = 1_193_182.0 / 2385.0;
/// The master volume it comes with, out of 100, and what makes the steps of
/// the volume table it is worked into, of which there are 512.
const MASTER: u32 = 85;
const VOLUME_STEP: u32 = ((MASTER * 511) << 16) / 25_500;
/// The highest place in that table a voice reaches.
const LOUDEST: u8 = 248;
/// The card's volumes are logarithmic, 256 to a doubling. This is the one it
/// comes to for nothing.
const CLOSED: u16 = 0x700;
/// How much of that its ramps go in a frame of the card's.
const RAMP: f32 = 63.0;

/// How long a word to the card or from it takes, in seconds: about what the
/// bus such cards were in gives it.
const WORD: f64 = 1e-6;
/// The words it takes to tell the card of a channel, its volume at once or
/// by a ramp, and those for a note about to start. Only when it has been
/// through them all does it start the notes, the first channel's first.
const TELLING: u32 = 7;
const RAMPING: u32 = 11;
const PLACING: u32 = 40;
const PASSING: u32 = 1;
const STARTING: u32 = 8;
const RELOOPING: u32 = 10;

const KEY_OFF: u8 = 255;
const VOLUME: usize = 0;
const PANNING: usize = 1;
const FREQUENCY: usize = 2;
/// The effects, those the second column has in place of the first's below 7
/// among them.
const PORTA_UP: u8 = 1;
const PORTA_DOWN: u8 = 2;
const PORTAMENTO: u8 = 3;
const VIBRATO: u8 = 4;
const ARPEGGIATE: u8 = 5;
const LOUDER: u8 = 1;
const QUIETER: u8 = 2;
const RETRIGGER: u8 = 3;
const TREMOLO: u8 = 4;
const TREMOR: u8 = 5;
const SPECIAL: u8 = 14;
/// `E8x`, which changes how a sample loops.
const SAMPLE_STATUS: u8 = 8;

/// Whether some effect takes a sample out of its loop.
pub(super) fn unloops(song: &DigiTrakker) -> bool {
    let unloops = |(number, argument): &(u8, u8)| *number == SPECIAL && argument >> 4 == SAMPLE_STATUS && argument & 1 == 0;
    song.patterns.iter().flatten().any(|cell| cell.effects.iter().any(unloops))
}

/// Where the song is, and what all channels share.
#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    /// How far into the next tick it is, in 2^32ths.
    phase: u32,
    /// The part of a frame left over.
    carry: f64,
    /// Interrupts from telling the card of this tick to the next one, if it
    /// is yet to be told.
    rest: Option<u32>,
    main: u8,
    /// How often the row is to be played again, and whether it is.
    again: u8,
    repeated: bool,
    /// Which of an arpeggio's notes is next.
    step: u8,
    vibrato_wave: u8,
    tremolo_wave: u8,
    /// The row it was on, as its effects leave it, the pattern's last, the
    /// order, and the row a break goes to.
    at: u8,
    last: u8,
    order: usize,
    enter: u8,
    /// A pattern loop goes back to the top.
    top: bool,
    /// The tempo is 0: it never gets to another tick.
    stopped: bool,
}

/// One of a cell's effects: the number, what a repeated row plays it as, the
/// argument, and eight bytes to keep what it needs. What one leaves there
/// the next can come upon.
#[derive(Clone, Copy, Debug, Default)]
struct Column {
    number: u8,
    kept: u8,
    argument: u8,
    bytes: [u8; 8],
}

impl Column {
    fn word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]])
    }

    fn set_word(&mut self, at: usize, word: u16) {
        self.bytes[at..at + 2].copy_from_slice(&word.to_le_bytes());
    }

    /// Counts a byte down, and returns whether that makes it nothing.
    fn count(&mut self, at: usize) -> bool {
        self.bytes[at] = self.bytes[at].wrapping_sub(1);
        self.bytes[at] == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Hold {
    /// Until a key-off, at the point it holds.
    #[default]
    May,
    Does,
    /// The key is off.
    Never,
}

/// Where an envelope is.
#[derive(Clone, Copy, Debug, Default)]
struct Course {
    number: u8,
    hold: Hold,
    next: u8,
    /// Ticks to the next point; 0 for none.
    left: u8,
    /// In 256ths.
    value: u16,
    slope: u16,
}

impl Course {
    fn begin(number: u8) -> Course {
        Course { number, left: 1, ..Course::default() }
    }

    fn tick(&mut self, envelopes: &[DEnvelope]) {
        if self.hold == Hold::Does || self.left == 0 {
            return;
        }
        self.left -= 1;
        if self.left != 0 {
            self.value = self.value.wrapping_add(self.slope);
            return;
        }
        let envelope = envelopes.get(self.number as usize).copied().unwrap_or_default();
        let mut at = self.next;
        if envelope.sustain == Some(at) && self.hold == Hold::May {
            self.hold = Hold::Does;
        }
        if let Some((start, end)) = envelope.loop_
            && at == end
        {
            at = start;
        }
        self.next = at + 1;
        let point = |at: u8| envelope.points.get(at as usize).copied().unwrap_or_default();
        self.value = (point(at).1 as u16) << 8;
        let (ticks, value) = point(at + 1);
        self.left = ticks;
        if ticks != 0 {
            let way = ((value as i32) << 8) - self.value as i32;
            self.slope = (way / ticks as i32) as u16;
        }
    }

    fn value(&self) -> u8 {
        (self.value >> 8) as u8
    }
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The sample the instrument has given it, counting from 0.
    sample: u8,
    /// The one a note has taken up, and the rate that is played at.
    taken: u8,
    rate: u32,
    /// Bytes in to start from.
    offset: u32,
    start: bool,
    /// The sample's loop is let go of, or taken up again.
    looping: bool,
    relooped: bool,
    period: u16,
    /// The period the row brings, 0 for none.
    coming: u16,
    target: u16,
    volume: u8,
    /// The volume before the row or tick.
    before: u8,
    /// How much is left of the fade, what it goes by and what a key-off sets
    /// that to.
    fade: u16,
    fading: u16,
    fadeout: u16,
    /// The instrument's vibrato: its place, how far it has come in, and by
    /// how much it does.
    sway: u8,
    risen: u8,
    rise: u8,
    sway_speed: u8,
    sway_depth: u8,
    sway_wave: u8,
    bend: u16,
    courses: [Course; 3],
    columns: [Column; 2],
    vibrato_place: u8,
    tremolo_place: u8,
    /// The row before a pattern loop's first, 0xFFFF for the one above row 0,
    /// and how often it is still to be played.
    loop_row: u16,
    loop_left: u8,
    /// What an effect without an argument goes by.
    glide: u8,
    vibrato: u8,
    slide: u8,
    volume_slide: u8,
    chord: u8,
    tremolo: u8,
    tremor: u8,
    retrigger: u8,
    pan_slide: u8,
    main_slide: u8,
    balance: u8,
    /// What the card was told: how far to go in a frame, in 1024ths, the
    /// volume the program thinks it set and the one its ramp ends on, and the
    /// balance.
    step: u16,
    told: u16,
    heard: u16,
    side: u8,
}

/// Whether the song is one of its own.
pub(super) fn made(module: &Module) -> bool {
    module.digitrakker.is_some()
}

/// How far a tempo goes towards a tick with each interrupt, in 2^32ths.
fn pace(song: &DigiTrakker, tempo: u8) -> u32 {
    if song.whole_ticks {
        return (((tempo as u64 * 2 / 5) << 32) / 500) as u32;
    }
    (((tempo as u64) << 32) / 1250) as u32
}

/// The card's volume for one of 0 to 511, on a straight scale.
fn card_volume(level: u32) -> u16 {
    let level = level + 1;
    let place = level.ilog2();
    let volume = ((place + 7) << 8 | (level << 8 >> place) & 0xFF) as u16;
    // (A full doubling is a hair short, but for the first.)
    if level > 1 && level.is_power_of_two() { volume - 1 } else { volume }
}

fn channel_volume(level: u8) -> u16 {
    card_volume((level as u32 * VOLUME_STEP) >> 16)
}

/// The gain of a volume of the card's, that of a channel's loudest being 1.
fn gain(volume: u16) -> f32 {
    let plain = |volume: u16| (256 + (volume & 0xFF)) as f32 * ((volume >> 8) as f32).exp2();
    plain(volume) / plain(channel_volume(LOUDEST))
}

/// What a pitch envelope makes of a period, in 65536ths.
fn lift(value: u8) -> u32 {
    (65_536.0 * ((32.0 - (value & 63) as f64) / 64.0).exp2()) as u32
}

/// The period of a note, from 1 on. Past the last it has, the program reads
/// on into its tables for the pitch envelope and for the card's rates.
fn period_of(note: u8) -> u16 {
    let place = (note as usize).saturating_sub(1);
    let past = place.saturating_sub(PERIODS.len());
    match PERIODS.get(place) {
        Some(&period) => period,
        None if past < 128 => (lift(past as u8 / 2) >> (past % 2 * 16)) as u16,
        None => CARD_RATES[past - 128] as u16,
    }
}

/// An argument of 0 stands for the last.
fn recall(memory: &mut u8, argument: u8) -> u8 {
    if argument != 0 {
        *memory = argument;
    }
    *memory
}

/// The same for each of its digits.
fn recall_digits(memory: &mut u8, argument: u8) -> u8 {
    for digit in [0xF0, 0x0F] {
        if argument & digit != 0 {
            *memory = *memory & !digit | argument & digit;
        }
    }
    *memory
}

/// The size of a swing, of which bit 5 of its place says the way.
fn swing(wave: u8, place: u8, depth: u8) -> u16 {
    let size = match wave {
        0 => SINE[(place & 31) as usize],
        1 if place & 32 != 0 => ((place & 31) << 3).wrapping_neg(),
        1 => (place & 31) << 3,
        _ => 255,
    };
    size as u16 * depth as u16
}

/// Slides from 0xE0 up are for the row's first tick alone. The rest of the
/// argument, and whether it is one of the coarser of them.
fn fine(argument: u8) -> Option<u8> {
    match argument {
        0xF0.. => Some((argument & 15) << 2),
        0xE0.. => Some(argument & 15),
        _ => None,
    }
}

impl State {
    /// The period as the row will have it.
    fn pitch(&mut self) -> &mut u16 {
        if self.coming != 0 { &mut self.coming } else { &mut self.period }
    }

    fn set_volume(&mut self, volume: u8) {
        self.volume = volume;
    }

    fn louder(&mut self, by: u8) {
        self.volume = self.volume.saturating_add(by).min(254);
    }

    fn quieter(&mut self, by: u8) {
        self.volume = self.volume.saturating_sub(by);
    }

    /// Takes a cell's note, instrument and volume.
    fn take(&mut self, song: &DigiTrakker, cell: &DCell) {
        if cell.instrument != 0 {
            let zones = song.instruments.get(cell.instrument as usize - 1).map_or(&[][..], |zones| zones);
            // Without a note it is the first sample's.
            let zone = match cell.note {
                0 | KEY_OFF => zones.first(),
                note => zones.iter().find(|zone| zone.highest >= note - 1),
            };
            self.equip(&zone.copied().unwrap_or_default());
        }
        match cell.note {
            0 => {}
            KEY_OFF => {
                for course in &mut self.courses {
                    course.hold = Hold::Never;
                }
                self.fading = self.fadeout;
            }
            note => {
                let period = period_of(note);
                self.coming = period;
                if cell.effects[0].0 == PORTAMENTO {
                    self.target = period;
                } else {
                    self.taken = self.sample;
                    self.rate = song.samples.get(self.taken as usize).map_or(0, |sample| sample.rate);
                    (self.offset, self.start) = (0, true);
                    (self.looping, self.relooped) = (true, false);
                }
            }
        }
        if cell.volume != 0 {
            self.volume = cell.volume - 1;
        }
    }

    fn equip(&mut self, zone: &DZone) {
        self.sample = zone.sample.wrapping_sub(1);
        (self.fadeout, self.fade, self.fading) = (zone.fadeout, 0xFFFF, 0);
        (self.sway_speed, self.sway_depth, self.sway_wave) = (zone.vibrato.rate, zone.vibrato.depth, zone.vibrato.waveform);
        self.rise = 255 / zone.vibrato.sweep.saturating_add(1);
        (self.sway, self.risen) = (0, 0);
        for (kind, course) in self.courses.iter_mut().enumerate() {
            // (Without an envelope they stand still, wide open or halfway.)
            let value = if kind == VOLUME { 0x3F00 } else { 0x2000 };
            course.left = 0;
            course.value = value;
            if let Some(number) = zone.envelopes[kind] {
                *course = Course { value, ..Course::begin(number) };
            }
        }
        if let Some(volume) = zone.volume {
            self.volume = if zone.sample == 0 { 0 } else { volume };
        }
        if let Some(balance) = zone.balance {
            self.balance = balance;
        }
    }

    /// The fade, envelopes and instrument's vibrato on every tick.
    fn progress(&mut self, song: &DigiTrakker) {
        self.fade = self.fade.saturating_sub(self.fading);
        for (course, envelopes) in self.courses.iter_mut().zip(&song.envelopes) {
            course.tick(envelopes);
        }
        self.risen = self.risen.saturating_add(self.rise);
        self.sway = self.sway.wrapping_add(self.sway_speed);
        let below = self.sway & 128 != 0;
        let size = match self.sway_wave {
            0 => FINE_SINE[(self.sway & 127) as usize],
            1 if below => ((self.sway & 127) << 1).wrapping_neg(),
            1 => (self.sway & 127) << 1,
            _ => 255,
        };
        let size = (size as u16 * self.risen as u16) >> 8;
        let bend = (size * self.sway_depth as u16) >> 8;
        self.bend = if below { bend } else { bend.wrapping_neg() };
    }

    /// The balance with its envelope, which swings it as far as the nearer
    /// side is.
    fn side(&self) -> u8 {
        let balance = self.balance & 0x7F;
        let room = 64 - (balance as i32 - 64).abs();
        let swing = self.courses[PANNING].value().wrapping_sub(0x20) as i8 as i32;
        (balance as i32 + ((swing * room) >> 5)) as u8
    }

    /// The volume with everything that is taken off it, 0 to [`LOUDEST`].
    fn level(&self, main: u8) -> u8 {
        let level = (self.volume as u32 * main as u32 * self.fade as u32) >> 22;
        ((level * self.courses[VOLUME].value() as u32) >> 8) as u8
    }

    /// How far to go through the sample in a frame of the card's.
    fn card_step(&self, card_rate: u32) -> u16 {
        let period = (self.period as u64 * lift(self.courses[FREQUENCY].value()) as u64) >> 16;
        let period = period & !0xFFFF | (period as u16).wrapping_add(self.bend) as u64;
        // (What is beyond the card comes out as something it can play.)
        (self.rate as u64 * CLOCK).checked_div(period * card_rate as u64).unwrap_or(0) as u16 & 0xFFFE
    }

    fn vibrate(&mut self, wave: u8, column: &Column) {
        self.vibrato_place = self.vibrato_place.wrapping_add(column.bytes[2]) & 63;
        let size = swing(wave, self.vibrato_place, column.bytes[3]) >> 4;
        let middle = column.word(0);
        self.period = if self.vibrato_place & 32 == 0 { middle.wrapping_add(size) } else { middle.wrapping_sub(size) };
    }

    fn tremble(&mut self, wave: u8, column: &Column) {
        self.tremolo_place = self.tremolo_place.wrapping_add(column.bytes[2]) & 63;
        let size = (swing(wave, self.tremolo_place, column.bytes[3]) >> 5) as u8;
        let middle = column.bytes[0];
        let volume = if self.tremolo_place & 32 == 0 { middle.saturating_add(size) } else { middle.saturating_sub(size).max(1) };
        self.set_volume(volume);
    }

    fn change_volume(&mut self, change: u8) {
        let volume = self.volume as u32;
        match change {
            0 | 8 => {}
            1..=5 => self.quieter(2 << change),
            9..=13 => self.louder(2 << (change & 7)),
            6 => self.volume = (volume * 2 / 3) as u8,
            7 => self.volume = (volume / 2) as u8,
            14 => self.volume = (volume * 3 / 2).min(254) as u8,
            _ => self.volume = (volume * 2).min(254) as u8,
        }
    }
}

/// How many voices the card plays a song with: the more, the lower its rate.
fn card_voices(module: &Module) -> usize {
    module.digitrakker.as_ref().map_or(0, |song| song.channels as usize).clamp(FEWEST_VOICES, 32)
}

/// The rate the card plays a song at, which has a fraction the program's own
/// table leaves out.
pub(super) fn card_rate(module: &Module) -> f64 {
    617_400.0 / card_voices(module) as f64
}

impl Player {
    /// Plays a part of a tick and returns how many frames it is: first up to
    /// where the card is told of it, only notes that are to start again being
    /// let go, then the rest.
    pub(super) fn dt_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        let Some(own) = module.digitrakker.as_deref() else { return 0 };
        let mut turns = Vec::new();
        let interrupts = if let Some(rest) = self.dt.rest.take() {
            turns = self.dt_tell(song);
            self.tick_heard = self.tick;
            self.tick += 1;
            if self.tick >= self.speed {
                self.tick = 0;
                self.dt.repeated = self.dt.again > 0;
                self.dt.again = self.dt.again.saturating_sub(1);
                self.row_done = !self.dt.repeated;
            }
            if self.dt.stopped {
                // It would go on for ever as it is.
                (self.next_order, self.next_row, self.broke, self.row_done) = (module.orders.len(), 0, true, true);
            }
            rest
        } else {
            if self.dt.stopped {
                (self.dt.stopped, self.tempo) = (false, module.initial_tempo);
            }
            if !self.row_started {
                let last = (self.order, self.row, self.pattern);
                self.dt.repeated = false;
                self.dt.step = 0;
                if !self.begin_row(module) {
                    (self.order, self.row, self.pattern) = last;
                    self.ended = true;
                    return 0;
                }
                self.dt_advance(module, own);
            } else if self.tick == 0 {
                self.dt.step = 0;
                for channel in 0..self.dt_channels(own) {
                    self.dt_play_row(own, channel, None);
                }
            } else {
                self.dt.step = (self.dt.step + 1) % 3;
                for channel in 0..self.dt_channels(own) {
                    self.dt_effects(channel);
                }
            }
            for channel in 0..self.dt_channels(own) {
                let state = &mut self.channels[channel];
                state.dt.progress(own);
                if state.dt.start {
                    self.displace(module, channel);
                    let state = &mut self.channels[channel].dt;
                    (state.told, state.heard) = (CLOSED, CLOSED);
                }
            }
            let step = pace(own, self.tempo.min(255) as u8);
            self.dt.stopped = step == 0;
            // (Two seconds and a half, where there is no end to it.)
            let whole = if step == 0 { 1250 } else { ((1u64 << 32) - self.dt.phase as u64).div_ceil(step as u64) as u32 };
            self.dt.phase = self.dt.phase.wrapping_add(whole.wrapping_mul(step));
            self.dt.rest = Some(whole.max(2) - 1);
            1
        };
        self.update_voices_by_turns(song, &turns);
        self.poly_wait();
        let exact = interrupts as f64 / INTERRUPTS * self.rate as f64 / self.tempo_factor + self.dt.carry;
        let frames = exact.floor().max(1.0);
        self.dt.carry = exact - frames;
        self.seconds += frames / self.rate as f64 * self.tempo_factor;
        frames as u32
    }

    fn dt_channels(&self, own: &DigiTrakker) -> usize {
        self.channels.len().min(own.channels as usize)
    }

    pub(super) fn dt_reset(&mut self, module: &Module) {
        let Some(own) = module.digitrakker.as_deref() else { return };
        self.speed = if own.speed == 0 { 256 } else { own.speed as u32 };
        self.tempo = own.tempo as u32;
        // (The program's timer runs all along, so where the first tick falls
        // is chance. This is the middle of what it can be.)
        self.dt = Clock { phase: pace(own, own.tempo) / 2, main: own.main_volume, ..Clock::default() };
        for (state, balance) in self.channels.iter_mut().zip(own.balances) {
            let (told, looping) = (CLOSED, true);
            state.dt = State { balance, loop_row: 0xFFFF, looping, told, heard: told, side: balance >> 3, ..State::default() };
        }
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn dt_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        let Some(own) = song.module.digitrakker.as_deref() else { return };
        if channel == 0 {
            let rows = song.module.patterns[self.pattern].rows;
            (self.dt.at, self.dt.last) = (self.row as u8, (rows.clamp(1, 256) - 1) as u8);
            (self.dt.order, self.dt.top) = (self.order, false);
        }
        let shown = &mut self.channels[channel];
        shown.cell = cell;
        if channel >= own.channels as usize {
            return;
        }
        if cell.instrument != 0 {
            shown.instrument = cell.instrument as usize;
        }
        if (1..=120).contains(&cell.note) {
            shown.pattern_note = cell.note;
        }
        let columns = song.module.channels;
        let cell = own.patterns.get(self.pattern).and_then(|cells| cells.get(self.row * columns + channel));
        self.dt_play_row(own, channel, Some(cell.copied().unwrap_or_default()));
        self.channels[channel].loop_count = self.channels[channel].dt.loop_left as u32;
    }

    /// A row of a channel, with its cell, or for the second time or a later
    /// one without.
    fn dt_play_row(&mut self, own: &DigiTrakker, channel: usize, cell: Option<DCell>) {
        let state = &mut self.channels[channel].dt;
        state.before = state.volume;
        if matches!(state.columns[0].number, VIBRATO | ARPEGGIATE) {
            state.period = state.columns[0].word(0);
        }
        if matches!(state.columns[1].number, TREMOLO | TREMOR) {
            state.volume = state.columns[1].bytes[0];
        }
        match &cell {
            Some(cell) => {
                state.take(own, cell);
                for (column, (number, argument)) in state.columns.iter_mut().zip(cell.effects) {
                    (column.number, column.kept, column.argument) = (number & 15, number & 15, argument);
                }
            }
            None => state.columns.iter_mut().for_each(|column| column.number = column.kept),
        }
        // `EFx` has the rest of its argument in the other column. (A row
        // that is played again looks for it on the row that comes next.)
        let arguments = match cell {
            Some(cell) => cell.effects.map(|(_, argument)| argument),
            None => {
                let pattern = self.song.module.orders.get(self.next_order).map(|pattern| *pattern as usize);
                let cells = pattern.and_then(|pattern| own.patterns.get(pattern));
                let cell = cells.and_then(|cells| cells.get(self.next_row * self.song.module.channels + channel));
                cell.map_or([0; 2], |cell| cell.effects.map(|(_, argument)| argument))
            }
        };
        for place in 0..2 {
            let mut column = self.channels[channel].dt.columns[place];
            if (1..=6).contains(&column.number) {
                let (vibrato, tremolo) = (self.dt.vibrato_wave, self.dt.tremolo_wave);
                let state = &mut self.channels[channel].dt;
                if place == 0 { state.begin_pitch(&mut column, vibrato) } else { state.begin_volume(&mut column, tremolo) }
            } else {
                self.dt_begin(own, channel, &mut column, arguments);
            }
            self.channels[channel].dt.columns[place] = column;
        }
        let state = &mut self.channels[channel].dt;
        if state.coming != 0 {
            state.period = std::mem::take(&mut state.coming);
        }
    }

    /// The effects either column can have, on a row's first tick.
    fn dt_begin(&mut self, own: &DigiTrakker, channel: usize, column: &mut Column, arguments: [u8; 2]) {
        let state = &mut self.channels[channel].dt;
        let argument = column.argument;
        match column.number {
            7 => self.tempo = argument as u32,
            8 => state.balance = argument & 0x7F,
            9 => {
                column.kept = 0;
                let (kind, number) = match argument {
                    0..0x40 => (VOLUME, argument),
                    0x40..0x80 => (PANNING, argument - 0x40),
                    _ => (FREQUENCY, argument - 0x80),
                };
                let value = if kind == VOLUME { 0x3F00 } else { 0x2000 };
                state.courses[kind] = Course { value, ..Course::begin(number) };
            }
            0xB => {
                column.kept = 0;
                self.dt.at = self.dt.last;
                // (To the first place is to go off the end, and so to where
                // the song starts over.)
                let orders = self.song.module.orders.len();
                if (argument as usize) < orders {
                    self.dt.order = (argument as usize).checked_sub(1).unwrap_or(orders - 1);
                }
            }
            0xC => self.dt.main = argument.max(1),
            0xD => {
                column.kept = 0;
                self.dt.at = self.dt.last;
                self.dt.enter = (argument >> 4) * 10 + (argument & 15);
            }
            0xF => self.speed = if argument == 0 { 256 } else { argument as u32 },
            SPECIAL => {
                column.bytes[0] = argument >> 4 << 1;
                self.dt_begin_special(own, channel, column, arguments);
            }
            _ => {}
        }
    }

    fn dt_begin_special(&mut self, own: &DigiTrakker, channel: usize, column: &mut Column, arguments: [u8; 2]) {
        let speed = self.speed;
        let state = &mut self.channels[channel].dt;
        let digit = column.argument & 15;
        match column.argument >> 4 {
            1 | 2 => column.bytes[1] = recall(&mut state.pan_slide, digit),
            4 => self.dt.vibrato_wave = digit & 3,
            5 => {
                let rate = own.samples.get(state.sample as usize).map_or(0, |sample| sample.rate);
                state.rate = ((rate as u64 * TUNINGS[(digit ^ 8) as usize] as u64) >> 16) as u32;
            }
            6 => {
                column.kept = 0;
                if digit == 0 {
                    state.loop_row = (self.dt.at as u16).wrapping_sub(1);
                    return;
                }
                if state.loop_left == 0 {
                    state.loop_left = digit + 1;
                }
                state.loop_left -= 1;
                if state.loop_left != 0 {
                    self.dt.top = state.loop_row == 0xFFFF;
                    self.dt.at = state.loop_row as u8;
                }
            }
            7 => self.dt.tremolo_wave = digit & 3,
            SAMPLE_STATUS => (state.looping, state.relooped) = (digit & 1 != 0, true),
            9 => {
                let every = recall(&mut state.retrigger, digit);
                (column.bytes[1], column.bytes[2]) = (every, every);
                state.start = true;
            }
            0xA | 0xB => column.bytes[1] = recall(&mut state.main_slide, digit),
            0xC => state.begin_cut(column, digit, speed),
            0xD if digit != 0 && state.coming != 0 => {
                // What sounded goes on, at its volume, until then.
                column.set_word(2, std::mem::take(&mut state.coming));
                state.start = false;
                column.bytes[4] = std::mem::replace(&mut state.volume, state.before);
                state.begin_cut(column, digit, speed);
            }
            0xE => {
                self.dt.again = digit;
                column.kept = 0;
            }
            0xF => {
                let end = own.samples.get(state.taken as usize).map_or(0, |sample| sample.end);
                let offset = ((arguments[0] & 15) as u32) << 16 | (arguments[1] as u32) << 8;
                state.offset = if offset < end { offset } else { end.saturating_sub(1) };
                state.start = true;
            }
            _ => {}
        }
    }

    /// Finds the row after this one, as its effects have it.
    fn dt_advance(&mut self, module: &Module, own: &DigiTrakker) {
        (self.next_order, self.next_row) = (self.order, 0);
        self.broke = false;
        if self.dt.top {
            self.next_order = self.dt.order;
            // (A loop back to the top stays in its pattern, whatever jump
            // comes with it, and only what follows is the jump's.)
            self.dt_stay();
            return;
        }
        if self.dt.at < self.dt.last {
            self.next_row = self.dt.at as usize + 1;
            self.dt_stay();
            return;
        }
        let order = self.dt.order + 1;
        self.next_order = if order >= module.orders.len() { module.restart } else { order };
        let pattern = module.orders.get(self.next_order).and_then(|pattern| module.patterns.get(*pattern as usize));
        let last = pattern.map_or(64, |pattern| pattern.rows).max(1) - 1;
        self.next_row = (std::mem::take(&mut self.dt.enter) as usize).min(last);
        self.broke = true;
        for channel in 0..self.dt_channels(own) {
            self.channels[channel].dt.loop_row = 0xFFFF;
        }
    }

    fn dt_stay(&mut self) {
        self.next_order = self.order;
    }

    /// The effects of a channel on the ticks after a row's first.
    fn dt_effects(&mut self, channel: usize) {
        let (vibrato, tremolo, step) = (self.dt.vibrato_wave, self.dt.tremolo_wave, self.dt.step as usize);
        self.channels[channel].dt.before = self.channels[channel].dt.volume;
        for place in 0..2 {
            let state = &mut self.channels[channel].dt;
            let mut column = state.columns[place];
            match (place, column.number) {
                (_, SPECIAL) => {
                    match column.bytes[0] >> 1 {
                        1 => state.balance = state.balance.saturating_sub(column.bytes[1]),
                        2 => state.balance = state.balance.saturating_add(column.bytes[1]).min(127),
                        9 if column.count(2) => {
                            column.bytes[2] = column.bytes[1];
                            state.start = true;
                        }
                        0xA => self.dt.main = self.dt.main.saturating_add(column.bytes[1]),
                        0xB => self.dt.main = self.dt.main.saturating_sub(column.bytes[1]).max(1),
                        0xC if column.count(1) => state.volume = 0,
                        0xD if column.count(1) => {
                            (state.period, state.volume) = (column.word(2), column.bytes[4]);
                            (state.start, state.offset) = (true, 0);
                        }
                        _ => {}
                    }
                }
                (0, PORTA_UP) if state.period != 0 => state.period = state.period.saturating_sub(column.word(0)).max(1),
                (0, PORTA_DOWN) if state.period != 0 => state.period = state.period.saturating_add(column.word(0)),
                (0, PORTAMENTO) if column.word(0) != 0 => {
                    let way = column.word(0);
                    let moved = state.period.wrapping_add(way);
                    let short = if way & 0x8000 == 0 {
                        moved < state.target
                    } else {
                        moved < state.period && moved > state.target
                    };
                    if !short {
                        column.set_word(0, 0);
                    }
                    state.period = if short { moved } else { state.target };
                }
                (0, VIBRATO) => state.vibrate(vibrato, &column),
                (0, ARPEGGIATE) => state.period = column.word(step * 2),
                (1, LOUDER) => state.louder(column.bytes[0]),
                (1, QUIETER) => state.quieter(column.bytes[0]),
                (1, RETRIGGER) if column.count(2) => {
                    column.bytes[2] = column.bytes[1];
                    state.start = true;
                    state.change_volume(column.bytes[3]);
                }
                (1, TREMOLO) => state.tremble(tremolo, &column),
                (1, TREMOR) => {
                    column.bytes[1] = column.bytes[1].wrapping_add(1);
                    let on = column.bytes[1] < column.bytes[2];
                    if !on && column.bytes[1] >= column.bytes[3] {
                        column.bytes[1] = 0;
                    }
                    state.volume = if on || column.bytes[1] == 0 { column.bytes[0] } else { 0 };
                }
                _ => {}
            }
            self.channels[channel].dt.columns[place] = column;
        }
    }

    /// Tells the card where all channels have got to, and starts notes. Gives
    /// how many frames in each channel's turn was.
    fn dt_tell(&mut self, song: &Song) -> Vec<u32> {
        let module = &song.module;
        let Some(own) = module.digitrakker.as_deref() else { return Vec::new() };
        let counted = CARD_RATES[card_voices(module) - FEWEST_VOICES];
        let mut words = 0;
        let mut turns = Vec::with_capacity(self.channels.len());
        for channel in 0..self.dt_channels(own) {
            turns.push((words as f64 * WORD * self.rate as f64) as u32);
            let state = &mut self.channels[channel];
            let now = &mut state.dt;
            let volume = channel_volume(now.level(self.dt.main));
            // A ramp to a volume ends on a whole sixteenth of a doubling. The
            // rest is set when it is asked for again.
            let at_once = volume >> 4 == now.told >> 4;
            now.heard = if at_once { volume } else { volume & 0xFF0 };
            words += if at_once { TELLING } else { RAMPING } + if now.start { PLACING } else { 0 };
            now.told = volume;
            now.step = now.card_step(counted);
            now.side = now.side() >> 3 & 15;
            // (Only for show: the voice goes by the state itself.)
            state.volume = (now.volume as i32 + 2) / 4;
            state.pan = now.balance as i32 * 2;
            state.period = now.period as i32;
            state.sample = now.taken as usize;
        }
        for channel in 0..self.dt_channels(own) {
            let now = &mut self.channels[channel].dt;
            let (start, relooped) = (std::mem::take(&mut now.start), std::mem::take(&mut now.relooped));
            let looping = now.looping;
            words += PASSING + if relooped { RELOOPING } else { 0 };
            if start {
                self.dt_start(song, own, channel, words as f64 * WORD * self.rate as f64);
                words += STARTING;
            }
            if relooped || start {
                self.voices[channel].in_sustain &= looping;
            }
            self.channels[channel].dt.offset = 0;
        }
        turns
    }

    /// Starts a channel's sample, so many frames late.
    fn dt_start(&mut self, song: &Song, own: &DigiTrakker, channel: usize, late: f64) {
        self.displace(&song.module, channel);
        let state = &self.channels[channel];
        let index = state.dt.taken as usize;
        let (Some(prepared), Some(sample)) = (song.waves.get(index), own.samples.get(index)) else { return };
        let frame = state.dt.offset >> sample.bits16 as u32;
        let in_sustain = prepared.sustain.is_some() && state.dt.looping;
        let wave = prepared.wave(in_sustain, Layout::default());
        if song.sample_frames(index) == 0 || (!wave.loops() && frame >= wave.end) {
            return;
        }
        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample: index,
            pattern_note: state.pattern_note,
            fade: 65536,
            fresh: true,
            in_sustain,
            cutoff: 127,
            ..Voice::default()
        };
        voice.late = late.ceil() as u32;
        voice.cursor.position = (frame as u64) << FRAC_BITS;
        voice.cursor.position += ((late.ceil() - late) * self.dt_increment(&voice) as f64) as u64;
        self.voices[channel] = voice;
    }

    /// How far a channel's voice goes through its sample in a frame. The card
    /// takes 512ths.
    pub(super) fn dt_increment(&self, voice: &Voice) -> u64 {
        let step = (self.channels[voice.channel].dt.step >> 1) as f64;
        let rate = card_rate(&self.song.module) / self.rate as f64 * self.pitch_factor;
        (step * rate * (1u64 << (FRAC_BITS - 9)) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn dt_level(&self, channel: usize) -> f32 {
        gain(self.channels[channel].dt.heard)
    }

    /// Sends a voice's volume towards where it belongs, as the card's ramps
    /// do, and returns the gains it will come to on either side.
    pub(super) fn dt_gains(&self, voice: &mut Voice, silenced: bool, separation: f32, scale: f32) -> (f32, f32) {
        let state = self.channels[voice.channel].dt;
        let volume = if voice.dying || !voice.foreground { CLOSED } else { state.heard };
        let balance = if voice.foreground { state.side } else { voice.balance.unwrap_or(state.side) };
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
        let gains = if silenced { (0.0, 0.0) } else { sides(volume) };
        let speed = RAMP * (card_rate(&self.song.module) / self.rate as f64) as f32;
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
        if self.ramping && from >> 4 != volume >> 4 && (voice.fresh || last != volume) && (!silenced || voice.dying) {
            let distance = volume as f32 - from as f32;
            let ratio = (speed * distance.signum() / 256.0).exp2();
            voice.gains.slide(sides(from), gains, ratio, (distance.abs() / speed).ceil() as u32);
        }
        gains
    }
}

impl State {
    /// The first column's own effects, on a row's first tick.
    fn begin_pitch(&mut self, column: &mut Column, wave: u8) {
        let argument = column.argument;
        match column.number {
            PORTA_UP | PORTA_DOWN => {
                let argument = recall(&mut self.slide, argument);
                let Some(amount) = fine(argument) else { return column.set_word(0, argument as u16 * 8) };
                column.number = 0;
                let (up, amount) = (column.kept == PORTA_UP, amount as u16 * 2);
                let pitch = self.pitch();
                if *pitch != 0 {
                    *pitch = if up { pitch.saturating_sub(amount).max(1) } else { pitch.saturating_add(amount) };
                }
            }
            PORTAMENTO => {
                let way = recall(&mut self.glide, argument) as u16 * 8;
                self.coming = 0;
                column.set_word(0, if self.period < self.target { way } else { way.wrapping_neg() });
            }
            VIBRATO => {
                let digits = recall_digits(&mut self.vibrato, argument);
                (column.bytes[2], column.bytes[3]) = (digits >> 4, digits & 15);
                column.set_word(0, *self.pitch());
                self.vibrate(wave, column);
                self.coming = self.period;
            }
            ARPEGGIATE => {
                let digits = recall(&mut self.chord, argument);
                let base = *self.pitch();
                column.set_word(0, base);
                for (at, digit) in [(2, digits >> 4), (4, digits & 15)] {
                    let factor = (digit as usize).checked_sub(1).map_or(65_536, |above| ARPEGGIO[above] as u32);
                    column.set_word(at, ((base as u32 * factor) >> 16) as u16);
                }
            }
            _ => {}
        }
    }

    /// The second column's.
    fn begin_volume(&mut self, column: &mut Column, wave: u8) {
        let argument = column.argument;
        match column.number {
            LOUDER | QUIETER => {
                let argument = recall(&mut self.volume_slide, argument);
                let Some(amount) = fine(argument) else { return column.bytes[0] = argument };
                column.number = 0;
                if column.kept == LOUDER { self.louder(amount) } else { self.quieter(amount) }
            }
            RETRIGGER => {
                let every = recall(&mut self.retrigger, argument & 15);
                (column.bytes[1], column.bytes[2], column.bytes[3]) = (every, every, argument >> 4);
                self.start = true;
            }
            TREMOLO => {
                let digits = recall_digits(&mut self.tremolo, argument);
                (column.bytes[2], column.bytes[3]) = (digits >> 4, digits & 15);
                column.bytes[0] = self.volume;
                self.tremble(wave, column);
            }
            TREMOR => {
                let digits = recall(&mut self.tremor, argument);
                let on = digits >> 4;
                column.bytes[..4].copy_from_slice(&[self.volume, 0, on, on + (digits & 15)]);
            }
            _ => {}
        }
    }

    /// A cut comes no later than the row's last tick.
    fn begin_cut(&mut self, column: &mut Column, tick: u8, speed: u32) {
        let tick = if tick as u32 >= speed { (speed - 1) as u8 } else { tick };
        if tick == 0 {
            self.volume = 0;
        } else {
            column.bytes[1] = tick;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, DSample, Format, Pattern, Sample};

    const RATE: u32 = 48_000;

    fn cell(note: u8, first: (u8, u8), second: (u8, u8)) -> DCell {
        DCell { note, instrument: (note != 0) as u8, volume: 0, effects: [first, second] }
    }

    fn effects(first: (u8, u8), second: (u8, u8)) -> DCell {
        cell(0, first, second)
    }

    /// A song of the first channel's cells, in patterns of so many rows.
    fn song(cells: &[DCell], rows: usize, speed: u8) -> Module {
        let mut module = Module::new(Format::It);
        module.channels = 2;
        module.channel_settings = vec![ChannelSetting::default(); 2];
        module.samples = vec![Sample { c5_speed: 16726, global_volume: 64, data: vec![8000; 30_000], ..Sample::default() }];
        let mut own = DigiTrakker { channels: 2, main_volume: 255, speed, tempo: 125, ..DigiTrakker::default() };
        own.balances = [64; 32];
        own.instruments = vec![vec![DZone { sample: 1, highest: 119, volume: Some(200), ..DZone::default() }]];
        own.envelopes = [vec![DEnvelope::default(); 64], vec![DEnvelope::default(); 64], vec![DEnvelope::default(); 64]];
        own.samples = vec![DSample { rate: 8363, last: 29_999, end: 29_999, bits16: false }];
        for cells in cells.chunks(rows) {
            module.orders.push(module.patterns.len() as u16);
            module.patterns.push(Pattern { rows, cells: vec![Cell::default(); rows * 2] });
            let mut all = vec![DCell::default(); rows * 2];
            for (row, cell) in cells.iter().enumerate() {
                all[row * 2] = *cell;
            }
            own.patterns.push(all);
        }
        module.digitrakker = Some(Box::new(own));
        module
    }

    /// The order, row, period and volume at each tick.
    fn heard(module: Module) -> Vec<(usize, usize, u16, u8)> {
        let mut player = Player::new(Song::new(module), RATE);
        player.set_repeat(false);
        let mut heard = Vec::new();
        while player.skip_tick() != 0 && heard.len() < 10_000 {
            // (Each tick comes in two parts.)
            if player.dt.rest.is_some() {
                let state = player.channels[0].dt;
                heard.push((player.order(), player.row(), state.period, state.volume));
            }
        }
        heard
    }

    fn periods(cells: &[DCell], speed: u8) -> Vec<u16> {
        heard(song(cells, cells.len(), speed)).iter().map(|tick| tick.2).collect()
    }

    fn volumes(cells: &[DCell], speed: u8) -> Vec<u8> {
        heard(song(cells, cells.len(), speed)).iter().map(|tick| tick.3).collect()
    }

    fn rows(cells: &[DCell], length: usize) -> Vec<(usize, usize)> {
        heard(song(cells, length, 1)).iter().map(|tick| (tick.0, tick.1)).collect()
    }

    #[test]
    fn a_volume_is_as_the_card_has_it() {
        // From the program's memory, the first and the last it can reach.
        assert_eq!((card_volume(0), card_volume(1)), (0x700, 0x7FF));
        assert_eq!((VOLUME_STEP * LOUDEST as u32) >> 16, 422);
        assert!((gain(channel_volume(LOUDEST)) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn notes_past_the_last_are_what_follows_in_memory() {
        assert_eq!([120, 121, 122, 123, 247, 248, 249, 254].map(period_of), [57, 27145, 1, 26147, 46845, 0, 44100, 32494]);
    }

    #[test]
    fn both_columns_act_at_once() {
        let cells = [cell(49, (0, 0), (0, 0)), effects((PORTA_DOWN, 2), (QUIETER, 10))];
        let ticks = heard(song(&cells, 2, 3));
        assert_eq!((ticks[0].2, ticks[0].3), (3421, 200));
        assert_eq!(ticks[3..].iter().map(|tick| (tick.2, tick.3)).collect::<Vec<_>>(), [(3421, 200), (3437, 190), (3453, 180)]);
    }

    #[test]
    fn fine_slides_go_once() {
        assert_eq!(periods(&[cell(49, (PORTA_UP, 0xF3), (0, 0))], 3), [3421 - 24; 3]);
        assert_eq!(periods(&[cell(49, (PORTA_UP, 0xE3), (0, 0))], 3), [3421 - 6; 3]);
        assert_eq!(volumes(&[cell(49, (0, 0), (QUIETER, 0xF3))], 3), [188; 3]);
        assert_eq!(volumes(&[cell(49, (0, 0), (QUIETER, 0xE3))], 3), [197; 3]);
    }

    #[test]
    fn a_portamento_stops_at_its_note() {
        let slide = cell(51, (PORTAMENTO, 40), (0, 0));
        assert_eq!(periods(&[cell(49, (0, 0), (0, 0)), slide], 3)[3..], [3421, 3101, 3047]);
    }

    #[test]
    fn an_arpeggio_goes_high_low_and_back() {
        let periods = periods(&[cell(49, (ARPEGGIATE, 0xC7), (0, 0))], 4);
        let above = |semitones: usize| ((3421 * ARPEGGIO[semitones - 1] as u32) >> 16) as u16;
        assert_eq!(periods, [3421, above(12), above(7), 3421]);
    }

    #[test]
    fn a_delayed_note_leaves_the_last_one_sounding() {
        let delayed = DCell { volume: 51, ..cell(61, (0, 0), (SPECIAL, 0xD2)) };
        let ticks = heard(song(&[cell(49, (0, 0), (0, 0)), delayed], 2, 4));
        assert_eq!(ticks[4..].iter().map(|tick| (tick.2, tick.3)).collect::<Vec<_>>(), [(3421, 200), (3421, 200), (1710, 50), (1710, 50)]);
    }

    #[test]
    fn a_cut_comes_by_the_last_tick() {
        assert_eq!(volumes(&[cell(49, (SPECIAL, 0xC1), (0, 0))], 3), [200, 0, 0]);
        assert_eq!(volumes(&[cell(49, (SPECIAL, 0xC9), (0, 0))], 3), [200, 200, 0]);
        assert_eq!(volumes(&[cell(49, (SPECIAL, 0xC0), (0, 0))], 3), [0, 0, 0]);
    }

    #[test]
    fn an_empty_instrument_turns_the_volume_off() {
        let missing = DCell { instrument: 9, ..DCell::default() };
        assert_eq!(volumes(&[cell(49, (0, 0), (0, 0)), missing], 1), [200, 0]);
    }

    #[test]
    fn an_envelope_holds_until_the_key_is_let_go() {
        let mut points = [(0, 0); 15];
        points[..3].copy_from_slice(&[(1, 0), (2, 40), (2, 20)]);
        let envelope = [DEnvelope { points, sustain: Some(1), loop_: None }];
        let mut course = Course::begin(0);
        let next = |course: &mut Course| {
            course.tick(&envelope);
            course.value()
        };
        assert_eq!([0; 6].map(|_| next(&mut course)), [0, 20, 40, 40, 40, 40]);
        course.hold = Hold::Never;
        let after = [0; 4].map(|_| next(&mut course));
        assert_eq!(after, [30, 20, 20, 20]);
    }

    #[test]
    fn a_key_off_fades_from_the_same_tick() {
        let mut module = song(&[cell(49, (0, 0), (0, 0)), DCell { note: KEY_OFF, ..DCell::default() }], 2, 2);
        module.digitrakker.as_mut().unwrap().instruments[0][0].fadeout = 0x4000;
        let mut player = Player::new(Song::new(module), RATE);
        for _ in 0..5 {
            player.skip_tick();
        }
        assert_eq!(player.channels[0].dt.fade, 0xFFFF - 0x4000);
    }

    #[test]
    fn a_pattern_loop_plays_as_often_as_it_says() {
        let cells = [effects((0, 0), (0, 0)), effects((SPECIAL, 0x60), (0, 0)), effects((SPECIAL, 0x62), (0, 0)), DCell::default()];
        let rows: Vec<usize> = rows(&cells, 4).iter().map(|place| place.1).collect();
        assert_eq!(rows, [0, 1, 2, 1, 2, 1, 2, 3]);
    }

    #[test]
    fn jumps_and_breaks() {
        let none = DCell::default();
        // To the tenth row, in decimal, which the next pattern is too short for.
        assert_eq!(rows(&[effects((0xD, 0x10), (0, 0)), none, none, none], 2), [(0, 0), (1, 1)]);
        assert_eq!(rows(&[effects((0xB, 2), (0, 0)), none, none, none, none, none], 2), [(0, 0), (2, 0), (2, 1)]);
        // Past the end is no jump at all.
        assert_eq!(rows(&[effects((0xB, 9), (0, 0)), none, none, none], 2), [(0, 0), (1, 0), (1, 1)]);
        // To the first place is to where the song starts over.
        let mut module = song(&[none, effects((0xB, 0), (0, 0)), none, none], 1, 1);
        module.restart = 3;
        let orders: Vec<usize> = heard(module).iter().map(|tick| tick.0).collect();
        assert_eq!(orders, [0, 1, 3]);
    }

    #[test]
    fn a_row_repeated_slides_again() {
        let cells = [cell(49, (PORTA_UP, 0xF1), (SPECIAL, 0xE2))];
        assert_eq!(periods(&cells, 1), [3413, 3405, 3397]);
    }

    #[test]
    fn ticks_keep_to_the_tempo() {
        let mut player = Player::new(Song::new(song(&vec![DCell::default(); 64], 64, 6)), RATE);
        player.set_repeat(false);
        while player.skip_tick() != 0 {}
        assert!((player.position_seconds() - 64.0 * 6.0 / 50.0).abs() < 0.01, "{}", player.position_seconds());
        // Before version 2.99, 146 beats a minute were 58 ticks a second.
        let mut old = song(&vec![DCell::default(); 64], 64, 6);
        let own = old.digitrakker.as_mut().unwrap();
        (own.tempo, own.whole_ticks) = (146, true);
        let mut player = Player::new(Song::new(old), RATE);
        player.set_repeat(false);
        while player.skip_tick() != 0 {}
        assert!((player.position_seconds() - 64.0 * 6.0 / 58.0).abs() < 0.01, "{}", player.position_seconds());
        // Without a tempo the song never gets on, and is over.
        let mut player = Player::new(Song::new(song(&[effects((7, 0), (0, 0)), DCell::default()], 2, 6)), RATE);
        player.set_repeat(false);
        while player.skip_tick() != 0 {}
        assert!(player.position_seconds() < 5.0 && player.row() == 0);
    }

    #[test]
    fn a_seek_lands_where_playing_would() {
        let cells = [
            cell(49, (VIBRATO, 0x48), (TREMOLO, 0x66)), cell(60, (SPECIAL, 0xD3), (LOUDER, 7)),
            effects((ARPEGGIATE, 0x47), (RETRIGGER, 0x92)), cell(30, (PORTA_UP, 9), (TREMOR, 0x21)),
        ];
        for frames in [1usize, 777, 6001, 13_500, 20_001] {
            let start = || {
                let mut player = Player::new(Song::new(song(&cells, 4, 6)), RATE);
                player.set_ramping(false);
                player
            };
            let mut player = start();
            player.seek_exact(frames as f64 / RATE as f64);
            let mut straight = start();
            straight.render_interleaved(&mut vec![0.0; frames * 2]);
            let (mut a, mut b) = (vec![0.0; 4000], vec![0.0; 4000]);
            player.render_interleaved(&mut a);
            straight.render_interleaved(&mut b);
            assert!(a == b && a.iter().any(|value| *value != 0.0), "{frames}");
        }
    }
}
