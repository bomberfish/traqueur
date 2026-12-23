//! Songs MultiTracker saved, played as MultiTracker 1.01b did.
//!
//! It has no ticks to a row. Effects run fifty times a second whatever the
//! tempo, and rows come at a pace of their own, so that a row may begin
//! between two rounds of them.

use super::screamtracker::letter;
use super::{Player, Voice};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, Format, Module, VolCmd};
use crate::song::Song;
use crate::wave::Wave;

/// What it mixed at for a Sound Blaster, as its setup suggests.
const MIX_RATE: u32 = 20_000;
/// A round of effects, in frames of that.
const BLOCK: u32 = MIX_RATE / 50;
/// The Ultrasound's timer counts eighty microseconds: a round of effects.
const TIMER_RATE: u32 = 12_500;
const TIMER_TICK: u32 = 251;
/// How far the first row starts before a round there.
const TIMER_LEAD: u32 = 156;
/// The Ultrasound's rate with all its 32 voices.
const CARD_RATE: f64 = 19_293.75;
/// How long the program takes to set a note going there, in seconds, before it
/// comes to the next channel: 29 millionths for the card and the rest for a
/// fast PC to work it out.
const START: f64 = 41e-6;

/// The bottom octave: how far through a sample a frame goes, in 65536ths.
const SPEEDS: [u32; 13] = [
    6934, 7346, 7784, 8248, 8736, 9256, 9808, 10390, 11008, 11662, 12356, 13092, 13870,
];

const SINE: [i32; 64] = [
    0, 24, 49, 73, 97, 120, 141, 161, 180, 197, 211, 224, 235, 243, 250, 253,
    254, 253, 250, 244, 235, 225, 212, 197, 180, 162, 141, 120, 97, 74, 50, 25,
    0, -24, -49, -73, -97, -119, -141, -161, -179, -196, -211, -224, -235, -243, -249, -253,
    -254, -253, -250, -244, -235, -225, -212, -197, -180, -162, -142, -120, -98, -74, -50, -25,
];

const LOUDEST: i32 = 64;

/// When the next round of effects and the next row are due.
#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    /// The song was made with a Gravis Ultrasound.
    pub ultrasound: bool,
    /// In the units of the card's own clock.
    to_round: u32,
    to_row: u32,
    /// How long until the nearer of them.
    slice: u32,
    /// Beats a minute (of four rows), and what the Ultrasound's timer was
    /// last loaded with.
    beats: u32,
    loaded: u32,
    /// A row's length in rounds, or none when beats count.
    rounds: Option<u32>,
    /// Rounds since the row began.
    count: u32,
    /// The part of a frame left over.
    carry: f64,
    /// The instruments' finetunes, which `E5x` changes for good.
    tunings: Vec<i8>,
}

/// What MultiTracker keeps for a channel.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    on: bool,
    /// It has a voice sounding.
    playing: bool,
    /// Where in the sample to start, once it can.
    start: Option<u32>,
    /// The speed heard, the one vibrato swings about and the one a
    /// portamento is going to.
    speed: u32,
    centre: u32,
    target: u32,
    volume: i32,
    /// The volume tremolo swings about.
    level: i32,
    tuning: i8,
    note: u32,
    effect: u8,
    argument: u32,
    glide: u32,
    vibrato: u8,
    tremolo: u8,
    /// Vibrato and tremolo share a place in the wave.
    wave: u8,
}

/// Whether MultiTracker saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.format == Format::S3m && module.type_name == "mtm"
}

/// Whether the song shows that its author had a Gravis Ultrasound. Only
/// there do channels go anywhere but to alternate sides, and only there is
/// a sample heard past its first 65535 frames.
pub(super) fn for_ultrasound(module: &Module) -> bool {
    let moved = |cell: &Cell| cell.effect == letter(b'S') && cell.param >> 4 == 8;
    let usual = |(index, pan): (usize, u8)| pan >> 4 == if index % 2 == 0 { 4 } else { 11 } || (index % 2 == 1 && pan >> 4 == 12);
    module.patterns.iter().any(|pattern| pattern.cells.iter().any(moved))
        || module.long_samples
        || !module.channel_settings.iter().map(|setting| setting.pan).enumerate().all(usual)
}

/// A note's speed. A finetune goes in a straight line towards the notes
/// next to it: by sevenths upwards, by eighths downwards.
fn speed(note: u32, tuning: i8) -> u32 {
    let (key, octave) = ((note % 12) as usize, note / 12);
    let plain = SPEEDS[key] as i32;
    let step = match tuning {
        1.. => (SPEEDS[key + 1] as i32 - plain) / 7,
        _ if key > 0 => (plain - SPEEDS[key - 1] as i32) / 8,
        _ => (plain - SPEEDS[11] as i32 / 2) / 8,
    };
    ((plain + step * tuning as i32) as u32) << octave
}

/// The rate a sample plays at for its C-5.
pub(crate) fn middle_rate(module: &Module, tuning: i8) -> u32 {
    let speed = speed(24, tuning);
    let rate = if for_ultrasound(module) { (speed / 63 >> 1) as f64 / 512.0 * CARD_RATE } else { speed as f64 / 65536.0 * MIX_RATE as f64 };
    rate.round() as u32
}

/// The rate the program mixes at, or the card.
pub(super) fn native_rate(module: &Module) -> u32 {
    if for_ultrasound(module) { CARD_RATE.round() as u32 } else { MIX_RATE }
}

/// A speed as a period, in 256ths of an Amiga's, and back again.
fn turned(value: u32) -> u32 {
    (SPEEDS[0] * 1712 * 256).checked_div(value).unwrap_or(0)
}

/// Slides a speed by some of a period, up if positive.
fn bend(speed: u32, amount: i32) -> u32 {
    turned((turned(speed) as i64 - amount as i64) as u32)
}

/// How far the Sound Blaster's mixer goes through a sample from a frame of
/// it, in 65536ths, in some frames of its own. It goes back to a loop's start
/// exactly, short of the end by whatever was too little for another frame.
fn distance(wave: &Wave, start: u32, speed: u32, mut frames: u32) -> u64 {
    let (speed, mut start, mut way) = (speed as u64, start, 0);
    while wave.loops() && speed != 0 {
        let room = wave.loop_end.saturating_sub(start) as u64;
        if (speed * frames as u64) >> 16 <= room {
            break;
        }
        let taken = ((room << 16) / speed) as u32;
        if taken == 0 && start == wave.loop_start {
            break;
        }
        frames -= taken;
        way += room << 16;
        start = wave.loop_start;
    }
    way + speed * frames as u64
}

/// A volume on the Ultrasound, whose volumes are four bits of exponent and
/// eight of mantissa: a straight line between doublings of a true curve.
fn card_volume(volume: i32) -> f32 {
    if volume <= 0 {
        return 0.0;
    }
    let register = ((volume as f32 / LOUDEST as f32).log2() * 256.0 + 4095.0) as i32;
    (256 + (register & 255)) as f32 / 511.0 * ((register >> 8) as f32 - 15.0).exp2()
}

/// The effect and argument the file had, from how the loader wrote them.
fn original(cell: Cell) -> (u8, u8) {
    let (value, low) = (cell.param, cell.param & 15);
    match cell.vol_cmd {
        VolCmd::Volume => return (0xC, cell.vol),
        VolCmd::FineUp => return (0xE, 0xA0 | cell.vol & 15),
        VolCmd::FineDown => return (0xE, 0xB0 | cell.vol & 15),
        _ => {}
    }
    let beside = match cell.vol_cmd {
        VolCmd::PortaUp | VolCmd::PortaDown => cell.vol.saturating_mul(4),
        _ => 0,
    };
    const PLAIN: [(u8, u8); 9] =
        [(b'J', 0), (b'G', 3), (b'H', 4), (b'L', 5), (b'K', 6), (b'R', 7), (b'O', 9), (b'D', 0xA), (b'B', 0xB)];
    if let Some((_, effect)) = PLAIN.iter().find(|(name, _)| letter(*name) == cell.effect) {
        return (*effect, value);
    }
    match cell.effect {
        effect if effect == letter(b'F') && value >= 0xF0 => (0xE, 0x10 | low),
        effect if effect == letter(b'E') && value >= 0xF0 => (0xE, 0x20 | low),
        effect if effect == letter(b'F') => (1, value.saturating_add(beside)),
        effect if effect == letter(b'E') => (2, value.saturating_add(beside)),
        effect if effect == letter(b'C') => (0xD, (value >> 4) * 10 + low),
        effect if effect == letter(b'A') || effect == letter(b'T') => (0xF, value),
        effect if effect == letter(b'Q') => (0xE, 0x90 | low),
        effect if effect == letter(b'S') && value >> 4 == 2 => (0xE, 0x50 | low ^ 8),
        effect if effect == letter(b'S') => (0xE, value),
        _ => (0, 0),
    }
}

impl State {
    fn slide_volume(&mut self) {
        let change = if self.argument > 15 { (self.argument >> 4) as i32 } else { -(self.argument as i32) };
        self.volume = (self.volume + change).clamp(0, LOUDEST);
    }

    fn vibrate(&mut self) {
        self.wave = (self.wave + (self.vibrato >> 4)) & 63;
        if self.centre != 0 {
            self.speed = bend(self.centre, SINE[self.wave as usize] * (self.vibrato & 15) as i32);
        }
    }

    /// One round of a portamento. Once there, it and its volume slide are
    /// over.
    fn glide(&mut self) {
        if self.speed == 0 {
            return;
        }
        let up = self.speed < self.target;
        if turned(self.speed) <= self.glide {
            self.speed = self.target;
        } else if self.speed != self.target {
            let next = bend(self.speed, if up { self.glide as i32 } else { -(self.glide as i32) });
            if next != 0 {
                self.speed = next;
            }
            if (up && self.speed >= self.target) || (!up && self.speed <= self.target) {
                self.speed = self.target;
                (self.effect, self.argument) = (0, 0);
            }
        }
    }
}

impl Clock {
    pub(super) fn new(module: &Module) -> Clock {
        if !made(module) {
            return Clock::default();
        }
        let ultrasound = for_ultrasound(module);
        Clock {
            ultrasound,
            to_round: if ultrasound { TIMER_LEAD } else { 0 },
            beats: 125,
            loaded: 125,
            rounds: Some(6),
            tunings: module.samples.iter().map(|sample| sample.finetune).collect(),
            ..Clock::default()
        }
    }

    /// How long a row lasts, in the card's own units.
    fn row(&mut self) -> u32 {
        if self.ultrasound {
            // Sixteen runs of a timer of 320 microseconds, the first two of
            // them as the row before set it: the card has begun a run anew by
            // the time the program writes what the one after is to be.
            let run = |beats: u32| 4 * (2929 / beats.max(1) + 1);
            let first = std::mem::replace(&mut self.loaded, self.beats);
            return 2 * run(first) + 14 * run(self.beats);
        }
        match self.rounds {
            Some(rounds) => rounds * BLOCK,
            None => MIX_RATE / (self.beats / 15).max(1),
        }
    }
}

impl Player {
    /// Plays on to the next round of effects or the next row, and returns
    /// how many frames that is.
    pub(super) fn multi_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
        }
        if self.multi.to_row == 0 {
            // (A delayed row begins anew but for its notes.)
            self.multi.to_row = self.multi.row();
            self.multi.count = 0;
        }
        if self.multi.to_round == 0 {
            let card = self.multi.ultrasound;
            self.multi.to_round = if card { TIMER_TICK } else { BLOCK };
            self.multi.count += card as u32;
            for channel in 0..self.channels.len() {
                self.multi_effect(song, channel);
            }
            self.multi.count += !card as u32;
        }
        let mut busy = 0.0;
        for channel in 0..self.channels.len() {
            if self.multi_settle(song, channel) && self.multi.ultrasound {
                self.voices[channel].late = (busy * self.rate as f64 / self.tempo_factor) as u32;
                busy += START;
            }
        }
        let slice = self.multi.to_round.min(self.multi.to_row);
        self.multi.slice = slice;
        self.update_voices(song);

        let clock = &mut self.multi;
        clock.to_round -= slice;
        clock.to_row -= slice;
        self.tick_heard = self.tick;
        self.tick = clock.count;
        let units = if clock.ultrasound { TIMER_RATE } else { MIX_RATE };
        let exact = slice as f64 * self.rate as f64 / units as f64 / self.tempo_factor + clock.carry;
        let frames = exact.floor().max(1.0);
        clock.carry = exact - frames;
        if clock.to_row == 0 {
            self.pass += 1;
            self.row_done = self.pass >= self.pattern_delay.max(1);
        }
        self.seconds += frames / self.rate as f64 * self.tempo_factor;
        frames as u32
    }

    pub(super) fn multi_next(&mut self) {
        if let Some(order) = self.jump_order {
            self.broke = true;
            self.next_order = if order < self.song.module.orders.len() { order } else { 0 };
            self.next_row = self.break_row.unwrap_or(0);
        }
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn multi_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        self.multi_catch_up(channel);
        let (effect, argument) = original(cell);
        let state = &mut self.channels[channel];
        state.cell = cell;
        let now = &mut state.multi;
        let number = cell.instrument as usize;
        if let (0xE, 5, Some(tuning)) = (effect, argument >> 4, number.checked_sub(1).and_then(|at| self.multi.tunings.get_mut(at))) {
            *tuning = (argument & 15) as i8;
        }
        if number != 0 {
            now.on = true;
            if effect != 3 || state.instrument != number {
                now.start = Some(0);
            }
            state.instrument = number;
            state.sample = number - 1;
            now.volume = song.module.samples.get(number - 1).map_or(0, |sample| (sample.volume as i32).min(LOUDEST));
            now.tuning = self.multi.tunings.get(number - 1).copied().unwrap_or(0);
        }
        if now.effect != 7 {
            now.level = now.volume;
        }
        let glides = matches!(effect, 3 | 5);
        // (The lowest note a file can have is 1.)
        let note = (1..=120).contains(&cell.note).then(|| (cell.note as u32).saturating_sub(37));
        if let Some(note) = note.filter(|_| !glides) {
            now.note = note;
            state.pattern_note = cell.note;
            if effect != 0xE || argument >> 4 != 0xD || argument == 0xD0 {
                now.start = Some(0);
                now.on = true;
                now.speed = speed(note, now.tuning);
                now.centre = now.speed;
            }
        }
        let vibrated = matches!(now.effect, 4 | 6);
        if !vibrated {
            now.centre = now.speed;
        }
        if now.effect == 7 && effect != 7 {
            now.wave = 0;
        }
        if vibrated && !matches!(effect, 4 | 6) && note.is_none() && number == 0 {
            now.wave = 0;
            now.speed = now.centre;
        }

        (now.effect, now.argument) = (effect, argument as u32);
        match effect {
            1 | 2 => now.argument <<= 8,
            3 | 5 => {
                if effect == 3 && argument != 0 {
                    now.glide = (argument as u32) << 8;
                }
                if let Some(note) = note {
                    now.target = speed(note, now.tuning);
                }
            }
            4 => {
                if argument & 0xF0 != 0 {
                    now.vibrato = now.vibrato & 15 | argument & 0xF0;
                }
                if argument & 15 != 0 {
                    now.vibrato = now.vibrato & 0xF0 | argument & 15;
                }
            }
            7 if argument != 0 => now.tremolo = argument,
            9 => {
                let place = argument as u32 * 256;
                if self.multi.ultrasound || place <= song.sample_frames(state.sample) {
                    now.start = Some(place);
                }
            }
            0xB => (self.jump_order, self.break_row) = (Some(argument as usize), None),
            0xC if argument as i32 <= LOUDEST => now.volume = argument as i32,
            0xD => (self.jump_order, self.break_row) = (Some(self.order + 1), Some(argument as usize)),
            0xE => match argument >> 4 {
                // (By the whole argument: `E1x` goes 16 further than it says,
                // and `E2x` 32.)
                1 if now.speed != 0 => now.speed = bend(now.speed, (argument as i32) << 8),
                2 if now.speed != 0 => now.speed = bend(now.speed, -((argument as i32) << 8)),
                0xA => now.volume = (now.volume + (argument & 15) as i32).min(LOUDEST),
                0xB => now.volume = (now.volume - (argument & 15) as i32).max(0),
                0xE => self.pattern_delay = (argument & 15) as u32,
                _ => {}
            },
            0xF if argument >= 0x20 => {
                (self.multi.beats, self.multi.rounds) = (argument as u32, None);
                self.tempo = argument as u32;
            }
            0xF if argument != 0 => {
                (self.multi.beats, self.multi.rounds) = (750 / argument as u32, Some(argument as u32));
                (self.speed, self.tempo) = (argument as u32, 125);
            }
            _ => {}
        }
    }

    /// A round of a channel's effect.
    fn multi_effect(&mut self, song: &Song, channel: usize) {
        self.multi_catch_up(channel);
        let count = self.multi.count;
        let state = &mut self.channels[channel];
        let (instrument, now) = (state.instrument, &mut state.multi);
        match now.effect {
            0 if now.argument != 0 && now.note != 0 => {
                let above = [0, now.argument >> 4, now.argument & 15][(count % 3) as usize];
                now.speed = speed(now.note + above, 0);
            }
            1 | 2 if now.speed != 0 && now.note != 0 => {
                let amount = now.argument as i32;
                now.speed = bend(now.speed, if now.effect == 1 { amount } else { -amount });
            }
            3 => now.glide(),
            4 => now.vibrate(),
            5 if now.speed != 0 => {
                now.glide();
                now.slide_volume();
            }
            6 => {
                now.vibrate();
                now.slide_volume();
            }
            7 => {
                now.wave = (now.wave + (now.tremolo >> 4)) & 63;
                let swing = (SINE[now.wave as usize] * (now.tremolo & 15) as i32) >> 8;
                now.volume = (now.level + swing).clamp(0, LOUDEST);
            }
            0xA => now.slide_volume(),
            0xE => {
                let due = now.argument & 15 == count;
                match now.argument >> 4 {
                    8 => state.pan = (now.argument as i32 & 15) * 17,
                    9 if due => (now.start, now.on) = (Some(0), true),
                    0xC if due => now.on = false,
                    0xD if due => {
                        let sample = instrument.checked_sub(1).and_then(|at| song.module.samples.get(at));
                        now.volume = sample.map_or(0, |sample| (sample.volume as i32).min(LOUDEST));
                        (now.start, now.on) = (Some(0), true);
                        now.speed = speed(now.note, now.tuning);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A sample played to its end since the last look is stopped, and back
    /// at its start.
    fn multi_catch_up(&mut self, channel: usize) {
        let now = &mut self.channels[channel].multi;
        if now.playing && !self.voices[channel].active {
            now.playing = false;
            if !self.multi.ultrasound {
                (now.on, now.start) = (false, Some(0));
            }
        }
    }

    /// Hands the channel's state to its voice, or gives it one if it should
    /// be sounding. Returns whether that is a new one.
    fn multi_settle(&mut self, song: &Song, channel: usize) -> bool {
        let mut started = false;
        let card = self.multi.ultrasound;
        let state = &mut self.channels[channel];
        let now = &mut state.multi;
        state.volume = now.volume;
        // (Only for show: the voice steps by the speed itself.)
        state.period = (turned(now.speed) / 64).clamp(1, 1 << 24) as i32;
        if !now.on {
            if now.playing {
                now.playing = false;
                // The Sound Blaster's mixer can take it up again from there.
                now.start = now.start.or((!card).then_some((self.voices[channel].cursor.position >> FRAC_BITS) as u32));
                self.displace(&song.module, channel);
            }
            return false;
        }
        if let (Some(start), true) = (now.start, now.speed != 0) {
            (now.start, now.playing) = (None, false);
            // (An instrument the song lacks is an empty one: it is silent.)
            let wave = song.waves.get(state.sample).filter(|_| song.sample_frames(state.sample) > 0).map(|wave| &wave.main);
            let voice = wave.and_then(|wave| {
                if wave.is_past(start) {
                    return None;
                }
                // (The Ultrasound brings a place past the loop back round it.)
                let position = match start.checked_sub(wave.loop_end) {
                    Some(past) if wave.loops() => wave.loop_start + if card { past % (wave.loop_end - wave.loop_start).max(1) } else { 0 },
                    _ => start,
                };
                let end = if wave.loops() { wave.loop_end } else { wave.end };
                let mut voice = Voice {
                    active: true,
                    foreground: true,
                    channel,
                    sample: state.sample,
                    pattern_note: state.pattern_note,
                    fade: 65536,
                    fresh: true,
                    cutoff: 127,
                    ..Voice::default()
                };
                voice.cursor.position = (position as u64) << FRAC_BITS;
                (position < end).then_some(voice)
            });
            started = voice.is_some();
            now.playing = started;
            self.displace(&song.module, channel);
            self.voices[channel] = voice.unwrap_or_default();
        }
        if !card {
            // The Sound Blaster's mixer starts each time on a whole sample.
            let position = &mut self.voices[channel].cursor.position;
            *position = *position >> FRAC_BITS << FRAC_BITS;
        }
        started
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn multi_increment(&self, song: &Song, voice: &Voice) -> u64 {
        let speed = self.channels[voice.channel].multi.speed;
        let one = (1u64 << FRAC_BITS) as f64;
        let (step, rate) = if self.multi.ultrasound {
            // The card steps in 512ths of a sample.
            (((speed / 63) as u16 >> 1) as f64 / 512.0, CARD_RATE)
        } else {
            let start = (voice.cursor.position >> FRAC_BITS) as u32;
            let way = distance(&song.waves[voice.sample].main, start, speed, self.multi.slice);
            // (The hair more is for a way that is whole.)
            (way as f64 / 65536.0 / self.multi.slice.max(1) as f64 * (1.0 + 1e-9), MIX_RATE as f64)
        };
        (step * rate / self.rate as f64 * self.pitch_factor * one) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn multi_level(&self, channel: usize) -> f32 {
        let volume = self.channels[channel].multi.volume;
        if self.multi.ultrasound { card_volume(volume) } else { volume as f32 / LOUDEST as f32 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Loop, LoopKind, Pattern, Sample};

    /// A cell with MultiTracker's own note number, as the loader has it.
    fn cell(note: u8, instrument: u8, effect: u8, param: u8) -> Cell {
        Cell { note: if note == 0 { 0 } else { note + 37 }, instrument, effect, param, ..Cell::default() }
    }

    /// A song of one channel, from the top of its only pattern, with a
    /// looped sample and one that is not. `pan` is as in the file.
    fn player(cells: &[Cell], pan: u8) -> Player {
        let mut player = Player::new(Song::new(module(cells, pan)), 48_000);
        player.set_ramping(false);
        player
    }

    fn module(cells: &[Cell], pan: u8) -> Module {
        let mut module = Module::new(Format::S3m);
        module.type_name = "mtm".into();
        module.channels = 1;
        module.channel_settings = vec![ChannelSetting { pan: pan * 17, ..ChannelSetting::default() }];
        let sample = Sample { volume: 64, global_volume: 64, data: vec![8000; 3000], ..Sample::default() };
        let looped = Loop { kind: LoopKind::Forward, start: 0, end: 2999 };
        module.samples = vec![Sample { loop_: looped, ..sample.clone() }, Sample { volume: 48, ..sample }];
        let mut cells = cells.to_vec();
        cells.resize(64, Cell::default());
        module.patterns = vec![Pattern { rows: 64, cells }];
        module.orders = vec![0];
        module
    }

    /// The row, speed and volume after each slice of the song.
    fn heard(cells: &[Cell], pan: u8) -> Vec<(usize, u32, i32)> {
        let mut player = player(cells, pan);
        let mut heard = Vec::new();
        while player.row() < cells.len() && player.skip_tick() != 0 {
            let state = player.channels[0].multi;
            heard.push((player.row(), state.speed, state.volume));
        }
        heard.retain(|(row, ..)| *row < cells.len());
        heard
    }

    #[test]
    fn a_long_sample_is_one_for_the_ultrasound_once_the_song_is_laid_out_too() {
        let rate = |length: usize| {
            // (On the sides a Sound Blaster has them.)
            let mut module = module(&[cell(24, 1, 0, 0)], 4);
            module.samples[1].data = vec![100; length];
            native_rate(&Song::new(module).module)
        };
        assert_eq!((rate(65_535), rate(65_536)), (MIX_RATE, CARD_RATE.round() as u32));
    }

    #[test]
    fn an_ultrasound_s_voice_ends_on_the_next_sample_s_first_byte() {
        let heard = |pan: u8, first: i16| {
            let mut module = module(&[cell(24, 1, 0, 0)], pan);
            module.samples[0].loop_ = Loop::default();
            module.samples[1].data[0] = first;
            let mut player = Player::new(Song::new(module), 48_000);
            let (mut left, mut right) = (vec![0.0; 48_000], vec![0.0; 48_000]);
            player.render(&mut left, &mut right, None);
            (left[1000] + right[1000], left[47_999] + right[47_999])
        };
        let (playing, after) = heard(7, -16_000);
        assert!((after / playing + 2.0).abs() < 0.01, "{playing} {after}");
        assert_eq!(heard(7, 0).1, 0.0);
        // (Nor on a Sound Blaster.)
        assert_eq!(heard(4, -16_000).1, 0.0);
    }

    /// When each of the first rows begins, in thousandths of a second.
    fn starts(cells: &[Cell], pan: u8) -> Vec<u32> {
        let mut player = player(cells, pan);
        let mut starts = Vec::new();
        for _ in 0..200 {
            let at = player.position_seconds();
            player.skip_tick();
            if player.row() == starts.len() {
                starts.push((at * 1000.0).round() as u32);
            }
            if starts.len() == cells.len() {
                break;
            }
        }
        starts
    }

    #[test]
    fn a_tempo_is_a_pace_of_rows_and_a_speed_resets_it() {
        let (speed, tempo) = (letter(b'A'), letter(b'T'));
        let rows = |effect, param| starts(&[cell(0, 0, effect, param), Cell::default(), Cell::default()], 4);
        assert_eq!(rows(0, 0), [0, 120, 240]);
        assert_eq!(rows(speed, 3), [0, 60, 120]);
        // 0x96 is ten rows a second and 0x90 only nine, whatever the speed.
        assert_eq!(rows(tempo, 0x96), [0, 100, 200]);
        assert_eq!(rows(tempo, 0x90), [0, 111, 222]);
        // The Ultrasound's timer makes a row 122.88 ms.
        let card = starts(&[Cell::default(); 9], 0);
        assert_eq!((card[1], card[8]), (123, 983));
        // Two of a row's sixteen runs are still of the tempo before.
        let slow = starts(&[cell(0, 0, tempo, 0x20), Cell::default(), Cell::default()], 0);
        assert_eq!(slow, [0, 428, 899]);
    }

    #[test]
    fn an_ultrasound_s_notes_start_one_after_another() {
        let note = cell(25, 1, 0, 0);
        let mut module = module(&[], 0);
        module.channels = 8;
        module.channel_settings.resize(8, module.channel_settings[0].clone());
        for pattern in &mut module.patterns {
            pattern.cells = vec![Cell::default(); pattern.rows as usize * 8];
        }
        for channel in [0, 1, 7] {
            module.patterns[0].cells[channel] = note;
        }
        let mut player = Player::new(Song::new(module), 48_000);
        assert!(player.multi.ultrasound);
        player.next_tick();
        let late = |channel: usize| player.voices[channel].late;
        // 41 millionths of a second for each before it, silent ones aside.
        assert_eq!((late(0), late(1), late(7)), (0, 1, 3));
    }

    #[test]
    fn notes_and_finetunes_have_the_pitches_measured() {
        // A loop of 32 frames, played by MultiTracker with a Sound Blaster:
        // C#, C#+5, C#-5 and F#+5, and with an Ultrasound C#. (Its loops come
        // round a hair early: see `distance`.)
        let hertz = |note, tuning| speed(note, tuning) as f64 / 65536.0 * MIX_RATE as f64 / 32.0;
        for (note, tuning, measured) in [(25, 0, 280.5), (25, 5, 291.9), (25, -5, 271.4), (30, 5, 390.4)] {
            assert!((hertz(note, tuning) / measured - 1.0).abs() < 0.004, "{note} {tuning}: {}", hertz(note, tuning));
        }
        let mut card = player(&[cell(25, 1, 0, 0)], 0);
        card.skip_tick();
        assert!((card.voices_sounding().next().unwrap().rate / 32.0 / 275.4 - 1.0).abs() < 0.004);
    }

    #[test]
    fn effects_run_on_every_round() {
        let slide = letter(b'D');
        let volumes = |param| heard(&[cell(25, 2, 0, 0), cell(0, 0, slide, param)], 4)[6..].iter().map(|(.., volume)| *volume).collect::<Vec<_>>();
        assert_eq!(volumes(3), [45, 42, 39, 36, 33, 30]);
        assert_eq!(volumes(0x30), [51, 54, 57, 60, 63, 64]);
    }

    #[test]
    fn fine_slides_go_by_their_whole_argument() {
        // Played, `E18` raised a C# from 280.5 Hz by 24 of a period of 404.
        let after = |effect, param| heard(&[cell(25, 1, 0, 0), cell(0, 0, effect, param)], 4).last().unwrap().1;
        let plain = speed(25, 0) as f64;
        assert!((after(letter(b'F'), 0xF8) as f64 / plain - 404.0 / 380.0).abs() < 0.001);
        assert!((after(letter(b'E'), 0xF8) as f64 / plain - 404.0 / 444.0).abs() < 0.001);
    }

    #[test]
    fn an_arpeggio_and_a_tremolo_leave_what_they_reached() {
        let rows = [cell(25, 1, letter(b'J'), 0x37), Cell::default()];
        let speeds: Vec<u32> = heard(&rows, 4).iter().map(|heard| heard.1).collect();
        let (base, third, fifth) = (speed(25, 0), speed(28, 0), speed(32, 0));
        assert_eq!(speeds[..7], [base, third, fifth, base, third, fifth, fifth]);
        let rows = [cell(25, 2, letter(b'R'), 0x4F), Cell::default(), Cell::default()];
        let volumes: Vec<i32> = heard(&rows, 4).iter().map(|heard| heard.2).collect();
        assert_eq!(volumes[..7], [53, 58, 61, 62, 61, 58, 58]);
    }

    #[test]
    fn an_instrument_alone_starts_its_sample_over() {
        let start = |cells: &[Cell]| {
            let mut player = player(cells, 4);
            for _ in 0..7 {
                player.skip_tick();
            }
            player.voices[0].cursor.position >> FRAC_BITS
        };
        // (A round is 179 frames of the sample at this pitch.)
        assert!(start(&[cell(25, 1, 0, 0), Cell::default()]) > 1200);
        assert!(start(&[cell(25, 1, 0, 0), cell(0, 1, 0, 0)]) < 180);
        assert!(start(&[cell(25, 1, 0, 0), cell(0, 1, letter(b'G'), 0)]) > 1200);
        // One the song lacks is silent.
        let mut lacking = player(&[cell(25, 1, 0, 0), cell(0, 9, 0, 0)], 4);
        for _ in 0..7 {
            lacking.skip_tick();
        }
        assert_eq!(lacking.voices_sounding().count(), 0);
    }

    #[test]
    fn a_row_delay_makes_rows_of_it_in_all() {
        let rows = |param| starts(&[cell(25, 1, letter(b'S'), param), Cell::default()], 4)[1];
        assert_eq!((rows(0xE0), rows(0xE1), rows(0xE3)), (120, 120, 360));
    }

    #[test]
    fn a_loop_is_started_over_exactly() {
        // 1399 frames at 0.4675: 2992 of the mixer's, and 0.7 left over.
        let mut module = Module::new(Format::S3m);
        module.samples = vec![Sample {
            data: vec![0; 1900],
            loop_: Loop { kind: LoopKind::Forward, start: 500, end: 1899 },
            ..Sample::default()
        }];
        let song = Song::new(module);
        let wave = &song.waves[0].main;
        assert_eq!(distance(wave, 0, 65536, 400), 400 << 16);
        // From 1800, three frames of 30 reach 1890, and the next is at 500.
        assert_eq!(distance(wave, 1800, 30 << 16, 4), (99 + 30) << 16);
    }

    #[test]
    fn the_cards_volumes_are_a_curve() {
        // From its table: 0x9000 for 1, 0xE000 for 32, 0xE952 for 48.
        for (volume, share) in [(1, 256.0 / 32.0), (32, 256.0), (48, 405.0), (64, 511.0)] {
            assert!((card_volume(volume) - share / 511.0).abs() < 0.004, "{volume}");
        }
        assert_eq!(card_volume(0), 0.0);
    }
}
