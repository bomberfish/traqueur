//! A channel as Scream Tracker 3 itself runs one, for the songs it saved.
//!
//! What a channel does follows from a few numbers kept from tick to tick:
//! its volume and pitch as they are heard, and as the last note or volume
//! left them. Effects change one or the other, nothing is put back at the
//! end of a row, and the sample's place, end and speed are each set on
//! their own. Much that sounds peculiar to Scream Tracker comes from that.
//! AdLib channels take notes in a way of their own and share the effects.

use super::effects::decode;
use super::voice::Voice;
use super::Player;
use crate::mixer::FRAC_BITS;
use crate::module::{ORDER_END, ORDER_SKIP, Cell, Format, Module, NOTE_CUT, NOTE_OFF, VolCmd};
use crate::quirks::Quirk;
use crate::song::Song;

/// The parameter an effect letter goes by in a cell.
pub(super) const fn letter(name: u8) -> u8 {
    name - b'A' + 1
}

const D: u8 = letter(b'D');
const G: u8 = letter(b'G');
const H: u8 = letter(b'H');
const I: u8 = letter(b'I');
const K: u8 = letter(b'K');
const L: u8 = letter(b'L');
const O: u8 = letter(b'O');
const R: u8 = letter(b'R');
const S: u8 = letter(b'S');
const U: u8 = letter(b'U');

/// `S2x` leaves the sample's speed at one of these, for what is worked out
/// from it afterwards.
const FINETUNES: [u32; 16] =
    [8363, 8413, 8463, 8529, 8581, 8651, 8723, 8757, 7895, 7941, 7985, 8046, 8107, 8169, 8232, 8280];

/// The highest volume there is; 64 is taken for it.
const LOUDEST: i32 = 63;

/// A channel's memory.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The oscillator that vibrato and tremolo share: 0..=126 in twos; with
    /// `RESTART`, a wave that starts over with its note does so.
    wave: u8,
    /// The last instrument number was a sample's.
    has_sample: bool,
    /// The sample has an end to play to. A note-off takes it away, and only
    /// an instrument number brings it back.
    open: bool,
    /// It moves: a pitch was set since it was stopped.
    running: bool,
    /// A voice is sounding it...
    playing: bool,
    /// ...or if none is, where it stands, in whole samples.
    position: u32,
    /// Where notes start, and what `O00` makes that again.
    offset: u32,
    offset_memory: u32,

    /// The volume as it stands, and as a note or volume last set it.
    volume: i32,
    own_volume: i32,
    /// What the mixer plays: the volume when it was last set, by the global
    /// volume of that moment.
    pub heard: u8,
    /// The pitch as it stands, as a note or slide last set it, and the one a
    /// glide makes for. All are sixteen bits wide.
    pitch: i16,
    own_pitch: i16,
    target: i16,

    /// The note arpeggios are above.
    arpeggio_key: Option<i32>,
    /// The row's parameter, once a memory has filled it in.
    parameter: u8,
    last_parameter: u8,
    vibrato: u8,
    glide: u8,
    glissando: bool,
    retrigger: u8,
    tremor: u8,
    tremor_on: bool,
    cut: u8,
    delay: u8,
}

const RESTART: u8 = 128;

/// Half a turn of the sine, which goes on in the negative.
const SINE: [i32; 32] = [
    0x00, 0x18, 0x31, 0x4A, 0x61, 0x78, 0x8D, 0xA1, 0xB4, 0xC5, 0xD4, 0xE0, 0xEB, 0xF4, 0xFA, 0xFD, 0xFF, 0xFD, 0xFA,
    0xF4, 0xEB, 0xE0, 0xD4, 0xC5, 0xB4, 0xA1, 0x8D, 0x78, 0x61, 0x4A, 0x31, 0x18,
];

/// Where the song goes next, as Scream Tracker keeps it: one loop for all
/// the channels, and a jump or break that waits until no loop is counting.
/// A row delay goes through the end of the row once for each repeat, from
/// the row it had already gone on to, so what the row asks for is done
/// again from there.
#[derive(Clone, Debug)]
pub(super) struct Flow {
    order: usize,
    row: i32,
    /// The loop's first row, -1 where none has been given.
    loop_start: i32,
    loop_count: u8,
    loop_jump: Option<i32>,
    leaving: Leaving,
    to_order: Option<usize>,
    to_row: i32,
    /// How far the count of rows is ahead of the row being read, which
    /// lasts until the pattern is looked up anew.
    ahead: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Leaving {
    No,
    Pattern,
    /// `BFF`, which was meant to end the song.
    Song,
}

impl Default for Flow {
    fn default() -> Flow {
        Flow {
            order: 0,
            row: 0,
            loop_start: -1,
            loop_count: 0,
            loop_jump: None,
            leaving: Leaving::No,
            to_order: None,
            to_row: 0,
            ahead: 0,
        }
    }
}

impl Flow {
    pub fn enter(&mut self, order: usize, row: usize) {
        (self.order, self.row) = (order, row as i32 + self.ahead);
    }

    pub fn repeat(&mut self) {
        self.row -= 1;
    }

    /// What tells one passing over a row from another, if anything does.
    pub fn state(&self) -> Option<u64> {
        (self.loop_count != 0 || self.leaving != Leaving::No)
            .then(|| self.loop_count as u64 | (self.leaving as u64) << 8 | (self.to_row as u64) << 16)
    }

    fn jump(&mut self, order: u8) {
        if order == 0xFF {
            self.leaving = Leaving::Song;
        } else {
            (self.leaving, self.to_order) = (Leaving::Pattern, Some(order as usize));
        }
    }

    fn row_break(&mut self, row: u8, any_digits: bool) {
        // The row is in decimal, and can be past the pattern's end: one
        // empty row is played there.
        let (tens, units) = (row >> 4, row & 15);
        if any_digits || (tens <= 9 && units <= 9) {
            (self.leaving, self.to_row) = (Leaving::Pattern, (tens * 10 + units) as i32);
        }
    }

    fn pattern_loop(&mut self, count: u8, before_3_03: bool) {
        if count == 0 {
            self.loop_start = self.row;
            return;
        }
        if self.loop_count == 0 {
            self.loop_count = count + 1;
            if self.loop_start < 0 {
                self.loop_start = if before_3_03 { self.row } else { 0 };
            }
        }
        self.loop_count -= 1;
        if self.loop_count > 0 {
            self.loop_jump = (self.loop_start >= 0).then_some(self.loop_start);
        } else if !before_3_03 {
            self.loop_start = self.row + 1;
        }
    }

    fn next_pattern(&mut self, orders: &[u16]) {
        let at = |order: usize| orders.get(order).copied().unwrap_or(ORDER_END);
        while at(self.order) == ORDER_SKIP {
            self.order += 1;
        }
        // (Only a repeated row gets past the end of the list this way.)
        self.order = self.to_order.take().unwrap_or(if at(self.order) == ORDER_END { 1 } else { self.order + 1 });
        self.row = std::mem::take(&mut self.to_row);
        self.loop_start = -1;
        self.loop_jump = None;
        self.ahead = 0;
    }
}

/// Whether Scream Tracker 3 itself saved the song. (Scream Tracker 2's songs
/// borrow the S3M rules but had another player.)
pub(super) fn made(module: &Module) -> bool {
    module.format == Format::S3m && matches!(module.type_name.as_str(), "s3m" | "mo3") && module.tracker.starts_with("Scream Tracker")
}

/// A note's period at a sample's speed, in whole numbers. Scream Tracker
/// halves its table for each octave, dropping what is left over, and only
/// then fits it to the sample; others who write S3M round once.
pub(super) fn period(module: &Module, key: i32, c5_speed: u32) -> i32 {
    let base = (crate::tables::OCTAVE_PERIODS[(key % 12) as usize] as u64) << 5;
    let (octave, speed) = (key / 12, c5_speed.max(1) as u64);
    let period = if made(module) { 8363 * (base >> octave) / speed } else { 8363 * base / (speed << octave) };
    period.clamp(1, 1 << 30) as i32
}

/// The pitch of the note nearest `pitch`, for glides in semitones. Scream
/// Tracker looks through eleven notes of the octave and so never finds a B:
/// those become the A sharp below or the C above.
fn whole_note(pitch: u16, c5_speed: u32, below: bool) -> u16 {
    const MIDDLE: u32 = 8363;
    const OCTAVE: [u16; 11] = [27392, 25856, 24384, 23040, 21696, 20480, 19328, 18240, 17216, 16256, 15360];
    // (Halfway from the B to the C above.)
    const END: u32 = (14512 + 13696) / 2;
    const B: u16 = 14512;
    let speed = c5_speed.clamp(1, 65535);
    let plain = pitch as u32 * speed;
    if plain >> 16 >= MIDDLE {
        return pitch;
    }
    let plain = plain / MIDDLE;
    let end = if below { B as u32 } else { END };
    let octave = (0..8).find(|octave| end >> octave < plain).unwrap_or(7);
    let nearest = if below {
        // (Before 3.20 it took the note before the first it had come up to,
        // which for a C is the B under it, and a B where there was none.)
        match OCTAVE.iter().position(|note| (note >> octave) as u32 <= plain) {
            Some(0) => Some((B as u32 * 2) >> octave),
            Some(place) => Some((OCTAVE[place - 1] >> octave) as u32),
            None => Some((B >> octave) as u32),
        }
    } else {
        OCTAVE.iter().map(|note| (note >> octave) as u32).min_by_key(|note| note.abs_diff(plain))
    };
    let tuned = nearest.unwrap_or(plain) * MIDDLE;
    if tuned >> 16 >= speed { pitch } else { (tuned / speed) as u16 }
}

impl State {
    /// The wave where it stands, 255 at its fullest, then moved on.
    fn swing(&mut self, wave: u8, speed: u8, random: u16) -> i32 {
        if self.wave & RESTART != 0 {
            self.wave = if wave & 4 != 0 { self.wave & 127 } else { 0 };
        }
        let step = (self.wave >> 1) as usize;
        let value = match wave & 3 {
            1 if step == 0 => 0,
            1 => step as i32 * 8 - 256,
            2 => if step < 32 { 255 } else { 0 },
            _ => if step < 32 { SINE[step] } else { -SINE[step - 32] },
        };
        let mut next = self.wave;
        if wave & 3 == 3 {
            next = next.wrapping_add(random as u8 & 0x1E);
        }
        self.wave = next.wrapping_add(speed << 1) & 126;
        value
    }
}

/// The AdLib chip's channel that a pattern channel plays on, if one.
fn adlib_channel(module: &Module, channel: usize) -> Option<usize> {
    module.channel_settings.get(channel)?.adlib.map(usize::from)
}

/// `Qxy`'s change of volume.
fn retriggered(volume: i32, how: u8) -> i32 {
    let changed = match how {
        1..=5 => volume - (1 << (how - 1)),
        9..=13 => volume + (1 << (how - 9)),
        6 => volume * 10 >> 4,
        7 => volume * 8 >> 4,
        14 => volume * 24 >> 4,
        15 => volume * 32 >> 4,
        _ => volume,
    };
    changed.clamp(0, LOUDEST)
}

impl Player {
    /// The end of the row, or of one of its repeats: settles what follows.
    pub(super) fn scream_next(&mut self, module: &Module) {
        let waits = !self.quirks.has(Quirk::ScreamTracker301);
        let flow = &mut self.scream_flow;
        flow.row += 1;
        if let Some(row) = flow.loop_jump.take() {
            flow.row = row;
            flow.ahead = 0;
        }
        self.fine_delay = 0;
        let leaves = |flow: &Flow| flow.row >= 64 || ((flow.loop_count == 0 || !waits) && flow.leaving != Leaving::No);
        if leaves(flow) && flow.leaving == Leaving::Song {
            // The song goes on: the row lasts a tick longer and is counted
            // twice.
            flow.leaving = Leaving::No;
            flow.row += 1;
            flow.ahead += 1;
            self.fine_delay = 1;
        }
        if leaves(flow) {
            flow.leaving = Leaving::No;
            flow.next_pattern(&module.orders);
            self.broke = true;
        }
        (self.next_order, self.next_row) = (flow.order, (flow.row - flow.ahead).max(0) as usize);
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn scream_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        self.scream_catch_up(channel);
        let state = &mut self.channels[channel];
        state.cell = cell;
        state.st3.parameter = cell.param;
        match cell.note {
            1..=120 => {
                state.pattern_note = cell.note;
                state.st3.arpeggio_key = Some(cell.note as i32 - 1);
            }
            // (254 to Scream Tracker, whose arpeggio reads it as a note: past
            // the last octave and round to the first.)
            NOTE_OFF | NOTE_CUT => state.st3.arpeggio_key = Some(14),
            _ => {}
        }
        let delayed = cell.effect == S && cell.param >> 4 == 0xD;
        if !delayed {
            self.scream_note(song, channel);
        }
        self.scream_first_tick(song, channel);
    }

    /// The row's effect on its first tick, or on the first of each of its
    /// repeats.
    pub(super) fn scream_first_tick(&mut self, song: &Song, channel: usize) {
        self.scream_catch_up(channel);
        let before_3_03 = self.quirks.has(Quirk::ScreamTracker301);
        let before_3_20 = self.quirks.has(Quirk::ScreamTracker303);
        let state = &mut self.channels[channel];
        let (effect, st3) = (state.cell.effect, &mut state.st3);
        if st3.parameter != 0 {
            st3.last_parameter = st3.parameter;
        }
        match effect {
            0 | D => {
                st3.retrigger = 0;
                if st3.pitch != st3.own_pitch {
                    st3.pitch = st3.own_pitch;
                    self.scream_pitch(song, channel);
                }
            }
            _ => {
                if effect != I {
                    st3.tremor = 0;
                    st3.tremor_on = true;
                }
                // (All but these have the next wave start over.)
                if !matches!(effect, H | K | R | U) || (effect == U && before_3_03) {
                    st3.wave |= RESTART;
                }
            }
        }
        // (`G`, `H`, `K`, `L`, `R`, `U` and `V` wait for the next tick.)
        let state = &mut self.channels[channel];
        if effect == S && state.st3.parameter == 0 {
            state.st3.parameter = state.st3.last_parameter;
        }
        let parameter = state.st3.parameter;
        state.fx = decode(Format::S3m, effect, parameter);
        match effect {
            D => self.scream_volume_slide(song, channel, true),
            5 | 6 => self.scream_portamento(song, channel, true),
            I => self.scream_tremor(channel),
            10 => self.scream_arpeggio(song, channel, 0),
            17 => self.scream_retrigger(song, channel),
            S => {
                let value = parameter & 15;
                match parameter >> 4 {
                    1 | 8 if before_3_03 => {}
                    1 if before_3_20 => self.channels.iter_mut().for_each(|state| state.st3.glissando = value != 0),
                    1 => state.st3.glissando = value != 0,
                    2 => state.c5_speed = FINETUNES[value as usize],
                    3 => state.vibrato_wave = value & 7,
                    4 => state.tremolo_wave = value & 7,
                    0xC => state.st3.cut = value,
                    0xD => state.st3.delay = value,
                    0xB => self.scream_flow.pattern_loop(value, before_3_03),
                    8 | 0xA | 0xE => self.first_tick(song, channel),
                    _ => {}
                }
            }
            2 => self.scream_flow.jump(parameter),
            3 => self.scream_flow.row_break(parameter, before_3_20),
            // Speed and tempo are the song's.
            1 | 20 => self.first_tick(song, channel),
            _ => {}
        }
        self.scream_settle(song, channel);
    }

    /// The row's effect on any other tick.
    pub(super) fn scream_tick(&mut self, song: &Song, channel: usize) {
        self.scream_catch_up(channel);
        let tick = self.tick;
        let state = &mut self.channels[channel];
        match state.cell.effect {
            D => self.scream_volume_slide(song, channel, false),
            5 | 6 => self.scream_portamento(song, channel, false),
            G => self.scream_glide(song, channel, false),
            H => self.scream_vibrato(song, channel, false, false),
            I => self.scream_tremor(channel),
            10 => self.scream_arpeggio(song, channel, tick % 3),
            K => {
                self.scream_volume_slide(song, channel, false);
                self.scream_vibrato(song, channel, false, true);
            }
            L => {
                self.scream_volume_slide(song, channel, false);
                self.scream_glide(song, channel, true);
            }
            17 => self.scream_retrigger(song, channel),
            R => self.scream_tremolo(channel),
            S if state.st3.parameter >> 4 == 0xC && state.st3.cut > 0 => {
                // A cut takes the speed away, not the volume: an effect that
                // sets the pitch brings the sound back.
                state.st3.cut -= 1;
                if state.st3.cut == 0 {
                    state.st3.running = false;
                }
            }
            S if state.st3.parameter >> 4 == 0xD && state.st3.delay > 0 => {
                state.st3.delay -= 1;
                if state.st3.delay == 0 {
                    self.scream_note(song, channel);
                }
            }
            U if !self.quirks.has(Quirk::ScreamTracker301) => self.scream_vibrato(song, channel, true, false),
            // (Heard on each channel only as its own volume is next set.)
            22 if state.st3.parameter <= 64 => self.global_volume = state.st3.parameter as i32 * 2,
            _ => {}
        }
        self.scream_settle(song, channel);
    }

    /// The row's instrument, note and volume.
    fn scream_note(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        if let Some(chip) = adlib_channel(module, channel) {
            return self.scream_adlib_note(song, channel, chip);
        }
        let cell = self.channels[channel].cell;
        if cell.instrument != 0 {
            self.scream_instrument(song, channel, cell.instrument as usize);
        }
        let state = &mut self.channels[channel];
        let st3 = &mut state.st3;
        if !st3.has_sample {
            return;
        }
        if cell.effect == O {
            if cell.param != 0 || self.quirks.has(Quirk::ScreamTracker301) {
                st3.offset_memory = (cell.param as u32) << 8;
            }
            st3.offset = st3.offset_memory;
        }
        if matches!(cell.note, NOTE_OFF | NOTE_CUT) {
            (st3.open, st3.running) = (false, false);
            (st3.pitch, st3.target) = (0, -1);
            st3.volume = 0;
            self.scream_volume(channel);
            self.scream_place(song, channel, 1);
        } else if (1..=120).contains(&cell.note) {
            let glides = matches!(cell.effect, G | L);
            let start = st3.offset;
            let new = period(module, cell.note as i32 - 1, state.c5_speed).min(32767) as i16;
            state.note = cell.note;
            st3.target = new;
            if !glides || st3.own_pitch == 0 {
                st3.pitch = new;
                state.st3.wave = 0;
                self.scream_pitch(song, channel);
                // (Amiga limits have by now held the pitch, but not this.)
                self.channels[channel].st3.own_pitch = new;
            }
            if !glides {
                self.scream_place(song, channel, start);
            }
        }
        if cell.vol_cmd == VolCmd::Volume {
            let st3 = &mut self.channels[channel].st3;
            st3.volume = (cell.vol as i32).min(LOUDEST);
            st3.own_volume = st3.volume;
            self.scream_volume(channel);
        }
    }

    /// The same for an AdLib channel. A glide's note leaves the pitch be, but
    /// since version 3.01 Scream Tracker counts it as the channel's own at
    /// once, so that there is nothing left to glide.
    fn scream_adlib_note(&mut self, song: &Song, channel: usize, chip: usize) {
        let module = &song.module;
        let Some(adlib) = self.adlib.as_deref_mut() else { return };
        let state = &mut self.channels[channel];
        let cell = state.cell;
        if cell != Cell::default() {
            adlib.touch();
        }
        if cell.instrument != 0 {
            let index = cell.instrument as usize - 1;
            state.instrument = index + 1;
            let settings = module.samples.get(index).and_then(|sample| sample.adlib.as_ref());
            if !adlib.instrument(chip, index, settings) {
                return;
            }
            state.sample = index;
            state.c5_speed = module.samples[index].c5_speed & 0xFFFF;
            state.st3.volume = (module.samples[index].volume as i32).min(LOUDEST);
        }
        let off = matches!(cell.note, NOTE_OFF | NOTE_CUT);
        if off || (1..=120).contains(&cell.note) {
            let glides = cell.effect == G;
            if !glides && !off {
                adlib.note(chip);
            }
            let new = if off { 0 } else { period(module, cell.note as i32 - 1, state.c5_speed).min(32767) as i16 };
            let glides_work = ["Scream Tracker 3.00", "Scream Tracker 3.01"].iter().any(|early| module.tracker.starts_with(early));
            if !glides {
                state.st3.pitch = new;
                self.scream_pitch(song, channel);
            }
            let st3 = &mut self.channels[channel].st3;
            if !glides || !glides_work {
                st3.own_pitch = new;
            }
            st3.target = new;
        }
        if cell.vol_cmd == VolCmd::Volume {
            let st3 = &mut self.channels[channel].st3;
            st3.volume = (cell.vol as i32).min(LOUDEST);
            st3.own_volume = st3.volume;
            if let Some(adlib) = self.adlib.as_deref_mut() {
                adlib.volume_changed(chip);
            }
        }
    }

    /// An instrument number: its volume, its speed and its sample's data and
    /// end, all at once, whatever is sounding. The pitch and the place in
    /// the sample stay.
    fn scream_instrument(&mut self, song: &Song, channel: usize, number: usize) {
        let state = &mut self.channels[channel];
        state.st3.offset = 0;
        state.instrument = number;
        state.st3.has_sample = true;
        let Some(sample) = song.module.samples.get(number - 1) else { return };
        if sample.adlib.is_some() {
            state.st3.has_sample = false;
            return;
        }
        // (An empty slot changes nothing: the last sample plays on.)
        let Some(wave) = song.waves.get(number - 1).filter(|_| song.sample_frames(number - 1) > 0) else { return };
        state.c5_speed = sample.c5_speed & 0xFFFF;
        state.sample = number - 1;
        state.st3.volume = (sample.volume as i32).min(LOUDEST);
        state.st3.own_volume = state.st3.volume;
        state.st3.open = true;
        self.scream_volume(channel);

        let voice = &mut self.voices[channel];
        if !self.channels[channel].st3.playing || voice.sample == number - 1 {
            return;
        }
        voice.sample = number - 1;
        voice.instrument = 0;
        let (wave, position) = (&wave.main, voice.cursor.position >> FRAC_BITS);
        if wave.loops() && position >= wave.loop_end as u64 {
            let length = ((wave.loop_end - wave.loop_start) as u64) << FRAC_BITS;
            let past = voice.cursor.position - ((wave.loop_end as u64) << FRAC_BITS);
            voice.cursor.position = ((wave.loop_start as u64) << FRAC_BITS) + past % length.max(1);
        } else if position >= wave.end as u64 {
            self.scream_place(song, channel, position.min(u32::MAX as u64) as u32);
        }
    }

    /// The volume has been set: it reaches the mixer by way of the global
    /// volume as it is now.
    fn scream_volume(&mut self, channel: usize) {
        let global = (self.global_volume.clamp(0, 128) / 2) << 2;
        let st3 = &mut self.channels[channel].st3;
        st3.heard = ((st3.volume * global) >> 8) as u8;
    }

    /// The pitch has been set, which sets the sample moving.
    fn scream_pitch(&mut self, song: &Song, channel: usize) {
        let st3 = &mut self.channels[channel].st3;
        if song.module.amiga_limits {
            let clamp = |pitch: i16| (pitch as u16).clamp(453, 3424) as i16;
            st3.own_pitch = clamp(st3.own_pitch);
            if st3.pitch != 0 {
                st3.pitch = clamp(st3.pitch);
            }
        }
        st3.running = st3.pitch != 0;
        let pitch = st3.pitch as u16;
        if let (Some(chip), Some(adlib)) = (adlib_channel(&song.module, channel), self.adlib.as_deref_mut()) {
            adlib.pitch(chip, if pitch == 0 { 0 } else { pitch.clamp(64, 32767) as u32 });
        }
    }

    /// Moves the channel to a place in its sample. What was sounding is
    /// faded out aside.
    fn scream_place(&mut self, song: &Song, channel: usize, position: u32) {
        self.displace(&song.module, channel);
        let st3 = &mut self.channels[channel].st3;
        st3.playing = false;
        st3.position = position;
    }

    /// Before a tick's effects: a sample that has played to its end since
    /// the last is stopped there.
    fn scream_catch_up(&mut self, channel: usize) {
        let ultrasound = self.song.module.ultrasound.is_some();
        let st3 = &mut self.channels[channel].st3;
        if st3.playing && !self.voices[channel].active {
            st3.playing = false;
            st3.position = u32::MAX;
            // (The Ultrasound's voice keeps its speed.)
            st3.running &= ultrasound;
        }
    }

    /// After a tick's effects: hands the channel's state to its voice, or
    /// gives it one if it should be sounding.
    fn scream_settle(&mut self, song: &Song, channel: usize) {
        let state = &mut self.channels[channel];
        // (Sixteen bits without a sign, of which this much is heard.)
        state.period = (state.st3.pitch as u16).min(32767) as i32;
        state.volume = state.st3.volume;
        let st3 = state.st3;
        if !st3.playing && st3.open && st3.running {
            if let Some(wave) = song.waves.get(state.sample) {
                let wave = &wave.main;
                let mut position = st3.position as u64;
                // The Ultrasound takes a place past the loop back round it.
                // The Sound Blaster's mixer leaves such a sample alone.
                if wave.loops() && position >= wave.loop_end as u64 && st3.position != u32::MAX && song.module.ultrasound.is_some() {
                    let (start, end) = (wave.loop_start as u64, wave.loop_end as u64);
                    position = start + (position - end) % (end - start).max(1);
                }
                let end = if wave.loops() { wave.loop_end } else { wave.end } as u64;
                if position < end {
                    let mut voice = Voice {
                        active: true,
                        foreground: true,
                        channel,
                        sample: state.sample,
                        pattern_note: state.pattern_note,
                        in_sustain: song.waves[state.sample].sustain.is_some(),
                        fade: 65536,
                        fresh: true,
                        cutoff: state.cutoff,
                        resonance: state.resonance,
                        ..Voice::default()
                    };
                    voice.cursor.position = position << FRAC_BITS;
                    state.st3.playing = true;
                    self.displace(&song.module, channel);
                    self.voices[channel] = voice;
                }
            }
        }
        let state = &self.channels[channel];
        if state.st3.playing {
            let pitch = (state.period, state.vibrato_delta, state.arpeggio_semitones);
            self.voices[channel].halted = (!state.st3.running).then_some(pitch);
        }
    }

    // ---- effects --------------------------------------------------------------

    /// Fills in a parameter of 0 from the one memory most effects share.
    fn scream_parameter(&mut self, channel: usize) -> u8 {
        let st3 = &mut self.channels[channel].st3;
        if st3.parameter == 0 {
            st3.parameter = st3.last_parameter;
        }
        st3.parameter
    }

    fn scream_volume_slide(&mut self, song: &Song, channel: usize, first: bool) {
        if let (Some(chip), Some(adlib)) = (adlib_channel(&song.module, channel), self.adlib.as_deref_mut()) {
            adlib.volume_changed(chip);
        }
        let parameter = self.scream_parameter(channel);
        let (up, down) = ((parameter >> 4) as i32, (parameter & 15) as i32);
        let change = match (up, down) {
            (0, 15) => -15,
            (up, 15) => if first { up } else { 0 },
            (15, 0) => 15,
            (15, down) => if first { -down } else { 0 },
            _ if first && !song.module.fast_volume_slides => return,
            (up, 0) => up,
            (_, down) => -down,
        };
        let st3 = &mut self.channels[channel].st3;
        st3.volume = (st3.volume + change).clamp(0, LOUDEST);
        self.scream_volume(channel);
    }

    fn scream_portamento(&mut self, song: &Song, channel: usize, first: bool) {
        if self.channels[channel].st3.own_pitch == 0 {
            return;
        }
        let parameter = self.scream_parameter(channel);
        let step = match (first, parameter) {
            (false, 0..=0xDF) => parameter as i32 * 4,
            (true, 0xE1..=0xF0) => (parameter & 15) as i32,
            (true, 0xF1..) => (parameter & 15) as i32 * 4,
            _ => return,
        };
        let state = &mut self.channels[channel];
        let up = state.cell.effect == 6;
        if self.quirks.has(Quirk::ScreamTracker301) {
            let step = if up { -step } else { step } as i16;
            state.st3.pitch = state.st3.pitch.wrapping_add(step);
            state.st3.own_pitch = state.st3.own_pitch.wrapping_add(step);
            self.scream_pitch(song, channel);
            return;
        }
        let pitch = state.st3.pitch as i32 + if up { -step } else { step };
        // (Downwards the check is of the sixteen bits without a sign.)
        state.st3.pitch = if up { pitch.max(0) } else { (pitch as u16).min(32767) as i32 } as i16;
        state.st3.own_pitch = state.st3.pitch;
        self.scream_pitch(song, channel);
    }

    /// `Gxx`, and `Lxy`'s glide, which goes at the last `Gxx`'s rate.
    fn scream_glide(&mut self, song: &Song, channel: usize, beside_slide: bool) {
        let state = &mut self.channels[channel];
        let st3 = &mut state.st3;
        if !beside_slide {
            if st3.own_pitch == 0 {
                if st3.target == 0 {
                    return;
                }
                (st3.own_pitch, st3.pitch) = (st3.target, st3.target);
            }
            if st3.parameter == 0 {
                st3.parameter = st3.glide;
            } else {
                st3.glide = st3.parameter;
            }
        }
        if self.quirks.has(Quirk::ScreamTracker301) {
            let (pitch, target, step) = (st3.pitch as u16, st3.target as u16, (st3.glide as u16) << 2);
            if pitch == target {
                return;
            }
            let pitch = if pitch < target { pitch.wrapping_add(step).min(target) } else { pitch.saturating_sub(step).max(target) };
            (st3.pitch, st3.own_pitch) = (pitch as i16, pitch as i16);
            self.scream_pitch(song, channel);
            return;
        }
        if st3.own_pitch == st3.target {
            return;
        }
        let step = (st3.glide as i16) << 2;
        if st3.own_pitch < st3.target {
            st3.own_pitch = st3.own_pitch.wrapping_add(step);
            if st3.own_pitch as u16 > st3.target as u16 {
                st3.own_pitch = st3.target;
            }
        } else {
            st3.own_pitch = st3.own_pitch.wrapping_sub(step).max(st3.target);
        }
        st3.pitch = st3.own_pitch;
        if st3.glissando {
            st3.pitch = whole_note(st3.own_pitch as u16, state.c5_speed, self.quirks.has(Quirk::ScreamTracker303)) as i16;
        }
        self.scream_pitch(song, channel);
    }

    fn scream_vibrato(&mut self, song: &Song, channel: usize, fine: bool, beside_slide: bool) {
        let state = &mut self.channels[channel];
        let st3 = &mut state.st3;
        if !beside_slide {
            if st3.parameter == 0 {
                st3.parameter = st3.vibrato;
            }
            if st3.parameter >> 4 == 0 {
                st3.parameter |= st3.vibrato & 0xF0;
            }
            st3.vibrato = st3.parameter;
        }
        if st3.own_pitch == 0 {
            return;
        }
        let (speed, depth) = (st3.vibrato >> 4, (st3.vibrato & 15) as i32);
        let swing = state.st3.swing(state.vibrato_wave, speed, self.scream_random) * depth;
        // (Scream Tracker 2's swings twice as wide.)
        let shift = if fine { 7 } else { 5 } - song.module.st2_vibrato as i32;
        state.st3.pitch = state.st3.own_pitch.wrapping_add((swing >> shift) as i16);
        self.scream_pitch(song, channel);
    }

    fn scream_tremolo(&mut self, channel: usize) {
        let parameter = self.scream_parameter(channel);
        let state = &mut self.channels[channel];
        let st3 = &mut state.st3;
        if parameter >> 4 == 0 {
            st3.parameter |= st3.last_parameter & 0xF0;
        }
        st3.last_parameter = st3.parameter;
        if st3.own_volume <= 0 {
            return;
        }
        let (speed, depth) = (st3.parameter >> 4, (st3.parameter & 15) as i32);
        let swing = state.st3.swing(state.tremolo_wave, speed, self.scream_random) * depth;
        state.st3.volume = (state.st3.own_volume + (swing >> 7)).clamp(0, LOUDEST);
        self.scream_volume(channel);
    }

    fn scream_tremor(&mut self, channel: usize) {
        let forgets = self.quirks.has(Quirk::ScreamTracker303);
        let parameter = if forgets { self.channels[channel].st3.parameter } else { self.scream_parameter(channel) };
        let st3 = &mut self.channels[channel].st3;
        if st3.tremor > 0 {
            st3.tremor -= 1;
            return;
        }
        st3.tremor_on = !st3.tremor_on;
        (st3.volume, st3.tremor) = if st3.tremor_on { (st3.own_volume, parameter >> 4) } else { (0, parameter & 15) };
        self.scream_volume(channel);
    }

    fn scream_arpeggio(&mut self, song: &Song, channel: usize, step: u32) {
        let parameter = self.scream_parameter(channel);
        let state = &mut self.channels[channel];
        let Some(note) = state.st3.arpeggio_key else { return };
        let above = [0, parameter >> 4, parameter & 15][step as usize];
        let key = note + above as i32;
        state.st3.pitch = period(&song.module, key, state.c5_speed).min(32767) as i16;
        self.scream_pitch(song, channel);
    }

    fn scream_retrigger(&mut self, song: &Song, channel: usize) {
        let parameter = self.scream_parameter(channel);
        let st3 = &mut self.channels[channel].st3;
        let every = parameter & 15;
        if every == 0 || every > st3.retrigger {
            st3.retrigger = st3.retrigger.wrapping_add(1);
            return;
        }
        st3.retrigger = 1;
        st3.volume = retriggered(st3.volume, parameter >> 4);
        self.scream_volume(channel);
        self.scream_place(song, channel, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glides_in_semitones_miss_every_b() {
        // The C, the A sharp, and a B on its way to each.
        assert_eq!(whole_note(856, 8363, false), 856);
        assert_eq!(whole_note(960, 8363, false), 960);
        assert_eq!(whole_note(919, 8363, false), 960);
        assert_eq!(whole_note(907, 8363, false), 960);
        assert_eq!(whole_note(1712, 8363, false), 1712);
        // Before 3.20 it stops on the last note not yet reached, but on the B
        // all the way from the A sharp to the C.
        assert_eq!(whole_note(856, 8363, true), 907);
        assert_eq!(whole_note(900, 8363, true), 907);
        assert_eq!(whole_note(907, 8363, true), 907);
        assert_eq!(whole_note(959, 8363, true), 907);
        assert_eq!(whole_note(961, 8363, true), 1016);
    }

    #[test]
    fn a_loop_without_a_start_comes_back_to_its_own_row_before_3_03() {
        // The rows Scream Tracker 3.01 and 3.03 played of a pattern with an
        // `SB2` on its row 2 and no `SB0`.
        for (early, rows) in [(true, [0, 1, 2, 2, 2, 3, 4, 5, 6]), (false, [0, 1, 2, 0, 1, 2, 0, 1, 2])] {
            let mut flow = Flow::default();
            let mut played = Vec::new();
            for _ in 0..rows.len() {
                played.push(flow.row);
                if flow.row == 2 {
                    flow.pattern_loop(2, early);
                }
                flow.row = flow.loop_jump.take().unwrap_or(flow.row + 1);
            }
            assert_eq!(played, rows);
        }
    }

    #[test]
    fn octaves_are_halved_before_the_sample_is_fitted() {
        // B-5: 907 * 16 >> 5 is 453, and 453 * 8363 / 8183 is 462.
        let mut module = Module::new(Format::S3m);
        module.tracker = "Scream Tracker 3.20 - 3.21 (SB)".into();
        assert_eq!(period(&module, 83, 8183), 462);
        module.tracker = "OpenMPT 1.31".into();
        assert_eq!(period(&module, 83, 8183), 463);
    }
}
