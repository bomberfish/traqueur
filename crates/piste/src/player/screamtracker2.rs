//! Songs Scream Tracker 2.2 and 2.3 saved, played as version 2.3 did.
//!
//! Its files do not say which of the two wrote them. 2.3 was the last and
//! the longest in use, and the only one with all the effects its manual has.

use super::screamtracker::letter;
use super::{Player, Voice, TEMPO_UNIT};
use crate::mixer::FRAC_BITS;
use crate::module::{Cell, Format, Module, NOTE_CUT, NOTE_MIN, VolCmd};
use crate::song::Song;
use crate::tables::{st2_tempo, st2_tick};
use crate::wave::Wave;

/// Ten times the periods of its lowest octave.
const PERIODS: [u32; 12] = [17120, 16160, 15240, 14400, 13560, 12800, 12080, 11400, 10760, 10160, 9600, 9070];
/// What it finds past the table's end, where it looks for a B that an
/// arpeggio has reached.
const PAST: u32 = 59089;
/// The rate a sample's own is reckoned against.
const TUNING: u32 = 8192;
/// A period times the rate it plays at.
const CLOCK: u32 = 35_468_950;
/// A shorter period stands still.
const SHORTEST: u16 = 551;
const LOUDEST: i32 = 64;

const SINE: [i32; 32] = [
    0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253,
    255, 253, 250, 244, 235, 224, 212, 197, 180, 161, 141, 120, 97, 74, 49, 24,
];

/// Its place in the song.
#[derive(Clone, Debug, Default)]
pub(super) struct Clock {
    /// The byte that holds the ticks in a row and a tick's length.
    tempo: u8,
    /// Ticks left of the row.
    left: u32,
    /// Where the song goes when the pattern ends, if a `B` said.
    next: Option<usize>,
    leave: bool,
    /// The part of a frame left over.
    carry: f64,
    /// A tick's length in its mixer's frames, and that of the one playing.
    length: u32,
    frames: u32,
}

/// What it keeps for a channel.
#[derive(Clone, Copy, Debug)]
pub(super) struct State {
    /// The period heard, and the one it goes back to.
    period: u16,
    base: u16,
    /// The note as it writes one, an octave in the upper four bits.
    note: u8,
    rate: u32,
    volume: i32,
    /// The volume tremor comes back to.
    level: i32,
    effect: u8,
    argument: u8,
    glide: u8,
    vibrato: u8,
    wave: u8,
    tremor: u8,
    sounding: bool,
    start: bool,
    /// It was cut, and has no sample until it is given an instrument.
    empty: bool,
}

impl Default for State {
    fn default() -> State {
        State {
            period: 0, base: 0, note: 0, rate: 0, volume: 0, level: 0, effect: 0, argument: 0,
            glide: 0, vibrato: 0, wave: 0, tremor: 0, sounding: true, start: false, empty: false,
        }
    }
}

/// Whether the song is one of theirs.
pub(super) fn made(module: &Module) -> bool {
    module.format == Format::S3m && module.type_name == "stm" && module.mix_rate.is_some()
}

/// A note's period for a sample, given the rate of its C.
fn period(note: u8, rate: u32) -> u16 {
    let plain = match (note >> 4, note & 15) {
        (octave @ 0..=4, key @ 0..=11) => PERIODS[key as usize] >> octave,
        (15, 15) => PAST,
        _ => 0,
    };
    let rate = if rate == 0 { TUNING } else { rate };
    (plain * TUNING / rate).min(65535) as u16
}

/// How far its mixer goes through a sample from a place in it, in some
/// frames of its own, all in 65536ths. It goes back to a loop's start
/// exactly, whatever it was past the end by but for the fraction.
pub(super) fn distance(wave: &Wave, place: u64, step: u64, mut frames: u64) -> u64 {
    if !wave.loops() || step == 0 {
        return step * frames;
    }
    let (start, end) = ((wave.loop_start as u64) << 16, (wave.loop_end as u64) << 16);
    let (mut place, mut way) = (place, 0u64);
    loop {
        let taken = end.saturating_sub(place).div_ceil(step).max(1);
        if taken > frames {
            return way.wrapping_add(frames * step);
        }
        frames -= taken;
        let past = (place + taken * step).saturating_sub(end);
        // (Less than nothing, if the place given was past the end already.)
        way = way.wrapping_add(taken * step).wrapping_sub(past >> 16 << 16);
        place = start + (past & 0xFFFF);
    }
}

impl State {
    fn slide(&mut self, amount: i32) {
        self.period = self.period.wrapping_add((amount * 10) as u16);
    }

    fn slide_volume(&mut self) {
        let (up, down) = ((self.argument >> 4) as i32, (self.argument & 15) as i32);
        // Down has precedence.
        self.volume = if down != 0 { (self.volume - down).max(0) } else { (self.volume + up).min(LOUDEST) };
    }

    fn glide(&mut self) {
        let (now, target) = (self.period as i16, self.base as i16);
        let amount = self.glide as i16 * 10;
        if now < target {
            self.period = now.wrapping_add(amount).min(target) as u16;
        } else if now > target {
            self.period = now.wrapping_sub(amount).max(target) as u16;
        }
    }

    fn vibrate(&mut self) {
        let sine = if self.wave < 32 { SINE[self.wave as usize] } else { -SINE[self.wave as usize - 32] };
        let swing = (sine * (self.vibrato & 15) as i32) >> 7;
        self.period = self.base.wrapping_add((swing * 10) as u16);
        self.wave = (self.wave + (self.vibrato >> 4)) & 63;
    }

    fn tremble(&mut self) {
        if self.tremor != 0 {
            self.tremor -= 1;
            return;
        }
        self.sounding = !self.sounding;
        (self.volume, self.tremor) = if self.sounding { (self.level, self.argument >> 4) } else { (0, self.argument & 15) };
    }

    /// The lower digit's note, the base and the upper digit's, by how many
    /// ticks are left of the row.
    fn arpeggiate(&mut self, left: u32) {
        let above = [self.argument & 15, 0, self.argument >> 4][(left % 3) as usize];
        let (mut octave, mut key) = (self.note & 0xF0, (self.note & 15) + above);
        if key >= 11 {
            // (A B itself comes out below nothing.)
            key = key.wrapping_sub(12);
            octave = octave.wrapping_add(16);
        }
        self.period = period(octave | key, self.rate);
        self.base = self.period;
    }

    /// A tick of the channel's effect, with some of them left in the row.
    fn tick(&mut self, left: u32) {
        let argument = self.argument as i32;
        let effect = self.effect + b'A' - 1;
        match effect {
            b'I' => return self.tremble(),
            b'J' => return self.arpeggiate(left),
            _ => (self.tremor, self.sounding) = (0, true),
        }
        if effect == b'H' {
            if argument != 0 {
                self.vibrato = self.argument;
            }
            return self.vibrate();
        }
        if effect != b'G' {
            self.wave = 0;
        }
        match effect {
            b'G' => {
                if argument != 0 {
                    self.glide = self.argument;
                }
                self.glide();
            }
            b'E' => self.slide(argument),
            b'F' => self.slide(-argument),
            b'L' => {
                self.slide_volume();
                self.glide();
            }
            // Any other effect, and none, brings back the pitch a slide has
            // left. (`K` begins its vibrato anew each tick, so has none.)
            _ => {
                self.period = self.base;
                if matches!(effect, b'D' | b'K') {
                    self.slide_volume();
                }
            }
        }
    }
}

impl Clock {
    pub(super) fn new(module: &Module) -> Clock {
        let rate = module.mix_rate.filter(|_| made(module));
        let tempo = module.st2_first_tempo;
        Clock { tempo, length: rate.map_or(0, |rate| st2_tick(tempo, rate)), ..Clock::default() }
    }
}

impl Player {
    /// Plays a tick and returns how many frames it is.
    pub(super) fn st2_tick(&mut self, song: &Song) -> u32 {
        let module = &song.module;
        // (A new tempo is only heard from the row's second tick.)
        self.st2.frames = self.st2.length;
        if self.row_started {
            self.st2.left -= 1;
            for channel in 0..self.channels.len() {
                self.channels[channel].st2.tick(self.st2.left);
                self.st2_settle(song, channel);
            }
        } else {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
            self.speed = (self.st2.tempo as u32 >> 4).max(1);
            self.st2.left = self.speed - 1;
        }
        let rate = module.mix_rate.unwrap_or(self.rate);
        self.update_voices(song);

        self.tick_heard = self.tick;
        self.tick += 1;
        let exact = self.st2.frames as f64 * self.rate as f64 / rate as f64 / self.tempo_factor + self.st2.carry;
        let whole = exact.floor().max(1.0);
        self.st2.carry = exact - whole;
        self.row_done = self.st2.left == 0;
        self.seconds += whole / self.rate as f64 * self.tempo_factor;
        whole as u32
    }

    pub(super) fn st2_next(&mut self) {
        if self.st2.leave || self.next_row == 0 {
            self.broke = self.st2.leave || self.st2.next.is_some();
            self.next_order = self.st2.next.take().unwrap_or(self.order + 1);
            self.next_row = 0;
            self.st2.leave = false;
        }
    }

    /// Takes a channel's cell at the start of a row.
    pub(super) fn st2_row(&mut self, song: &Song, channel: usize, cell: Cell) {
        let state = &mut self.channels[channel];
        state.cell = cell;
        let now = &mut state.st2;
        (now.effect, now.argument) = (cell.effect, cell.param);
        let volume = (cell.vol_cmd == VolCmd::Volume).then_some(cell.vol);
        if let Some(volume) = volume {
            (now.volume, now.level) = (volume as i32, volume as i32);
        }
        let place = cell.note.checked_sub(36 + NOTE_MIN).map(|key| (key / 12) << 4 | key % 12);
        if now.effect == letter(b'G') {
            // (The instrument beside it is not looked at.)
            if let Some(note) = place.filter(|_| cell.note != NOTE_CUT) {
                now.base = period(note, now.rate);
            }
        } else {
            let mut cut = cell.note == NOTE_CUT;
            if cell.instrument != 0 {
                state.instrument = cell.instrument as usize;
                state.sample = state.instrument - 1;
                let sample = song.module.samples.get(state.sample);
                if volume.is_none() {
                    now.volume = sample.map_or(0, |sample| sample.volume as i32);
                    now.level = now.volume;
                }
                now.rate = sample.map_or(0, |sample| sample.c5_speed);
                // It plays from its start, even with no note beside it.
                now.start = true;
                now.empty = false;
                cut |= song.sample_frames(state.sample) == 0;
            }
            if cut {
                (now.start, now.empty) = (false, true);
                self.displace(&song.module, channel);
                self.voices[channel] = Voice::default();
            } else if let Some(note) = place {
                now.note = note;
                state.pattern_note = cell.note;
                now.period = period(note, now.rate);
                now.base = now.period;
                now.start = true;
            }
        }
        match cell.effect {
            effect if effect == letter(b'A') && cell.param != 0 => {
                self.st2.tempo = cell.param;
                self.st2.length = st2_tick(cell.param, song.module.mix_rate.unwrap_or(self.rate));
                let tempo = st2_tempo(cell.param);
                (self.tempo, self.tempo_fraction) = (tempo / TEMPO_UNIT, tempo % TEMPO_UNIT);
            }
            effect if effect == letter(b'B') => self.st2.next = Some(cell.param as usize),
            effect if effect == letter(b'C') => self.st2.leave = true,
            // Tremor alone runs on the row's first tick too.
            effect if effect == letter(b'I') => self.channels[channel].st2.tremble(),
            _ => {}
        }
        self.st2_settle(song, channel);
    }

    /// Hands the channel's state to its voice, and gives it one if a sample
    /// is to start.
    fn st2_settle(&mut self, song: &Song, channel: usize) {
        let state = &mut self.channels[channel];
        state.volume = state.st2.volume;
        // (Only for show: the voice steps by the period itself.)
        state.period = (state.st2.period as i32 * 2 / 5).max(1);
        if std::mem::take(&mut state.st2.start) && !state.st2.empty && song.sample_frames(state.sample) > 0 {
            self.displace(&song.module, channel);
            let state = &self.channels[channel];
            self.voices[channel] = Voice {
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
        }
    }

    /// How far a channel's voice goes through its sample in a frame.
    pub(super) fn st2_increment(&self, song: &Song, voice: &Voice) -> u64 {
        let period = self.channels[voice.channel].st2.period;
        let rate = song.module.mix_rate.unwrap_or(self.rate) as u64;
        if period < SHORTEST {
            return 0;
        }
        let step = (((CLOCK / period as u32) as u64) << 16) / rate;
        let place = voice.cursor.position >> (FRAC_BITS - 16);
        let frames = self.st2.frames.max(1) as u64;
        let way = distance(&song.waves[voice.sample].main, place, step, frames) as f64 / frames as f64;
        // (The hair more is for a way that is whole.)
        (way / 65536.0 * (1.0 + 1e-9) * rate as f64 / self.rate as f64 * self.pitch_factor * (1u64 << FRAC_BITS) as f64) as u64
    }

    /// How loud a channel is, 1 being the loudest.
    pub(super) fn st2_level(&self, channel: usize) -> f32 {
        let global = self.song.module.global_volume as i32 / 2;
        ((self.channels[channel].st2.volume * global) >> 6) as f32 / LOUDEST as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{ChannelSetting, Loop, LoopKind, Pattern, Sample};

    const C2: u8 = 2 * 12 + 36 + NOTE_MIN;

    fn cell(note: u8, instrument: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument, effect: if effect == 0 { 0 } else { letter(effect) }, param, ..Cell::default() }
    }

    fn player(cells: &[Cell]) -> Player {
        let mut module = Module::new(Format::S3m);
        module.type_name = "stm".into();
        module.mix_rate = Some(15_909);
        (module.st2_tempo, module.st2_first_tempo) = (true, 0x60);
        module.channels = 1;
        module.channel_settings = vec![ChannelSetting::default()];
        module.global_volume = 128;
        let sample = Sample { volume: 64, global_volume: 64, c5_speed: 8192, data: vec![8000; 3200], ..Sample::default() };
        let loop_ = Loop { kind: LoopKind::Forward, start: 0, end: 3200 };
        module.samples = vec![Sample { loop_, ..sample.clone() }, Sample { volume: 40, ..sample.clone() }, Sample { data: vec![], ..sample }];
        let mut cells = cells.to_vec();
        cells.resize(64, Cell::default());
        module.patterns = vec![Pattern { rows: 64, cells }];
        module.orders = vec![0, 0];
        let mut player = Player::new(Song::new(module), 48_000);
        player.set_ramping(false);
        player
    }

    /// The pitch in hertz and the volume on each tick of the song.
    fn heard(cells: &[Cell]) -> Vec<(u32, i32)> {
        let mut player = player(cells);
        let mut heard = Vec::new();
        while player.skip_tick() != 0 && player.row() < cells.len() && player.order() == 0 {
            let state = player.channels[0].st2;
            let sounds = player.voices[0].active && state.period >= SHORTEST;
            heard.push((if sounds { CLOCK / state.period as u32 } else { 0 }, state.volume));
        }
        heard
    }

    fn pitches(cells: &[Cell]) -> Vec<u32> {
        heard(cells).into_iter().map(|(pitch, _)| pitch).collect()
    }

    /// The pitches below were heard from Scream Tracker 2.3 itself, playing a
    /// loop of 32 frames: 258.9 Hz for the plain C-2, which is 8,287 a second.
    #[test]
    fn a_slide_is_undone_by_the_next_row_without_one() {
        let slid = pitches(&[cell(C2, 1, 0, 0), cell(0, 0, b'F', 3), cell(0, 0, 0, 0)]);
        assert_eq!(slid[..6], [8287; 6]);
        assert_eq!((slid[6], slid[11]), (8287, 8588));
        // (263.7 Hz for the row, then 258.9.)
        assert_eq!((slid[12], slid[13]), (8588, 8287));
        // A slide to a note that is broken off jumps there.
        let glide = pitches(&[cell(C2, 1, 0, 0), cell(C2 + 4, 0, b'G', 2), cell(0, 0, b'G', 0), cell(0, 0, 0, 0)]);
        assert_eq!((glide[11], glide[17]), (8485, 8693));
        assert_eq!((glide[18], glide[19]), (8693, 10462));
    }

    #[test]
    fn an_arpeggio_goes_wrong_on_a_b() {
        let chord = pitches(&[cell(C2, 1, b'J', 0x47)]);
        // By the ticks left of the row: the lower digit, the upper, none.
        assert_eq!(chord, [8287, 8287, 12445, 10462, 8287, 12445]);
        // G-2 and four semitones: a low note where the B should be.
        assert_eq!(pitches(&[cell(C2 + 7, 1, b'J', 0x43)])[3], 600);
        // It stays on its last note.
        assert_eq!(pitches(&[cell(C2, 1, b'J', 0x47), cell(0, 0, 0, 0)])[7], 12445);
    }

    #[test]
    fn tremor_begins_silent_and_volumes_come_back() {
        let levels: Vec<i32> = heard(&[cell(C2, 1, 0, 0), cell(0, 0, b'I', 0x21), cell(0, 0, b'I', 0x21)]).iter().map(|tick| tick.1).collect();
        assert_eq!(levels[6..], [0, 0, 64, 64, 64, 0, 0, 64, 64, 64, 0, 0]);
    }

    #[test]
    fn an_instrument_alone_starts_its_sample_over() {
        let mut player = player(&[cell(C2, 1, 0, 0), cell(0, 2, 0, 0)]);
        for _ in 0..7 {
            player.skip_tick();
        }
        assert_eq!((player.voices[0].sample, player.channels[0].st2.volume), (1, 40));
        assert!(player.voices[0].cursor.position >> FRAC_BITS < 200);
    }

    #[test]
    fn a_note_after_a_cut_needs_an_instrument() {
        let notes = pitches(&[cell(C2, 1, 0, 0), cell(NOTE_CUT, 0, 0, 0), cell(C2, 0, 0, 0), cell(C2, 1, 0, 0), cell(C2, 3, 0, 0)]);
        assert_eq!([0, 6, 12, 18, 24].map(|tick| notes[tick]), [8287, 0, 0, 8287, 0]);
    }

    #[test]
    fn a_tempo_is_heard_from_the_second_tick() {
        // 318 frames a tick at 0x60; at 0x68 a tick is 15909 / 47.
        let mut player = player(&[cell(C2, 1, b'A', 0x68)]);
        let ticks: Vec<u32> = (0..4).map(|_| player.skip_tick()).collect();
        assert_eq!(ticks, [959, 1020, 1020, 1019]);
        // No ticks to a row is one.
        assert_eq!(pitches(&[cell(C2, 1, b'A', 0x04), cell(0, 0, 0, 0)]).len(), 2);
    }

    #[test]
    fn only_the_order_is_taken_from_a_jump_and_a_break() {
        let mut player = player(&[cell(C2, 1, b'B', 1), cell(0, 0, 0, 0), cell(0, 0, b'C', 0x10)]);
        for _ in 0..18 {
            player.skip_tick();
        }
        assert_eq!((player.order(), player.row()), (0, 2));
        player.skip_tick();
        assert_eq!((player.order(), player.row()), (1, 0));
    }
}
