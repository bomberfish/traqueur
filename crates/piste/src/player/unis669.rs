//! Songs in UNIS 669's extended format, played as its version 1.10 did.
//!
//! It played on a Gravis Ultrasound alone, called by the card's own timer,
//! and works in hertz. All of this is from its code.

use super::screamtracker::letter;
use super::ultratracker::gain;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, Module, VolCmd};
use crate::song::Song;

/// What it takes each note for: 46 for each step of the card's, which is
/// 44100/1024 Hz. The last four are off the end of its octaves.
const NOTES: [u16; 64] = [
    2166, 2300, 2453, 2607, 2760, 2913, 3067, 3258, 3450, 3642, 3872, 4102,
    4332, 4600, 4868, 5175, 5482, 5788, 6133, 6517, 6900, 7283, 7743, 8203,
    8663, 9200, 9737, 10312, 10925, 11577, 12267, 12995, 13800, 14605, 15487, 16407,
    17365, 18400, 19473, 20623, 21850, 23153, 24533, 25990, 27600, 29210, 30973, 32813,
    34730, 36800, 38947, 41247, 43700, 46307, 49067, 51980, 55200, 58420, 61947, 65535,
    0, 0, 0, 0,
];
/// The lowest of them, as piste counts notes.
const LOWEST: u8 = 37;
const HERTZ_A_STEP: u16 = 46;

/// The upper byte of the card's volume for each of the format's.
const VOLUMES: [u8; 16] = [
    0x04, 0x90, 0xA8, 0xB6, 0xBE, 0xC3, 0xC7, 0xCB, 0xCF, 0xD2, 0xD4, 0xD6, 0xD8, 0xDA, 0xDC, 0xDE,
];
const LOUDEST: u8 = 15;
/// What it ramps a voice down to before a note.
const CLOSED: u8 = 0x20;

/// Ticks to a row for each tempo, less one.
const TEMPOS: [u8; 16] = [0, 2, 5, 8, 11, 14, 17, 20, 24, 26, 29, 33, 36, 41, 44, 47];

const VIBRATO: [i16; 13] = [0, 780, 1369, 1625, 1472, 972, 230, -576, -1228, -1587, -1561, -1152, -448];
/// What a slide's parameter counts in on each tick.
const SLIDE: u16 = 14;
/// Above this a slide up ends.
const TOP: u16 = 65000;

/// The card's timer: 33 times 320 microseconds.
const TICK: f64 = 33.0 * 320e-6;
/// What a call takes besides, in seconds. It matters where the waiting is
/// within a hundredth of a tick: played on PCs of five speeds such rows were
/// late 9 times in 15.
const WORK: f64 = 60e-6;
/// The card's rate, playing 14 voices.
pub(super) const CARD_RATE: f64 = 44_100.0;

#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    tempo: u8,
    /// Seconds this tick has spent waiting for the card's volume ramps.
    busy: f64,
    /// The part of a frame left over.
    carry: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Effect {
    #[default]
    None,
    Up(u8),
    Down(u8),
    To(u8),
    Vibrato(u8),
    /// Ticks between, less one.
    Retrigger(u8),
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    hertz: u16,
    /// Added for a time: by a vibrato, or on one row.
    bend: u16,
    target: u16,
    volume: u8,
    effect: Effect,
    vibrato_place: u8,
    waited: u8,
    repeats: u8,
    pan: u8,
    /// What the card was last told: its step, and its volume's upper byte.
    step: u16,
    card_volume: u8,
}

/// Whether the song is in UNIS 669's own format.
pub(super) fn made(module: &Module) -> bool {
    module.type_name == "669" && module.tracker == "UNIS 669"
}

impl State {
    fn send_pitch(&mut self) {
        self.step = self.hertz.wrapping_add(self.bend) / HERTZ_A_STEP;
    }

    /// Ramps the card's volume to another, by 63 a frame, and waits for it.
    fn ramp(&mut self, clock: &mut Clock, to: u8) {
        // (It is over in the frame after it gets there.)
        let frames = (self.card_volume.abs_diff(to) as f64 * 16.0 / 63.0).ceil() + 1.0;
        clock.busy += frames / CARD_RATE;
        self.card_volume = to;
    }

    fn send_volume(&mut self, clock: &mut Clock) {
        self.ramp(clock, VOLUMES[self.volume.min(LOUDEST) as usize]);
    }

    /// A row's effect. Those with none leave the last one to go on, unless
    /// there is a note.
    fn read(&mut self, cell: Cell, note: Option<u16>, clock: &mut Clock) {
        const SPEED: u8 = letter(b'A');
        const UP: u8 = letter(b'F');
        const DOWN: u8 = letter(b'E');
        const TO: u8 = letter(b'G');
        const VIBRATO: u8 = letter(b'H');
        const PAN: u8 = letter(b'P');
        const RETRIGGER: u8 = letter(b'Q');
        const ADJUST: u8 = letter(b'S');
        let amount = cell.param & 15;
        if let Some(note) = note {
            if cell.effect == TO {
                (self.effect, self.target) = (Effect::To(amount << 2), note);
            } else {
                self.hertz = note;
            }
        }
        match cell.effect {
            UP => self.effect = Effect::Up(amount),
            DOWN => self.effect = Effect::Down(amount),
            TO => {}
            VIBRATO => self.effect = Effect::Vibrato(amount),
            RETRIGGER => {
                self.effect = Effect::Retrigger(amount);
                (self.waited, self.repeats) = (0, 0);
            }
            ADJUST => (self.effect, self.bend) = (Effect::None, (amount as u16) << 4),
            PAN => {
                self.effect = Effect::None;
                match cell.param {
                    0x4F => self.pan = self.pan.saturating_sub(1),
                    0xF4 => self.pan = (self.pan + 1).min(15),
                    _ => {}
                }
            }
            SPEED => {
                clock.tempo = amount;
                if note.is_some() {
                    self.effect = Effect::None;
                }
            }
            _ if note.is_some() => self.effect = Effect::None,
            _ => {}
        }
    }

    /// A tick of its effect. Gives whether the note starts again.
    fn tick(&mut self) -> bool {
        match self.effect {
            Effect::None => return false,
            Effect::Up(amount) => {
                self.hertz = self.hertz.wrapping_add(amount as u16 * SLIDE);
                if self.hertz > TOP {
                    self.effect = Effect::None;
                }
            }
            Effect::Down(amount) => match self.hertz.checked_sub(amount as u16 * SLIDE) {
                Some(hertz) => self.hertz = hertz,
                None => (self.hertz, self.effect) = (0, Effect::None),
            },
            Effect::To(amount) => {
                let by = amount as u16 * SLIDE;
                if self.hertz == self.target {
                    self.effect = Effect::None;
                    return false;
                }
                let up = self.hertz < self.target;
                self.hertz = if up { self.hertz.wrapping_add(by) } else { self.hertz.wrapping_sub(by) };
                if if up { self.hertz >= self.target } else { self.hertz <= self.target } {
                    (self.hertz, self.effect) = (self.target, Effect::None);
                }
            }
            Effect::Vibrato(amount) => {
                let wave = VIBRATO[self.vibrato_place as usize % VIBRATO.len()];
                let sway = |wave: i16| (wave as i32 * amount as i32 >> 4) as i16;
                // (Rounded towards nothing, either way.)
                self.bend = if wave < 0 { !sway(!wave) } else { sway(wave) } as u16;
                self.vibrato_place = (self.vibrato_place + 1) % VIBRATO.len() as u8;
            }
            Effect::Retrigger(gap) => {
                if self.waited < gap {
                    self.waited += 1;
                    return false;
                }
                self.waited = 0;
                if self.repeats >= 4 {
                    self.effect = Effect::None;
                }
                self.repeats += 1;
                return true;
            }
        }
        self.send_pitch();
        false
    }
}

impl Player {
    pub(super) fn unis_reset(&mut self, module: &Module) {
        if !made(module) {
            return;
        }
        self.unis = Clock::default();
        for (state, setting) in self.channels.iter_mut().zip(&module.channel_settings) {
            state.unis = State { pan: setting.pan / 17, card_volume: VOLUMES[0], ..State::default() };
        }
    }

    /// Plays a tick and returns how many frames it is.
    pub(super) fn unis_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        self.unis.busy = 0.0;
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            self.speed = TEMPOS[self.unis.tempo as usize & 15] as u32 + 1;
        }
        for channel in 0..self.channels.len() {
            if self.channels[channel].unis.tick() {
                self.unis_start(song, channel);
            }
        }
        for state in &mut self.channels {
            let now = &state.unis;
            state.volume = (now.volume as i32 * 64 + 8) / LOUDEST as i32;
            state.pan = now.pan as i32 * 17;
            // (Only for show.)
            state.period = -(now.step as i32);
        }
        self.update_voices(song);

        self.tick_heard = self.tick;
        self.tick += 1;
        // The timer's calls while it is still waiting are lost, so a row with
        // many notes takes longer.
        let calls = ((self.unis.busy + WORK) / TICK).floor() + 1.0;
        let exact = calls * TICK * self.rate as f64 / self.tempo_factor + self.unis.carry;
        let whole = exact.floor().max(1.0);
        self.unis.carry = exact - whole;
        self.row_done = self.tick >= self.speed;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        whole as u32
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn unis_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        // (A pattern's own tempo counts from its first row.)
        if self.row == 0 && channel == 0 {
            self.unis.tempo = song.module.pattern_speeds.get(self.pattern).copied().unwrap_or(4);
        }
        let state = &mut self.channels[channel];
        state.cell = cell;
        let now = &mut state.unis;
        now.bend = 0;
        let note = (LOWEST..LOWEST + 64).contains(&cell.note).then(|| NOTES[(cell.note - LOWEST) as usize]);
        now.read(cell, note, &mut self.unis);
        if cell.vol_cmd == VolCmd::Volume {
            now.volume = ((cell.vol as u32 * LOUDEST as u32 + 32) / 64).min(LOUDEST as u32) as u8;
        }
        if note.is_some() {
            // A slide to the note starts the sample again as well, at the
            // pitch it had.
            state.pattern_note = cell.note;
            state.instrument = cell.instrument as usize;
            state.sample = state.instrument.wrapping_sub(1);
            return self.unis_start(song, channel);
        }
        if cell.effect == letter(b'S') {
            now.send_pitch();
        }
        if cell.vol_cmd == VolCmd::Volume {
            now.send_volume(&mut self.unis);
        }
    }

    /// Starts a channel's sample, once the card has closed its voice.
    fn unis_start(&mut self, song: &Song, channel: usize) {
        let now = &mut self.channels[channel].unis;
        now.ramp(&mut self.unis, CLOSED);
        now.send_pitch();
        let late = (self.unis.busy * self.rate as f64 / self.tempo_factor) as u32;
        now.send_volume(&mut self.unis);
        self.displace(&song.module, channel);
        let state = &self.channels[channel];
        if song.sample_frames(state.sample) == 0 {
            return;
        }
        self.voices[channel] = Voice {
            active: true,
            foreground: true,
            channel,
            sample: state.sample,
            pattern_note: state.pattern_note,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            late,
            ..Voice::default()
        };
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn unis_increment(&self, voice: &Voice) -> u64 {
        // (The card does not look at the lowest bit.)
        let hertz = (self.channels[voice.channel].unis.step & !1) as f64 * CARD_RATE / 1024.0;
        (hertz / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn unis_level(&self, channel: usize) -> f32 {
        let card = |volume: u8| gain((volume as u16) << 4);
        card(self.channels[channel].unis.card_volume) / card(VOLUMES[LOUDEST as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Pattern, Sample};

    const C: u8 = LOWEST + 24;
    const SPEED: u8 = letter(b'A');
    const DOWN: u8 = letter(b'E');
    const UP: u8 = letter(b'F');
    const TO: u8 = letter(b'G');
    const VIBRATE: u8 = letter(b'H');
    const PAN: u8 = letter(b'P');
    const REPEAT: u8 = letter(b'Q');
    const ADJUST: u8 = letter(b'S');

    fn cell(note: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument: (note != 0) as u8, effect, param, vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() }
    }

    /// On two channels, three ticks to a row.
    fn player(cells: &[[Cell; 2]]) -> Player {
        let mut module = Module::new(Format::It);
        module.type_name = "669".into();
        module.tracker = "UNIS 669".into();
        module.channels = 2;
        module.channel_settings = [4, 11].map(|pan| ChannelSetting { pan: pan * 17, ..ChannelSetting::default() }).to_vec();
        module.samples = vec![Sample { volume: 64, global_volume: 64, data: vec![8000; 60_000], ..Sample::default() }];
        module.pattern_speeds = vec![1];
        module.patterns = vec![Pattern { rows: cells.len(), cells: cells.concat() }];
        module.orders = vec![0];
        Player::new(Song::new(module), 48_000)
    }

    /// What the first channel comes to on each tick.
    fn ticks<T>(cells: &[Cell], look: impl Fn(&Player) -> T) -> Vec<T> {
        let mut player = player(&cells.iter().map(|&cell| [cell, Cell::default()]).collect::<Vec<_>>());
        let mut seen = Vec::new();
        while player.skip_tick() != 0 {
            seen.push(look(&player));
        }
        seen
    }

    fn hertz(cells: &[Cell]) -> Vec<u16> {
        ticks(cells, |player| player.channels[0].unis.hertz)
    }

    #[test]
    fn slides_last_until_a_note_or_effect() {
        assert_eq!(hertz(&[cell(C, UP, 1), cell(0, 0, 0)]), [8677, 8691, 8705, 8719, 8733, 8747]);
        assert_eq!(hertz(&[cell(C, DOWN, 2), cell(C, 0, 0)])[2..], [8579, 8663, 8663, 8663]);
        // By four times as much towards a note, 537 away.
        assert_eq!(hertz(&[cell(C, 0, 0), cell(C + 1, TO, 4)])[3..], [8887, 9111, 9200]);
    }

    #[test]
    fn a_vibrato_and_an_adjustment_are_beside_the_pitch() {
        let steps = |cells: &[Cell]| ticks(cells, |player| player.channels[0].unis.step);
        assert_eq!(steps(&[cell(C, VIBRATE, 8), cell(0, 0, 0)]), [188, 196, 203, 205, 204, 198]);
        // Nothing tells the card that it is over.
        assert_eq!(steps(&[cell(C, ADJUST, 15), cell(0, 0, 0)]), [193; 6]);
    }

    #[test]
    fn a_note_repeats_five_times() {
        let mut player = player(&vec![[cell(C, REPEAT, 1), Cell::default()], [Cell::default(); 2], [Cell::default(); 2], [Cell::default(); 2], [Cell::default(); 2]]);
        let mut starts = Vec::new();
        for tick in 0..15 {
            player.skip_tick();
            if player.channels[0].unis.repeats as usize > starts.len() {
                starts.push(tick);
            }
        }
        assert_eq!(starts, [1, 3, 5, 7, 9]);
    }

    #[test]
    fn a_step_of_pan_is_one_of_the_card_s() {
        assert_eq!(ticks(&[cell(C, PAN, 0xF4), cell(0, PAN, 0xF4)], |player| player.channels[0].pan)[2..4], [5 * 17, 6 * 17]);
    }

    #[test]
    fn the_second_note_waits_for_the_first() {
        let mut player = player(&[[cell(C, 0, 0); 2]]);
        player.next_tick();
        // The first closes from 4 to 32 in 9 of the card's frames, opens to
        // 222 in 50, and then the second closes.
        assert_eq!((player.voices[0].late, player.voices[1].late), (9, 74));
    }

    #[test]
    fn speeds_are_ticks_to_a_row() {
        let length = |tempo: u8| ticks(&[cell(C, SPEED, tempo), cell(0, 0, 0)], |_| ()).len();
        assert_eq!((length(0), length(1), length(2), length(15)), (2, 6, 12, 96));
    }
}
