//! ChibiTracker's own playback, where its songs heard something other than
//! Impulse Tracker's: the player it was made with is its own, and only its
//! file format is Impulse Tracker's. (Read from its source.)

use super::Player;
use super::voice::{EnvelopeCursor, Voice};
use crate::module::{Envelope, Format, Module, NOTE_MAX, NOTE_NONE, Sample};
use crate::tables::OCTAVE_PERIODS;

/// Whether ChibiTracker saved the song.
pub(super) fn made(module: &Module) -> bool {
    module.format == Format::It && module.tracker == "ChibiTracker"
}

/// A key's period: with linear slides 768 to the octave, the same for every
/// sample, and falling as the pitch rises; without, an Amiga one in quarters
/// for the sample's own rate.
pub(super) fn note_period(key: i32, c5_speed: u32, linear: bool) -> i32 {
    if linear {
        return 9216 - key * 64;
    }
    let base = (OCTAVE_PERIODS[(key % 12) as usize] as u64) << 4;
    ((8363 * base >> (key / 12)) / u64::from((c5_speed >> 1).max(1))).clamp(1, 1 << 30) as i32
}

/// The rate a sample plays at for a period, which the player holds between
/// 40 and 50000. It works in whole numbers: the period's frequency, then that
/// against C-5's in 256ths of middle C's hertz, each with the remainder
/// dropped, which is heard on the lowest notes.
pub(super) fn frequency(period: f64, c5_speed: u32, linear: bool) -> f64 {
    const MIDDLE_C: u64 = 66_976;
    let whole = |period: u64| {
        if linear {
            let step = (535_232.0 * (-((period % 768) as f64) / 768.0).exp2()) as u64;
            let octave = (period / 768) as i64 - 2;
            if octave > 0 { step >> octave.min(63) } else { step << -octave }
        } else {
            8363 * 1712 / period.max(1)
        }
    };
    let c5 = whole(note_period(60, c5_speed, linear) as u64).max(1);
    let played = whole(period.clamp(40.0, 50_000.0) as u64) * MIDDLE_C / c5;
    f64::from(c5_speed) * played as f64 / MIDDLE_C as f64
}

/// What a `Dxy` of its does as the row starts. Only `xF` and `Fy` act then:
/// `D0F` and `DF0`, which Impulse Tracker also slides at once, are plain
/// slides to it and wait for the second tick.
pub(super) fn first_tick_slide(parameter: u8) -> i32 {
    let (up, down) = ((parameter >> 4) as i32, (parameter & 15) as i32);
    match (up, down) {
        (0, _) | (_, 0) => 0,
        (_, 15) => up,
        (15, _) => -down,
        _ => 0,
    }
}

/// One tick of `Nxy`, which slides the channel volume on every tick,
/// the first included, unless it is one of the fine forms.
pub(super) fn channel_slide(parameter: u8, first_tick: bool) -> i32 {
    let (up, down) = ((parameter >> 4) as i32, (parameter & 15) as i32);
    match (up, down) {
        (0, _) => -down,
        (_, 0) => up,
        (15, _) if first_tick => -down,
        (_, 15) if first_tick => up,
        _ => 0,
    }
}

/// Its sine, half a turn of 32 steps.
const SINE: [u8; 32] = [
    0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253, 255, 253, 250, 244, 235, 224, 212, 197, 180, 161,
    141, 120, 97, 74, 49, 24,
];

/// How far a tick of vibrato bends the pitch, down positive, in the units
/// slides use. The wave is read at `position` before it moves on, and its
/// sign is that of the position taken as a signed byte.
pub(super) fn vibrato(position: u8, waveform: u8, depth: u8, old_effects: bool, fine: bool, random: &mut u32) -> i32 {
    let signed = position as i8;
    let step = (position >> 2) & 31;
    let wave = match waveform {
        1 => 255,
        2 => {
            let ramp = step << 3;
            if signed < 0 { 255 - ramp as i32 } else { ramp as i32 }
        }
        3 => {
            *random = random.wrapping_mul(0x41C6_4E6D).wrapping_add(0x3039);
            (*random >> 16) as i32 & 255
        }
        _ => SINE[step as usize] as i32,
    };
    let size = (wave * depth as i32) >> if old_effects { 7 } else { 8 };
    let size = if fine { size } else { size << 2 };
    // (Its periods grow as the pitch falls.)
    if signed < 0 { -size } else { size }
}

/// The cutoff a note is filtered at, on Impulse Tracker's scale, or `None`
/// for no filter. It keeps a cutoff as twice the file's number, with 255 for
/// none set, so an instrument's own 127 does filter, as a filter envelope on
/// a note with no cutoff does; `envelope` is that envelope's value.
pub(super) fn cutoff(set: u8, instrument_asks_127: bool, envelope: Option<u32>) -> Option<u8> {
    let full = match set {
        127.. if instrument_asks_127 => 254,
        127.. => 255,
        _ => u32::from(set) * 2,
    };
    let heard = match envelope {
        Some(value) => (full * (value * 255 / 64) / 255).min(254),
        None => full,
    };
    (heard < 255).then_some((heard >> 1) as u8)
}

/// An instrument's random variation of a note: what to take from its volume,
/// in sixty-fourths, and add to its panning. `volume` is a percentage and
/// `pan` a quarter of the reach; `draws` are random, -128..128.
pub(super) fn swings(volume: u8, pan: u8, draws: [i32; 2]) -> (i32, i32) {
    let [a, b] = draws.map(|draw| draw.unsigned_abs() as i32);
    let quieter = if volume == 0 { 0 } else { -((a % i32::from(volume) * 64 + 50) / 100) };
    let shift = if pan == 0 { 0 } else { b % (i32::from(pan) * 4) };
    (quieter, if draws[1] < 0 { -shift } else { shift })
}

/// A tick of an envelope: its value, a whole number, and whether it has
/// run out. It runs out as its last point is read, not the tick after.
pub(super) fn step_envelope(cursor: &mut EnvelopeCursor, envelope: &Envelope, released: bool) -> (f32, bool) {
    let points = &envelope.points;
    let Some(last) = points.last() else { return (64.0, true) };
    let tick = cursor.tick;
    let value = match points.iter().position(|point| point.tick >= tick) {
        Some(0) => points[0].value as i32,
        Some(at) => {
            let (a, b) = (points[at - 1], points[at]);
            let rise = (tick - a.tick) as i32 * (b.value as i32 - a.value as i32);
            a.value as i32 + rise / (b.tick - a.tick).max(1) as i32
        }
        None => last.value as i32,
    };
    let looped = match (envelope.sustain, envelope.loop_) {
        (Some(sustain), _) if !released => Some(sustain),
        (_, loop_) => loop_,
    };
    let mut next = tick.saturating_add(1);
    if let Some((start, end)) = looped
        && let (Some(start), Some(end)) = (points.get(start as usize), points.get(end as usize))
        && next > end.tick
    {
        next = start.tick;
    }
    cursor.ended = next > last.tick;
    cursor.tick = next.min(last.tick);
    (value as f32, cursor.ended)
}

/// A tick of a sample's automatic vibrato, as a slide up in sixty-fourths
/// of a semitone. It has Impulse Tracker's speed and sweep the other way
/// about: the depth grows by the speed, and the wave moves on by the sweep,
/// after it is read.
pub(super) fn auto_vibrato(voice: &mut Voice, sample: &Sample) -> i32 {
    let vibrato = sample.vibrato;
    let full = (vibrato.depth as u32) << 8;
    let position = voice.vibrato_position;
    let shifted = position.wrapping_add(128) as i32 >> 1;
    let wave = match vibrato.waveform {
        _ if vibrato.depth == 0 => 0,
        1 => 63 - shifted,
        2 => if position < 128 { 64 } else { -64 },
        // (Its "random" is a rising ramp.)
        3 => shifted - 64,
        _ => {
            let size = (64.0 * (f64::from(position & 127) * std::f64::consts::PI / 128.0).sin()) as i32;
            if position < 128 { size } else { -size }
        }
    };
    // (`rate` is what Impulse Tracker's files call speed, `sweep` rate.)
    if voice.vibrato_depth >> 8 < vibrato.depth as u32 {
        voice.vibrato_depth += vibrato.rate as u32;
    } else {
        voice.vibrato_depth = full;
    }
    voice.vibrato_position = position.wrapping_add(vibrato.sweep);
    // (Halved for linear slides; the file's periods rise as pitch falls.)
    (wave * voice.vibrato_depth as i32) >> 17
}

impl Player {
    /// The random part of a started instrument's volume and panning, which
    /// lasts until the next instrument.
    pub(super) fn vary_chibi(&mut self, module: &Module, channel: usize) {
        let draws = [(); 2].map(|_| crate::tables::impulse_random(&mut self.impulse_seed) as i8 as i32);
        let state = &mut self.channels[channel];
        let voice = &mut self.voices[channel];
        let Some(definition) = module.instruments.get(voice.instrument.wrapping_sub(1)) else { return };
        let (quieter, shift) = swings(definition.volume_swing, definition.pan_swing, draws);
        voice.volume_swing = quieter;
        // (The offset is the voice's, so the next note starts clean.)
        if !state.surround {
            voice.pan_offset += shift;
        }
    }

    /// A tick of `Hxy`, `Uxy` or the volume column's vibrato. A note starts
    /// the wave again, and it rests on the first tick only under "old
    /// effects".
    pub(super) fn vibrato_chibi(&mut self, module: &Module, channel: usize) {
        let first_tick = self.tick == 0;
        let state = &mut self.channels[channel];
        // (It moves whether or not anything sounds, once a note has played.)
        if state.last_note == 0 {
            return;
        }
        if first_tick && state.cell.note != NOTE_NONE && state.cell.note <= NOTE_MAX {
            state.vibrato_position = 0;
        }
        let fine = matches!(state.fx, super::effects::Fx::FineVibrato(_));
        state.vibrato_delta = vibrato(
            state.vibrato_position,
            state.vibrato_wave,
            state.vibrato_depth / 4,
            module.old_effects,
            fine,
            &mut self.impulse_seed,
        );
        if !(module.old_effects && first_tick) {
            state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed.wrapping_mul(4));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slides_by_fifteen_wait_for_the_second_tick() {
        assert_eq!(first_tick_slide(0x0F), 0);
        assert_eq!(first_tick_slide(0xF0), 0);
        assert_eq!(first_tick_slide(0x3F), 3);
        assert_eq!(first_tick_slide(0xF3), -3);
        assert_eq!(first_tick_slide(0xFF), 15);
    }

    #[test]
    fn channel_slides_run_on_the_first_tick() {
        assert_eq!(channel_slide(0x03, true), -3);
        assert_eq!(channel_slide(0x30, false), 3);
        assert_eq!(channel_slide(0xF2, true), -2);
        assert_eq!(channel_slide(0xF2, false), 0);
    }

    #[test]
    fn envelopes_count_in_whole_numbers_and_end_on_their_last_point() {
        use crate::module::EnvelopePoint;
        let envelope = Envelope {
            enabled: true,
            points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 11, value: 0 }],
            ..Envelope::default()
        };
        let mut cursor = EnvelopeCursor::default();
        assert_eq!(step_envelope(&mut cursor, &envelope, false), (64.0, false));
        // (64 - 64/11: the fraction is dropped from the step, not the sum.)
        assert_eq!(step_envelope(&mut cursor, &envelope, false), (59.0, false));
        cursor.tick = 11;
        assert_eq!(step_envelope(&mut cursor, &envelope, false), (0.0, true));
    }

    #[test]
    fn automatic_vibrato_sweeps_by_the_speed_and_moves_by_the_sweep() {
        let mut sample = Sample::default();
        sample.vibrato = crate::module::AutoVibrato { waveform: 0, sweep: 64, depth: 11, rate: 24 };
        let mut voice = Voice::default();
        assert_eq!(auto_vibrato(&mut voice, &sample), 0);
        assert_eq!((voice.vibrato_position, voice.vibrato_depth), (64, 24));
        voice.vibrato_depth = (11 << 8) - 24;
        assert_eq!(auto_vibrato(&mut voice, &sample), (64 * (11 << 8)) >> 17);
    }

    #[test]
    fn a_cutoff_of_127_filters_only_where_an_instrument_or_envelope_asks() {
        assert_eq!(cutoff(127, false, None), None);
        assert_eq!(cutoff(127, true, None), Some(127));
        assert_eq!(cutoff(127, false, Some(64)), Some(127));
        assert_eq!(cutoff(100, false, None), Some(100));
        assert_eq!(cutoff(100, false, Some(32)), Some(49));
    }

    #[test]
    fn random_volume_only_falls() {
        assert_eq!(swings(0, 0, [-128, 127]), (0, 0));
        assert_eq!(swings(50, 4, [99, -15]), (-31, -15));
        assert_eq!(swings(50, 4, [-99, 16]), (-31, 0));
    }

    #[test]
    fn vibrato_is_read_before_it_moves() {
        let mut random = 0;
        // Nothing at the start, and down in pitch for the first half turn.
        assert_eq!(vibrato(0, 0, 8, false, false, &mut random), 0);
        assert_eq!(vibrato(64, 0, 8, false, false, &mut random), 28);
        assert_eq!(vibrato(192, 0, 8, false, false, &mut random), -28);
        assert_eq!(vibrato(64, 0, 8, true, true, &mut random), 15);
    }
}
