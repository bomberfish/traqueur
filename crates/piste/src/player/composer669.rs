//! Songs Composer 669 saved, played as its version 1.3 did.
//!
//! It mixed in pairs of frames, each as far through the sample as a note's
//! step says, and all its effects do is add to that step. All of this is
//! from its code.

use super::screamtracker::letter;
use super::screamtracker2::distance;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, Module, VolCmd};
use crate::song::Song;

/// How far each note goes through its sample in two frames, in 256ths.
const STEPS: [i16; 60] = [
    49, 51, 55, 58, 61, 65, 69, 73, 77, 82, 87, 92,
    98, 103, 110, 116, 123, 130, 138, 146, 155, 164, 174, 185,
    196, 207, 220, 233, 247, 261, 277, 293, 311, 329, 349, 370,
    392, 415, 440, 466, 494, 523, 554, 587, 622, 659, 699, 740,
    784, 831, 880, 932, 988, 1047, 1109, 1175, 1245, 1319, 1398, 1481,
];
/// The lowest of them, as piste counts notes.
const LOWEST: u8 = 37;

/// The seconds two frames last: 23 millionths for each byte of the four.
const PAIR: f64 = 92e-6;
/// Two buffers of 350 frames.
const PAIRS_A_TICK: u32 = 350;
const LOUDEST: u8 = 15;

#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    /// Ticks to a row, and those left of this one.
    speed: u8,
    left: u32,
    /// The part of a frame left over.
    carry: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    step: i16,
    volume: u8,
    /// What each tick adds to the step, or takes from it.
    slide: i16,
    down: bool,
    /// Whether it turns about on every tick (a vibrato).
    turns: bool,
    /// Ticks until a portamento is at its note, if there is one.
    ticks: u16,
    target: i16,
    /// What `d` has added to the note.
    adjusted: i16,
}

/// Whether Composer 669 saved the song. (UNIS 669, which also saves these,
/// is another program.)
pub(super) fn made(module: &Module) -> bool {
    module.type_name == "669" && module.tracker == "Composer 669"
}

/// Slides go by odd numbers.
fn odd(amount: u8) -> i16 {
    (amount as i16 * 2 - 1).max(0)
}

impl State {
    fn still(&mut self) {
        (self.slide, self.ticks, self.turns, self.adjusted) = (0, 0, false, 0);
    }

    fn glide(&mut self, target: i16, amount: u8) {
        self.target = target;
        self.down = target <= self.step;
        let slide = odd(amount);
        if slide != 0 {
            self.slide = slide;
            // (Of no ticks at all, when it is nearly there: then nothing
            // stops it, and it goes on past.)
            self.ticks = target.abs_diff(self.step) / slide as u16;
        }
    }

    fn effect(&mut self, effect: u8, amount: u8) {
        self.step = self.step.wrapping_sub(self.adjusted);
        self.still();
        const BESIDE: u8 = b'@';
        match effect.wrapping_add(BESIDE) {
            b'F' => (self.down, self.slide) = (false, odd(amount)),
            b'E' => (self.down, self.slide) = (true, odd(amount)),
            b'S' => {
                self.adjusted = amount as i16 * 2;
                self.step = self.step.wrapping_add(self.adjusted);
            }
            b'H' => (self.turns, self.slide) = (true, amount as i16 * 16),
            _ => {}
        }
    }

    fn tick(&mut self) {
        self.down ^= self.turns;
        if self.ticks > 0 {
            self.ticks -= 1;
            if self.ticks == 0 {
                (self.slide, self.step) = (0, self.target);
            }
        }
        self.step = if self.down { self.step.wrapping_sub(self.slide) } else { self.step.wrapping_add(self.slide) };
    }
}

impl Player {
    /// Plays a tick and returns how many frames it is.
    pub(super) fn composer_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            if self.row == 0 {
                self.composer.speed = module.pattern_speeds.get(self.pattern).copied().unwrap_or(4);
            }
            for channel in &self.channels {
                if channel.cell.effect == letter(b'A') {
                    self.composer.speed = channel.cell.param;
                }
            }
            // (Its count of ticks is a byte, taken down before it is looked
            // at.)
            self.speed = if self.composer.speed == 0 { 256 } else { self.composer.speed as u32 };
            self.composer.left = self.speed;
        }
        for state in &mut self.channels {
            let now = &mut state.composer;
            now.tick();
            state.volume = (now.volume as i32 * 64 + 8) / LOUDEST as i32;
            // (Only for show.)
            state.period = -(now.step.max(0) as i32);
        }
        self.update_voices(song);

        self.tick_heard = self.tick;
        self.tick += 1;
        self.composer.left -= 1;
        let exact = PAIRS_A_TICK as f64 * PAIR * self.rate as f64 / self.tempo_factor + self.composer.carry;
        let whole = exact.floor().max(1.0);
        self.composer.carry = exact - whole;
        self.row_done = self.composer.left == 0;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        whole as u32
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn composer_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        let state = &mut self.channels[channel];
        state.cell = cell;
        let now = &mut state.composer;
        if cell.vol_cmd == VolCmd::Volume {
            now.volume = ((cell.vol as u32 * LOUDEST as u32 + 32) / 64).min(LOUDEST as u32) as u8;
        }
        if cell.note == 0 {
            if cell.effect != 0 {
                now.effect(cell.effect, cell.param & 15);
            }
            return;
        }
        let step = STEPS[(cell.note.saturating_sub(LOWEST) as usize).min(STEPS.len() - 1)];
        now.still();
        if cell.effect == letter(b'G') {
            // The sample goes on, whichever the cell names.
            now.glide(step, cell.param & 15);
            return;
        }
        now.step = step;
        if cell.effect != 0 {
            now.effect(cell.effect, cell.param & 15);
        }
        state.pattern_note = cell.note;
        state.instrument = cell.instrument as usize;
        state.sample = state.instrument.wrapping_sub(1);
        self.displace(&song.module, channel);
        let sample = self.channels[channel].sample;
        if song.sample_frames(sample) == 0 {
            return;
        }
        self.voices[channel] = Voice {
            active: true,
            foreground: true,
            channel,
            sample,
            pattern_note: cell.note,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            ..Voice::default()
        };
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn composer_increment(&self, song: &Song, voice: &Voice) -> u64 {
        // (Taken below nothing, it went backwards, into whatever sample was
        // before it. Here it stands still.)
        let step = (self.channels[voice.channel].composer.step.max(0) as u64) << 8;
        let wave = &song.waves[voice.sample].main;
        let mut place = voice.cursor.position >> (FRAC_BITS - 16);
        // (The mixer may not have gone back to the loop's start yet.)
        let (start, end) = ((wave.loop_start as u64) << 16, (wave.loop_end as u64) << 16);
        if wave.loops() && place >= end {
            place = start + (place - start) % (end - start);
        }
        let way = distance(wave, place, step, PAIRS_A_TICK as u64) as f64 / PAIRS_A_TICK as f64;
        // (The hair more is for a way that is whole.)
        (way / 65536.0 * (1.0 + 1e-9) / (PAIR * self.rate as f64) * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn composer_level(&self, channel: usize) -> f32 {
        self.channels[channel].composer.volume as f32 / LOUDEST as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Loop, LoopKind, Pattern, Sample};

    const C: u8 = LOWEST + 24;
    const UP: u8 = letter(b'F');
    const DOWN: u8 = letter(b'E');
    const TO: u8 = letter(b'G');
    const ADJUST: u8 = letter(b'S');
    const VIBRATO: u8 = letter(b'H');
    const SPEED: u8 = letter(b'A');

    fn cell(note: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument: (note != 0) as u8, effect, param, vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() }
    }

    fn player(cells: &[Cell], speed: u8) -> Player {
        let mut module = Module::new(Format::It);
        module.type_name = "669".into();
        module.tracker = "Composer 669".into();
        module.channels = 1;
        module.channel_settings = vec![ChannelSetting::default()];
        module.samples = vec![Sample { volume: 64, global_volume: 64, data: vec![8000; 30_000], ..Sample::default() }];
        module.pattern_speeds = vec![speed];
        module.patterns = vec![Pattern { rows: cells.len(), cells: cells.to_vec() }];
        module.orders = vec![0];
        Player::new(Song::new(module), 48_000)
    }

    /// The channel's step after each tick.
    fn steps(cells: &[Cell]) -> Vec<i16> {
        let mut player = player(cells, 3);
        let mut steps = Vec::new();
        while player.skip_tick() != 0 {
            steps.push(player.channels[0].composer.step);
        }
        steps
    }

    #[test]
    fn slides_start_at_once_and_last() {
        // By odd numbers, over rows with nothing or a volume alone.
        assert_eq!(steps(&[cell(C, UP, 2), cell(0, 0, 0)]), [199, 202, 205, 208, 211, 214]);
        assert_eq!(steps(&[cell(C, DOWN, 1), cell(0, UP, 0)]), [195, 194, 193, 193, 193, 193]);
        assert_eq!(steps(&[cell(C, UP, 1), cell(C, 0, 0)]), [197, 198, 199, 196, 196, 196]);
    }

    #[test]
    fn a_portamento_ends_on_its_note_or_runs_past() {
        // 11 apart: three ticks of 3, the last of which is the note.
        assert_eq!(steps(&[cell(C, 0, 0), cell(C + 1, TO, 2), cell(0, 0, 0)])[3..], [199, 202, 207, 207, 207, 207]);
        // Already there, or nearer than a tick: nothing ends it.
        assert_eq!(steps(&[cell(C, 0, 0), cell(C, TO, 1)])[3..], [195, 194, 193]);
        assert_eq!(steps(&[cell(C, 0, 0), cell(C + 1, TO, 7)])[3..], [209, 222, 235]);
    }

    #[test]
    fn an_adjustment_is_undone_by_the_next_effect() {
        assert_eq!(steps(&[cell(C, ADJUST, 5), cell(0, 0, 0), cell(0, UP, 1)]), [206, 206, 206, 206, 206, 206, 197, 198, 199]);
    }

    #[test]
    fn a_vibrato_is_to_one_side() {
        assert_eq!(steps(&[cell(C, VIBRATO, 1), cell(0, 0, 0)]), [180, 196, 180, 196, 180, 196]);
        // Which is up, after an odd number of ticks.
        assert_eq!(steps(&[cell(C, VIBRATO, 1), cell(C, VIBRATO, 1)])[3..], [212, 196, 212]);
    }

    #[test]
    fn speeds_are_ticks_to_a_row() {
        let length = |cells: &[Cell]| {
            let mut player = player(cells, 3);
            while player.skip_tick() != 0 {}
            (player.position_seconds() / (350.0 * PAIR)).round()
        };
        assert_eq!(length(&[cell(C, 0, 0), cell(0, SPEED, 5), cell(0, 0, 0)]), 13.0);
        assert_eq!(length(&[cell(C, SPEED, 0)]), 256.0);
    }

    #[test]
    fn a_short_loop_is_a_whole_number_of_pairs() {
        // 1.5 frames of the sample at a time: 10 are 7 of these, not 6.67.
        let mut wave = crate::wave::Wave::default();
        let looped = Loop { kind: LoopKind::Forward, start: 0, end: 10 };
        (wave.loop_start, wave.loop_end) = (looped.start, looped.end);
        assert_eq!(distance(&wave, 0, 3 << 15, 7), 10 << 16 | 0x8000);
    }

    #[test]
    fn seeking_lands_where_playing_would() {
        let cells: Vec<Cell> = (0..64u8)
            .map(|row| match row % 5 {
                0 => cell(C + row % 9, VIBRATO, 2),
                1 => cell(0, UP, 1),
                2 => cell(C + 4, TO, 3),
                3 => cell(0, ADJUST, row % 16),
                _ => cell(C - row % 7, DOWN, 1),
            })
            .collect();
        let mut all = vec![0.0; 48_000 * 2 * 6];
        player(&cells, 3).render_interleaved(&mut all);
        for at in [4_801, 31_234, 100_003, 200_000] {
            let mut sought = player(&cells, 3);
            sought.seek_exact(at as f64 / 48_000.0);
            let mut part = vec![0.0; 9600];
            sought.render_interleaved(&mut part);
            for index in 1000..part.len() {
                assert!((part[index] - all[at * 2 + index]).abs() < 1e-3, "{at} + {index}");
            }
        }
    }
}
