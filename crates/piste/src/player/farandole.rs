//! Songs Farandole Composer saved, played as its version 1.00 did.
//!
//! It played on a Gravis Ultrasound alone. The PC's timer calls it a few
//! times a row, and each time it moves the slides, vibratos and repeated
//! notes on; a new row is read at the end of the last of those. Before it
//! touches a voice it waits for the card to finish the volume ramp it was
//! told of, so the notes of a row start one after another. All of this is
//! from its code.

use super::ultratracker::{CLOSED, Ramp, STOP, gain};
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{FarCell, Module};
use crate::song::Song;

/// The card's step for each note, counting from 1, in 1024ths of a frame:
/// not all of them in tune. After its six octaves comes what else it keeps
/// there.
const NOTES: [u16; 100] = [
    0, 118, 124, 132, 140, 148, 157, 167, 176, 187, 198, 211, 223,
    236, 250, 264, 280, 297, 315, 334, 355, 375, 397, 420, 446,
    472, 500, 530, 559, 592, 630, 667, 705, 746, 792, 838, 890,
    939, 995, 1057, 1115, 1179, 1252, 1318, 1410, 1493, 1561, 1664, 1750,
    1880, 2051, 2071, 2206, 2360, 2476, 2603, 2743, 3076, 3275, 3661, 3797,
    3905, 4061, 4415, 4615, 4836, 5077, 5344, 5641, 5973, 6346, 6769, 7254,
    0, 3584, 16, 5395, 23, 7194, 0, 0, 3853, 4625, 5652, 6424, 7451, 0, 0,
    512, 4, 2311, 11, 4110, 0, 0, 769, 1541, 2568, 3340, 15,
];

/// The upper byte of the card's volume for each quarter of a volume. After
/// them comes text, all of it but silent.
const VOLUMES: [u8; 69] = [
    0x20, 0x90, 0x98, 0xA0, 0xA8, 0xB0, 0xB4, 0xB8, 0xBC, 0xC0, 0xC2, 0xC4, 0xC6, 0xC8, 0xCA, 0xCC,
    0xCE, 0xD0, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xDB, 0xDC, 0xDD, 0xDE,
    0xDF, 0xE0, 0xE1, 0xE1, 0xE2, 0xE2, 0xE3, 0xE3, 0xE4, 0xE4, 0xE5, 0xE5, 0xE6, 0xE6, 0xE7, 0xE7,
    0xE8, 0xE8, 0xE9, 0xE9, 0xEA, 0xEA, 0xEB, 0xEB, 0xEC, 0xEC, 0xED, 0xED, 0xEE, 0xEE, 0xEF, 0xEF,
    0xEF, 0x00, 0x00, 0xFA, 0xFA,
];

/// Intervals to a row's worth of time for each tempo: `128 / tempo`.
const TEMPOS: [i16; 16] = [256, 128, 64, 42, 32, 25, 21, 18, 16, 14, 12, 11, 10, 9, 9, 8];

/// The rate of the PC's timer, and what the program takes it for.
const TIMER: f64 = 1_193_182.0;
const TIMER_TAKEN: i32 = 1_197_255;
/// The card's, playing 17 voices: one more than it uses.
const CARD_RATE: f64 = 44_100.0 * 14.0 / 17.0;
/// Seconds the program takes over a row before its first note, on a fast PC:
/// some 270,000 instructions, so ten times this on a 486.
const ROW: f64 = 0.0009;
const LOUDEST: i16 = 15;
/// A vibrato's place starts over from here.
const CYCLE: u16 = 0x80;

/// What all channels share.
#[derive(Clone, Debug)]
pub(super) struct Clock {
    /// The tempo, and what fine tempos have added to its interval.
    tempo: u8,
    fine: i16,
    /// Tempos as they were in the versions before 0.96, or as effect `04`
    /// puts them right: then the timer runs eight times as fast, and every
    /// eighth call moves the effects on.
    old_tempos: bool,
    /// How often it is called in a row, and how often yet in this one.
    calls: u32,
    left: u32,
    /// Seconds between calls, and until the next one is due.
    interval: f64,
    due: f64,
    /// Whether it waits for each ramp.
    waits: bool,
    /// Seconds this call has taken so far.
    spent: f64,
    /// The part of a frame left over.
    carry: f64,
    vibrato_depth: u8,
}

impl Default for Clock {
    fn default() -> Clock {
        Clock {
            tempo: 4,
            fine: 0,
            old_tempos: true,
            calls: 4,
            left: 1,
            interval: 1.0 / 32.0,
            due: 1.0 / 32.0,
            waits: true,
            spent: 0.0,
            carry: 0.0,
            vibrato_depth: 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Vibrato {
    #[default]
    Off,
    /// Until a row without one.
    ThisRow,
    Kept,
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    cell: FarCell,
    sample: u8,
    note: u8,
    frequency: i16,
    /// What slides have come to, in 256ths, what each call adds to that, and
    /// where a slide to a note ends.
    bend: i32,
    slide: i32,
    target: i32,
    /// What the card was last told.
    step: u16,
    vibrato: Vibrato,
    vibrato_speed: u16,
    vibrato_place: u16,
    /// 0..=15, and the same of slides to a volume, in quarters.
    volume: i16,
    volume_bend: i16,
    volume_gone: i16,
    volume_slide: i16,
    volume_target: i16,
    /// How often a note has yet to repeat, how long between, how long since;
    /// what it plays.
    repeats: i32,
    repeat_gap: i32,
    repeat_gone: i32,
    repeat_sample: u8,
    repeat_volume: u8,
    /// A note's offset, and how far along it is.
    offset: u8,
    offset_gone: u8,
    pan: u8,
    /// The card's volume: where its ramp began, where it goes, how long ago
    /// in the card's frames, and whether it began on this call.
    from: u16,
    to: u16,
    age: f32,
    told: bool,
}

/// Whether Farandole Composer saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.farandole.is_some()
}

fn frequency(note: u8) -> i16 {
    NOTES.get(note as usize).map_or(0, |step| *step as i16)
}

/// The card's volume for one in quarters, 12 bits.
fn card_volume(quarters: i16) -> u16 {
    match usize::try_from(quarters) {
        Ok(at) => VOLUMES.get(at).map_or(CLOSED, |volume| (*volume as u16) << 4),
        Err(_) => 0,
    }
}

fn vibrato(depth: u8, place: u16) -> i16 {
    let turn = place as f64 / CYCLE as f64 * std::f64::consts::TAU;
    // (The hair less is what adding up its steps lost it.)
    (depth as f64 * turn.sin() * (1.0 - 1e-6)) as i16
}

/// How often the program is called in a row, and the seconds between, for an
/// interval; `None` for one that leaves both as they are.
fn timing(interval: i16, old_tempos: bool) -> Option<(u32, f64)> {
    let (calls, count) = if old_tempos {
        let mut count = TIMER_TAKEN.checked_div(interval as i32)? as u32;
        // The timer counts no further than 65536, so slow tempos have more
        // calls to a row, though not in proportion.
        let mut halved = 0;
        while count > 0xFFFF {
            count >>= 1;
            halved += 1;
        }
        (halved + (halved >= 2) as u32 + 4, count)
    } else {
        (33, (TIMER_TAKEN as u32).checked_div(((interval as i32) << 5) as u32 >> 2)?)
    };
    let count = match count & 0xFFFF {
        0 => 0x10000,
        count => count,
    };
    Some((calls, count as f64 / TIMER))
}

impl Clock {
    fn interval(&self) -> i16 {
        TEMPOS.get(self.tempo as usize).map_or(0, |interval| interval.wrapping_add(self.fine))
    }

    /// Sets the timer, which starts afresh.
    fn set(&mut self) {
        let fine = if self.old_tempos { 0 } else { self.fine };
        if let Some((calls, seconds)) = timing(self.interval().wrapping_add(fine), self.old_tempos) {
            (self.calls, self.left) = (calls, calls);
            (self.interval, self.due) = (seconds, self.spent + seconds);
        }
    }

    /// Fine tempos: up, or down.
    fn fine_tempo(&mut self, amount: i16) {
        let now = self.interval().wrapping_add(amount);
        self.fine = match amount {
            0 => 0,
            1.. if now >= 100 => 100,
            ..0 if now <= 0 => 0,
            _ => self.fine + amount,
        };
        self.set();
    }

    /// How much each call adds to go some way in `parameter` rows or so.
    fn share(&self, way: i32, parameter: u8) -> i32 {
        let calls = self.interval().wrapping_mul(parameter.max(1) as i16);
        way.checked_div(calls as i32).unwrap_or(0)
    }

    /// The calls between the parts of a note cut in `parts`, times two.
    fn gap(&self, parts: i32) -> i32 {
        (self.interval() as i32).checked_div(parts).unwrap_or(0) / if self.old_tempos { 4 } else { 2 }
    }
}

impl State {
    /// The card's volume as it is now.
    fn level(&self) -> u16 {
        let far = (self.age * STOP) as u16;
        if self.to >= self.from { self.from.saturating_add(far).min(self.to) } else { self.from.saturating_sub(far).max(self.to) }
    }

    /// Sends the card's volume to another.
    fn ramp(&mut self, clock: &mut Clock, to: u16) {
        // (Of the volume it is at, it reads the upper byte.)
        let from = if self.told && clock.waits { self.to } else { self.level() } & 0xFF0;
        let from = from.max(CLOSED);
        if clock.waits {
            // (It is over in the frame after it gets there.)
            clock.spent += ((to.abs_diff(from) as f64 / STOP as f64).ceil() + 1.0) / CARD_RATE;
        }
        if !self.told {
            self.from = from;
        }
        (self.to, self.age, self.told) = (to, 0.0, true);
    }

    fn quarters(&self) -> i16 {
        (self.volume << 2).wrapping_add(self.volume_bend)
    }

    fn send_volume(&mut self, clock: &mut Clock) {
        self.ramp(clock, card_volume(self.quarters()));
    }

    fn pitch(&self) -> i32 {
        self.frequency as i32 + self.bend / 256
    }

    /// Slides, vibrato and the volume, on every call.
    fn effects(&mut self, clock: &mut Clock) {
        if self.vibrato != Vibrato::Off {
            self.vibrato_place += self.vibrato_speed;
            if self.vibrato_place >= CYCLE {
                self.vibrato_place = 0;
            }
        }
        if self.slide != 0 {
            let going = if self.slide < 0 { self.target < self.pitch() } else { self.target > self.pitch() };
            if going {
                self.bend = self.bend.wrapping_add(self.slide);
            } else {
                self.frequency = self.target as i16;
                (self.bend, self.slide, self.target) = (0, 0, 0);
            }
        }
        self.step = (self.pitch() as i16).wrapping_add(vibrato(clock.vibrato_depth, self.vibrato_place)) as u16;

        if self.volume_slide == 0 {
            return;
        }
        let up = self.volume_slide > 0;
        let going = if up { self.volume_target > self.quarters() } else { self.volume_target < self.quarters() };
        if going {
            self.volume_gone = self.volume_gone.wrapping_add(self.volume_slide);
        } else {
            self.volume = self.volume_target / 4;
            (self.volume_slide, self.volume_gone) = (0, 0);
            if up {
                // (It clears the wrong target, and a slide to a note on its
                // way up ends at once, at nothing.)
                self.target = 0;
            } else {
                self.volume_target = 0;
            }
        }
        self.volume_bend = self.volume_gone;
        if self.quarters() < 0 {
            self.volume = self.volume_target / 4;
            (self.volume_slide, self.volume_gone, self.volume_target) = (0, 0, 0);
            self.ramp(clock, CLOSED);
        } else {
            self.send_volume(clock);
        }
    }

    /// Whether the note is to play again on this call.
    fn repeats(&mut self) -> bool {
        if self.quarters() == 0 || self.repeats == 0 {
            return false;
        }
        self.repeat_gone += 2;
        if self.repeat_gone < self.repeat_gap {
            return false;
        }
        let now = self.offset == 0 || self.offset == self.offset_gone;
        self.offset_gone = self.offset_gone.wrapping_add(1);
        now
    }

    /// Slides up or down at once, a row's worth.
    fn bend(&mut self, amount: i32) {
        self.bend = self.bend.wrapping_add(amount << 10);
        (self.target, self.slide) = (0, 0);
    }

    fn glide(&mut self, clock: &Clock, parameter: u8) {
        self.target = frequency(self.cell.note) as i32;
        let way = self.target - self.pitch();
        // (In 256ths, though rounded to eight of them.)
        self.slide = clock.share(way.wrapping_abs() << 8, parameter).wrapping_mul(8 * way.signum());
    }

    fn slide_volume(&mut self, clock: &Clock, parameter: u8) {
        self.volume_target = self.cell.volume as i16 * 4 - 1;
        let way = self.volume_target as i32 - self.quarters() as i32;
        self.volume_slide = (clock.share(way.abs() << 4, parameter) * way.signum()) as i16;
    }

    fn repeat(&mut self, clock: &Clock, repeats: i32) {
        (self.repeats, self.repeat_gap, self.repeat_gone) = (repeats, clock.gap(repeats + 1), 0);
        (self.repeat_sample, self.repeat_volume) = (self.cell.sample, self.cell.volume);
    }

    fn vibrate(&mut self, vibrato: Vibrato, parameter: u8) {
        if self.vibrato == Vibrato::Off {
            (self.vibrato, self.vibrato_place) = (vibrato, 0);
        }
        self.vibrato_speed = parameter as u16 * 6;
    }

    fn still(&mut self) {
        (self.vibrato, self.vibrato_speed, self.vibrato_place) = (Vibrato::Off, 0, 0);
    }
}

impl Player {
    pub(super) fn far_reset(&mut self, module: &Module) {
        if !made(module) {
            return;
        }
        self.far = Clock { tempo: module.initial_speed.min(255) as u8, ..Clock::default() };
        self.far.set();
        self.far.left = 1;
        for (state, setting) in self.channels.iter_mut().zip(&module.channel_settings) {
            state.far = State { pan: setting.pan >> 4, from: CLOSED, to: CLOSED, ..State::default() };
        }
    }

    /// Plays from one call of the timer's to the next, and returns how many
    /// frames that is.
    pub(super) fn far_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        let Some(far) = module.farandole.as_deref() else { return 1 };
        let reads = !self.row_started;
        if reads {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
        }
        self.far.spent = 0.0;
        for state in &mut self.channels {
            state.far.told = false;
        }
        if self.far.old_tempos || self.far.left & 7 == 1 {
            for channel in 0..self.channels.len() {
                self.channels[channel].far.effects(&mut self.far);
                if self.channels[channel].far.repeats() {
                    let now = &mut self.channels[channel].far;
                    now.volume = now.repeat_volume as i16 - 1;
                    now.sample = now.repeat_sample;
                    self.far_start(song, channel);
                    let now = &mut self.channels[channel].far;
                    now.send_volume(&mut self.far);
                    (now.repeats, now.repeat_gone) = (now.repeats - 1, 0);
                }
            }
        }
        self.far.left = self.far.left.saturating_sub(1);
        if reads {
            self.far.left = self.far.calls;
            self.far.spent += ROW;
            let pattern = far.patterns.get(self.pattern);
            let first = self.row * module.channels;
            for channel in 0..self.channels.len() {
                let cell = pattern.and_then(|pattern| pattern.cells.get(first + channel)).copied().unwrap_or_default();
                self.far_read(song, channel, cell);
            }
            self.speed = self.far.calls;
            if pattern.is_some_and(|pattern| self.row >= pattern.last) {
                (self.next_order, self.next_row, self.broke) = (self.order + 1, 0, true);
            }
        }
        for state in &mut self.channels {
            let now = &state.far;
            state.volume = now.volume.clamp(0, LOUDEST) as i32 * 64 / LOUDEST as i32;
            state.pan = now.pan as i32 * 17;
            state.pattern_note = if now.note == 0 { 0 } else { now.note.saturating_add(36) };
            // (Only for show: the voice steps by the card's own number.)
            state.period = -(now.step as i32);
        }
        self.update_voices(song);
        self.poly_wait();

        // The timer's calls are met once it is done. One that came in the
        // meantime is made up for, more than one are lost.
        let clock = &mut self.far;
        let missed = ((clock.spent - clock.due) / clock.interval).floor() + 1.0;
        let length = if missed >= 1.0 {
            clock.due += missed * clock.interval - clock.spent;
            clock.spent
        } else {
            std::mem::replace(&mut clock.due, clock.interval)
        };
        let exact = length * self.rate as f64 / self.tempo_factor + clock.carry;
        let whole = exact.floor().max(1.0);
        clock.carry = exact - whole;
        self.row_done = clock.left <= 1;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        let age = (whole * CARD_RATE / self.rate as f64) as f32;
        for state in &mut self.channels {
            state.far.age += age;
        }
        self.tick_heard = self.tick;
        self.tick += 1;
        whole as u32
    }

    /// Reads a channel's cell.
    fn far_read(&mut self, song: &Song, channel: usize, cell: FarCell) {
        let on = !song.module.channel_settings.get(channel).is_some_and(|setting| setting.muted);
        let (effect, parameter) = (cell.effect >> 4, cell.effect & 15);
        let now = &mut self.channels[channel].far;
        now.cell = cell;
        (now.offset, now.offset_gone, now.repeats) = (0, 0, 0);
        if cell.note != 0 {
            now.note = cell.note;
        }
        if cell.note != 0 && on && effect != 3 {
            now.frequency = frequency(cell.note);
            now.step = now.frequency as u16;
            now.sample = cell.sample;
            (now.bend, now.slide, now.target) = (0, 0, 0);
            self.far_start(song, channel);
        }
        let (now, clock) = (&mut self.channels[channel].far, &mut self.far);
        if cell.volume != 0 && on && effect != 0xA {
            (now.volume_gone, now.volume_bend, now.volume_target, now.volume_slide) = (0, 0, 0, 0);
            now.volume = cell.volume as i16 - 1;
            now.send_volume(clock);
        }
        match effect {
            0 => match parameter {
                1 | 2 => clock.waits = parameter == 2,
                // It means to leave the sample's loop, but has the card stop
                // at the sample's start.
                3 => self.displace(&song.module, channel),
                4 | 5 => {
                    clock.old_tempos = parameter == 5;
                    clock.set();
                }
                _ => {}
            },
            1 => now.bend(parameter as i32),
            2 => now.bend(-(parameter as i32)),
            3 if cell.note != 0 => now.glide(clock, parameter),
            // (One of no parts at all stops the program.)
            4 if cell.note != 0 && parameter != 0 => now.repeat(clock, parameter as i32 - 1),
            5 => clock.vibrato_depth = parameter,
            6 => now.vibrate(Vibrato::ThisRow, parameter),
            7 | 8 => {
                let by = if effect == 7 { parameter as i16 } else { -(parameter as i16) };
                now.volume = (now.volume + by).clamp(0, LOUDEST);
                now.send_volume(clock);
            }
            9 if parameter == 0 => now.still(),
            9 => now.vibrate(Vibrato::Kept, parameter),
            0xA if cell.volume != 0 => now.slide_volume(clock, parameter),
            0xB => now.pan = parameter,
            0xC => {
                now.offset = parameter;
                if cell.note != 0 {
                    now.repeat(clock, 14);
                }
            }
            0xD => clock.fine_tempo(-(parameter as i16)),
            0xE => clock.fine_tempo(parameter as i16),
            0xF => {
                clock.tempo = parameter;
                clock.set();
            }
            _ => {}
        }
        let now = &mut self.channels[channel].far;
        if now.vibrato == Vibrato::ThisRow && effect != 6 {
            now.still();
        }
    }

    /// Starts a channel's sample, as quiet as can be.
    fn far_start(&mut self, song: &Song, channel: usize) {
        self.voices[channel].wait = (self.far.spent * self.rate as f64 / self.tempo_factor) as u32;
        self.displace(&song.module, channel);
        let now = &mut self.channels[channel].far;
        now.ramp(&mut self.far, CLOSED);
        now.from = CLOSED;
        let (sample, note) = (now.sample as usize, now.note);
        let state = &mut self.channels[channel];
        (state.instrument, state.sample) = (sample + 1, sample);
        if song.sample_frames(sample) == 0 {
            return;
        }
        self.voices[channel] = Voice {
            active: true,
            foreground: true,
            channel,
            sample,
            pattern_note: note.saturating_add(36),
            fade: 65536,
            fresh: true,
            cutoff: 127,
            wait: (self.far.spent * self.rate as f64 / self.tempo_factor) as u32,
            ..Voice::default()
        };
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn far_increment(&self, voice: &Voice) -> u64 {
        // (The card has no use for the lowest bit.)
        let step = (self.channels[voice.channel].far.step >> 1) as f64 / 512.0;
        (step * CARD_RATE / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn far_level(&self, channel: usize) -> f32 {
        let to = self.channels[channel].far.to;
        if to <= CLOSED { 0.0 } else { gain(to) }
    }

    /// Sends a voice's volume where the card's ramps take it, and returns the
    /// gains it will come to on either side.
    pub(super) fn far_gains(&self, voice: &mut Voice, silenced: bool, separation: f32, scale: f32) -> (f32, f32) {
        let state = self.channels.get(voice.channel).filter(|_| voice.foreground && !silenced);
        let ramp = state.map(|state| {
            let now = &state.far;
            Ramp { from: now.level(), to: now.to, told: now.told, pan: now.pan, pace: STOP }
        });
        self.card_gains(voice, ramp, CARD_RATE, separation, scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, FarPattern, Farandole, Format, Loop, LoopKind, Pattern, Sample};

    const RATE: u32 = 48_000;

    fn cell(note: u8, volume: u8, effect: u8) -> FarCell {
        FarCell { note, sample: 0, volume, effect }
    }

    /// A song at tempo 4 whose rows are given for its first channels, in one
    /// pattern, with one looped sample.
    fn player(rows: &[&[FarCell]]) -> Player {
        const CHANNELS: usize = 16;
        let mut module = Module::new(Format::It);
        module.type_name = "far".into();
        module.channels = CHANNELS;
        module.initial_speed = 4;
        module.channel_settings = vec![ChannelSetting { pan: 7 * 16 + 8, ..ChannelSetting::default() }; CHANNELS];
        module.samples = vec![Sample {
            volume: 64,
            global_volume: 64,
            data: vec![8000; 20_000],
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 20_000 },
            ..Sample::default()
        }];
        let cells = rows.iter().flat_map(|row| (0..CHANNELS).map(|at| row.get(at).copied().unwrap_or_default())).collect();
        module.patterns = vec![Pattern { rows: rows.len(), cells: vec![Default::default(); rows.len() * CHANNELS] }];
        module.farandole = Some(Box::new(Farandole { patterns: vec![FarPattern { last: rows.len() - 1, cells }] }));
        module.orders = vec![0];
        Player::new(Song::new(module), RATE)
    }

    fn tick(player: &mut Player) -> u32 {
        player.next_tick()
    }

    fn state(player: &Player, channel: usize) -> State {
        player.channels[channel].far
    }

    #[test]
    fn tempos_come_from_the_timer() {
        // 1197255 / 32 = 37414 counts, four to a row.
        assert_eq!(timing(32, true), Some((4, 37_414.0 / TIMER)));
        // Slower than the timer goes: halved, with one more call to a row,
        // and two more from the second time.
        assert_eq!(timing(16, true), Some((5, 37_414.0 / TIMER)));
        assert_eq!(timing(8, true), Some((7, 37_414.0 / TIMER)));
        // Put right, there are 33 calls whatever the tempo.
        assert_eq!(timing(32, false), Some((33, 4_676.0 / TIMER)));
        assert_eq!(timing(16, false), Some((33, 9_353.0 / TIMER)));
        // Nothing to count, nothing changed.
        assert_eq!((timing(0, true), timing(0, false)), (None, None));
        for interval in i16::MIN..=i16::MAX {
            for old_tempos in [false, true] {
                let Some((calls, seconds)) = timing(interval, old_tempos) else { continue };
                assert!((4..=33).contains(&calls) && seconds > 0.0 && seconds < 0.06, "{interval}");
            }
        }
    }

    #[test]
    fn fine_tempos_have_their_limits() {
        let mut clock = Clock::default();
        clock.fine_tempo(6);
        assert_eq!((clock.fine, clock.interval()), (6, 38));
        // (Too fast, it is what was added that becomes 100.)
        for _ in 0..5 {
            clock.fine_tempo(15);
        }
        assert_eq!(clock.fine, 100);
        clock.fine_tempo(0);
        clock.fine_tempo(-15);
        clock.fine_tempo(-15);
        assert_eq!(clock.fine, -30);
        clock.fine_tempo(-2);
        assert_eq!(clock.fine, 0);
    }

    #[test]
    fn notes_wait_for_the_ramps_before_them() {
        let mut player = player(&[&[cell(25, 16, 0), cell(25, 16, 0)], &[cell(25, 16, 0)]]);
        tick(&mut player);
        // Nothing sounded, so the way down is one frame of the card's each,
        // and the first's way up is waited for.
        let up = (((0xEE0 - 0x200) as f64 / STOP as f64).ceil() + 1.0) / CARD_RATE;
        let frames = |seconds: f64| ((ROW + seconds) * RATE as f64) as u32;
        assert_eq!(player.voices[0].wait, frames(1.0 / CARD_RATE));
        assert_eq!(player.voices[1].wait, frames(up + 2.0 / CARD_RATE));
        for _ in 0..4 {
            tick(&mut player);
        }
        assert_eq!(player.voices[0].wait, frames(up));
    }

    #[test]
    fn a_note_without_a_volume_is_silent() {
        let mut player = player(&[&[cell(25, 0, 0)], &[cell(0, 5, 0)], &[cell(25, 0, 0x73)]]);
        tick(&mut player);
        assert_eq!((state(&player, 0).to, player.far_level(0)), (CLOSED, 0.0));
        for _ in 0..4 {
            tick(&mut player);
        }
        assert_eq!(state(&player, 0).to, card_volume(16));
        // A slide goes on from the volume before.
        for _ in 0..4 {
            tick(&mut player);
        }
        assert_eq!(state(&player, 0).to, card_volume(28));
    }

    #[test]
    fn slides_to_a_note_arrive() {
        let mut player = player(&[&[cell(25, 16, 0)], &[cell(32, 0, 0x31)], &[], &[]]);
        for _ in 0..5 {
            tick(&mut player);
        }
        assert_eq!((state(&player, 0).step, state(&player, 0).target), (472, 705));
        // 233 << 8 over 32, eight times.
        assert_eq!(state(&player, 0).slide, 1864 * 8);
        let steps: Vec<u16> = (0..5).map(|_| (tick(&mut player), state(&player, 0).step).1).collect();
        assert_eq!(steps, [530, 588, 646, 705, 705]);
        assert_eq!((state(&player, 0).slide, state(&player, 0).bend), (0, 0));
    }

    #[test]
    fn slides_up_and_down_are_heard_a_call_later() {
        let mut player = player(&[&[cell(25, 16, 0x15)], &[cell(0, 0, 0x22)]]);
        tick(&mut player);
        assert_eq!(state(&player, 0).step, 472);
        tick(&mut player);
        assert_eq!(state(&player, 0).step, 492);
        for _ in 0..4 {
            tick(&mut player);
        }
        assert_eq!(state(&player, 0).step, 484);
    }

    #[test]
    fn repeats_and_offsets() {
        // How many times each starts its note again in a row of four calls,
        // the last of which also reads the next row.
        for (effect, starts) in [(0x41, 0), (0x42, 1), (0x44, 3), (0x48, 4), (0x40, 0), (0xC0, 4), (0xC1, 1), (0xC3, 1), (0xC4, 0)] {
            let mut player = player(&[&[cell(25, 16, effect)], &[]]);
            tick(&mut player);
            let mut count = 0;
            for _ in 0..4 {
                // (One that starts again is moved aside first.)
                player.voices[0].cursor.position = u64::MAX;
                tick(&mut player);
                count += (player.voices[0].cursor.position == 0) as usize;
            }
            assert_eq!(count, starts, "{effect:X}");
        }
    }

    #[test]
    fn slides_to_a_volume() {
        let mut player = player(&[&[cell(25, 5, 0)], &[cell(0, 16, 0xA1)], &[], &[]]);
        for _ in 0..5 {
            tick(&mut player);
        }
        // From 16 quarters to 63: 47 << 4 over 32.
        assert_eq!((state(&player, 0).volume_slide, state(&player, 0).volume_target), (23, 63));
        let to: Vec<i16> = (0..4).map(|_| (tick(&mut player), state(&player, 0).quarters()).1).collect();
        assert_eq!(to, [39, 62, 85, 60]);
    }

    #[test]
    fn vibratos_last_a_row_or_until_told() {
        let mut player = player(&[&[cell(25, 16, 0x5F)], &[cell(0, 0, 0x64)], &[], &[cell(0, 0, 0x94)], &[], &[cell(0, 0, 0x90)], &[]]);
        let mut swings = Vec::new();
        for _ in 0..7 {
            let row: Vec<bool> = (0..4).map(|_| (tick(&mut player), state(&player, 0).step != 472).1).collect();
            swings.push(row.contains(&true));
        }
        // (The first call of a row still goes by the row before.)
        assert_eq!(swings, [false, true, true, true, true, true, false]);
        assert_eq!(vibrato(15, 32), 14);
        assert_eq!(vibrato(15, 96), -14);
        assert_eq!((vibrato(1, 32), vibrato(0, 32)), (0, 0));
    }

    #[test]
    fn many_ramps_take_longer_than_a_call() {
        let full: Vec<FarCell> = vec![cell(25, 16, 0); 16];
        let mut player = player(&[&full, &full, &[]]);
        let call = 37_414.0 / TIMER * RATE as f64;
        for _ in 0..4 {
            tick(&mut player);
        }
        // Down and up again for all of them: over 40 ms, and the timer has
        // called once in the meantime.
        let ramp = ((0xEE0 - 0x200) as f64 / STOP as f64).ceil() + 1.0;
        let ramps = (ROW + 32.0 * ramp / CARD_RATE) * RATE as f64;
        let (long, next) = (tick(&mut player) as f64, tick(&mut player) as f64);
        assert!((long - ramps).abs() < 2.0, "{long} {ramps}");
        assert!((long + next - 2.0 * call).abs() < 3.0, "{next}");
    }

    #[test]
    fn past_its_tables() {
        assert_eq!((frequency(74), frequency(101), frequency(255)), (3584, 0, 0));
        assert_eq!((card_volume(-1), card_volume(65), card_volume(67), card_volume(1000)), (0, 0, 0xFA0, CLOSED));
    }
}
