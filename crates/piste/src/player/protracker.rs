//! ProTracker's own playing, for the songs made with it.
//!
//! Its replayer keeps a few registers for each channel and writes the sound
//! chip's from them: a period and a volume, and the block of sample to play
//! next, which the chip takes up when it gets to the end of the one it is
//! on. What a song sounds like depends on just when each is written, so
//! this follows the replayer routine by routine.
//!
//! The order it plays rows in is its own too.
//!
//! It moves on to the next row as soon as it has read one. A row delay then
//! repeats the old row's effects from the new place, and at the end of the
//! delay the row is counted as done once more: a row broken to beside a delay
//! is passed over, and a loop beside one counts on every repeat.

use super::effects::{decode, Fx};
use super::voice::Voice;
use super::{Amiga, Player};
use crate::mixer::FRAC_BITS;
use crate::module::{AmSound, Cell, Format, Loop, Module, Pitch};
use crate::quirks::{Quirk, Quirks};
use crate::song::Song;
use crate::tables::PROTRACKER_FINETUNED;

const ROWS: usize = 64;

/// Whether the song goes from row to row as ProTracker does.
pub(super) fn orders(module: &Module, quirks: Quirks) -> bool {
    older(module, quirks).is_some()
        || module.format == Format::Mod
        && matches!(module.type_name.as_str(), "mod" | "mo3")
        && module.tracker.starts_with("ProTracker")
        && quirks.has(Quirk::DelayBreakSkipsRow)
        && quirks.has(Quirk::LoopAfterDelaySkipsRow)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Flow {
    /// The order, -1 just before the first.
    order: i32,
    row: usize,
    /// The row a break or a loop goes to, whichever came last.
    target: usize,
    looping: bool,
    leaving: bool,
    /// The order is past the last one, and so stands for the first.
    wrapped: bool,
}

impl Flow {
    pub fn enter(order: usize, row: usize) -> Flow {
        Flow { order: order as i32, row, ..Flow::default() }
    }

    pub fn jump(&mut self, order: u8) {
        // (Only seven bits of the order it adds up to are kept.)
        (self.order, self.target, self.leaving) = ((order & 0x7F) as i32 - 1, 0, true);
    }

    pub fn row_break(&mut self, row: u8) {
        (self.target, self.leaving) = (if (row as usize) < ROWS { row as usize } else { 0 }, true);
    }

    /// `E6x`, given its channel's own loop.
    pub fn pattern_loop(&mut self, count: u8, start: &mut usize, left: &mut u32) {
        if count == 0 {
            *start = self.row;
            return;
        }
        *left = if *left == 0 { count as u32 } else { *left - 1 };
        if *left > 0 {
            (self.target, self.looping) = (*start, true);
        }
    }

    /// The row, or a repeat of it, has been read: moves on. With more
    /// repeats to come the row is not counted yet.
    fn advance(&mut self, repeats_left: bool, orders: usize) {
        if !repeats_left {
            self.row += 1;
        }
        if std::mem::take(&mut self.looping) {
            self.row = std::mem::take(&mut self.target);
        }
        // (A jump beside a loop has lost its row by now.)
        if self.row >= ROWS || self.leaving {
            self.row = std::mem::take(&mut self.target);
            // Past the end it is at the first order at once, and may go on
            // from there; left past the end here, which is how the song
            // tells it has ended.
            self.order = if self.wrapped { 1 } else { self.order + 1 };
            self.wrapped = self.order as usize >= orders;
            self.leaving = false;
        }
    }
}

impl Player {
    pub(super) fn protracker_next(&mut self, module: &Module) {
        let flow = &mut self.protracker_flow;
        flow.advance(self.pass + 1 < self.pattern_delay, module.orders.len());
        self.broke = flow.order != self.order as i32;
        (self.next_order, self.next_row) = (flow.order.max(0) as usize, flow.row);
    }
}

/// Whether the song is ProTracker's own, to be played just as it plays it:
/// on four channels, with notes it has and every quirk in place.
pub(super) fn exactly(module: &Module, quirks: Quirks) -> bool {
    orders(module, quirks)
        && module.type_name == "mod"
        && module.pitch == Pitch::Family
        && module.channels == 4
        && module.amiga_limits
        && module.samples.len() == 31
        && [
            Quirk::SampleSwap,
            Quirk::RetriggerWithoutNote,
            Quirk::StackedOffset,
            Quirk::ArpeggioWraparound,
            Quirk::NoSlideMemory,
            Quirk::GlideTargetSticks,
            Quirk::ProTrackerOscillators,
            Quirk::ChannelFinetune,
            Quirk::UnplayedDelaySetsPeriod,
        ]
        .into_iter()
        .all(|quirk| quirks.has(quirk))
}

/// The trackers before ProTracker, whose replayers it grew out of. They
/// differ from it, and from each other, in what they write and when. (From
/// the programs themselves: NoiseTracker 1.2 and 2.0, SoundTracker 2.1,
/// III and VI, and Ultimate Soundtracker 1.21.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Older {
    /// NoiseTracker 2.0, and Startrekker after it.
    Noise,
    /// SoundTracker, from the second on.
    Sound,
    /// Ultimate Soundtracker.
    Ultimate,
}

/// Which of the older trackers made the song, if one did.
fn older(module: &Module, quirks: Quirks) -> Option<Older> {
    let fits = module.format == Format::Mod
        && module.type_name == "mod"
        && module.pitch == Pitch::Family
        && module.channels == 4
        && module.amiga_limits
        && quirks.has(Quirk::SampleSwap);
    if !fits {
        return None;
    }
    let made = |name: &str| module.tracker.contains(name);
    match module.samples.len() {
        31 if made("Startrekker") || module.tracker == "NoiseTracker" => Some(Older::Noise),
        35 if module.startrekker.is_some() => Some(Older::Noise),
        15 if made("Ultimate") => Some(Older::Ultimate),
        15 if made("oundtracker") || made("oundTracker") => Some(Older::Sound),
        _ => None,
    }
}

/// Whether the song is played from the replayers' registers here, rather
/// than by the rules all formats share.
pub(super) fn by_register(module: &Module, quirks: Quirks) -> bool {
    exactly(module, quirks) || older(module, quirks).is_some()
}

/// A stretch of sample for the sound chip to play, in frames; of silence,
/// with no sample.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Block {
    pub sample: Option<usize>,
    pub start: u32,
    pub length: u32,
}

impl Block {
    /// What an unlooped sample ends on, over and over.
    pub const SILENCE: Block = Block { sample: None, start: 0, length: 2 };

    /// Where it ends, as the mixer counts positions.
    pub fn end(&self) -> u64 {
        (self.start as u64 + self.length as u64) << FRAC_BITS
    }
}

/// The replayer's registers for one channel, by its own names less `n_`.
#[derive(Clone, Debug, Default)]
pub(super) struct Registers {
    /// The row's note, 0 to 35, if it has one.
    note: Option<usize>,
    command: u8,
    parameter: u8,
    sample: Option<usize>,
    start: u32,
    length: u32,
    looped: Block,
    finetune: u8,
    volume: i32,
    period: i16,
    wanted: i16,
    /// The glide goes up in pitch.
    upwards: bool,
    glide_speed: u8,
    glissando: bool,
    vibrato: u8,
    vibrato_position: u8,
    vibrato_wave: u8,
    tremolo: u8,
    tremolo_position: u8,
    tremolo_wave: u8,
    offset: u8,
    invert_speed: u8,
    invert_count: u8,
    invert_at: u32,
    /// SoundTracker's slides run on their own period, which its arpeggio
    /// does not hear of.
    slid: i16,
    am: Am,
}

/// StarTrekker's synthetic instrument on a channel.
#[derive(Clone, Copy, Debug, Default)]
struct Am {
    on: bool,
    /// The instrument last named, whatever it is.
    instrument: usize,
    level: i16,
    /// 1 to 5 as the envelope goes; 0 for none.
    stage: u8,
    sustain: i16,
    /// In degrees.
    vibrato: i16,
}

/// 128 times the sine of each degree to the ninetieth, as StarTrekker has it.
const DEGREES: [i16; 91] = [
    0, 2, 4, 6, 8, 11, 13, 15, 17, 20, 22, 24, 26, 28, 30, 33, 35, 37, 39, 41, 43, 45, 47, 50, 52, 54, 56, 58, 60, 62, 63, 65,
    67, 69, 71, 73, 75, 77, 78, 80, 82, 83, 85, 87, 88, 90, 92, 93, 95, 96, 98, 99, 100, 102, 103, 104, 106, 107, 108, 109, 110,
    111, 113, 114, 115, 116, 116, 117, 118, 119, 120, 121, 121, 122, 123, 123, 124, 124, 125, 125, 126, 126, 126, 127, 127, 127,
    127, 127, 127, 127, 128,
];

fn sine(degree: i16) -> i32 {
    let (half, at) = (degree.rem_euclid(360) / 180, degree.rem_euclid(180) as usize);
    // (The program's falling side has 64 where its rising one has 63.)
    let value = if at == 150 { 64 } else { DEGREES[if at > 90 { 180 - at } else { at }] as i32 };
    if half == 0 { value } else { -value }
}

impl Am {
    /// A tick of the envelope. Gives whether the sound has ended.
    fn step(&mut self, sound: &AmSound) -> bool {
        let (target, by) = match self.stage {
            1 => sound.attack,
            2 => sound.second_attack,
            3 => sound.decay,
            4 => {
                self.sustain = self.sustain.wrapping_sub(1);
                if self.sustain < 0 {
                    self.stage = 5;
                }
                return false;
            }
            _ => {
                self.level = self.level.wrapping_sub(sound.release);
                if self.level >= 0 {
                    return false;
                }
                (self.on, self.level, self.stage) = (false, 0, 0);
                return true;
            }
        };
        let rises = self.level < target;
        if self.level != target {
            self.level = if rises { self.level.wrapping_add(by) } else { self.level.wrapping_sub(by) };
            if if rises { self.level < target } else { self.level > target } {
                return false;
            }
        }
        self.level = target;
        self.stage += 1;
        if self.stage == 4 {
            self.sustain = sound.sustain;
        }
        false
    }
}

/// What lies past the period table in ProTracker's memory, where a high
/// enough arpeggio on the last finetune ends up.
const OVERRUN: [i16; 15] =
    [774, 1800, 2314, 3087, 4113, 4627, 5400, 6426, 6940, 7713, 8739, 9253, 24625, 12851, 13365];

/// The period table: 36 notes and a 0 for each finetune, one after another.
/// Reading off a finetune's end gets the next.
fn table(finetune: u8, index: usize) -> i16 {
    let at = finetune as usize * 37 + index;
    match PROTRACKER_FINETUNED.get(at / 37) {
        Some(row) => row.get(at % 37).map_or(0, |&period| period as i16),
        None => OVERRUN.get(at - 16 * 37).copied().unwrap_or(0),
    }
}

/// The first note of a finetune with a period no longer than `period`
/// (36, the 0, at the latest).
fn find(finetune: u8, period: i16) -> usize {
    (0..36).find(|&index| period >= table(finetune, index)).unwrap_or(36)
}

/// The one table the older trackers have, with nothing but zeros after it.
fn plain(index: usize) -> i16 {
    PROTRACKER_FINETUNED[0].get(index).map_or(0, |&period| period as i16)
}

/// The same as Ultimate Soundtracker and the SoundTrackers have it. An
/// arpeggio past the last note finds the table's closing zero, then the names
/// of the notes, which the programs keep next.
fn plain_or_name(index: usize) -> i16 {
    const NAMES: &[u8; 28] = b"c-1 c#1 d-1 d#1 e-1 f-1 f#1 ";
    match index.checked_sub(37).and_then(|past| NAMES.as_chunks::<2>().0.get(past)) {
        Some(&letters) => i16::from_be_bytes(letters),
        None => plain(index),
    }
}

/// The sine all its waves are read from.
pub(super) const SINE: [u8; 32] = [
    0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253, 255, 253, 250, 244, 235, 224, 212, 197, 180,
    161, 141, 120, 97, 74, 49, 24,
];

/// How fast each `EFx` runs.
const INVERT: [u8; 16] = [0, 5, 6, 7, 8, 10, 11, 13, 16, 19, 22, 26, 32, 43, 64, 128];

/// A wave's value at a position. (`falling` is the position the sawtooth
/// goes by, which for the tremolo is the vibrato's.)
fn wave(kind: u8, position: u8, falling: u8) -> i32 {
    let at = position >> 2 & 0x1F;
    match kind & 3 {
        0 => SINE[at as usize] as i32,
        1 if falling < 128 => (at << 3) as i32,
        1 => 255 - (at << 3) as i32,
        _ => 255,
    }
}

/// The synthetic instrument a channel is on, if it is, and which sample the
/// first waveform is.
fn am_sound<'a>(song: &'a Song, am: &Am) -> Option<(&'a AmSound, usize)> {
    let more = song.module.startrekker.as_ref().filter(|_| am.on)?;
    Some((more.sounds.get(am.instrument)?.as_ref()?, more.first_wave))
}

impl Player {
    /// A row's first tick in one of the older trackers. Only the effects on
    /// the song and the volume are seen to here, and the period is written
    /// for a new note alone.
    fn older_row(&mut self, song: &Song, channel: usize, cell: Cell, older: Older) {
        let noise = older == Older::Noise;
        let state = &mut self.channels[channel];
        state.cell = cell;
        let r = &mut state.protracker;
        r.note = (49..=84).contains(&cell.note).then(|| cell.note as usize - 49);
        (r.command, r.parameter) = (cell.effect & 15, cell.param);
        if let Some(index) = (cell.instrument as usize).checked_sub(1).filter(|&index| index < song.module.samples.len()) {
            let sample = &song.module.samples[index];
            let Loop { start, end, .. } = sample.loop_;
            let looped = sample.loop_.is_active();
            r.sample = Some(index);
            r.start = 0;
            r.volume = sample.volume as i32;
            r.looped = if looped { Block { sample: Some(index), start, length: end - start } } else { Block::SILENCE };
            r.length = if looped && start > 0 { end } else { song.sample_frames(index) };
            state.volume = sample.volume as i32;
            (state.instrument, state.sample) = (index + 1, index);
            let sound = song.module.startrekker.as_ref().and_then(|more| more.sounds.get(index)?.as_ref());
            let r = &mut state.protracker;
            (r.am.on, r.am.instrument) = (sound.is_some(), index);
            if let Some(sound) = sound {
                r.volume = (sound.level as u16 >> 2) as i32 & 0xFF;
            }
        }
        let r = &mut state.protracker;
        let mut started = false;
        // (A StarTrekker song may have a note its table does not: it plays
        // whatever period is written.)
        let odd = (song.module.startrekker.is_some() && (1..=120).contains(&cell.note) && r.note.is_none())
            .then(|| (856.0 * ((49.0 - cell.note as f64) / 12.0).exp2()).round() as i16);
        if let Some(period) = r.note.map(|note| table(0, note)).or(odd) {
            if noise && !r.am.on && r.length == 0 {
                // An empty sample turns the channel off.
                self.voices[channel].active = false;
                self.voices[channel].block = None;
            } else if noise && matches!(r.command, 3 | 5) {
                r.wanted = if r.period == period { 0 } else { period };
                r.upwards = r.period > period;
            } else if let Some((sound, first)) = am_sound(song, &r.am) {
                // (A glide goes for the note as it is, octaves and all.)
                let wave = Block { sample: Some(first + sound.wave as usize), start: 0, length: crate::load::WAVE as u32 };
                (r.am.level, r.am.stage, r.am.vibrato) = (sound.level, 1, 0);
                r.period = (period as u16).checked_shl(sound.octave as u32).unwrap_or(0) as i16;
                (r.vibrato_position, r.sample, r.looped) = (0, wave.sample, wave);
                self.protracker_start(song, channel, wave.start, wave.length);
                started = true;
            } else {
                (r.period, r.slid, r.vibrato_position) = (period, period, 0);
                let (start, length) = (r.start, r.length);
                self.protracker_write(channel, period);
                self.protracker_start(song, channel, start, length);
                started = true;
            }
        } else if older == Older::Ultimate {
            // It slides from the row's own note, there or not.
            r.slid = 0;
        }
        // NoiseTracker tells the chip of the loop on every row. SoundTracker
        // leaves it to go round what it was started on, unless what comes
        // next is silence.
        if noise || started || self.registers(channel).looped == Block::SILENCE {
            self.protracker_loop(song, channel);
        }

        let r = self.registers(channel);
        let (command, parameter) = (r.command, r.parameter);
        let fx = match command {
            _ if older == Older::Ultimate => Fx::None,
            0xB => Fx::Jump(parameter),
            0xD => Fx::Break(0),
            0xE if song.module.startrekker.as_ref().is_some_and(|more| more.macros) => Fx::None,
            0xE => Fx::LedFilter(parameter & 1 == 0),
            0xF if noise => Fx::Speed(parameter.clamp(1, 31)),
            0xF if parameter & 15 != 0 => Fx::Speed(parameter & 15),
            0xC => {
                let volume = parameter.min(64) as i32;
                // (SoundTracker's own idea of the volume stays as it was.)
                if noise {
                    r.volume = volume;
                }
                self.channels[channel].volume = volume;
                Fx::None
            }
            _ => Fx::None,
        };
        let any = fx != Fx::None;
        self.channels[channel].fx = fx;
        if any {
            self.protracker_song_effect(song, channel);
        }
        self.startrekker_tick(song, channel);
    }

    /// What StarTrekker does for a synthetic instrument at the end of every
    /// tick.
    fn startrekker_tick(&mut self, song: &Song, channel: usize) {
        // (Which noise it is goes by the place in the song.)
        let ticks = (self.order * 64 + self.row) * self.speed as usize + self.tick as usize;
        let state = &mut self.channels[channel];
        let r = &mut state.protracker;
        let Some((sound, first)) = am_sound(song, &r.am).filter(|_| r.am.stage != 0) else { return };
        let ended = r.am.step(sound);
        state.volume = ((r.am.level as u16 >> 2) as i32 & 127).min(64);
        r.period = r.period.wrapping_add(sound.fall);
        // (The product's low word is what it goes by.)
        let sway = (sound.vibrato_depth as i32 * sine(r.am.vibrato)) as i16 >> 7;
        let period = r.period.wrapping_add(sway);
        r.am.vibrato = r.am.vibrato.wrapping_add(sound.vibrato_speed);
        if r.am.vibrato >= 360 {
            r.am.vibrato -= 360;
        }
        self.protracker_write(channel, period);
        self.channels[channel].unwritten = false;
        let voice = &mut self.voices[channel];
        if ended {
            voice.active = false;
            voice.block = None;
            return;
        }
        // New noise takes the old's place under the voice.
        let noise = Some(first + 3);
        let start = (ticks % crate::load::NOISES * crate::load::WAVE) as u32;
        if let Some(block) = voice.block.as_mut().filter(|block| block.sample == noise) {
            let into = voice.cursor.position.saturating_sub((block.start as u64) << FRAC_BITS);
            voice.cursor.position = ((start as u64) << FRAC_BITS) + into;
            block.start = start;
        }
        for next in [&mut voice.next_block, &mut self.channels[channel].protracker.looped] {
            if next.sample == noise {
                next.start = start;
            }
        }
    }

    /// Any other tick in one of the older trackers.
    fn older_tick(&mut self, song: &Song, channel: usize, older: Older) {
        let tick = self.tick;
        let r = self.registers(channel);
        let parameter = r.parameter;
        if older == Older::Noise {
            match (r.command, parameter) {
                (0, 1..) if tick % 3 != 0 => {
                    let up = if tick % 3 == 1 { parameter >> 4 } else { parameter & 15 };
                    let period = plain(find(0, r.period) + up as usize);
                    self.protracker_write(channel, period);
                }
                (1 | 2, _) => {
                    let by = if r.command == 1 { -(parameter as i16) } else { parameter as i16 };
                    r.period = if by < 0 { (r.period + by).max(113) } else { (r.period + by).min(856) };
                    self.protracker_period(channel);
                }
                (3, _) => {
                    if parameter != 0 {
                        r.glide_speed = parameter;
                    }
                    self.protracker_glide(channel);
                }
                (4, _) => {
                    // (The whole parameter is remembered, not each half.)
                    if parameter != 0 {
                        r.vibrato = parameter;
                    }
                    self.protracker_vibrato(channel);
                }
                (5, _) => self.protracker_glide(channel),
                (6, _) => self.protracker_vibrato(channel),
                _ => self.protracker_period(channel),
            }
            // StarTrekker writes the pitch with nowhere to glide to, too.
            let r = self.registers(channel);
            if matches!(r.command, 3 | 5) && r.wanted == 0 && song.module.tracker.contains("Startrekker") {
                self.protracker_period(channel);
            }
            let r = self.registers(channel);
            if matches!(r.command, 5 | 6 | 0xA) {
                r.volume_slide();
                self.protracker_volume(channel);
            }
            return;
        }
        // SoundTracker leaves alone what has no parameter: the last pitch of
        // an arpeggio stays.
        if parameter == 0 {
            return;
        }
        match r.command {
            0 => {
                let up = match tick {
                    1 | 4 => parameter >> 4,
                    2 | 5 => parameter & 15,
                    3 => 0,
                    _ => return,
                };
                let period = plain_or_name(find(0, r.period) + up as usize);
                self.protracker_write(channel, period);
            }
            1 | 2 => {
                let by = if r.command == 1 { -(parameter as i16) } else { parameter as i16 };
                r.slid = match older {
                    Older::Ultimate => r.slid.wrapping_add(by),
                    _ if by < 0 => (r.slid + by).max(113),
                    _ => (r.slid + by).min(856),
                };
                let period = r.slid;
                self.protracker_write(channel, period);
            }
            0xA => {
                r.volume_slide();
                self.protracker_volume(channel);
            }
            _ => {}
        }
    }

    fn registers(&mut self, channel: usize) -> &mut Registers {
        &mut self.channels[channel].protracker
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn protracker_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        if let Some(older) = older(&song.module, self.quirks) {
            return self.older_row(song, channel, cell, older);
        }
        let state = &mut self.channels[channel];
        state.cell = cell;
        state.fx = decode(Format::Mod, cell.effect, cell.param);
        let r = &mut state.protracker;
        if (r.note, r.command, r.parameter) == (None, 0, 0) {
            self.protracker_period(channel);
        }
        let r = self.registers(channel);
        r.note = (49..=84).contains(&cell.note).then(|| cell.note as usize - 49);
        (r.command, r.parameter) = (cell.effect & 15, cell.param);
        if let Some(index) = (cell.instrument as usize).checked_sub(1).filter(|&index| index < 31) {
            let sample = &song.module.samples[index];
            let Loop { start, end, .. } = sample.loop_;
            let looped = sample.loop_.is_active();
            r.sample = Some(index);
            r.start = 0;
            r.finetune = sample.finetune as u8 & 15;
            r.volume = sample.volume as i32;
            r.looped = if looped { Block { sample: Some(index), start, length: end - start } } else { Block::SILENCE };
            r.length = if looped && start > 0 { end } else { song.sample_frames(index) };
            r.invert_at = start;
            let state = &mut self.channels[channel];
            (state.instrument, state.sample) = (index + 1, index);
        }

        let r = self.registers(channel);
        let mut starts = None;
        match (r.note, r.command) {
            (Some(_), 0xE) if r.parameter >> 4 == 5 => {
                r.finetune = r.parameter & 15;
                starts = self.protracker_note(channel);
            }
            (Some(note), 3 | 5) => {
                let mut index = find(r.finetune, table(0, note));
                if r.finetune & 8 != 0 && index > 0 {
                    index -= 1;
                }
                r.wanted = table(r.finetune, index);
                r.upwards = r.period > r.wanted;
                if r.period == r.wanted {
                    r.wanted = 0;
                }
            }
            (Some(_), 9) => {
                self.protracker_first_effect(song, channel);
                starts = self.protracker_note(channel);
            }
            (Some(_), _) => starts = self.protracker_note(channel),
            _ => {}
        }
        self.protracker_first_effect(song, channel);
        self.protracker_volume(channel);
        if let Some((start, length)) = starts {
            self.protracker_start(song, channel, start, length);
        }
        self.protracker_loop(song, channel);
    }

    /// Any other tick of a row, or the first of one of its repeats.
    pub(super) fn protracker_tick(&mut self, song: &Song, channel: usize) {
        if let Some(older) = older(&song.module, self.quirks) {
            self.older_tick(song, channel, older);
            return self.startrekker_tick(song, channel);
        }
        self.protracker_invert(song, channel);
        let tick = self.tick;
        let r = self.registers(channel);
        match (r.command, r.parameter) {
            (0, 0) => {}
            (0, parameter) => {
                let up = match tick % 3 {
                    0 => 0,
                    1 => parameter >> 4,
                    _ => parameter & 15,
                };
                if up == 0 && tick % 3 == 0 {
                    self.protracker_period(channel);
                } else {
                    let index = find(r.finetune, r.period);
                    // (A period below them all is left as it was.)
                    if r.period >= table(r.finetune, index) {
                        let period = table(r.finetune, index + up as usize);
                        self.protracker_write(channel, period);
                    }
                }
            }
            (1, parameter) => self.protracker_slide(channel, parameter, true),
            (2, parameter) => self.protracker_slide(channel, parameter, false),
            (3, parameter) => {
                if parameter != 0 {
                    r.glide_speed = parameter;
                }
                self.protracker_glide(channel);
            }
            (4, parameter) => {
                if parameter & 15 != 0 {
                    r.vibrato = r.vibrato & 0xF0 | parameter & 15;
                }
                if parameter >> 4 != 0 {
                    r.vibrato = r.vibrato & 15 | parameter & 0xF0;
                }
                self.protracker_vibrato(channel);
            }
            (5, _) => {
                self.protracker_glide(channel);
                self.registers(channel).volume_slide();
            }
            (6, _) => {
                self.protracker_vibrato(channel);
                self.registers(channel).volume_slide();
            }
            (0xE, _) => self.protracker_extended(song, channel),
            (7, parameter) => {
                self.protracker_period(channel);
                let r = self.registers(channel);
                if parameter & 15 != 0 {
                    r.tremolo = r.tremolo & 0xF0 | parameter & 15;
                }
                if parameter >> 4 != 0 {
                    r.tremolo = r.tremolo & 15 | parameter & 0xF0;
                }
                let depth = (wave(r.tremolo_wave, r.tremolo_position, r.vibrato_position) * (r.tremolo & 15) as i32) >> 6;
                let volume = if r.tremolo_position < 128 { r.volume + depth } else { r.volume - depth };
                r.tremolo_position = r.tremolo_position.wrapping_add(r.tremolo >> 2 & 0x3C);
                // (Here the volume is not written again.)
                self.channels[channel].volume = volume.clamp(0, 64);
                return;
            }
            (command, _) => {
                self.protracker_period(channel);
                if command == 0xA {
                    self.registers(channel).volume_slide();
                }
            }
        }
        self.protracker_volume(channel);
    }

    /// The effects a row's first tick sees to.
    fn protracker_first_effect(&mut self, song: &Song, channel: usize) {
        let r = self.registers(channel);
        match r.command {
            9 => {
                if r.parameter != 0 {
                    r.offset = r.parameter;
                }
                let offset = (r.offset as u32) << 8;
                if offset < r.length {
                    r.length -= offset;
                    r.start += offset;
                } else {
                    r.length = 2;
                }
            }
            0xB | 0xD | 0xF => self.protracker_song_effect(song, channel),
            0xC => r.volume = r.parameter.min(64) as i32,
            0xE => self.protracker_extended(song, channel),
            _ => self.protracker_period(channel),
        }
    }

    /// An effect on the whole song, which leaves the channel alone.
    fn protracker_song_effect(&mut self, song: &Song, channel: usize) {
        let period = self.channels[channel].period;
        self.first_tick(song, channel);
        self.channels[channel].period = period;
    }

    fn protracker_extended(&mut self, song: &Song, channel: usize) {
        let tick = self.tick;
        let r = self.registers(channel);
        let value = r.parameter & 15;
        match r.parameter >> 4 {
            // The filter, loops and delays are the song's.
            0 | 6 | 0xE if tick == 0 => self.protracker_song_effect(song, channel),
            1 if tick == 0 => self.protracker_slide(channel, value, true),
            2 if tick == 0 => self.protracker_slide(channel, value, false),
            3 => r.glissando = value != 0,
            4 => r.vibrato_wave = value,
            5 => r.finetune = value,
            7 => r.tremolo_wave = value,
            9 if value != 0 && !(tick == 0 && r.note.is_some()) && tick.is_multiple_of(value as u32) => self.protracker_restart(song, channel),
            0xA if tick == 0 => r.volume = (r.volume + value as i32).min(64),
            0xB if tick == 0 => r.volume = (r.volume - value as i32).max(0),
            0xC if tick == value as u32 => r.volume = 0,
            0xD if tick == value as u32 && r.note.is_some() => self.protracker_restart(song, channel),
            0xF if tick == 0 => {
                r.invert_speed = value;
                self.protracker_invert(song, channel);
            }
            _ => {}
        }
    }

    /// Sets the row's note, and gives what of the sample to start on. (An
    /// offset beside it moves the start on once more after that.) A delayed
    /// note waits.
    fn protracker_note(&mut self, channel: usize) -> Option<(u32, u32)> {
        let r = self.registers(channel);
        let note = r.note?;
        r.period = table(r.finetune, note);
        if r.command == 0xE && r.parameter >> 4 == 0xD {
            return None;
        }
        let block = (r.start, r.length);
        if r.vibrato_wave & 4 == 0 {
            r.vibrato_position = 0;
        }
        if r.tremolo_wave & 4 == 0 {
            r.tremolo_position = 0;
        }
        self.protracker_period(channel);
        Some(block)
    }

    fn protracker_slide(&mut self, channel: usize, by: u8, up: bool) {
        let r = self.registers(channel);
        let by = by as i16;
        r.period = if up { r.period.wrapping_sub(by) } else { r.period.wrapping_add(by) };
        // Only the low twelve bits are looked at, so one slid below 0 comes
        // round to the far end, and is not stopped.
        let low = r.period & 0xFFF;
        if up && low < 113 {
            r.period = r.period & !0xFFF | 113;
        } else if !up && low > 856 {
            r.period = r.period & !0xFFF | 856;
        }
        let period = r.period & 0xFFF;
        self.protracker_write(channel, period);
    }

    fn protracker_glide(&mut self, channel: usize) {
        let r = self.registers(channel);
        if r.wanted <= 0 {
            return;
        }
        let speed = r.glide_speed as i16;
        r.period = if r.upwards { r.period - speed } else { r.period + speed };
        if if r.upwards { r.period <= r.wanted } else { r.period >= r.wanted } {
            r.period = std::mem::take(&mut r.wanted);
        }
        let mut period = r.period;
        if r.glissando {
            let index = find(r.finetune, period);
            period = table(r.finetune, if period >= table(r.finetune, index) { index } else { 35 });
        }
        self.protracker_write(channel, period);
    }

    fn protracker_vibrato(&mut self, channel: usize) {
        let r = self.registers(channel);
        let depth = ((wave(r.vibrato_wave, r.vibrato_position, r.vibrato_position) * (r.vibrato & 15) as i32) >> 7) as i16;
        let period = if r.vibrato_position < 128 { r.period + depth } else { r.period - depth };
        r.vibrato_position = r.vibrato_position.wrapping_add(r.vibrato >> 2 & 0x3C);
        self.protracker_write(channel, period);
    }

    /// `EFx`: turns the loop's bytes over one at a time, in the sample
    /// itself.
    fn protracker_invert(&mut self, song: &Song, channel: usize) {
        let r = self.registers(channel);
        if r.invert_speed == 0 {
            return;
        }
        r.invert_count += INVERT[r.invert_speed as usize];
        if r.invert_count < 128 {
            return;
        }
        r.invert_count = 0;
        let Block { sample: Some(sample), start, length } = r.looped else { return };
        r.invert_at += 1;
        if r.invert_at >= start + length {
            r.invert_at = start;
        }
        let at = r.invert_at as usize + crate::wave::GUARD_BEFORE;
        let Some(wave) = song.waves.get(sample) else { return };
        let data = match self.inverted.iter_mut().position(|(index, _)| *index == sample) {
            Some(which) => &mut self.inverted[which].1,
            None => {
                self.inverted.push((sample, wave.main.data.clone()));
                &mut self.inverted.last_mut().expect("just pushed").1
            }
        };
        if let Some(value) = data.get_mut(at) {
            *value = (-1 - (*value >> 8)) << 8;
        }
    }

    /// Writes the channel's own period to the chip.
    fn protracker_period(&mut self, channel: usize) {
        let period = self.registers(channel).period;
        self.protracker_write(channel, period);
    }

    /// Writes a period to the chip, to which 0 is the longest, and which
    /// cannot keep up with one much below 113 (as its emulation finds out
    /// for itself).
    fn protracker_write(&mut self, channel: usize, period: i16) {
        let shortest = if self.asks_for_words(&self.song.module) { 1 } else { 113 };
        self.channels[channel].period = match period as u16 as i32 {
            0 => 65536,
            period => period.max(shortest),
        } * 4;
    }

    fn protracker_volume(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        state.volume = state.protracker.volume;
    }

    /// `E9x` and `EDx`: the sample again from its start.
    fn protracker_restart(&mut self, song: &Song, channel: usize) {
        self.protracker_period(channel);
        let r = self.registers(channel);
        let (start, length) = (r.start, r.length);
        self.protracker_start(song, channel, start, length);
        self.protracker_loop(song, channel);
    }

    /// Has the chip start on the channel's sample.
    fn protracker_start(&mut self, song: &Song, channel: usize, start: u32, length: u32) {
        let state = &mut self.channels[channel];
        if state.cell.note != 0 {
            (state.note, state.pattern_note) = (state.cell.note, state.cell.note);
        }
        let r = &state.protracker;
        let playable = r.sample.filter(|&index| length > 0 && song.waves.get(index).is_some());
        // To the chip a length of nothing is its longest, 65536 words, and an
        // empty sample's silence has to be waited out.
        let block = Block { sample: playable, start, length: if length == 0 { 65536 * 2 } else { length } };
        let note = state.pattern_note;
        let chip = self.amiga != Amiga::Off;
        if !chip {
            self.displace(&song.module, channel);
        }
        let last = std::mem::take(&mut self.voices[channel]);
        let mut voice = Voice {
            active: chip || playable.is_some(),
            foreground: true,
            channel,
            sample: playable.unwrap_or(0),
            pattern_note: note,
            fade: 65536,
            fresh: true,
            paula: last.paula,
            paula_pan: last.paula_pan,
            block: (chip || playable.is_some()).then_some(block),
            next_block: Block::SILENCE,
            ..Voice::default()
        };
        voice.paula.restart();
        voice.cursor.position = (block.start as u64) << FRAC_BITS;
        self.voices[channel] = voice;
    }

    /// Tells the chip what to play when it gets to the end of what it is on:
    /// the loop of the channel's sample.
    fn protracker_loop(&mut self, song: &Song, channel: usize) {
        let chip = self.amiga != Amiga::Off;
        let r = self.registers(channel);
        let (looped, named) = (r.looped, r.sample);
        let voice = &mut self.voices[channel];
        if voice.block.is_none() {
            return;
        }
        voice.next_block = looped;
        // Without the chip the ordinary mixer does the same as near as it
        // can, a sample at a time.
        if chip {
            return;
        }
        let Some(sample) = named.filter(|&index| song.waves.get(index).is_some()) else { return };
        if voice.active {
            // (One without a loop ends the sound there.)
            voice.swap = (voice.sample != sample).then_some(sample);
        } else if looped.sample.is_some() {
            voice.active = true;
            voice.sample = sample;
            voice.cursor.position = (looped.start as u64) << FRAC_BITS;
        }
    }
}

impl Registers {
    fn volume_slide(&mut self) {
        self.volume = match self.parameter >> 4 {
            0 => (self.volume - (self.parameter & 15) as i32).max(0),
            up => (self.volume + up as i32).min(64),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{LoopKind, Pattern, Sample};

    /// A player on ProTracker's own four-channel song of one pattern, whose
    /// first channel is `cells`; sample 1 is looped, sample 2 is not.
    fn player(cells: &[Cell]) -> Player {
        let player = Player::new(Song::new(song_of(cells)), 48_000);
        assert!(exactly(&player.song.module, player.quirks));
        player
    }

    fn song_of(cells: &[Cell]) -> Module {
        let mut module = Module::new(Format::Mod);
        module.type_name = "mod".into();
        module.tracker = "ProTracker".into();
        module.channels = 4;
        module.channel_settings = vec![Default::default(); 4];
        module.amiga = true;
        module.amiga_limits = true;
        module.quirks = Quirks::of(Format::Mod);
        let sample = |loop_| Sample { data: vec![8000; 2048], loop_, volume: 64, global_volume: 64, c5_speed: 8363, ..Sample::default() };
        module.samples = vec![sample(Loop::default()); 31];
        module.samples[2] = Sample::default();
        module.samples[0] = sample(Loop { kind: LoopKind::Forward, start: 1024, end: 2048 });
        let mut rows = vec![Cell::default(); 64 * 4];
        for (row, cell) in cells.iter().enumerate() {
            rows[row * 4] = *cell;
        }
        module.patterns = vec![Pattern { rows: 64, cells: rows, ..Pattern::default() }];
        module.orders = vec![0];
        module
    }

    fn cell(note: u8, instrument: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument, effect, param, ..Cell::default() }
    }

    /// The period the chip has on each tick.
    fn periods(cells: &[Cell], ticks: usize) -> Vec<i32> {
        let mut player = player(cells);
        (0..ticks)
            .map(|_| {
                player.skip_tick();
                player.channels[0].period / 4
            })
            .collect()
    }

    #[test]
    fn a_bent_period_stands_until_it_is_written_again() {
        // A volume beside nothing on the next row's first tick leaves the
        // vibrato's last pitch; no effect at all puts it back.
        let start = [cell(61, 1, 4, 0x4F)];
        let held = periods(&[start[0], cell(0, 0, 0xC, 32)], 8);
        assert_ne!(held[5], 428);
        assert_eq!((held[6], held[7]), (held[5], 428));
        assert_eq!(periods(&[start[0], cell(0, 0, 0, 0)], 7)[6], 428);
    }

    #[test]
    fn only_slides_keep_to_the_amiga_s_range() {
        // The lowest note at finetune -8 is at 907, which a slide down cuts
        // to 856.
        let low = [cell(49, 0, 0xE, 0x58), cell(0, 0, 2, 1)];
        let mut first = low[0];
        first.instrument = 1;
        assert_eq!(periods(&[first, low[1]], 8)[5..], [907, 907, 856]);
    }

    #[test]
    fn a_high_arpeggio_on_the_last_finetune_reads_past_the_table() {
        assert_eq!(table(15, 35), 114);
        assert_eq!((table(15, 36), table(15, 37), table(15, 38)), (0, 774, 1800));
        assert_eq!(table(0, 37), 850);
        assert_eq!(table(15, 60), 0);
    }

    #[test]
    fn an_offset_beside_a_note_counts_again_after_it() {
        let mut player = player(&[cell(61, 1, 9, 2), cell(61, 0, 0, 0)]);
        player.skip_tick();
        assert_eq!(player.voices[0].block, Some(Block { sample: Some(0), start: 512, length: 1536 }));
        for _ in 0..6 {
            player.skip_tick();
        }
        assert_eq!(player.voices[0].block.map(|block| block.start), Some(1024));
        assert_eq!(player.voices[0].next_block, Block { sample: Some(0), start: 1024, length: 1024 });
    }

    #[test]
    fn a_finished_sample_rests_until_a_looped_one_is_named() {
        // Sample 2 runs out within the row; naming sample 1 with no note
        // has its loop taken up.
        let mut player = player(&[cell(61, 2, 0, 0), cell(0, 0, 0, 0), cell(0, 0, 0, 0), cell(0, 1, 0, 0)]);
        let mut out = [vec![0.0; 960], vec![0.0; 960]];
        let mut play = |player: &mut Player, ticks: usize| {
            for _ in 0..ticks {
                let [left, right] = &mut out;
                player.render(left, right, None);
            }
        };
        play(&mut player, 17);
        assert!(player.voices[0].resting());
        assert_eq!(player.active_voices(), 0);
        play(&mut player, 3);
        assert_eq!(player.voices[0].block, Some(player.voices[0].next_block));
        assert_eq!(player.active_voices(), 1);
    }

    #[test]
    fn an_empty_sample_is_a_long_silence() {
        // Naming a looped sample does not bring the channel back.
        let mut player = player(&[cell(61, 3, 0, 0), cell(0, 1, 0, 0)]);
        for _ in 0..20 {
            player.skip_tick();
        }
        assert!(player.voices[0].resting());
    }

    #[test]
    fn invert_loop_turns_the_loop_over_in_the_sample() {
        let mut player = player(&[cell(61, 1, 0xE, 0xFF)]);
        player.skip_tick();
        // (One byte a tick at the fastest, the loop's second first.)
        let (sample, data) = &player.inverted[0];
        let at = 1025 + crate::wave::GUARD_BEFORE;
        assert_eq!((*sample, data[at], data[at + 1]), (0, (-1 - (8000 >> 8)) << 8, 8000));
        player.seek(0, 0);
        assert!(player.inverted.is_empty());
    }

    /// The same song from an older tracker, with that many samples.
    fn older_player(tracker: &str, samples: usize, cells: &[Cell]) -> Player {
        let mut module = song_of(cells);
        module.tracker = tracker.into();
        module.samples.truncate(samples);
        let player = Player::new(Song::new(module), 48_000);
        assert!(older(&player.song.module, player.quirks).is_some());
        player
    }

    fn older_ticks(tracker: &str, samples: usize, cells: &[Cell], ticks: usize) -> Vec<(i32, i32)> {
        let mut player = older_player(tracker, samples, cells);
        (0..ticks)
            .map(|_| {
                player.skip_tick();
                (player.channels[0].period / 4, player.channels[0].volume)
            })
            .collect()
    }

    #[test]
    fn noisetracker_writes_no_period_on_a_row_s_first_tick() {
        // ProTracker puts the pitch back at once on a row with no effect.
        let ticks = older_ticks("NoiseTracker", 31, &[cell(61, 1, 4, 0x4F), cell(0, 0, 0, 0)], 8);
        assert_ne!(ticks[5].0, 428);
        assert_eq!((ticks[6].0, ticks[7].0), (ticks[5].0, 428));
    }

    #[test]
    fn noisetracker_remembers_a_vibrato_whole() {
        // A depth alone stops it turning, where ProTracker keeps the speed.
        let ticks = older_ticks("Startrekker", 31, &[cell(61, 1, 4, 0x44), cell(0, 0, 4, 0x04)], 12);
        assert!(ticks[7..].iter().all(|tick| tick.0 == ticks[7].0));
    }

    #[test]
    fn startrekker_writes_the_pitch_with_nowhere_to_glide_to() {
        let cells = [cell(61, 1, 4, 0x4F), cell(0, 0, 3, 1)];
        let (noise, star) = (older_ticks("NoiseTracker", 31, &cells, 8), older_ticks("Startrekker", 31, &cells, 8));
        assert_ne!(noise[7].0, 428);
        assert_eq!((star[6].0, star[7].0), (star[5].0, 428));
    }

    /// A StarTrekker song whose instrument 3 is synthetic, and its cells.
    fn synth_player(sound: &[(usize, i16)], cells: &[Cell]) -> Player {
        let mut module = song_of(cells);
        module.tracker = "Startrekker".into();
        let mut more = vec![0; 24 + 120 * 32];
        more[..16].copy_from_slice(b"ST1.3 ModuleINFO");
        more[24 + 360..][..2].copy_from_slice(b"AM");
        for &(at, value) in sound {
            more[24 + 360 + at..][..2].copy_from_slice(&value.to_be_bytes());
        }
        assert!(!module.add_companion(b"something else"));
        assert!(module.wants_companion() && module.add_companion(&more) && !module.wants_companion());
        Player::new(Song::new(module), 48_000)
    }

    #[test]
    fn startrekker_s_synth_follows_its_envelope() {
        // Up from 64 to 128 by 32, down to 100 by 100, two more ticks there,
        // then away by 60; an octave down, and falling.
        let sound =
            [(6, 64), (8, 128), (10, 32), (12, 128), (14, 1), (16, 100), (18, 100), (20, 0), (24, 60), (26, 1), (28, 3), (34, 1)];
        let mut player = synth_player(&sound, &[cell(61, 3, 0, 0), Cell::default()]);
        let ticks: Vec<(i32, i32, bool)> = (0..9)
            .map(|_| {
                player.skip_tick();
                (player.channels[0].period / 4, player.channels[0].volume, player.voices[0].active)
            })
            .collect();
        let expected = [24, 32, 32, 25, 25, 10, 0, 0, 0];
        assert_eq!(ticks.iter().map(|tick| tick.1).collect::<Vec<_>>(), expected);
        assert_eq!(ticks.iter().map(|tick| tick.0).take(3).collect::<Vec<_>>(), [859, 862, 865]);
        assert_eq!(ticks.iter().filter(|tick| tick.2).count(), 6);
    }

    #[test]
    fn startrekker_s_synth_glides_to_the_note_as_written() {
        let sound = [(6, 255), (8, 255), (10, 1), (12, 255), (14, 1), (16, 255), (18, 1), (20, 99), (34, 1)];
        let mut player = synth_player(&sound, &[cell(61, 3, 0, 0), cell(61, 0, 3, 0x40)]);
        for _ in 0..12 {
            player.skip_tick();
        }
        // From 856 towards 428, not towards the 856 it plays at.
        assert_eq!(player.channels[0].period / 4, 856 - 5 * 0x40);
    }

    #[test]
    fn noisetracker_turns_the_channel_off_for_an_empty_sample() {
        let mut player = older_player("NoiseTracker", 31, &[cell(61, 1, 0, 0), cell(61, 3, 0, 0)]);
        for _ in 0..7 {
            player.skip_tick();
        }
        assert!(!player.voices[0].active);
    }

    #[test]
    fn soundtracker_s_arpeggio_stops_where_it_is() {
        let periods: Vec<i32> =
            older_ticks("SoundTracker 2.0 / 2.1 / 2.2", 15, &[cell(61, 1, 0, 0x47), cell(0, 0, 0, 0)], 9).iter().map(|tick| tick.0).collect();
        assert_eq!(periods, [428, 339, 285, 428, 339, 285, 285, 285, 285]);
    }

    #[test]
    fn soundtracker_s_arpeggio_past_the_last_note_reads_the_notes_names() {
        assert_eq!((plain_or_name(35), plain_or_name(36)), (113, 0));
        assert_eq!((plain_or_name(37), plain_or_name(38)), (0x632D, 0x3120));
        // The furthest there is: fifteen above the last note.
        assert_eq!((plain_or_name(49), plain_or_name(50)), (0x6623, 0x3120));
        let ticks = older_ticks("Master Soundtracker 1.0", 15, &[cell(84, 1, 0, 0x2F)], 3);
        assert_eq!((ticks[1].0, ticks[2].0), (0x632D, 0x3120));
    }

    #[test]
    fn soundtracker_slides_from_the_sample_s_volume() {
        // Past a volume command, which only the chip hears of.
        let ticks = older_ticks("Master Soundtracker 1.0", 15, &[cell(61, 1, 0xC, 10), cell(0, 0, 0xA, 1)], 8);
        assert_eq!((ticks[5].1, ticks[6].1, ticks[7].1), (10, 10, 63));
    }

    #[test]
    fn ultimate_soundtracker_bends_from_the_row_s_own_note() {
        let ticks = older_ticks("Ultimate Soundtracker 1.0-1.21", 15, &[cell(61, 1, 2, 2), cell(0, 0, 2, 2)], 8);
        // With no note there it counts from nothing.
        assert_eq!((ticks[5].0, ticks[7].0), (438, 2));
    }
}
