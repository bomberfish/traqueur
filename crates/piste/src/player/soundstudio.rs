//! OctaMED Soundstudio's songs that it mixes in software, pitched as its
//! mixing player has them (`promixplayer.a`, by OctaMED's author).
//!
//! It counts pitch in whole hertz, from a table of its own. Slides, glides
//! and vibrato still go by periods: each step turns the frequency into one,
//! moves that, and turns it back, all in whole numbers.
//!
//! It takes the clock for an NTSC Amiga's. On a PAL one, which everything
//! else here is played on too, its songs come out that much lower and slower.

use std::sync::LazyLock;

use super::effects::Fx;
use super::{PAL_CLOCK, Player};
use crate::module::{EFFECT_MED_MIX, EFFECT_MED_SHARE_DOWN, EFFECT_MED_SHARE_UP, MedClock, MedMix, Module, VolCmd};

/// What periods are counted at here: the clock of an NTSC Amiga.
const CLOCK: u32 = 3_579_545;
/// How fast a PAL Amiga plays, for what it takes itself to be.
pub(super) const PAL: f64 = PAL_CLOCK / 4.0 / CLOCK as f64;
/// Its lowest note, as piste counts them.
const LOWEST: i32 = 25;
const NOTES: usize = 72;

/// The frequencies of every note at each finetune, -8 to 7, one after
/// another: a finetune is so many hertz at the lowest note, and each note is
/// the one before by a ratio in 65536ths, less what that drops. (With a floating-
/// point unit the player would have them exact, three cents higher at most.)
static TABLE: LazyLock<Vec<u16>> = LazyLock::new(|| {
    let mut table = Vec::with_capacity(16 * NOTES);
    for finetune in -8i64..8 {
        let mut frequency = (68_583_572 + finetune * 509_916) as u64;
        for _ in 0..NOTES {
            table.push((frequency >> 16) as u16);
            // (The product is kept to 32 bits, and now and then loses a hertz.)
            let below = ((frequency & 0xFFFF) * 69_433 & 0xFFFF_FFFF) >> 16;
            frequency = (frequency >> 16) * 69_433 + below;
        }
    }
    table
});

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// What the channel plays at, before vibrato and arpeggio.
    hertz: u16,
    /// Where a glide goes, 0 if nowhere.
    target: u16,
    /// The note last named, whether it was played or glided to, and the
    /// finetune of the note last played.
    note: i32,
    finetune: i8,
    vibrato: u8,
    vibrato_speed: u8,
    vibrato_at: u8,
}

pub(super) fn made(module: &Module) -> bool {
    matches!(module.med_clock, Some(MedClock::Mixed(_)))
}

/// A note's frequency. (Past the table's end is the next finetune's.)
fn hertz(note: i32, finetune: i8) -> u16 {
    let at = (finetune.clamp(-8, 7) as i32 + 8) * NOTES as i32 + note - LOWEST;
    TABLE[at.clamp(0, TABLE.len() as i32 - 1) as usize]
}

/// The period of a frequency. (A 68000 leaves a quotient that does not fit
/// sixteen bits undivided.)
fn period(hertz: u16) -> u16 {
    let quotient = CLOCK / hertz.max(1) as u32;
    if quotient > 0xFFFF { CLOCK as u16 } else { quotient as u16 }
}

/// A frequency whose period is moved by so much.
fn moved(from: u16, by: i32) -> u16 {
    match (from, period(from).wrapping_add_signed(by as i16)) {
        (0, _) | (_, 0) => from,
        (_, to) => period(to),
    }
}

impl State {
    pub fn start(&mut self, note: u8, finetune: i8) {
        (self.note, self.finetune) = (note as i32, finetune);
        (self.hertz, self.vibrato_at) = (hertz(self.note, finetune), 0);
    }

    fn glide(&mut self, speed: u8) {
        if self.target == 0 || self.hertz == 0 {
            return;
        }
        let from = period(self.hertz) as i32;
        let there = if self.hertz > self.target {
            // Down: a longer period.
            let to = moved(self.hertz, speed as i32);
            if to > self.target { Some(to) } else { None }
        } else {
            let to = moved(self.hertz, -(speed as i32));
            if from > speed as i32 && to < self.target { Some(to) } else { None }
        };
        self.hertz = there.unwrap_or_else(|| std::mem::take(&mut self.target));
    }

    /// What a vibrato adds to the frequency on this tick, and steps on.
    fn vibrate(&mut self, shallow: bool) -> i32 {
        let by = super::effects::med_vibrato(self.vibrato_at.wrapping_mul(2), self.vibrato, shallow);
        self.vibrato_at = self.vibrato_at.wrapping_add(self.vibrato_speed);
        moved(self.hertz, by) as i32 - self.hertz as i32
    }

    fn set_vibrato(&mut self, parameter: u8) {
        if parameter & 15 != 0 {
            self.vibrato = parameter & 15;
        }
        if parameter >> 4 != 0 {
            self.vibrato_speed = (parameter >> 4) * 2;
        }
    }

    /// A step of a slide by so many 2048ths of the frequency.
    fn share(&mut self, parameter: u8, up: bool) {
        let by = ((self.hertz as u32 * parameter as u32) << 5 >> 16) as u16;
        self.hertz = if up { self.hertz.saturating_add(by) } else { self.hertz.saturating_sub(by).max(1) };
    }
}

/// The echo and the separation, which all that has been mixed goes through.
#[derive(Clone, Debug, Default)]
pub(super) struct Effects {
    now: MedMix,
    rate: u32,
    line: Vec<[f32; 2]>,
    at: usize,
}

impl Effects {
    /// (In mono, and as it is, there is nothing to do.)
    pub fn idle(&self) -> bool {
        self.now.echo == 0 && self.now.separation == 0 && !self.now.stereo
    }

    pub fn new(settings: &MedMix) -> Effects {
        Effects { now: *settings, ..Effects::default() }
    }

    fn set(&mut self, parameter: u8) {
        let low = parameter & 15;
        match parameter >> 4 {
            0xE if (1..=6).contains(&low) => self.now.echo_depth = 7 - low,
            0xD if low <= 4 => self.now.separation = low as i8,
            0xD if low >= 12 => self.now.separation = low as i8 - 16,
            _ => {}
        }
    }

    pub fn process(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]) {
        let echoes = matches!(self.now.echo, 1 | 2) && self.now.echo_length > 0;
        if echoes && self.rate != rate {
            let frames = (self.now.echo_length as f64 / 1000.0 / PAL * rate as f64).round() as usize;
            (self.rate, self.line, self.at) = (rate, vec![[0.0; 2]; frames.max(1)], 0);
        }
        let halved = |times: i32| 0.5f32.powi(times);
        if echoes {
            let share = halved(self.now.echo_depth as i32);
            for (left, right) in left.iter_mut().zip(right.iter_mut()) {
                let slot = &mut self.line[self.at];
                let [same, other] = if self.now.echo == 2 { [slot[1], slot[0]] } else { *slot };
                (*left, *right) = (*left + same * share, *right + other * share);
                // (Not down to numbers so small that they are slow.)
                *slot = [*left, *right].map(|value| if value.abs() < 1e-20 { 0.0 } else { value });
                self.at = (self.at + 1) % self.line.len();
            }
        }
        let share = match self.now.separation {
            0 => 0.0,
            by @ 1.. => -halved(5 - by as i32),
            by => halved(5 + by as i32),
        };
        for (left, right) in left.iter_mut().zip(right.iter_mut()) {
            (*left, *right) = (*left + *right * share, *right + *left * share);
            if self.now.stereo {
                std::mem::swap(left, right);
            }
        }
    }
}

impl Player {
    /// Sets the pitch of a tick, once everything else about it is settled.
    pub(super) fn soundstudio_tick(&mut self, module: &Module, channel: usize) {
        let (tick, new_row) = (self.tick, self.tick == 0 && self.pass == 0);
        let cell = self.channels[channel].cell;
        let fx = self.channels[channel].fx;
        let named = if new_row && (1..=120).contains(&cell.note) {
            self.resolve(module, self.channels[channel].instrument, cell.note).map(|(_, note)| note as i32)
        } else {
            None
        };
        let scripted = self.voices[channel].instrument.checked_sub(1).and_then(|at| module.instruments.get(at)).is_some_and(|it| it.synth.is_some());
        let state = &mut self.channels[channel];
        let speed = state.mem_tone_porta;
        let now = &mut state.mixed;
        let glides = matches!(fx, Fx::TonePorta(_)) || cell.vol_cmd == VolCmd::TonePorta;
        if let Some(note) = named {
            now.note = note;
            if glides {
                now.target = hertz(note, now.finetune);
            } else if matches!(fx, Fx::Retune(_)) {
                now.hertz = hertz(note, now.finetune);
            }
        }
        // (The song says whether slides rest on a row's first tick.)
        let slides = tick != 0 || module.fast_portamentos;
        let mut bend = 0;
        match fx {
            Fx::PortaUp(by) if slides => now.hertz = moved(now.hertz, -(by as i32)),
            Fx::PortaDown(by) if slides => now.hertz = moved(now.hertz, by as i32),
            Fx::FinePortaUp(by) if tick == 0 => now.hertz = moved(now.hertz, -(by as i32)),
            Fx::FinePortaDown(by) if tick == 0 => now.hertz = moved(now.hertz, by as i32),
            Fx::TonePorta(_) | Fx::TonePortaVol(_) if slides => now.glide(speed),
            Fx::Vibrato(by) | Fx::FineVibrato(by) => {
                if tick == 0 {
                    now.set_vibrato(by);
                }
                bend = now.vibrate(matches!(fx, Fx::FineVibrato(_)));
            }
            Fx::VibratoVol(_) if tick != 0 || module.fast_volume_slides => bend = now.vibrate(false),
            Fx::MedVibrato(by) if tick < 3 => bend = -(by as i32),
            Fx::Arpeggio(by) => {
                let up = super::effects::med_arpeggio(module.arpeggio, by, tick);
                bend = hertz(now.note + up, now.finetune) as i32 - hertz(now.note, now.finetune) as i32;
            }
            _ => match cell.effect {
                EFFECT_MED_MIX if new_row => {
                    if let Some(effects) = &mut self.med_mix {
                        effects.set(cell.param);
                    }
                }
                EFFECT_MED_SHARE_UP | EFFECT_MED_SHARE_DOWN => now.share(cell.param, cell.effect == EFFECT_MED_SHARE_UP),
                _ => {}
            },
        }
        // (A second command, from another page, may be in the other column.)
        match cell.vol_cmd {
            VolCmd::TonePorta if slides => now.glide(speed),
            VolCmd::PortaUp if slides => now.hertz = moved(now.hertz, cell.vol as i32 * -4),
            VolCmd::PortaDown if slides => now.hertz = moved(now.hertz, cell.vol as i32 * 4),
            VolCmd::VibratoDepth => {
                if tick == 0 {
                    now.set_vibrato(cell.vol & 15);
                }
                bend += now.vibrate(false);
            }
            _ => {}
        }
        let hertz = (now.hertz as i32 + bend).max(0);
        // Frequencies are negative where the rest of the player has periods.
        // A synthetic voice's script goes on from there in periods.
        state.period = if scripted && hertz > 0 { (PAL_CLOCK / hertz as f64).round() as i32 } else { -hertz };
        (state.vibrato_delta, state.arpeggio_semitones) = (0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Cell, ChannelSetting, Format, Pattern, Sample};
    use crate::song::Song;

    /// OctaMED's C-4, and a semitone.
    const C4: u8 = LOWEST as u8 + 36;

    fn cell(note: u8, effect: u8, param: u8) -> Cell {
        Cell { note, instrument: (note != 0) as u8, effect, param, ..Cell::default() }
    }

    /// What one channel plays at after each of a row's six ticks.
    fn heard(cells: &[Cell]) -> Vec<i32> {
        let mut module = Module::new(Format::Mod);
        module.type_name = "med".into();
        module.med_clock = Some(MedClock::Mixed(None));
        module.arpeggio = crate::module::Arpeggio::OctaMed;
        module.channels = 1;
        module.channel_settings = vec![ChannelSetting::default()];
        module.samples = vec![Sample { volume: 64, global_volume: 64, c5_speed: 8363, data: vec![8000; 200_000], ..Sample::default() }];
        module.patterns = vec![Pattern { rows: cells.len(), cells: cells.to_vec() }];
        module.orders = vec![0];
        let mut player = Player::new(Song::new(module), 48_000);
        let mut tick = || {
            player.skip_tick();
            player.channel_voice(0).map_or(0, |voice| (voice.rate / PAL).round() as i32)
        };
        (0..cells.len() * 6).map(|_| tick()).collect()
    }

    #[test]
    fn notes_are_whole_hertz_from_a_table_that_loses_some() {
        // As UADE's run of the player has them.
        let notes = |note: i32| hertz(LOWEST - 1 + note, 0);
        assert_eq!([29, 37, 44, 49, 54, 61, 66].map(notes), [5265, 8358, 12_523, 16_716, 22_313, 33_432, 44_627]);
        assert_eq!([56, 58, 60].map(|note| hertz(LOWEST - 1 + note, -1)), [24_884, 27_931, 31_352]);
        assert_eq!(heard(&[cell(C4, 0, 0)]), [8358; 6]);
    }

    #[test]
    fn slides_go_by_periods_and_back() {
        // 3579545 / 8358 is 428: two less, five times, from the second tick.
        let up = heard(&[cell(C4, 1, 2)]);
        assert_eq!(up, [8358, 8402, 8442, 8482, 8522, 8563]);
        assert_eq!(heard(&[cell(C4, 2, 2)])[1..3], [8324, 8285]);
        // By a share of the frequency, on every tick.
        assert_eq!(heard(&[cell(C4, EFFECT_MED_SHARE_UP, 64)])[..2], [8619, 8888]);
        assert_eq!(heard(&[cell(C4, EFFECT_MED_SHARE_DOWN, 64)])[0], 8097);
    }

    #[test]
    fn a_glide_stops_on_its_note() {
        let glide = heard(&[cell(C4, 0, 0), cell(C4 + 2, 3, 20)]);
        assert_eq!(glide[6..], [8358, 8773, 9225, 9382, 9382, 9382]);
        let down = heard(&[cell(C4, 0, 0), cell(C4 - 2, 3, 40)]);
        assert_eq!(down[6..], [8358, 7648, 7446, 7446, 7446, 7446]);
    }

    #[test]
    fn arpeggio_and_vibrato_leave_the_pitch_alone() {
        let up = heard(&[cell(C4, 0, 0x37), cell(0, 0, 0)]);
        assert_eq!(up[..3], [hertz(C4 as i32 + 3, 0), hertz(C4 as i32 + 7, 0), 8358].map(i32::from));
        assert_eq!(up[6..], [8358; 6]);
        let swung = heard(&[cell(C4, 4, 0x48), cell(0, 0, 0)]);
        assert!(swung[1] < 8358 && swung[6..] == [8358; 6], "{swung:?}");
    }

    /// What comes of one frame on the left, at a thousand frames a second.
    fn mixed(settings: MedMix) -> Vec<[f32; 2]> {
        let (mut left, mut right) = (vec![0.0; 50], vec![0.0; 50]);
        left[0] = 1.0;
        Effects::new(&settings).process(1000, &mut left, &mut right);
        left.into_iter().zip(right).map(|(left, right)| [left, right]).collect()
    }

    #[test]
    fn the_echo_halves_so_often_and_may_cross_over() {
        // (Twenty milliseconds are 20.2 on a PAL Amiga.)
        let echo = MedMix { echo: 1, echo_depth: 2, echo_length: 20, ..MedMix::default() };
        let same = mixed(echo);
        assert_eq!([same[0], same[20], same[40]], [[1.0, 0.0], [0.25, 0.0], [0.0625, 0.0]]);
        assert!(same.iter().enumerate().all(|(at, frame)| at % 20 == 0 || *frame == [0.0; 2]));
        let crossed = mixed(MedMix { echo: 2, ..echo });
        assert_eq!([crossed[0], crossed[20], crossed[40]], [[1.0, 0.0], [0.0, 0.25], [0.0625, 0.0]]);
        // One of another kind is none.
        assert_eq!(mixed(MedMix { echo: 3, ..echo })[20], [0.0; 2]);
    }

    #[test]
    fn the_separation_mixes_the_sides_or_parts_them() {
        let first = |separation: i8| mixed(MedMix { separation, ..MedMix::default() })[0];
        assert_eq!([-4, -1, 0, 1, 4].map(first), [[1.0, 0.5], [1.0, 0.0625], [1.0, 0.0], [1.0, -0.0625], [1.0, -0.5]]);
        assert_eq!(mixed(MedMix { stereo: true, ..MedMix::default() })[0], [0.0, 1.0]);
    }

    #[test]
    fn a_command_changes_both() {
        let mut effects = Effects::new(&MedMix { echo_depth: 3, separation: 1, ..MedMix::default() });
        let mut after = |parameter: u8| {
            effects.set(parameter);
            (effects.now.echo_depth, effects.now.separation)
        };
        assert_eq!([0xE1, 0xE6, 0xE7, 0xDC, 0xD4, 0xD5].map(&mut after), [(6, 1), (1, 1), (1, 1), (1, -4), (1, 4), (1, 4)]);
    }
}
