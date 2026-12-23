//! Digi Booster 1.x's songs, a tick at a time as the tracker has them.
//!
//! From the author's own player and the code of version 1.7, which are the
//! same but for how they mix. On every tick a channel has a period and a
//! volume, which its effects change for good; a period of nothing is
//! silence, and an effect beside silence does nothing.

use super::protracker::SINE;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, EFFECT_REVERSE_SAMPLE, Module};
use crate::song::Song;
use crate::tables::PROTRACKER_FINETUNED;
use crate::wave::Layout;

/// The lowest note, as piste counts them.
const LOWEST: u8 = 49;
/// Where slides stop.
const SHORTEST: i32 = 113;
const LONGEST: i32 = 856;
const ROWS: i32 = 64;
const SAMPLES: usize = 31;

const GLIDE: u8 = 3;
const GLIDE_AND_SLIDE: u8 = 5;
const EXTENDED: u8 = 14;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// What is heard, 0 being nothing, and what the last tick left.
    period: i32,
    last: i32,
    /// The note last played, which arpeggios start from.
    note: i32,
    volume: i32,
    /// The effect under way: a row's, until something ends it.
    effect: u8,
    parameter: u8,
    /// Where a glide goes, if one is under way.
    target: i32,
    rises: bool,
    glide: u8,
    up: u8,
    down: u8,
    slide: u8,
    /// The pitch a vibrato is about, 0 when there is none.
    centre: i32,
    vibrato: u8,
    vibrato_at: u8,
    /// Ticks since the last retrigger.
    retrace: u8,
    high_offset: u8,
    off: bool,
    /// The sample last named, and how far each had got when it was left (0
    /// if it had not been): a glide to a sample goes on from there.
    sample: usize,
    left_at: [u64; SAMPLES],
    /// Where `E60` was. A finished loop forgets it.
    loop_order: usize,
    /// The row before it, as the tracker counts.
    loop_row: i32,
}

/// Where the song goes next.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Flow {
    order: i32,
    /// The one before the next row.
    row: i32,
    /// The ticks a pattern delay lasts, if there is one.
    delay: u32,
}

pub(super) fn made(module: &Module) -> bool {
    module.type_name == "digi"
}

/// A note's period on a sample tuned so far off. Past the table's eight steps
/// either way, each is a 140th of the period.
fn tuned(note: u8, finetune: i8) -> i32 {
    let index = note.saturating_sub(LOWEST).min(35) as usize;
    let period = PROTRACKER_FINETUNED[0][index] as i32;
    match finetune {
        -8..=7 => PROTRACKER_FINETUNED[(finetune & 15) as usize][index] as i32,
        _ => period - period * finetune.unsigned_abs() as i32 / 140 * finetune.signum() as i32,
    }
}

/// So many semitones above a period's note, on a sample in tune.
fn above(period: i32, semitones: u8) -> i32 {
    let notes = &PROTRACKER_FINETUNED[0];
    match notes.iter().position(|&note| period >= note as i32) {
        Some(index) => notes[(index + semitones as usize).min(35)] as i32,
        None => period,
    }
}

impl State {
    fn silence(&mut self) {
        (self.period, self.effect, self.parameter) = (0, 0, 0);
    }

    /// What an effect does once, as its row starts.
    fn start_effect(&mut self) {
        let low = self.parameter & 15;
        match (self.effect, self.parameter >> 4) {
            (12, _) => self.volume = self.parameter as i32,
            (EXTENDED, 1) => self.bend(-(low as i32)),
            (EXTENDED, 2) => self.bend(low as i32),
            (EXTENDED, 8) => self.high_offset = low,
            (EXTENDED, 0xA) => self.volume = (self.volume + low as i32).min(64),
            (EXTENDED, 0xB) => self.volume = (self.volume - low as i32).max(0),
            _ => {}
        }
    }

    fn bend(&mut self, by: i32) {
        self.period = if by < 0 { (self.period + by).max(SHORTEST) } else { (self.period + by).min(LONGEST) };
    }

    /// What an effect does on every tick, the row's first among them, which
    /// it counts as the `speed`th. Returns whether the sample starts again.
    fn tick(&mut self, count: u32, speed: u32) -> bool {
        let last = count + 1 == speed;
        if last {
            // The slides have the last tick off.
            match (self.effect, self.parameter >> 4) {
                (0 | GLIDE | 4, _) | (EXTENDED, 9 | 0xC) => {}
                (GLIDE_AND_SLIDE, _) => (self.effect, self.parameter) = (GLIDE, 0),
                _ => (self.effect, self.parameter) = (0, 0),
            }
        }
        if self.period != 0 {
            self.period = self.period.max(SHORTEST);
        }
        if self.period == 0 {
            self.silence();
        }
        let (parameter, low) = (self.parameter, self.parameter & 15);
        let mut again = false;
        match self.effect {
            0 if parameter != 0 => {
                self.period = match (count + 2) % 3 {
                    0 => self.note,
                    1 => above(self.note, parameter >> 4),
                    _ => above(self.note, low),
                }
            }
            1 => {
                let by = super::recall(&mut self.up, parameter);
                self.bend(-(by as i32));
            }
            2 => {
                let by = super::recall(&mut self.down, parameter);
                self.bend(by as i32);
            }
            GLIDE => self.glide(parameter, count),
            4 => self.vibrato(parameter, last),
            GLIDE_AND_SLIDE => {
                self.volume_slide(parameter);
                self.glide(0, count);
            }
            6 => {
                self.volume_slide(parameter);
                self.vibrato(0, last);
            }
            10 => self.volume_slide(parameter),
            EXTENDED if parameter >> 4 == 9 => {
                if count == 1 {
                    self.retrace = 0;
                }
                again = self.retrace == low.wrapping_sub(1);
                self.retrace = if again { 0 } else { self.retrace.wrapping_add(1) };
            }
            EXTENDED if parameter >> 4 == 0xC && low as u32 == count => self.volume = 0,
            _ => {}
        }
        if self.period != 0 {
            self.period = self.period.max(SHORTEST);
        }
        self.last = self.period;
        again
    }

    fn volume_slide(&mut self, parameter: u8) {
        let by = super::recall(&mut self.slide, parameter);
        self.volume = if by >= 16 { (self.volume + (by >> 4) as i32).min(64) } else { (self.volume - by as i32).max(0) };
    }

    /// The tick that finds a new note only takes it for its target; the next
    /// is the first to move.
    fn glide(&mut self, parameter: u8, count: u32) {
        let by = if parameter == 0 { self.glide } else { parameter };
        if count == 1 {
            self.glide = by;
        }
        if self.last == 0 {
            return;
        }
        if self.target == 0 {
            self.target = self.period;
            self.period = self.last;
            self.rises = self.target < self.last;
            if self.target == self.last {
                self.target = 0;
            }
            return;
        }
        let now = if self.rises { self.last - by as i32 } else { self.last + by as i32 };
        let there = if self.rises { now <= self.target } else { now >= self.target };
        self.period = if there { std::mem::take(&mut self.target) } else { now };
    }

    fn vibrato(&mut self, parameter: u8, last: bool) {
        if self.centre == 0 {
            self.centre = self.period;
        }
        self.period = self.centre;
        if last {
            self.centre = 0;
            return;
        }
        // Each digit has a memory of its own.
        let digit = |mask: u8| if parameter & mask != 0 { parameter & mask } else { self.vibrato & mask };
        self.vibrato = digit(0xF0) | digit(0x0F);
        let by = (SINE[(self.vibrato_at >> 2 & 31) as usize] as i32 * (self.vibrato & 15) as i32) >> 7;
        self.period += if self.vibrato_at & 0x80 != 0 { -by } else { by };
        self.vibrato_at = self.vibrato_at.wrapping_add(self.vibrato >> 2 & 0x3C);
    }
}

impl Player {
    /// Takes a channel's cell as its row starts, or, with `again`, as a
    /// pattern delay has it start once more: with no note then, but its
    /// volume and its effect.
    pub(super) fn digi_row(&mut self, song: &Song, channel: usize, cell: Cell, again: bool) {
        let module = &song.module;
        self.channels[channel].cell = cell;
        self.digi_settle(channel);
        let now = &mut self.channels[channel].digi;
        (now.effect, now.parameter) = (cell.effect, cell.param);
        let named = (cell.instrument as usize).checked_sub(1).filter(|&index| index < SAMPLES);
        let sample = named.unwrap_or(now.sample);
        let volume = named.and_then(|index| module.samples.get(index)).map(|sample| sample.volume as i32);
        if cell.note != 0 && !now.off && !again {
            let gliding = cell.effect == GLIDE || cell.effect == GLIDE_AND_SLIDE && named.is_none();
            if cell.effect == GLIDE {
                now.target = 0;
            }
            now.centre = 0;
            let finetune = module.samples.get(sample).map_or(0, |sample| sample.finetune);
            now.note = tuned(cell.note, finetune);
            now.period = now.note;
            if !gliding {
                self.digi_start(song, channel, sample, cell.note, 0);
            } else if self.digi_reached(channel, sample) == 0 {
                self.channels[channel].digi.silence();
            } else if sample != self.channels[channel].digi.sample || !self.voices[channel].active || self.voices[channel].dying {
                let at = self.digi_reached(channel, sample);
                self.digi_start(song, channel, sample, cell.note, at);
            }
        }
        let now = &mut self.channels[channel].digi;
        if let Some(volume) = volume {
            now.volume = volume;
        }
        now.start_effect();
        self.digi_song_effect(song, channel, again);
        let now = &mut self.channels[channel].digi;
        if now.off || (now.effect, now.parameter) == (EXTENDED, 0x40) {
            now.silence();
        }
        if cell.effect == EFFECT_REVERSE_SAMPLE {
            self.digi_reverse(song, channel, cell.param);
        }
        self.digi_tick(song, channel);
    }

    /// The effects that reach past a channel's pitch and volume.
    fn digi_song_effect(&mut self, song: &Song, channel: usize, again: bool) {
        let (order, row) = (self.order, self.row);
        let state = &mut self.channels[channel];
        let now = &mut state.digi;
        let parameter = now.parameter;
        let low = parameter & 15;
        match (now.effect, parameter >> 4) {
            (9, _) => {
                // From where it is, not from the start.
                let by = (now.high_offset as u64) << 16 | (parameter as u64) << 8;
                self.digi_skip(song, channel, by);
            }
            // (On a delay's repeats the tracker would read other rows by now,
            // having gone where these say.)
            (11 | 13, _) | (EXTENDED, 6) if again => {}
            (11, _) => {
                (self.digi_flow.order, self.digi_flow.row) = (parameter.min(127) as i32, -1);
            }
            (13, _) => {
                // (After a jump, or a break to the first row, the order is
                // taken as moved on already.)
                if self.digi_flow.row != -1 {
                    self.digi_flow.order += 1;
                }
                let digits = (parameter >> 4, low);
                let to = if digits.0 > 9 || digits.1 > 9 { 0 } else { digits.0 * 10 + digits.1 };
                self.digi_flow.row = to.min(63) as i32 - 1;
            }
            (15, 2..) => (self.tempo, self.tempo_fraction) = (parameter as u32, 0),
            (15, _) if parameter != 0 => self.speed = parameter as u32,
            (EXTENDED, 0) => self.led_filter = low == 0,
            (EXTENDED, 5) => now.off = low == 0,
            (EXTENDED, 6) if low == 0 => {
                if state.loop_count == 0 {
                    (now.loop_order, now.loop_row) = (order, row as i32 - 1);
                }
            }
            (EXTENDED, 6) => {
                state.loop_count = if state.loop_count == 0 { low as u32 } else { state.loop_count - 1 };
                if state.loop_count == 0 {
                    (now.loop_order, now.loop_row) = (0, 0);
                } else {
                    // (With no start set it goes to the song's second row,
                    // the first being "before" the start.)
                    (self.digi_flow.order, self.digi_flow.row) = (now.loop_order as i32, now.loop_row);
                }
            }
            // (Counted in ticks of the speed so far, which the row may yet
            // change.)
            (EXTENDED, 0xE) if !again && low != 0 => self.digi_flow.delay = low as u32 * self.speed + 1,
            _ => {}
        }
    }

    /// Runs a channel's effect for the tick under way.
    pub(super) fn digi_tick(&mut self, song: &Song, channel: usize) {
        self.digi_settle(channel);
        let count = if self.tick == 0 { self.speed } else { self.tick };
        let speed = self.speed;
        let now = &mut self.channels[channel].digi;
        let again = now.tick(count, speed);
        let sample = now.sample;
        if again && now.period != 0 {
            self.digi_start(song, channel, sample, self.channels[channel].pattern_note, 0);
        }
        let state = &mut self.channels[channel];
        state.volume = state.digi.volume.min(64);
        if state.digi.period != 0 {
            state.period = state.digi.period * 4;
        } else if self.voices[channel].active && !self.voices[channel].dying {
            let at = self.digi_reached(channel, sample);
            self.channels[channel].digi.left_at[sample] = at;
            self.voices[channel].cut();
        }
    }

    /// Where the song goes after this row.
    pub(super) fn digi_next(&mut self, module: &Module) {
        let Flow { mut order, mut row, delay } = self.digi_flow;
        // (The row is left the first time it ends with the delay over.)
        self.pattern_delay = delay.div_ceil(self.speed.max(1));
        row += 1;
        if row >= ROWS {
            (order, row) = (order + 1, 0);
        }
        self.broke = order != self.order as i32;
        (self.next_order, self.next_row) = ((order as usize).min(module.orders.len()), row as usize);
    }

    pub(super) fn digi_enter(&mut self) {
        self.digi_flow = Flow { order: self.order as i32, row: self.row as i32, delay: 0 };
    }

    /// Ends a note whose sample has run out. While its partner sounds it is
    /// mixed on, as silence: its effects still count, and one can start it
    /// again.
    fn digi_settle(&mut self, channel: usize) {
        let voice = &self.voices[channel];
        let over = !voice.active || voice.dying || self.is_over(voice);
        let alone = self.channels.get(channel ^ 1).is_none_or(|partner| partner.digi.period == 0);
        let now = &mut self.channels[channel].digi;
        if now.period != 0 && over && alone {
            now.left_at[now.sample] = 0;
            now.last = 0;
            now.silence();
        }
    }

    /// How far a channel is into a sample, or was when it left it, in the
    /// mixer's steps; 0 if it is not to be gone on with.
    fn digi_reached(&self, channel: usize, sample: usize) -> u64 {
        let (now, voice) = (&self.channels[channel].digi, &self.voices[channel]);
        if voice.active && !voice.dying && voice.sample == sample {
            // (Not quite nothing for one that has only just begun.)
            return voice.cursor.position.max(1);
        }
        now.left_at[sample]
    }

    /// Plays a channel's sample from so far into it.
    fn digi_start(&mut self, song: &Song, channel: usize, sample: usize, note: u8, from: u64) {
        let last = self.channels[channel].digi.sample;
        if last != sample {
            self.channels[channel].digi.left_at[last] = self.digi_reached(channel, last);
        }
        let state = &mut self.channels[channel];
        state.digi.sample = sample;
        (state.sample, state.instrument) = (sample, sample + 1);
        (state.note, state.pattern_note) = (note, note);
        self.digi_forwards(song, channel);
        self.displace(&song.module, channel);
        if song.sample_frames(sample) == 0 {
            self.channels[channel].digi.silence();
            return;
        }
        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample,
            pattern_note: note,
            fade: 65536,
            fresh: true,
            cutoff: 127,
            ..Voice::default()
        };
        voice.cursor.position = from;
        self.voices[channel] = voice;
    }

    /// Moves a channel's sample on. Past the end of a loop it is back at its
    /// start; past the end of the sample it is over.
    fn digi_skip(&mut self, song: &Song, channel: usize, by: u64) {
        let voice = &mut self.voices[channel];
        let Some(wave) = song.waves.get(voice.sample).map(|prepared| &prepared.main) else { return };
        if !voice.active || voice.dying {
            return;
        }
        let to = (voice.cursor.position >> FRAC_BITS) + by;
        if !wave.loops() && to >= song.sample_frames(voice.sample) as u64 {
            self.channels[channel].digi.left_at[voice.sample] = 0;
            voice.active = false;
            self.channels[channel].digi.silence();
        } else if wave.loops() && to >= wave.loop_end as u64 {
            voice.cursor.position = (wave.loop_start as u64) << FRAC_BITS;
        } else {
            voice.cursor.position += by << FRAC_BITS;
        }
    }

    /// `E3x`, which only a channel without a partner can do: the two of a
    /// pair are mixed by code that knows nothing of it.
    fn digi_reverse(&mut self, song: &Song, channel: usize, parameter: u8) {
        let partner = channel ^ 1;
        let beside = song.module.cell(self.pattern, self.row, partner).is_some_and(|cell| cell.note != 0);
        if !beside && self.channels.get(partner).is_none_or(|state| state.digi.period == 0) {
            let layout = if parameter == 0 { Layout::Whole } else { Layout::Bouncing };
            self.reverse_whole(song, channel, layout, 0);
            self.channels[channel].reversed_until_note = true;
        }
    }

    /// A note turns its own channel's sample forwards, and its partner's.
    fn digi_forwards(&mut self, song: &Song, channel: usize) {
        for which in [channel, channel ^ 1] {
            if self.channels.get(which).is_some_and(|state| state.reversed_until_note) {
                self.play_backwards(song, which, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Format, Loop, LoopKind, Pattern, Sample};

    /// A note of period 428, and one of 214.
    const C2: u8 = LOWEST + 12;
    const C3: u8 = LOWEST + 24;

    fn cell(note: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument: (note != 0) as u8, effect, param, ..Cell::default() }
    }

    /// A song of so many channels, its cells row by row, whose second sample
    /// is 400 frames long and does not loop.
    fn player(channels: usize, cells: &[Cell]) -> Player {
        let mut module = Module::new(Format::Mod);
        module.type_name = "digi".into();
        module.channels = channels;
        module.channel_settings = vec![ChannelSetting::default(); channels];
        let looped = Loop { kind: LoopKind::Forward, start: 0, end: 30_000 };
        let sample = Sample { volume: 64, global_volume: 64, c5_speed: 8363, ..Sample::default() };
        module.samples = vec![
            Sample { data: vec![8000; 30_000], loop_: looped, ..sample.clone() },
            Sample { data: vec![8000; 400], volume: 40, ..sample },
        ];
        let mut pattern = vec![Cell::default(); 64 * channels];
        pattern[..cells.len()].copy_from_slice(cells);
        module.patterns = vec![Pattern { rows: 64, cells: pattern }];
        module.orders = vec![0, 0];
        Player::new(Song::new(module), 48_000)
    }

    /// The first channel's period and volume after each tick of some rows.
    fn ticks(cells: &[Cell]) -> Vec<(i32, i32)> {
        let mut player = player(1, cells);
        let mut tick = || {
            player.skip_tick();
            let now = &player.channels[0].digi;
            (now.period, now.volume)
        };
        (0..cells.len() * 6).map(|_| tick()).collect()
    }

    fn periods(cells: &[Cell]) -> Vec<i32> {
        ticks(cells).into_iter().map(|(period, _)| period).collect()
    }

    fn volumes(cells: &[Cell]) -> Vec<i32> {
        ticks(cells).into_iter().map(|(_, volume)| volume).collect()
    }

    /// Where the song is on each of so many ticks.
    fn rows(channels: usize, cells: &[Cell], ticks: usize) -> Vec<(usize, usize)> {
        let mut player = player(channels, cells);
        let mut tick = || {
            player.skip_tick();
            (player.order(), player.row())
        };
        (0..ticks).map(|_| tick()).collect()
    }

    #[test]
    fn slides_rest_on_the_last_tick_only() {
        assert_eq!(periods(&[cell(C2, 1, 2), cell(0, 2, 3)]), [426, 424, 422, 420, 418, 418, 421, 424, 427, 430, 433, 433]);
        // Without a parameter, by the last one of the same kind.
        assert_eq!(periods(&[cell(C2, 1, 2), cell(0, 1, 0)])[6..], [416, 414, 412, 410, 408, 408]);
        // Within the notes' own range.
        assert_eq!(periods(&[cell(LOWEST + 35, 1, 9)]), [113; 6]);
        assert_eq!(volumes(&[cell(C2, 12, 30), cell(0, 10, 0x04)])[6..], [26, 22, 18, 14, 10, 10]);
        assert_eq!(volumes(&[cell(C2, 12, 30), cell(0, 10, 0x34)])[6..], [33, 36, 39, 42, 45, 45]);
    }

    #[test]
    fn an_arpeggio_starts_on_the_tick_the_speed_says_and_stays() {
        // At speed 6: low digit, note, high digit. The last is kept.
        let up = periods(&[cell(C2, 0, 0x37), cell(0, 0, 0)]);
        assert_eq!(up[..6], [285, 428, 360, 285, 428, 360]);
        assert_eq!(up[6..], [360; 6]);
    }

    #[test]
    fn a_glide_moves_from_its_second_tick_to_the_last() {
        let glide = periods(&[cell(C2, 0, 0), cell(C3, 3, 40), cell(0, 3, 0)]);
        assert_eq!(glide[6..], [428, 388, 348, 308, 268, 228, 214, 214, 214, 214, 214, 214]);
        // From silence there is nothing to glide.
        assert_eq!(periods(&[cell(C2, 3, 40)]), [0; 6]);
    }

    #[test]
    fn a_vibrato_is_undone_on_the_last_tick_unless_it_slides_too() {
        // Half a sine of 32 steps, eight a tick.
        assert_eq!(periods(&[cell(C2, 4, 0x8F)]), [428, 449, 457, 449, 428, 428]);
        assert_eq!(periods(&[cell(C2, 4, 0x4F), cell(0, 6, 1), cell(0, 0, 0)])[12..], [periods(&[cell(C2, 4, 0x4F), cell(0, 6, 1)])[11]; 6]);
    }

    #[test]
    fn neither_tremolo_nor_delay_exists() {
        assert_eq!(ticks(&[cell(C2, 7, 0xFF)]), [(428, 64); 6]);
        assert_eq!(ticks(&[cell(C2, EXTENDED, 0xD3)]), [(428, 64); 6]);
    }

    #[test]
    fn samples_are_tuned_by_the_table_or_by_140ths() {
        assert_eq!([-8, -1, 0, 7].map(|tune| tuned(C2, tune)), [453, 431, 428, 407]);
        assert_eq!([-28, 14].map(|tune| tuned(C2, tune)), [513, 386]);
    }

    #[test]
    fn a_channel_is_switched_off_and_on() {
        let cells = [cell(C2, 0, 0), cell(0, EXTENDED, 0x50), cell(C2, 0, 0), cell(C3, EXTENDED, 0x51), cell(C3, 0, 0)];
        let heard: Vec<i32> = periods(&cells).into_iter().step_by(6).collect();
        assert_eq!(heard, [428, 0, 0, 0, 214]);
    }

    #[test]
    fn a_delay_is_counted_in_ticks_of_the_speed_before_it() {
        // Two channels: EE4 at speed 2 is nine ticks, and with F0C beside it
        // one row of twelve is enough.
        let still = cell(0, 0, 0);
        let row = |cells: &[Cell], row| rows(2, cells, 60).into_iter().filter(|&at| at == (0, row)).count();
        assert_eq!(row(&[cell(0, 15, 2), still, cell(0, EXTENDED, 0xE4), cell(0, 15, 12)], 1), 12);
        assert_eq!(row(&[cell(0, 15, 2), still, cell(0, EXTENDED, 0xE4), still], 1), 10);
    }

    #[test]
    fn breaks_and_loops_move_the_tracker_s_own_counters() {
        let starts = |channels, cells: &[Cell], count: usize| -> Vec<(usize, usize)> {
            rows(channels, cells, count * 6).into_iter().step_by(6).collect()
        };
        // A break's row is in decimal.
        assert_eq!(starts(1, &[cell(0, 13, 0x12)], 2), [(0, 0), (1, 12)]);
        // A loop of row 1, played three times in all.
        let still = cell(0, 0, 0);
        let looped = [still, cell(0, EXTENDED, 0x60), cell(0, EXTENDED, 0x62), still];
        assert_eq!(starts(1, &looped, 8).iter().map(|at| at.1).collect::<Vec<_>>(), [0, 1, 2, 1, 2, 1, 2, 3]);
    }

    #[test]
    fn an_ended_note_can_start_again_while_its_partner_sounds() {
        // A sample over within three ticks, sent back to its start on the
        // sixth of the next row's.
        let short = Cell { instrument: 2, ..cell(C2, 0, 0) };
        let again = cell(0, EXTENDED, 0x95);
        let sounds = |beside: Cell| {
            let mut player = player(2, &[short, beside, again, cell(0, 0, 0)]);
            (0..12).filter(|_| {
                player.skip_tick();
                player.channel_voice(0).is_some()
            }).count()
        };
        assert!(sounds(cell(C2, 0, 0)) > sounds(cell(0, 0, 0)));
    }

    #[test]
    fn a_bare_offset_goes_on_from_where_the_sample_is() {
        let mut player = player(1, &[cell(C2, 9, 2), cell(0, 9, 4)]);
        let mut at = || {
            player.skip_tick();
            player.voices[0].cursor.position >> FRAC_BITS
        };
        let places: Vec<u64> = (0..7).map(|_| at()).collect();
        assert!((512..700).contains(&places[0]));
        let (step, leap) = (places[5] - places[4], places[6] - places[5]);
        assert!(leap.abs_diff(step + 1024) <= 1, "{places:?}");
    }
}
