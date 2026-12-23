//! Songs UltraTracker saved, played as UltraTracker 1.6 or 1.5 did.
//!
//! It played on a Gravis Ultrasound alone. A cell has two effects, which run
//! side by side. Version 1.6 (whose files are of the fourth version) rewrote
//! much of the player: pitches eight times finer, effects that remember their
//! parameters, fine slides a tick later, a clock on the card in place of the
//! PC's. Files of the third version play as 1.5 played them, and so do those
//! of the two before, whose programs could not be found. All of this is from
//! the code of both.

use std::sync::Arc;

use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, LoopKind, Module, UltraCell, UltraTracker};
use crate::song::Song;
use crate::wave::Layout;

const NOTES: usize = 96;
/// A period times the rate it plays at, in version 1.6 and in 1.5.
const CLOCK: u32 = 57_272_720;
const OLD_CLOCK: u32 = 7_159_090;
/// Slides go no lower than these, nor higher than `HIGHEST`.
const LOWEST: u16 = 0x7D00;
const OLD_LOWEST: u16 = 0x0FA0;
const HIGHEST: u16 = 0x0E;

/// Version 1.5's period for each note, counting from 1, and what lies after
/// them in its memory, which an arpeggio can reach.
const OLD_PERIODS: [u16; 112] = [
    3424, 3232, 3048, 2880, 2712, 2560, 2416, 2280, 2152, 2032, 1920, 1812,
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 906,
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453,
    428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226,
    214, 202, 191, 180, 170, 160, 151, 143, 135, 127, 120, 113,
    107, 101, 95, 90, 85, 80, 76, 71, 67, 64, 60, 57,
    54, 51, 48, 45, 42, 40, 38, 36, 34, 32, 30, 28,
    27, 25, 24, 23, 21, 20, 19, 18, 17, 16, 15, 14,
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 906,
    856, 808, 762, 720,
];

/// Half a wave, for vibratos and tremolos.
const SINE: [u8; 32] = [
    0, 11, 23, 35, 45, 55, 65, 74, 83, 91, 99, 105, 112, 117, 121, 124,
    127, 124, 121, 117, 112, 105, 99, 91, 83, 74, 65, 55, 45, 35, 23, 11,
];

/// The card's rates for up to 14 voices, and for 15, 16 and so on, as the
/// program has them.
const CARD_RATES: [u32; 19] = [
    44_100, 41_160, 38_587, 36_317, 34_300, 32_494, 30_870, 29_400, 28_063, 26_843,
    25_725, 24_696, 23_746, 22_866, 22_050, 21_289, 20_580, 19_916, 19_293,
];
const FEWEST_VOICES: usize = 14;

/// The card's volumes are logarithmic, 256 to a doubling. A ramp goes through
/// so many in a frame of the card's, and faster to stop a voice.
const RAMP: f32 = 17.0;
pub(super) const STOP: f32 = 63.0;
/// Below this nothing is heard.
pub(super) const CLOSED: u16 = 0x200;
/// The loudest there is.
const LOUDEST: u16 = 0xF70;

/// How long the program takes to start a note, in seconds, before it comes to
/// the next channel's: most of it the card's, the rest a fast PC's.
const START: f64 = 45e-6;

/// Seconds version 1.5 takes to draw a row before playing it, on a fast PC.
const OLD_ROW: f64 = 0.00075;

const FIRST_SPEED: u8 = 6;
const FIRST_TEMPO: u8 = 125;
/// Parameters of the speed effect from here on are tempos.
const TEMPOS: u8 = 0x30;

/// What all channels share.
#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    /// The tempo of the tick that is on: a new one waits for the next.
    timer: u32,
    /// The part of a frame left over.
    carry: f64,
    /// The row a break goes to.
    broke_to: Option<usize>,
    /// Frames spent on the tick so far, waiting for voices to stop.
    spent: f64,
    /// Notes it has started on this tick.
    started: u32,
    /// ...and up to where a tempo last started the PC's timer afresh.
    afresh: f64,
    /// Version 1.6's periods, for each sample.
    periods: Arc<Vec<[u16; NOTES]>>,
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    cell: UltraCell,
    /// The last note, counting from 1, and instrument.
    note: u8,
    instrument: u8,
    volume: u8,
    period: u16,
    /// The rate it plays at, and that as the card has it: 512ths of a frame
    /// to one of the card's.
    hertz: u32,
    step: u32,
    /// Slides up and down. (Version 1.6 has the one for both.)
    slide: u16,
    down: u16,
    glide: u16,
    gliding: bool,
    target: u16,
    volume_slide: u8,
    fine_volume: u8,
    /// Speeds and depths, where they have got to, and whether they run and
    /// have moved the pitch or volume.
    vibrato: u8,
    vibrato_scale: u8,
    vibrato_place: i8,
    vibrates: bool,
    bent: bool,
    tremolo: u8,
    tremolo_place: i8,
    trembles: bool,
    shaken: bool,
    arpeggio: u8,
    /// Where in its sample a note starts, in bytes.
    offset: u32,
    retrigger: u8,
    cut: u8,
    note_delay: u8,
    /// The tick on which the channel reads its rows.
    row_delay: u8,
    /// How the last note plays: through its loop, through the other kind of
    /// loop, backwards.
    looped: bool,
    turned: bool,
    backwards: bool,
    /// A note is ready to start.
    ready: bool,
    /// What the card is to be told.
    tell_pitch: bool,
    tell_volume: bool,
    pan: u8,
    /// The card's volume: where its ramp began, where it goes, how long ago
    /// in the card's frames, and whether it began on this tick.
    from: u16,
    to: u16,
    age: f32,
    told: bool,
    /// How long the voice that was playing takes to stop.
    stopping: f64,
}

/// Where a volume of the card's is, where it goes and how fast.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ramp {
    pub from: u16,
    pub to: u16,
    /// Whether it has just begun.
    pub told: bool,
    pub pan: u8,
    /// Steps to each frame of the card's.
    pub pace: f32,
}

/// Whether UltraTracker saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.ultratracker.is_some()
}

/// Whether any note plays backwards, or with its loop turned.
pub(super) fn turns(song: &UltraTracker) -> bool {
    let turns = |parameter: u8| [parameter >> 4, parameter & 15].iter().any(|digit| matches!(digit, 2 | 3));
    song.patterns.iter().flatten().any(|cell| cell.with(5).any(turns))
}

impl UltraCell {
    /// The parameters of its effects of one number, the lower's first.
    fn with(self, number: u8) -> impl Iterator<Item = u8> {
        let low = (self.effects & 15 == number).then_some(self.low);
        let high = (self.effects >> 4 == number).then_some(self.high);
        low.into_iter().chain(high)
    }

    fn has(self, number: u8) -> bool {
        self.with(number).next().is_some()
    }

    /// The same, for the effects that share number 14.
    fn extended(self, number: u8) -> impl Iterator<Item = u8> {
        self.with(0xE).filter(move |parameter| parameter >> 4 == number).map(|parameter| parameter & 15)
    }

    fn delays(self) -> bool {
        self.extended(0xD).next().is_some()
    }

    /// Whether its note starts at once.
    fn strikes(self) -> bool {
        self.note != 0 && !self.has(3) && !self.delays()
    }
}

/// Version 1.6's periods for a sample whose middle C plays at `speed`.
fn periods(speed: u16) -> [u16; NOTES] {
    let mut hertz = (speed >> 2) as f64;
    std::array::from_fn(|_| {
        let period = if hertz > 0.0 { (CLOCK as f64 / hertz) as u32 as u16 } else { 0 };
        hertz = (hertz * 10_595.0 + 5_000.0) / 10_000.0;
        period
    })
}

/// The card's volume for one of the program's, 12 bits.
fn card_volume(volume: u8) -> u16 {
    if volume == 0 {
        return 0x260;
    }
    let doublings = volume.ilog2() as u16;
    let past = ((volume as u16) << 8 >> doublings) - 256;
    // (One less at each doubling, which rounds down to a step less.)
    0x800 + (doublings << 8) + past - (past == 0) as u16
}

pub(super) fn gain(volume: u16) -> f32 {
    let linear = |volume: u16| (256 + (volume & 0xFF)) as f32 * ((volume >> 8) as f32).exp2();
    linear(volume) / linear(LOUDEST)
}

/// How long a tick is, in seconds.
fn tick_length(new: bool, tempo: u32) -> f64 {
    if new {
        // The card's second timer, in steps of 320 microseconds.
        (7812 / tempo.max(1) + 1) as f64 * 320e-6
    } else {
        let hertz = (tempo * 24 / 60).max(1);
        (1_193_180 / hertz) as f64 / 1_193_182.0
    }
}

/// Digits left at 0 keep the ones before.
fn digits(parameter: u8, memory: &mut u8) {
    if parameter & 15 != 0 {
        *memory = *memory & 0xF0 | parameter & 15;
    }
    if parameter & 0xF0 != 0 {
        *memory = *memory & 15 | parameter & 0xF0;
    }
}

/// The wave of a vibrato or tremolo at a place, without its sign.
fn wave(place: i8) -> i32 {
    SINE[(place >> 2) as usize & 31] as i32
}

fn next_place(place: i8, swing: u8) -> i8 {
    place.wrapping_add((swing >> 2 & 0x3C) as i8)
}

impl State {
    /// The card's volume as it is now.
    fn level(&self) -> u16 {
        let far = (self.age * RAMP) as u16;
        if self.to >= self.from { self.from.saturating_add(far).min(self.to) } else { self.from.saturating_sub(far).max(self.to) }
    }

    /// Sends the card's volume to one of the program's.
    fn send_volume(&mut self, volume: u8) {
        let last = self.level() >> 4;
        let steps = card_volume(volume) >> 4;
        // It means to be there at once, but adds a sixteenth of the volume
        // before. Beyond the card's highest, that comes round to nothing, and
        // the ramp has all the way to go.
        let start = ((steps << 4) + last) & 0xFFF;
        self.to = (steps - 8) << 4;
        self.from = if steps - 8 < last { start.max(self.to) } else { start.min(self.to) };
        (self.age, self.told) = (0.0, true);
    }

    fn pitch(&mut self, period: u16, clock: u32, finetune: i16) {
        if period != 0 {
            self.hertz = ((clock / period as u32) as i32 + finetune as i32) as u32;
        }
        self.tell_pitch = true;
    }

    fn slide_volume(&mut self, both: u8) {
        self.volume = self.volume.saturating_sub((both & 15) << 2).saturating_add((both >> 4) << 2);
    }

    /// A tick of a glide. Returns whether it moved.
    fn glide(&mut self) -> bool {
        if !self.gliding || self.target == self.period {
            return false;
        }
        let up = self.target > self.period;
        self.period = if up {
            self.period.wrapping_add(self.glide)
        } else if self.period <= self.glide {
            HIGHEST
        } else {
            self.period - self.glide
        };
        if (up && self.period >= self.target) || (!up && self.period <= self.target) {
            self.period = self.target;
            self.gliding = false;
        }
        true
    }
}

impl Player {
    pub(super) fn ultra_reset(&mut self, module: &Module) {
        let Some(song) = &module.ultratracker else { return };
        let new = song.version >= 4;
        self.ultra = Clock {
            timer: module.initial_tempo,
            periods: Arc::new(if new { song.samples.iter().map(|sample| periods(sample.speed)).collect() } else { Vec::new() }),
            ..Clock::default()
        };
        for (state, setting) in self.channels.iter_mut().zip(&module.channel_settings) {
            let (pan, vibrato_scale) = (setting.pan / 17, if new { 2 } else { 4 });
            state.ultra = State { pan, vibrato_scale, from: CLOSED, to: CLOSED, ..State::default() };
        }
    }

    /// Takes a channel's cell at the start of a row, for show: the row is
    /// read below.
    pub(super) fn ultra_row(&mut self, channel: usize, cell: Cell) {
        self.channels[channel].cell = cell;
    }

    /// Plays a tick and returns how many frames it is.
    pub(super) fn ultra_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        let Some(ultra) = module.ultratracker.as_deref() else { return 1 };
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
        }
        let new = ultra.version >= 4;
        let tick = self.tick as u8;
        let channels = self.channels.len();
        let first = self.row * module.channels;
        let row = ultra.patterns.get(self.pattern).and_then(|cells| cells.get(first..first + module.channels)).unwrap_or(&[]);
        let due = |player: &Player, channel: usize| player.channels[channel].ultra.row_delay == tick;

        // (Version 1.5 draws a row before it plays it.)
        let drawn = if new || tick != 0 { 0.0 } else { OLD_ROW * self.rate as f64 };
        (self.ultra.spent, self.ultra.afresh, self.ultra.started) = (drawn, 0.0, 0);
        for channel in 0..channels {
            let now = &mut self.channels[channel].ultra;
            (now.told, now.stopping) = (false, 0.0);
            if !due(self, channel) {
                continue;
            }
            let now = &mut self.channels[channel].ultra;
            now.cell = row.get(channel).copied().unwrap_or_default();
            if now.cell.note != 0 {
                now.note = now.cell.note;
            }
            if now.cell.strikes() {
                self.channels[channel].ultra.stopping = self.ultra_stop(module, channel, new);
            }
        }
        // All are told to stop before it waits for any.
        // (A delay found on the way counts from the row after, or later in
        // this one.)
        let reads: Vec<bool> = (0..channels).map(|channel| due(self, channel)).collect();
        for channel in (0..channels).filter(|&channel| reads[channel]) {
            // It waits for each channel's as it comes to it.
            self.ultra.spent = self.ultra.spent.max(drawn + self.channels[channel].ultra.stopping);
            self.ultra_read(ultra, channel, new);
        }
        for channel in 0..channels {
            if due(self, channel) {
                self.ultra_strike(song, channel, new);
            }
        }
        for channel in 0..channels {
            if new {
                self.ultra_effects(song, channel, tick);
            } else {
                self.ultra_old_effects(song, channel, tick);
            }
            let voices = self.ultra_voices();
            let state = &mut self.channels[channel];
            let now = &mut state.ultra;
            if std::mem::take(&mut now.tell_pitch) {
                let rate = CARD_RATES[voices - FEWEST_VOICES];
                now.step = ((now.hertz << 9).wrapping_add(rate >> 1) / rate) & 0x7FFF;
            }
            if std::mem::take(&mut now.tell_volume) {
                now.send_volume(now.volume);
            }
            state.volume = (now.volume >> 2) as i32;
            state.pan = now.pan as i32 * 17;
            state.pattern_note = if now.note == 0 { 0 } else { now.note.saturating_add(24) };
            // (Only for show: the voice steps by the card's own number.)
            state.period = -(now.hertz.min(0xFFFFF) as i32);
        }
        self.update_voices(song);
        self.poly_wait();

        // The card's timer has begun on the next tick by the time a tempo is
        // read; the PC's begins afresh there and then.
        let tempo = if new { std::mem::replace(&mut self.ultra.timer, self.tempo) } else { self.tempo };
        let late = if new { 0.0 } else { self.ultra.afresh };
        let exact = tick_length(new, tempo) * self.rate as f64 / self.tempo_factor + late + self.ultra.carry;
        let whole = exact.floor().max(1.0);
        self.ultra.carry = exact - whole;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        let age = (whole * self.ultra_card_rate() / self.rate as f64) as f32;
        for state in &mut self.channels {
            state.ultra.age += age;
        }

        self.tick_heard = self.tick;
        self.tick += 1;
        if self.tick >= self.speed {
            self.tick = 0;
            self.row_done = true;
            if let Some(row) = self.ultra.broke_to.take() {
                (self.next_order, self.next_row, self.broke) = (self.order + 1, row, true);
            }
        }
        whole as u32
    }

    /// Stops a channel's voice. Returns how many frames that takes.
    fn ultra_stop(&mut self, module: &Module, channel: usize, new: bool) -> f64 {
        let now = &mut self.channels[channel].ultra;
        let end = if new { 0x200 } else { 0x600 };
        let far = now.level().saturating_sub(end) as f64;
        (now.from, now.to, now.age) = (end, end, 0.0);
        self.voices[channel].wait = self.ultra.spent as u32;
        self.displace(module, channel);
        // (It is over in the frame after it gets there.)
        ((far / STOP as f64).ceil() + 1.0) / self.ultra_card_rate() * self.rate as f64
    }

    /// A note's period. (`None` where the program has no more of them.)
    fn ultra_period(&self, note: u8, instrument: u8, new: bool) -> Option<u16> {
        if new {
            let periods = self.ultra.periods.get((instrument as usize).checked_sub(1)?)?;
            return periods.get((note as usize).checked_sub(1)?).copied();
        }
        OLD_PERIODS.get((note as usize).checked_sub(1)?).copied()
    }

    /// Reads a channel's cell.
    fn ultra_read(&mut self, ultra: &UltraTracker, channel: usize, new: bool) {
        let mut now = self.channels[channel].ultra;
        let cell = now.cell;
        let delayed = cell.delays();
        (now.cut, now.note_delay, now.arpeggio) = (0, 0, 0);
        if !new {
            (now.slide, now.down, now.volume_slide, now.retrigger) = (0, 0, 0, 0);
        }
        if cell.instrument != 0 {
            now.instrument = cell.instrument;
            now.volume = ultra.samples.get(cell.instrument as usize - 1).map_or(0, |sample| sample.volume);
            now.tell_volume |= new && !delayed;
        }
        // An offset for each effect, or a finer one for both.
        now.offset = match cell.effects {
            0x99 => ((cell.high as u32) << 8 | cell.low as u32) << 2,
            _ => {
                let low = (cell.effects & 15 == 9).then_some(cell.low);
                let high = (cell.effects >> 4 == 9).then_some(cell.high);
                (low.or(high).unwrap_or(0) as u32) << 10
            }
        };
        let period = if cell.note == 0 { None } else { self.ultra_period(cell.note, now.instrument, new) };
        if cell.strikes() {
            now.period = period.unwrap_or(0);
            now.tell_pitch = true;
            now.prepare();
        }
        for parameter in cell.with(5) {
            if parameter & 15 == 0xC || parameter >> 4 == 0xC {
                if now.ready {
                    now.looped = false;
                }
                self.ultra_leave_loop(channel);
            }
        }
        for parameter in cell.with(0xC) {
            now.volume = parameter;
            now.tell_volume |= new && !delayed;
        }
        for parameter in cell.with(0xF) {
            if parameter < TEMPOS {
                self.speed = parameter as u32;
            } else {
                self.tempo = parameter as u32;
                self.ultra.afresh = self.ultra.spent;
            }
        }
        if self.speed == 0 {
            (self.speed, self.tempo) = (FIRST_SPEED as u32, FIRST_TEMPO as u32);
            self.ultra.afresh = self.ultra.spent;
        }
        for parameter in cell.with(0xB) {
            now.pan = parameter & 15;
        }
        let scale = if new { 16 } else { 2 };
        for parameter in cell.with(1).filter(|&parameter| parameter != 0) {
            now.slide = parameter as u16 * scale;
        }
        for parameter in cell.with(2).filter(|&parameter| parameter != 0) {
            *(if new { &mut now.slide } else { &mut now.down }) = parameter as u16 * scale;
        }
        for parameter in cell.with(3) {
            if parameter != 0 || !new {
                now.glide = parameter as u16 * scale;
            }
            now.gliding = new || parameter != 0;
            if let Some(period) = period {
                now.target = period;
            }
        }
        for parameter in cell.with(0xA) {
            if parameter != 0 || !new {
                now.volume_slide = parameter;
            }
        }
        // (The upper's wins outright.)
        let vibrato = cell.with(4).last();
        now.vibrates = vibrato.is_some();
        digits(vibrato.unwrap_or(0), &mut now.vibrato);
        let tremolo = cell.with(7).last().filter(|_| new);
        now.trembles = tremolo.is_some();
        digits(tremolo.unwrap_or(0), &mut now.tremolo);
        for parameter in cell.with(0xE) {
            now.extended(parameter, new);
        }
        // (The lower's wins.)
        if let Some(parameter) = cell.with(0xD).next() {
            self.ultra.broke_to = Some((parameter >> 4) as usize * 10 + (parameter & 15) as usize);
        }
        if cell.effects >> 4 == 0 {
            now.arpeggio = cell.high;
        }
        if now.arpeggio == 0 && cell.effects & 15 == 0 {
            now.arpeggio = cell.low;
        }
        self.channels[channel].ultra = now;
    }

    /// Starts the note a channel has just read, or sets its volume.
    fn ultra_strike(&mut self, song: &Song, channel: usize, new: bool) {
        let now = &mut self.channels[channel].ultra;
        let cell = now.cell;
        let ready = std::mem::take(&mut now.ready);
        if now.note_delay == 0 && now.tell_pitch {
            let finetune = finetune(song, now.instrument);
            now.pitch(now.period, if new { CLOCK } else { OLD_CLOCK }, finetune);
        }
        if cell.note != 0 {
            if now.instrument != 0 && now.note_delay == 0 {
                if ready {
                    self.ultra_start(song, channel, new);
                } else {
                    self.ultra_turn_forwards(song, channel);
                }
                let now = &mut self.channels[channel].ultra;
                now.send_volume(now.volume);
                now.tell_volume = false;
            }
        } else if cell.instrument != 0 && !new {
            now.send_volume(now.volume);
        }
        let now = &mut self.channels[channel].ultra;
        if !new && now.note_delay == 0 {
            let changes = [cell.has(0xC), cell.extended(0xA).next().is_some(), cell.extended(0xB).next().is_some()];
            for _ in changes.iter().filter(|changes| **changes) {
                now.send_volume(now.volume);
            }
        }
    }

    /// Version 1.6's effects.
    fn ultra_effects(&mut self, song: &Song, channel: usize, tick: u8) {
        let mut now = self.channels[channel].ultra;
        let cell = now.cell;
        let finetune = finetune(song, now.instrument);
        let into = tick.wrapping_sub(now.row_delay);
        if into != 0 {
            if cell.has(1) && now.period > now.slide.saturating_add(HIGHEST) {
                now.period -= now.slide;
                now.pitch(now.period, CLOCK, finetune);
            }
            if cell.has(2) && now.period < LOWEST {
                now.period = now.period.wrapping_add(now.slide);
                now.pitch(now.period, CLOCK, finetune);
            }
            if now.glide() {
                now.pitch(now.period, CLOCK, finetune);
            }
            if cell.has(0xA) {
                now.slide_volume(now.volume_slide);
                now.tell_volume = true;
            }
        }
        if into == 1 {
            // The fine ones: down before up.
            if cell.extended(0xB).next().is_some() {
                now.slide_volume(now.fine_volume & 15);
                now.tell_volume = true;
            }
            if cell.extended(0xA).next().is_some() {
                now.slide_volume(now.fine_volume & 0xF0);
                now.tell_volume = true;
            }
            for (number, up) in [(1, true), (2, false)] {
                if cell.extended(number).next().is_some() {
                    now.period = if up { now.period.wrapping_sub(now.slide) } else { now.period.wrapping_add(now.slide) };
                    now.pitch(now.period, CLOCK, finetune);
                }
            }
        }
        let was_bent = std::mem::take(&mut now.bent);
        if now.arpeggio != 0 {
            let up = [now.arpeggio >> 4, now.arpeggio & 15, 0][tick as usize % 3];
            if let Some(period) = self.ultra_period(now.note.saturating_add(up), now.instrument, true) {
                now.pitch(period, CLOCK, finetune);
            }
            now.bent = true;
        }
        if now.vibrates {
            now.vibrate(4, LOWEST, CLOCK, finetune);
        }
        if was_bent && !now.bent {
            now.vibrato_place = 0;
            now.pitch(now.period, CLOCK, finetune);
        }
        if now.trembles {
            let swing = ((wave(now.tremolo_place) * (now.tremolo & 15) as i32) >> 5 << 2) as u8;
            let volume = now.volume;
            now.send_volume(if now.tremolo_place < 0 { volume.saturating_sub(swing) } else { volume.saturating_add(swing) });
            now.tremolo_place = next_place(now.tremolo_place, now.tremolo);
            now.shaken = true;
        } else if std::mem::take(&mut now.shaken) {
            now.tell_volume = true;
        }
        self.channels[channel].ultra = now;

        // (The number 9 with nothing yet to repeat stops the program.)
        let again = cell.extended(9).next().is_some() && tick.checked_rem(now.retrigger) == Some(0);
        if again && (tick != 0 || cell.note == 0) {
            self.ultra_again(song, channel, true);
        }
        let now = &mut self.channels[channel].ultra;
        if tick != 0 && tick.checked_rem(now.cut) == Some(0) {
            now.send_volume(0);
        }
        self.ultra_delayed(song, channel, tick, true);
    }

    /// Version 1.5's.
    fn ultra_old_effects(&mut self, song: &Song, channel: usize, tick: u8) {
        let mut now = self.channels[channel].ultra;
        let finetune = finetune(song, now.instrument);
        if tick != 0 {
            if now.slide != 0 && now.period > now.slide + HIGHEST {
                now.period -= now.slide;
                now.pitch(now.period, OLD_CLOCK, finetune);
            }
            if now.down != 0 && now.period < OLD_LOWEST {
                now.period += now.down;
                now.pitch(now.period, OLD_CLOCK, finetune);
            }
            if now.glide() {
                now.pitch(now.period, OLD_CLOCK, finetune);
            }
            if now.volume_slide != 0 {
                now.slide_volume(now.volume_slide);
                now.send_volume(now.volume);
            }
            if now.arpeggio != 0 {
                // The note is really moved, and stays where the row's last
                // tick puts it.
                let up = [0, now.arpeggio >> 4, now.arpeggio & 15][tick as usize % 3];
                if let Some(period) = self.ultra_period(now.note.saturating_add(up), now.instrument, false) {
                    now.period = period;
                }
                now.pitch(now.period, OLD_CLOCK, finetune);
            }
        }
        let was_bent = std::mem::take(&mut now.bent);
        if now.vibrates {
            now.vibrate(1, OLD_LOWEST, OLD_CLOCK, finetune);
        } else if was_bent {
            now.pitch(now.period, OLD_CLOCK, finetune);
        }
        self.channels[channel].ultra = now;
        if tick != 0 && tick.checked_rem(now.retrigger) == Some(0) {
            self.ultra_again(song, channel, false);
            let now = &mut self.channels[channel].ultra;
            now.send_volume(now.volume);
        }
        let now = &mut self.channels[channel].ultra;
        if tick != 0 && tick.checked_rem(now.cut) == Some(0) {
            now.send_volume(0);
        }
        self.ultra_delayed(song, channel, tick, false);
    }

    /// A delayed note's turn, if it is.
    fn ultra_delayed(&mut self, song: &Song, channel: usize, tick: u8, new: bool) {
        let now = &mut self.channels[channel].ultra;
        if now.note_delay == 0 || now.note_delay != tick || now.note == 0 {
            return;
        }
        now.note_delay = 0;
        let took = self.ultra_stop(&song.module, channel, new);
        self.ultra.spent += took;
        let now = self.channels[channel].ultra;
        let period = self.ultra_period(now.note, now.instrument, new).unwrap_or(0);
        let now = &mut self.channels[channel].ultra;
        now.prepare();
        now.ready = false;
        now.period = period;
        now.pitch(period, if new { CLOCK } else { OLD_CLOCK }, finetune(song, now.instrument));
        now.tell_volume = true;
        self.ultra_start(song, channel, new);
    }

    /// Plays the channel's note again, from its sample's start.
    fn ultra_again(&mut self, song: &Song, channel: usize, new: bool) {
        let took = self.ultra_stop(&song.module, channel, new);
        self.ultra.spent += took;
        let now = &mut self.channels[channel].ultra;
        now.offset = 0;
        now.tell_volume = true;
        // (Backwards from the start is nowhere.)
        if !now.backwards {
            self.ultra_start(song, channel, new);
        }
    }

    /// Starts a channel's voice as its note was prepared.
    fn ultra_start(&mut self, song: &Song, channel: usize, new: bool) {
        let state = &mut self.channels[channel];
        let now = state.ultra;
        let Some(sample) = (now.instrument as usize).checked_sub(1) else { return };
        let Some(prepared) = song.waves.get(sample).filter(|prepared| prepared.frames > 0) else { return };
        (state.instrument, state.sample) = (now.instrument as usize, sample);
        let looped = now.looped && prepared.sustain.is_some();
        let layout = match (now.backwards && prepared.has_reversed(), looped) {
            // (Version 1.5 has no loop going backwards.)
            (true, true) if new => Layout::Backwards,
            (true, _) => Layout::Whole,
            (false, true) if now.turned && prepared.has_reversed() => Layout::Turned,
            (false, _) => Layout::Forwards,
        };
        let in_sustain = looped && layout == Layout::Forwards;
        let wide = song.module.samples.get(sample).is_some_and(|sample| sample.bits16);
        // (An offset is in bytes only where there is a loop.)
        let start = match (now.backwards && !new, wide && looped) {
            (true, _) => 0,
            (false, true) => now.offset / 2,
            (false, false) => now.offset,
        };
        let wave = prepared.wave(in_sustain, layout);
        let position = match start.checked_sub(wave.loop_end) {
            _ if wave.is_past(start) => return,
            Some(past) if wave.loops() => wave.loop_start + past % (wave.loop_end - wave.loop_start),
            _ => start,
        };
        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample,
            pattern_note: now.note.saturating_add(24),
            layout,
            in_sustain,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            ..Voice::default()
        };
        voice.cursor.position = (position as u64) << FRAC_BITS;
        voice.wait = (self.ultra.spent + self.ultra.started as f64 * START * self.rate as f64) as u32;
        self.ultra.started += 1;
        self.voices[channel] = voice;
    }

    /// Lets a channel's voice play on forwards, past its loop.
    fn ultra_leave_loop(&mut self, channel: usize) {
        let song = self.song.clone();
        let voice = &mut self.voices[channel];
        let Some(prepared) = song.waves.get(voice.sample).filter(|_| voice.active) else { return };
        if std::mem::take(&mut voice.in_sustain) {
            voice.cursor.position = prepared.release_position(voice.cursor.position);
        } else if voice.layout != Layout::Forwards {
            voice.cursor.position = prepared.turn_around(voice.cursor.position, voice.layout, Layout::Forwards);
            voice.layout = Layout::Forwards;
        }
    }

    /// A note that does not start its sample again still sets a voice on its
    /// way back through a loop going forwards.
    fn ultra_turn_forwards(&mut self, song: &Song, channel: usize) {
        let voice = &mut self.voices[channel];
        let there_and_back = song.module.samples.get(voice.sample).is_some_and(|sample| sample.sustain.kind == LoopKind::PingPong);
        if !(voice.active && voice.in_sustain && there_and_back) {
            return;
        }
        let Some(prepared) = song.waves.get(voice.sample) else { return };
        let wave = prepared.wave(true, Layout::Forwards);
        let ends = (wave.loop_start as u64 + wave.loop_end as u64) << FRAC_BITS;
        if voice.cursor.position * 2 > ends {
            voice.cursor.position = (ends - voice.cursor.position).max((wave.loop_start as u64) << FRAC_BITS);
        }
    }

    fn ultra_voices(&self) -> usize {
        self.song.module.channels.clamp(FEWEST_VOICES, 32)
    }

    fn ultra_card_rate(&self) -> f64 {
        44_100.0 * FEWEST_VOICES as f64 / self.ultra_voices() as f64
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn ultra_increment(&self, voice: &Voice) -> u64 {
        let step = self.channels[voice.channel].ultra.step as f64 / 512.0;
        (step * self.ultra_card_rate() / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn ultra_level(&self, channel: usize) -> f32 {
        let to = self.channels[channel].ultra.to;
        if to <= CLOSED { 0.0 } else { gain(to) }
    }

    /// Sends a voice's volume where the card's ramps take it, and returns the
    /// gains it will come to on either side.
    pub(super) fn ultra_gains(&self, voice: &mut Voice, silenced: bool, separation: f32, scale: f32) -> (f32, f32) {
        let state = self.channels.get(voice.channel).filter(|_| voice.foreground && !silenced);
        let ramp = state.map(|state| {
            let now = &state.ultra;
            Ramp { from: now.level(), to: now.to, told: now.told, pan: now.pan, pace: RAMP }
        });
        self.card_gains(voice, ramp, self.ultra_card_rate(), separation, scale)
    }

    /// The same, for any program that leaves its volumes to the card's ramps.
    /// Without one, the voice is being stopped.
    pub(super) fn card_gains(&self, voice: &mut Voice, now: Option<Ramp>, card_rate: f64, separation: f32, scale: f32) -> (f32, f32) {
        let speed = (card_rate / self.rate as f64) as f32;
        let ratio = |far: f32, ramp: f32| (ramp * speed * far.signum() / 256.0).exp2();
        let Some(now) = now else {
            if self.ramping && voice.card_volume > CLOSED {
                let far = CLOSED as f32 - voice.card_volume as f32;
                let gains = (voice.gains.left, voice.gains.right);
                voice.gains.slide(gains, (0.0, 0.0), ratio(far, STOP), (-far / (STOP * speed)).ceil() as u32);
            }
            voice.card_volume = 0;
            return (0.0, 0.0);
        };
        let sides = |volume: u16| {
            let side = |balance: u8| {
                if volume <= CLOSED {
                    return 0.0;
                }
                let volume = volume.saturating_sub(super::ultrasound::PAN_OFFSETS[balance as usize & 15] as u16);
                gain(volume) * scale
            };
            let (left, right) = (side(now.pan), side(15 - now.pan.min(15)));
            let (middle, apart) = ((left + right) / 2.0, (left - right) / 2.0 * separation);
            ((middle + apart).max(0.0), (middle - apart).max(0.0))
        };
        let gains = sides(now.to);
        if self.ramping && (now.told || voice.fresh || voice.card_volume == 0) {
            let far = now.to as f32 - now.from as f32;
            voice.gains.slide(sides(now.from.max(CLOSED + 1)), gains, ratio(far, now.pace), (far.abs() / (now.pace * speed)).ceil() as u32);
        }
        voice.card_volume = now.to;
        gains
    }
}

fn finetune(song: &Song, instrument: u8) -> i16 {
    let samples = song.module.ultratracker.as_ref().map(|ultra| &ultra.samples);
    let sample = samples.and_then(|samples| samples.get((instrument as usize).checked_sub(1)?));
    sample.map_or(0, |sample| sample.finetune)
}

impl State {
    /// Gets a note ready to start, with what effect 5 says of how.
    fn prepare(&mut self) {
        (self.looped, self.turned, self.backwards, self.ready, self.gliding) = (true, false, false, true, false);
        for parameter in self.cell.with(5) {
            let says = |digit: u8| parameter & 15 == digit || parameter >> 4 == digit;
            self.looped &= !says(1);
            self.backwards |= says(2);
            self.turned ^= says(3);
        }
    }

    /// The effects that share number 14, as a row is read.
    fn extended(&mut self, parameter: u8, new: bool) {
        let low = parameter & 15;
        let slide = low as u16 * if new { 16 } else { 2 };
        match parameter >> 4 {
            0 => self.vibrato_scale = low,
            1 if self.period > slide + HIGHEST => {
                if !new {
                    self.period -= slide;
                    self.tell_pitch = true;
                } else if low != 0 {
                    self.slide = slide;
                }
            }
            2 if self.period < if new { LOWEST } else { OLD_LOWEST } => {
                if !new {
                    self.period += slide;
                    self.tell_pitch = true;
                } else if low != 0 {
                    self.slide = slide;
                }
            }
            8 if new => self.row_delay = low,
            9 if low != 0 || !new => self.retrigger = low,
            0xA if !new => self.volume = self.volume.saturating_add(low << 2),
            0xB if !new => self.volume = self.volume.saturating_sub(low << 2),
            0xA if low != 0 => self.fine_volume = self.fine_volume & 15 | low << 4,
            0xB if low != 0 => self.fine_volume = self.fine_volume & 0xF0 | low,
            0xC => self.cut = low,
            0xD if self.cell.note != 0 => self.note_delay = low,
            _ => {}
        }
    }

    /// A tick of a vibrato, about the note's own period.
    fn vibrate(&mut self, shift: u32, lowest: u16, clock: u32, finetune: i16) {
        let swing = (wave(self.vibrato_place) * self.vibrato_scale as i32 * (self.vibrato & 15) as i32) >> 7 << shift;
        let swing = swing as u16;
        let period = if self.vibrato_place < 0 { self.period.wrapping_sub(swing) } else { self.period.wrapping_add(swing) };
        self.vibrato_place = next_place(self.vibrato_place, self.vibrato);
        // (Beyond either end the last stays.)
        self.pitch(if period < lowest { period } else { 0 }, clock, finetune);
        self.bent = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Loop, Pattern, Sample, UltraSample};

    const ROWS: usize = 64;
    const RATE: u32 = 48_000;
    /// The note a sample plays at a quarter of its speed for, and two octaves
    /// above, its middle C.
    const C0: u8 = 1;
    const C2: u8 = 25;

    fn cell(note: u8, effects: u8, low: u8, high: u8) -> UltraCell {
        UltraCell { note, instrument: (note != 0) as u8, effects, low, high }
    }

    /// A song of one pattern whose rows are given for each channel. Its
    /// samples: one that does not loop, one that does, there and back.
    fn player(version: u8, rows: &[&[UltraCell]]) -> Player {
        let channels = rows[0].len();
        let mut module = Module::new(Format::It);
        module.type_name = "ult".into();
        module.channels = channels;
        module.channel_settings = vec![ChannelSetting { pan: 7 * 17, ..ChannelSetting::default() }; channels];
        let sample = Sample { volume: 64, global_volume: 64, c5_speed: 16_726, data: vec![8000; 20_000], ..Sample::default() };
        let sustain = Loop { kind: LoopKind::PingPong, start: 1000, end: 2000 };
        module.samples = vec![sample.clone(), Sample { sustain, ..sample }];
        let mut cells = rows.concat();
        cells.resize(ROWS * channels, UltraCell::default());
        module.patterns = vec![Pattern { rows: ROWS, cells: vec![Cell::default(); ROWS * channels] }];
        module.orders = vec![0, 0];
        let sample = UltraSample { volume: 128, speed: 8363, finetune: 0 };
        module.ultratracker =
            Some(Box::new(UltraTracker { version, patterns: vec![cells], samples: vec![sample, sample] }));
        Player::new(Song::new(module), RATE)
    }

    /// The first channel after each tick of some rows.
    fn states(version: u8, rows: &[UltraCell]) -> Vec<State> {
        let each: Vec<&[UltraCell]> = rows.iter().map(std::slice::from_ref).collect();
        let mut player = player(version, &each);
        (0..rows.len() * 6)
            .map(|_| {
                player.skip_tick();
                player.channels[0].ultra
            })
            .collect()
    }

    #[test]
    fn periods_are_as_in_the_program_s_memory() {
        let periods = periods(8363);
        assert_eq!((periods[0], periods[12]), (27403, 13668));
        for (index, period) in periods.iter().enumerate().take(60) {
            assert!((*period as i32 / 8 - OLD_PERIODS[index] as i32).abs() <= OLD_PERIODS[index] as i32 / 100 + 1, "{index}");
        }
        assert!(super::periods(0).iter().all(|period| *period != 1));
    }

    #[test]
    fn volumes_are_as_in_the_program_s_memory() {
        let volumes = [0, 1, 2, 3, 4, 5, 9, 64, 65, 127, 128, 129, 255].map(card_volume);
        assert_eq!(volumes, [608, 2047, 2303, 2432, 2559, 2624, 2848, 3583, 3588, 3836, 3839, 3842, 4094]);
        assert_eq!(gain(LOUDEST), 1.0);
    }

    #[test]
    fn a_new_tempo_waits_a_tick_only_in_1_6() {
        let rows = [cell(0, 0x0F, 250, 0)];
        let lengths = |version: u8| {
            let mut player = player(version, &[&rows]);
            [0; 3].map(|_| player.next_tick() as f64 / RATE as f64)
        };
        let near = |lengths: [f64; 3], expected: [f64; 3]| {
            assert!(lengths.iter().zip(expected).all(|(length, expected)| (length - expected).abs() < 3e-5), "{lengths:?}");
        };
        near(lengths(4), [0.02016, 0.01024, 0.01024]);
        // (Version 1.5's row with a tempo is as much longer as it took to
        // come to it.)
        near(lengths(3), [0.01 + OLD_ROW, 0.01, 0.01]);
    }

    #[test]
    fn a_tempo_in_1_5_waits_for_the_voices_up_to_it() {
        let length = |tempo_first: bool| {
            let (note, tempo) = (cell(C2, 0, 0, 0), cell(0, 0x0F, 125, 0));
            let mut second = [note, tempo];
            if tempo_first {
                second.swap(0, 1);
            }
            let mut player = player(3, &[&[note, note], &second]);
            (0..6).for_each(|_| { player.next_tick(); });
            player.next_tick() as f64 / RATE as f64
        };
        assert!((length(true) - 0.02 - OLD_ROW).abs() < 3e-5, "{}", length(true));
        assert!(length(false) > length(true) + 5e-4, "{}", length(false));
    }

    #[test]
    fn a_speed_of_0_is_the_first_speed_and_tempo() {
        let mut player = player(4, &[&[cell(0, 0xFF, 3, 200)], &[cell(0, 0x0F, 0, 0)]]);
        player.skip_tick();
        assert_eq!((player.speed, player.tempo), (3, 200));
        (0..3).for_each(|_| { player.skip_tick(); });
        assert_eq!((player.speed, player.tempo), (6, 125));
    }

    #[test]
    fn a_tremolo_swings_twice_its_wave() {
        let sent: Vec<u16> = states(4, &[cell(C2, 7, 0x4A, 0), cell(0, 7, 0, 0)]).iter().map(|state| state.to).collect();
        let to = |volume: u8| ((card_volume(volume) >> 4) - 8) << 4;
        // (The wave at 0, 45, 83, 112 and 127 of 127, for a depth of 10, then down.)
        assert_eq!(sent[..5], [128, 128 + 56, 128 + 100, 255, 255].map(to));
        assert_eq!(sent[8..11], [128, 128 - 56, 128 - 100].map(to));
    }

    #[test]
    fn slides_remember_only_in_1_6() {
        let rows = [cell(C0, 0x01, 2, 0), cell(0, 0x02, 0, 0), cell(0, 0x01, 0, 0)];
        let new: Vec<u16> = states(4, &rows).iter().map(|state| state.period).collect();
        assert_eq!((new[0], new[5], new[11], new[17]), (27403, 27403 - 160, 27403, 27403 - 160));
        let old: Vec<u16> = states(3, &rows).iter().map(|state| state.period).collect();
        assert_eq!((old[0], old[5], old[17]), (3424, 3424 - 20, 3424 - 20));
    }

    #[test]
    fn fine_effects_come_a_tick_later_in_1_6() {
        let rows = [cell(C2, 0xEE, 0x11, 0xB4)];
        let of = |version: u8| -> Vec<(u16, u8)> { states(version, &rows).iter().map(|state| (state.period, state.volume)).collect() };
        let first = periods(8363)[C2 as usize - 1];
        assert_eq!(of(4)[..3], [(first, 128), (first - 16, 112), (first - 16, 112)]);
        assert_eq!(of(3)[..2], [(854, 112), (854, 112)]);
    }

    #[test]
    fn an_arpeggio_moves_the_note_in_1_5() {
        let rows = [cell(C2, 0, 0, 0x37), UltraCell::default()];
        let periods = periods(8363);
        let hertz = |index: u8| CLOCK / periods[(C2 - 1 + index) as usize] as u32;
        let new: Vec<u32> = states(4, &rows).iter().map(|state| state.hertz).collect();
        assert_eq!(new[..7], [hertz(3), hertz(7), hertz(0), hertz(3), hertz(7), hertz(0), hertz(0)]);
        let old: Vec<u16> = states(3, &rows).iter().map(|state| state.period).collect();
        let at = |index: u8| OLD_PERIODS[(C2 - 1 + index) as usize];
        assert_eq!(old[..7], [at(0), at(3), at(7), at(0), at(3), at(7), at(7)]);
    }

    #[test]
    fn a_glide_goes_on_until_it_arrives() {
        let rows = [cell(C2, 0, 0, 0), cell(C2 + 1, 0x03, 1, 0), UltraCell::default(), UltraCell::default()];
        let states = states(3, &rows);
        assert_eq!((states[11].period, states[17].period), (856 - 10, 856 - 20));
        assert_eq!((states[23].period, states[23].gliding), (856 - 30, true));
    }

    #[test]
    fn a_loud_note_comes_in_slowly() {
        // Its ramp begins beyond the card's highest volume, which comes
        // round to its lowest. (One not so loud is there at once.)
        let mut now = State { from: CLOSED, to: CLOSED, ..State::default() };
        now.send_volume(200);
        assert_eq!((now.from, now.to), (0xF10, 0xF10));
        let mut now = State { from: CLOSED, to: CLOSED, ..State::default() };
        now.send_volume(255);
        assert_eq!((now.from, now.to), (0x10, 0xF70));
        now.age = 100.0;
        assert_eq!(now.level(), 0x10 + 1700);
        // Told twice it is there at once.
        now.age = 0.0;
        now.send_volume(255);
        assert_eq!(now.from, now.to);
    }

    #[test]
    fn effect_5_picks_the_way() {
        let start = |version: u8, instrument: u8, parameter: u8| {
            let note = UltraCell { instrument, ..cell(C2, 0x95, parameter, 1) };
            let mut player = player(version, &[&[note]]);
            player.skip_tick();
            let voice = &player.voices[0];
            (voice.layout, voice.in_sustain, voice.active)
        };
        assert_eq!(start(4, 1, 0), (Layout::Forwards, false, true));
        assert_eq!(start(4, 2, 0), (Layout::Forwards, true, true));
        assert_eq!(start(4, 2, 0x10), (Layout::Forwards, false, true));
        assert_eq!(start(4, 1, 2), (Layout::Whole, false, true));
        assert_eq!(start(4, 2, 2), (Layout::Backwards, false, true));
        assert_eq!(start(3, 2, 2), (Layout::Whole, false, true));
        assert_eq!(start(4, 2, 3), (Layout::Turned, false, true));
    }

    #[test]
    fn a_loop_is_left_forwards() {
        let mut player = player(4, &[&[UltraCell { instrument: 2, ..cell(49, 0, 0, 0) }], &[cell(0, 0x05, 0x0C, 0)]]);
        for _ in 0..6 {
            player.skip_tick();
        }
        assert!(player.voices[0].in_sustain);
        player.skip_tick();
        assert!(!player.voices[0].in_sustain);
        for _ in 0..600 {
            player.skip_tick();
        }
        // Past the sample's end the card holds its last value.
        assert_eq!((player.voices[0].active, player.active_voices(), player.channel_level(0)), (true, 0, [0.0; 2]));
        let (mut left, mut right) = ([0.0; 64], [0.0; 64]);
        player.render(&mut left, &mut right, None);
        assert!(left[0] > 0.01 && left.iter().all(|value| (value - left[0]).abs() < 1e-5), "{left:?}");
    }

    #[test]
    fn delays_and_breaks() {
        // A delayed note leaves the last until its tick; the lower effect's
        // break wins.
        let rows: [&[UltraCell]; 2] = [&[cell(C2, 0, 0, 0)], &[UltraCell { instrument: 2, ..cell(C2, 0xDE, 0xD3, 0x05) }]];
        let mut player = player(4, &rows);
        let mut samples = Vec::new();
        for _ in 0..13 {
            player.skip_tick();
            samples.push(player.voices[0].sample);
        }
        assert_eq!(samples[..12], [0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1]);
        assert_eq!((player.order(), player.row()), (1, 5));
    }

    #[test]
    fn rows_can_be_read_late_in_1_6() {
        let rows = [cell(0, 0x0E, 0x82, 0), cell(C2, 0, 0, 0)];
        let states = states(4, &rows);
        assert_eq!(states.iter().position(|state| state.note != 0), Some(8));
    }

    #[test]
    fn whatever_the_cells_it_goes_on() {
        let mut random = 1u32;
        let mut next = || {
            random = random.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (random >> 16) as u8
        };
        for version in [1, 3, 4, 4] {
            let rows: Vec<Vec<UltraCell>> = (0..ROWS)
                .map(|_| {
                    (0..4)
                        .map(|_| UltraCell { note: next(), instrument: next() & 3, effects: next(), low: next(), high: next() })
                        .collect()
                })
                .collect();
            let rows: Vec<&[UltraCell]> = rows.iter().map(|row| row.as_slice()).collect();
            let mut player = player(version, &rows);
            let (mut left, mut right) = (vec![0.0; 4 * RATE as usize], vec![0.0; 4 * RATE as usize]);
            player.render(&mut left, &mut right, None);
            assert!(left.iter().chain(&right).all(|value| value.is_finite() && value.abs() < 8.0));
        }
    }

    #[test]
    fn seeking_lands_where_playing_does_and_blocks_do_not_matter() {
        let rows: [&[UltraCell]; 4] = [
            &[cell(C2, 0x04, 0x46, 0), cell(C2 + 7, 0, 0x37, 0)],
            &[cell(C2 + 2, 0xE7, 0x86, 0x93), UltraCell::default()],
            &[cell(C2, 0xA1, 3, 0x40), cell(C2, 0x0C, 255, 0)],
            &[UltraCell::default(), cell(C2, 0x0E, 0xD2, 0)],
        ];
        for version in [3, 4] {
            let length = RATE as usize;
            let (mut left, mut right) = (vec![0.0; length], vec![0.0; length]);
            player(version, &rows).render(&mut left, &mut right, None);
            let mut other = player(version, &rows);
            let (mut part, mut side) = (vec![0.0; length], vec![0.0; length]);
            for (part, side) in part.chunks_mut(777).zip(side.chunks_mut(777)) {
                other.render(part, side, None);
            }
            let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4);
            assert!(near(&left, &part) && near(&right, &side));
            let at = length / 3;
            let mut sought = player(version, &rows);
            sought.seek_exact(at as f64 / RATE as f64);
            let (mut part, mut side) = (vec![0.0; length - at], vec![0.0; length - at]);
            sought.render(&mut part, &mut side, None);
            // (Past what a ramp under way at the time leaves.)
            assert!(near(&left[at + 512..], &part[512..]), "version {version}");
        }
    }

    #[test]
    fn a_row_s_notes_start_one_after_another() {
        for version in [3, 4] {
            let note = cell(C2, 0, 0, 0);
            let mut player = player(version, &[&[note, UltraCell::default(), note, note]]);
            player.skip_tick();
            let start = |channel: usize| player.ultra.spent as u32 + (channel as f64 * START * RATE as f64) as u32;
            // (Counted from before the tick was run.)
            let mut fresh = self::player(version, &[&[note, UltraCell::default(), note, note]]);
            fresh.next_tick();
            assert_eq!([0, 2, 3].map(|channel: usize| fresh.voices[channel].wait), [0, 1, 2].map(start), "version {version}");
        }
    }
}
