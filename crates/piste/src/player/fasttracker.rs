//! FastTracker 2's way with an XM file: what the note, instrument and
//! volume columns of a cell do, its effects tick by tick, and its
//! envelopes.
//!
//! A FastTracker channel is one voice that is never let go of. Its
//! envelopes, its fade and its key belong to the channel, not to the note:
//! an instrument number starts them over, a note on its own does not.
//! Notes are numbered as in the patterns; a sample's relative note is
//! added to them, and the sum has a range of its own.

use super::effects::{Fx, decode};
use super::voice::{EnvelopeCursor, Voice};
use super::{Player, recall};
use crate::mixer::{FRAC_BITS, Gains};
use crate::module::{Cell, Envelope, Format, Instrument, Module, NOTE_OFF, PanLaw, VolCmd};
use crate::quirks::{Quirk, Quirks};
use crate::song::Song;
use crate::tables::{fasttracker_amiga_period, fasttracker_period, modplug_waveform};

/// The lowest and highest notes FastTracker plays, counted in pattern
/// notes once the sample's relative note is added: its C-0 to A#9.
const LOWEST: i32 = 12;
const HIGHEST: i32 = 131;
/// The highest period a downward slide reaches.
const LONGEST_PERIOD: i32 = 31999;
/// Where an arpeggio's place in FastTracker's period table (sixteen to a
/// note, finetune included) runs off its top.
const ARPEGGIO_TOP: i32 = 8 * 12 * 16 + 14;

/// What a FastTracker channel keeps beyond the shared state.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct State {
    /// The relative note of the sample the channel last took up.
    transpose: i8,
    /// Tone portamento's speed (the volume column's can exceed a byte).
    glide_speed: u16,
    /// The glide has come up to its note from below, and from now on is
    /// treated as coming down to it.
    glide_arrived: bool,
    /// The song plays by FastTracker 2's rules to the letter.
    exact: bool,
    /// FastTracker 2: which way glides move, settled when the glide's
    /// note comes (0 nowhere, 1 to longer periods, 2 to shorter).
    glide_way: u8,
    /// A tone portamento has run since the note began.
    glided: bool,
    /// Glides move in semitones (`E3x`).
    glissando: bool,
    /// This row has a vibrato, a tremolo, a tremor.
    vibrato: bool,
    tremolo: bool,
    tremor_row: bool,
    /// This row's arpeggio, 0 for none.
    arpeggio: u8,
    /// FastTracker: the vibrato's last bend, which the pitch keeps after
    /// the vibrato stops moving it, and the period it bent. It goes when a
    /// row without `4xy` or `6xy` follows one with them, after an
    /// arpeggio, or when the period is set anew.
    held_vibrato: i32,
    held_base: i32,
    /// Tremor: the ticks left in its phase, 0x80 once it has run, 0x40
    /// while it sounds, 0x20 when an instrument number has stopped it.
    tremor: u8,
    /// This tick set the volume outright (a note, an instrument number,
    /// `Cxx`, the volume column, a cut, tremor), which FastTracker ramps
    /// to in 5 ms rather than over the whole tick.
    pub(super) quick: bool,
    /// The global volume this channel's voice was last given. FastTracker
    /// 2 hands a voice its volume only on a tick that touched it, so a
    /// change of global volume reaches a channel when its own volume next
    /// changes (or at once, for the channels after the one changing it).
    pub(super) global: Option<i32>,
    /// The volume and panning of the sample the last note started with,
    /// which an instrument number on its own brings back in FastTracker 2
    /// (none yet: silence, centred).
    old: Option<(i32, i32)>,
    /// FastTracker 2: the last note started without a glide, 0 for none,
    /// which `E9x`, `Rxy` and a delay with no note start again. One that
    /// was out of range counts too, and starts nothing then either.
    last: u8,
    /// The delayed note that came due last did start.
    started: bool,
    /// The volume the voice still has, when the channel's was changed on
    /// a tick that never touched the voice.
    pub(super) held: Option<i32>,
    /// FastTracker 2: the panning the voice still has, likewise. A delayed
    /// one in the volume column reaches the voice only if a note starts
    /// with it, or an instrument number or a panning envelope is there.
    pub(super) held_pan: Option<i32>,
    /// Whether the pitch slides wrap round as FastTracker 2's do.
    pub(super) wraps: bool,
    /// FastTracker 2: what a tremolo or tremor last added to the volume,
    /// which stays until something sets the volume, and the volume it was
    /// added to.
    held_tremolo: i32,
    tremolo_base: i32,
    /// FastTracker 2: the period that is heard, apart from the channel's
    /// own. Whatever last moved the pitch set it: a slide to the channel's,
    /// a vibrato or an arpeggio to somewhere near.
    heard: i32,
}

/// Whether the song plays by FastTracker 2's rules to the letter, rather
/// than as OpenMPT or ModPlug Tracker, which made it, understood them.
pub(super) fn exactly(module: &Module) -> bool {
    module.in_fasttracker() && !module.by_modplug() && !module.by_openmpt()
}

/// Whether FastTracker 2 itself saved the song, as far as the file shows:
/// other trackers' XMs play by its rules too, but not by every last one.
pub(super) fn own(module: &Module) -> bool {
    let signed = || module.tracker.get(..11).is_some_and(|name| name.eq_ignore_ascii_case("FastTracker"));
    exactly(module) && (module.type_name != "xm" || (module.pan_law == PanLaw::EqualPower && signed()))
}

/// Half a wave of FastTracker's vibrato and tremolo.
const SINE: [u8; 32] =
    [0, 24, 49, 74, 97, 120, 141, 161, 180, 197, 212, 224, 235, 244, 250, 253, 255, 253, 250, 244, 235, 224, 212, 197, 180, 161, 141, 120, 97, 74, 49, 24];

fn is_note(note: u8) -> bool {
    (1..=120).contains(&note)
}

impl Player {
    /// Whether FastTracker 2 would hand channel `channel`'s voice a new
    /// volume this tick: a note, an instrument number or a volume effect
    /// ran, or an envelope or fade-out is moving it.
    pub(super) fn fasttracker_touched(&self, song: &Song, channel: usize) -> bool {
        let module = &song.module;
        let state = &self.channels[channel];
        let voice = &self.voices[channel];
        let first = self.tick == 0;
        let cell = state.cell;
        let delayed = state.delay != 0;
        let note_tick = if delayed { self.tick == state.delay } else { first };
        let exact = !module.by_modplug();
        let enveloped =
            definition(module, state.instrument).is_some_and(|instrument| instrument.volume_envelope.enabled);
        if exact && delayed && note_tick && is_note(state.ft.last) && cell.note != NOTE_OFF {
            // A delayed note that could not start leaves the voice at its
            // old volume, whatever the volume column says.
            return state.ft.started || cell.instrument != 0 || (voice.active && (enveloped || voice.key_off || voice.fading));
        }
        if note_tick && cell.note != 0 {
            return true;
        }
        self.fasttracker_sets_volume(module, channel)
            || matches!(state.fx, Fx::NoteCut(p) | Fx::KeyOff(p) if self.tick == p as u32)
            || (voice.active && (enveloped || voice.key_off || voice.fading))
    }

    /// Whether this tick's cell sets channel `channel`'s volume outright,
    /// which in FastTracker 2 also undoes a tremor's silence until the
    /// tremor next moves.
    fn fasttracker_sets_volume(&self, module: &Module, channel: usize) -> bool {
        let state = &self.channels[channel];
        let first = self.tick == 0;
        let cell = state.cell;
        let delayed = state.delay != 0;
        let note_tick = if delayed { self.tick == state.delay } else { first };
        if note_tick && cell.instrument != 0 {
            return true;
        }
        let column = match cell.vol_cmd {
            // FastTracker 2 never gets to a fine slide beside a delay.
            VolCmd::FineUp | VolCmd::FineDown if delayed && exactly(module) => false,
            VolCmd::Volume | VolCmd::FineUp | VolCmd::FineDown => note_tick,
            VolCmd::SlideUp | VolCmd::SlideDown => !first,
            _ => false,
        };
        let effect = match state.fx {
            Fx::SetVolume(_) | Fx::FineVolUp(_) | Fx::FineVolDown(_) => first,
            Fx::VolSlide(_) | Fx::TonePortaVol(_) | Fx::VibratoVol(_) | Fx::Tremolo(_) | Fx::Tremor(_) => !first,
            _ => false,
        };
        column || effect
    }
}

/// The instrument whose fade-out speed FastTracker 2 takes up as the
/// envelopes start over (ModPlug Tracker kept to the playing one's).
fn fade_from(module: &Module, number: usize) -> Option<&Instrument> {
    definition(module, number).filter(|_| !module.by_modplug())
}

pub(super) fn definition(module: &Module, number: usize) -> Option<&Instrument> {
    number.checked_sub(1).and_then(|index| module.instruments.get(index))
}

/// The sample (its index) an instrument plays a note with.
fn keyed(module: &Module, instrument: &Instrument, note: u8) -> Option<usize> {
    let (_, number) = *instrument.keymap.get((note as usize).checked_sub(1)?)?;
    (number != 0 && number as usize <= module.samples.len()).then(|| number as usize - 1)
}

/// The period of a note: `real` counts semitones from FastTracker's C-0,
/// and finetune in 128ths of a semitone.
#[cfg(test)]
fn period_of(linear: bool, real: i32, finetune: i32) -> i32 {
    period_in(linear, real, finetune, false)
}

/// The same, from FastTracker 2's own Amiga table when `exact`.
fn period_in(linear: bool, real: i32, finetune: i32, exact: bool) -> i32 {
    let real = real.max(0);
    if linear {
        (7680 - real * 64 - finetune / 2).max(1)
    } else if exact {
        fasttracker_amiga_period(real, finetune).max(1)
    } else {
        fasttracker_period(real, finetune).max(1)
    }
}

/// A sample's finetune as the channel takes it up.
fn finetune_of(sample: &crate::module::Sample, quirks: Quirks) -> i8 {
    if quirks.has(Quirk::FinetuneEighths) { sample.finetune & !7 } else { sample.finetune }
}

/// The pattern note nearest a period: the note an arpeggio or a glissando
/// takes the channel to be playing.
fn note_of(linear: bool, period: i32, finetune: i32, exact: bool) -> i32 {
    // The lowest note no longer than the period, judged half a semitone up.
    let (mut low, mut count) = (1, 120);
    while count > 0 {
        let step = count / 2;
        let middle = low + step;
        if period_in(linear, middle - 13, finetune + 64, exact) > period {
            low = middle + 1;
            count -= step + 1;
        } else {
            count = step;
        }
    }
    low
}

/// An entry of FastTracker 2's own table of periods: sixteenths of a
/// semitone from C-0, which is at 16.
fn entry(linear: bool, index: i32) -> i32 {
    if linear { 7744 - 4 * index } else { crate::tables::fasttracker_amiga_period(0, (index - 16) * 8) }
}

/// The period of the note nearest `period`, `up` semitones higher, as
/// FastTracker 2 itself looks for it: only up to its B-7, half a note out at
/// the ends of its table, and at the table's last entries for any arpeggio
/// that would pass them.
fn nearest_period(linear: bool, period: i32, finetune: i32, up: i32) -> i32 {
    let entry = |index| entry(linear, index);
    let fine = (finetune >> 3) + 16;
    let (mut low, mut high) = (0, 8 * 12 * 16);
    for _ in 0..8 {
        let middle = ((low + high) >> 1) & !15;
        if period >= entry((middle + fine - 8).max(0)) {
            high = middle;
        } else {
            low = middle;
        }
    }
    let index = low + fine + up * 16;
    entry(if index >= ARPEGGIO_TOP { ARPEGGIO_TOP + 1 } else { index })
}

/// The frequency of a period as FastTracker works it out: the linear
/// table gives a frequency in its top octave in steps of a sixteenth of a
/// hertz, which is halved for each octave down; Amiga periods divide a
/// clock, the remainder dropped. Only FastTracker's own files (and MO3's
/// copies of them) count this way.
pub(super) fn frequency(module: &Module, period: f64, quirks: Quirks, rate: u32) -> Option<f64> {
    if !module.in_fasttracker() {
        return None;
    }
    // FastTracker's periods are whole and sixteen bits wide.
    let period = (period.max(0.0) as u32) & 0xFFFF;
    if module.linear_slides && quirks.has(Quirk::FrequencyWraps) && !module.by_modplug() {
        // FastTracker 2 itself counts down from the top of its range in
        // sixteen bits, so a period past the bottom wraps right round and
        // shifts the pitch away to next to nothing.
        if period == 0 {
            return Some(0.0);
        }
        // It steps through a sample by a whole number of 65536ths at its
        // mixing rate, which counts for a lot this far down.
        let inverse = 9216u16.wrapping_sub(period as u16) as u32;
        let shift = 14u32.wrapping_sub(inverse / 768) & 31;
        let rate = rate.max(1) as f64;
        let log = (16_777_216.0 * ((inverse % 768) as f64 / 768.0).exp2()).round() as i64;
        let factor = (256.0 * 65536.0 / rate * 8363.0).round() as i64;
        let delta = ((log * factor) >> 24) >> shift;
        return Some(delta as f64 * rate / 65536.0);
    }
    if !module.linear_slides && exactly(module) {
        // The same for Amiga periods: one division, and none by nothing.
        let rate = rate.max(1) as f64;
        let factor = (65536.0 / rate * (8363.0 * 1712.0)).round() as u64;
        return Some(factor.checked_div(period as u64).unwrap_or(0) as f64 * rate / 65536.0);
    }
    let sixteenths = if module.linear_slides {
        let octave = if quirks.has(Quirk::FrequencyWraps) {
            // Past the lowest octave the shift wraps round, and the pitch
            // jumps about.
            14u32.wrapping_sub((9216 + 767u32).wrapping_sub(period) / 768) & 0x1F
        } else if period > 29 * 768 {
            return Some(0.0);
        } else {
            period / 768 + 2
        };
        // The table: 8363 Hz times 64, down an octave over 768 steps.
        let step = (535_232.0 * (-((period % 768) as f64) / 768.0).exp2()) as u64;
        (step << 6) >> octave
    } else {
        (8363 * 1712 * 16) / period.max(1) as u64
    };
    Some(sixteenths as f64 / 16.0)
}

/// An envelope's value at a tick. Where points share a tick, the first of
/// them counts.
fn value_at(envelope: &Envelope, tick: u16) -> f32 {
    let points = &envelope.points;
    let Some(last) = points.last() else { return 0.0 };
    let Some(index) = points.iter().position(|point| tick <= point.tick) else { return last.value as f32 };
    let b = points[index];
    if tick >= b.tick || index == 0 {
        return b.value as f32;
    }
    let a = points[index - 1];
    if b.tick <= a.tick || tick <= a.tick {
        return a.value as f32;
    }
    a.value as f32 + (b.value as f32 - a.value as f32) * (tick - a.tick) as f32 / (b.tick - a.tick) as f32
}

/// Moves an envelope on a tick. Returns whether it ran off its end, and
/// whether it is being held at its sustain point.
fn advance(cursor: &mut EnvelopeCursor, envelope: &Envelope, released: bool) -> (bool, bool) {
    let points = &envelope.points;
    let Some(last) = points.last() else { return (false, false) };
    let tick_of = |index: u8| points.get(index as usize).map_or(last.tick, |point| point.tick);
    let mut position = cursor.tick.saturating_add(1);
    if let Some((start, end)) = envelope.loop_ {
        // A released key leaves a loop that ends on the sustain point.
        let escapes = released && envelope.sustain == Some((end, end));
        if position == tick_of(end) && !escapes {
            position = tick_of(start);
        }
    }
    let (mut ended, mut held) = (false, false);
    match envelope.sustain {
        Some((_, point)) if !released => {
            if position == tick_of(point).saturating_add(1) {
                position = tick_of(point);
                held = true;
            }
        }
        _ => {
            if position > last.tick {
                position = last.tick;
                ended = true;
            }
        }
    }
    cursor.tick = position;
    (ended, held)
}

/// FastTracker 2's envelope as it runs one: a tick count that must land
/// exactly on a point's tick for anything to happen there, and between
/// points a value in 8.8 fixed point stepped by a whole delta. A voice that
/// takes up another instrument without starting its envelopes over carries
/// the old value and step on until the count lands on one of the new
/// envelope's points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ft2Envelope {
    count: u16,
    point: u8,
    value: i16,
    step: i16,
}

impl Ft2Envelope {
    fn restart(&mut self) {
        self.count = u16::MAX;
        self.point = 0;
    }

    fn point(envelope: &Envelope, index: u8) -> (u16, i16) {
        envelope.points.get(index as usize).map_or((0, 0), |point| (point.tick, point.value as i16))
    }

    /// The key is released: a count past the point it is heading for is
    /// pulled back to just before it.
    fn release(&mut self, envelope: &Envelope) {
        let (tick, _) = Self::point(envelope, self.point);
        if self.count >= tick {
            self.count = tick.wrapping_sub(1);
        }
    }

    /// `Lxx`: puts the envelope at tick `position`, its value and step
    /// worked out as FastTracker 2 does.
    fn set_position(&mut self, envelope: &Envelope, position: u8) {
        self.count = (position as u16).wrapping_sub(1);
        let count = envelope.points.len() as i32;
        let at = |index: i32| Self::point(envelope, index.clamp(0, u8::MAX as i32) as u8);
        let mut point = 0i32;
        let mut update = true;
        let mut tick = position as i16;
        if count > 1 {
            point += 1;
            for _ in 0..count - 1 {
                if tick < at(point).0 as i16 {
                    point -= 1;
                    tick -= at(point).0 as i16;
                    if tick == 0 {
                        update = false;
                        break;
                    }
                    let ((x0, y0), (x1, y1)) = (at(point), at(point + 1));
                    let width = x1 as i16 - x0 as i16;
                    if width <= 0 {
                        update = true;
                        break;
                    }
                    let rise = (y1 - y0) as i8 as i32;
                    self.step = ((rise << 8) / width as i32) as i16;
                    self.value = (y0 << 8).wrapping_add((self.step as i32 * (tick as i32 - 1)) as i16);
                    point += 1;
                    update = false;
                    break;
                }
                point += 1;
            }
            if update {
                point -= 1;
            }
        }
        if update {
            self.step = 0;
            self.value = at(point).1 << 8;
        }
        if point >= count {
            point = (count - 1).max(0);
        }
        self.point = point as u8;
    }

    /// One tick: the envelope's value now, in 8.8 fixed point (0..=64).
    fn step(&mut self, envelope: &Envelope, held: bool) -> i32 {
        let mut point = self.point;
        let mut value = 0i16;
        let mut interpolated = false;
        self.count = self.count.wrapping_add(1);
        if self.count == Self::point(envelope, point).0 {
            self.value = Self::point(envelope, point).1 << 8;
            point += 1;
            if let Some((start, end)) = envelope.loop_ {
                point -= 1;
                let sustain = envelope.sustain.map(|(sustain, _)| sustain);
                if point == end && (sustain != Some(point) || held) {
                    point = start;
                    let (tick, level) = Self::point(envelope, point);
                    self.count = tick;
                    self.value = level << 8;
                }
                point += 1;
            }
            if (point as usize) < envelope.points.len() {
                let stops = held && envelope.sustain.is_some_and(|(sustain, _)| point - 1 == sustain);
                if stops {
                    self.step = 0;
                } else {
                    self.point = point;
                    let (x0, y0) = Self::point(envelope, point - 1);
                    let (x1, y1) = Self::point(envelope, point);
                    let width = x1 as i16 - x0 as i16;
                    if width > 0 {
                        let rise = (y1 - y0) as i8 as i32;
                        self.step = ((rise << 8) / width as i32) as i16;
                        value = self.value;
                        interpolated = true;
                    } else {
                        self.step = 0;
                    }
                }
            } else {
                self.step = 0;
            }
        }
        if !interpolated {
            self.value = self.value.wrapping_add(self.step);
            value = self.value;
            // (FastTracker 2 tests the high byte unsigned.)
            let high = (value >> 8) as u8;
            if high > 64 {
                value = if high <= 160 { 64 * 256 } else { 0 };
                self.step = 0;
            }
        }
        value as i32
    }
}

impl Voice {
    /// What a FastTracker channel starts with: its fade whole, its
    /// panning envelope free to move. (In FastTracker 2 the first
    /// instrument number, not the first note, makes the fade whole.)
    pub(super) fn prime_fasttracker(&mut self, module: &Module) {
        self.fade = if exactly(module) { 0 } else { 65536 };
        self.vibrato_step = exactly(module).then_some(0);
        self.panning_envelope_on = true;
    }

    /// Starts the envelopes over. FastTracker 2 takes the fade-out speed
    /// from `instrument` here, and keeps it whatever instrument the voice
    /// goes on to play.
    pub(super) fn restart_envelopes(&mut self, instrument: Option<&Instrument>) {
        self.volume_envelope = EnvelopeCursor::default();
        self.panning_envelope = EnvelopeCursor::default();
        self.fade_step = instrument.map(|instrument| instrument.fadeout);
        // (FastTracker 2's placeholder for a missing instrument has no
        // envelopes to start over.)
        if instrument.is_some_and(|instrument| instrument.volume_envelope.enabled) {
            self.ft2_volume.restart();
        }
        if instrument.is_some_and(|instrument| instrument.panning_envelope.enabled) {
            self.ft2_panning.restart();
        }
    }

    fn restart_auto_vibrato(&mut self, module: &Module) {
        (self.vibrato_depth, self.vibrato_swept, self.vibrato_position) = match exactly(module) {
            false => (0, false, 0),
            true => {
                // FastTracker 2 lets the last instrument's stand for one
                // with none.
                let vibrato = definition(module, self.instrument).and_then(|instrument| {
                    let keyed = instrument.keymap.iter().filter_map(|&(_, sample)| module.samples.get((sample as usize).checked_sub(1)?));
                    keyed.map(|sample| sample.vibrato).find(|vibrato| vibrato.depth != 0)
                });
                let Some(vibrato) = vibrato else { return };
                let full = (vibrato.depth as u32) << 8;
                let step = full.checked_div(vibrato.sweep as u32);
                self.vibrato_step = Some(step.unwrap_or(0));
                (if step.is_some() { 0 } else { full }, false, 0)
            }
        };
    }

    /// This tick's volume (0.0..=1.0) and panning (-32..=32) from a
    /// FastTracker instrument's envelopes, which then move on a tick; the
    /// fade-out takes its step between the two, when the note is
    /// `sounding`.
    pub(super) fn fasttracker_envelopes(
        &mut self,
        instrument: &Instrument,
        sounding: bool,
        quirks: Quirks,
        exact: bool,
    ) -> (f32, i32) {
        let runs = |envelope: &Envelope| envelope.enabled && !envelope.points.is_empty();
        if exact {
            // FastTracker 2's own: the fade first, then the envelopes, the
            // panning returned in 8.8 fixed point from the centre.
            // (Its speed is nothing until an instrument number has set it.)
            if self.fading && sounding {
                self.fade = (self.fade - self.fade_step.unwrap_or(0) as i32).max(0);
            }
            let held = !self.key_off;
            let volume = if instrument.volume_envelope.enabled {
                (self.ft2_volume.step(&instrument.volume_envelope, held) >> 8) as f32 / 64.0
            } else {
                1.0
            };
            let pan = if instrument.panning_envelope.enabled {
                self.ft2_panning.step(&instrument.panning_envelope, held) - 32 * 256
            } else {
                0
            };
            return (volume, pan);
        }
        let (mut volume, mut pan) = (1.0, 0);
        let envelope = &instrument.volume_envelope;
        if runs(envelope) {
            volume = value_at(envelope, self.volume_envelope.tick) / 64.0;
        }
        if self.fading && sounding {
            self.fade = (self.fade - self.fade_step.unwrap_or(instrument.fadeout) as i32).max(0);
        }
        if runs(envelope) {
            let (ended, _) = advance(&mut self.volume_envelope, envelope, self.key_off);
            // The end of the envelope lets a released note fade.
            if ended && self.key_off {
                self.fading = true;
            }
        }
        let envelope = &instrument.panning_envelope;
        if runs(envelope) {
            pan = value_at(envelope, self.panning_envelope.tick).floor() as i32 - 32;
            if self.panning_envelope_on {
                let (_, held) = advance(&mut self.panning_envelope, envelope, self.key_off);
                // FastTracker: a panning envelope that gets to its sustain
                // point with the key still down never leaves it.
                if held && quirks.has(Quirk::PanEnvelopeSticks) {
                    self.panning_envelope_on = false;
                }
            }
        }
        (volume, pan)
    }

    /// Moves on the envelopes of a channel with nothing sounding: they
    /// are the channel's, and a later note finds them where they got to.
    pub(super) fn fasttracker_idle(&mut self, module: &Module, quirks: Quirks) {
        if let Some(instrument) = definition(module, self.instrument) {
            let exact = !module.by_modplug();
            self.fasttracker_envelopes(instrument, false, quirks, exact);
        }
    }
}

impl Player {
    /// Takes a FastTracker channel's cell at the start of a row.
    pub(super) fn fasttracker_row(&mut self, song: &Song, channel: usize, mut cell: Cell) {
        let delays = self.quirks.has(Quirk::DelayedNoteRetriggers);
        // (FastTracker 2 has 128 instruments; a higher number is no number.)
        if cell.instrument > 128 && exactly(&song.module) {
            cell.instrument = 0;
        }
        let state = &mut self.channels[channel];
        state.cell = cell;
        let next = decode(Format::Xm, cell.effect, cell.param);
        let vibrating = |fx: Fx| matches!(fx, Fx::Vibrato(_) | Fx::VibratoVol(_));
        if (vibrating(state.fx) && !vibrating(next)) || matches!(state.fx, Fx::Arpeggio(_)) {
            state.ft.held_vibrato = 0;
            state.ft.heard = state.period;
        }
        state.fx = next;
        state.delay = match state.fx {
            Fx::NoteDelay(ticks) => ticks as u32,
            _ => 0,
        };
        // OpenMPT ignores a panning beside a delayed key-off. FastTracker 2
        // sets it unheard (see `held_pan`).
        if delays && state.delay != 0 && cell.note == NOTE_OFF && cell.vol_cmd == VolCmd::Panning && !exactly(&song.module) {
            state.cell.vol_cmd = VolCmd::None;
        }
        state.ft.vibrato = false;
        state.ft.tremolo = false;
        state.ft.tremor_row = false;
        state.ft.arpeggio = 0;
        // (A delayed number is noted at once, even if its tick never comes.)
        if state.delay != 0 && cell.instrument != 0 && exactly(&song.module) {
            state.waiting_instrument = cell.instrument as usize;
        }
        self.fasttracker_tick(song, channel);
    }

    /// One tick of a FastTracker channel's cell: the first of its row or
    /// any after. A row delay plays the row's later ticks over again, the
    /// count of ticks running on.
    pub(super) fn fasttracker_tick(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let quirks = self.quirks;
        let speed = self.speed.max(1);
        let ticks = self.pass * speed + self.tick;
        let first = ticks == 0;
        self.channels[channel].ft.quick = false;
        let state = &self.channels[channel];
        let cell = state.cell;
        let mut fx = state.fx;
        let delay = state.delay;
        let glide_cell = matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_)) || cell.vol_cmd == VolCmd::TonePorta;

        // The note's tick: a delayed note comes again on every playing of
        // the row, and one delayed past the row's end never comes.
        // (FastTracker 2 plays even an `ED0` again.)
        let again = delay == 0 && fx == Fx::NoteDelay(0) && self.tick == 0 && exactly(module);
        let due = delay < speed && (ticks == delay || ((delay > 0 || again) && self.tick == delay));
        // (FastTracker 2 itself gets to it after the volume column.)
        let last = due && (delay > 0 || !first) && exactly(module);
        if due && !last {
            self.fasttracker_note(song, channel, first);
        }

        // The volume column. Beside a delayed note it sits out the first
        // tick and, with an instrument number or a glide, the note's too.
        let column = delay == 0 || last || (!first && (ticks != delay || (cell.instrument == 0 && cell.vol_cmd != VolCmd::TonePorta)));
        if column {
            // (FastTracker 2's own volume column shares nothing with the
            // slides of the effect column.)
            let remembers = !exactly(module);
            let state = &mut self.channels[channel];
            match cell.vol_cmd {
                VolCmd::TonePorta => {
                    let mut amount = cell.vol as u16 * 16;
                    // FastTracker: beside a `3xx` the glide runs twice a
                    // tick at the volume column's speed, which is the one
                    // remembered; the `3xx`'s own speed counts not at all.
                    let doubled = matches!(fx, Fx::TonePorta(_)) && quirks.has(Quirk::DoubledVolumeGlide);
                    if doubled {
                        fx = Fx::None;
                    }
                    if delay != 0 {
                        amount = 0;
                    }
                    self.fasttracker_glide(module.linear_slides, channel, amount, first);
                    if doubled {
                        self.fasttracker_glide(module.linear_slides, channel, 0, first);
                    }
                }
                // These remember nothing: without a parameter they do nothing.
                VolCmd::SlideUp if cell.vol != 0 => {
                    if remembers {
                        state.mem_vol_slide = cell.vol << 4;
                    }
                    if !first {
                        state.volume = (state.volume + cell.vol as i32).min(64);
                    }
                }
                VolCmd::SlideDown if cell.vol != 0 => {
                    if remembers {
                        state.mem_vol_slide = cell.vol;
                    }
                    if !first {
                        state.volume = (state.volume - cell.vol as i32).max(0);
                    }
                }
                VolCmd::FineUp if cell.vol != 0 => {
                    if remembers {
                        state.mem_fine_vol_up = cell.vol;
                    }
                    if first {
                        state.volume = (state.volume + cell.vol as i32).min(64);
                    }
                }
                VolCmd::FineDown if cell.vol != 0 => {
                    if remembers {
                        state.mem_fine_vol_down = cell.vol;
                    }
                    if first {
                        state.volume = (state.volume - cell.vol as i32).max(0);
                    }
                }
                // FastTracker 2 never gets to it beside a delay.
                VolCmd::VibratoSpeed if delay != 0 && exactly(module) => {}
                // The speed alone starts no vibrato.
                VolCmd::VibratoSpeed if cell.vol != 0 => state.vibrato_speed = cell.vol,
                VolCmd::VibratoDepth => {
                    if cell.vol != 0 {
                        state.vibrato_depth = cell.vol;
                    }
                    state.ft.vibrato = true;
                    if exactly(module) {
                        if !first {
                            state.vibrate();
                        }
                    }
                    // Beside a vibrato in the effect column, FastTracker
                    // moves this one on first, at the speed it had before
                    // the effect sets its own.
                    let doubled = matches!(state.fx, Fx::Vibrato(_) | Fx::VibratoVol(_));
                    if doubled && !first && module.by_openmpt() {
                        state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed);
                    }
                }
                VolCmd::PanSlideLeft if !first => {
                    // FastTracker: a slide left by nothing goes hard left.
                    if cell.vol != 0 {
                        state.pan = (state.pan - cell.vol as i32).max(0);
                    } else if quirks.has(Quirk::PanSlideZero) {
                        state.pan = 0;
                    }
                }
                VolCmd::PanSlideRight if !first => state.pan = (state.pan + cell.vol as i32).min(255),
                _ => {}
            }
        }
        let slides = matches!(cell.vol_cmd, VolCmd::PanSlideLeft | VolCmd::PanSlideRight) && column;
        if (slides || matches!(fx, Fx::PanSlide(_))) && !first
            || first && (matches!(fx, Fx::SetPan(_)) || cell.vol_cmd == VolCmd::Panning && delay == 0)
        {
            self.channels[channel].ft.held_pan = None;
        }
        if last {
            self.fasttracker_note(song, channel, first);
        }

        let state = &mut self.channels[channel];
        state.ft.exact = exactly(module);
        state.ft.wraps = !module.by_modplug() && module.in_fasttracker() && module.type_name != "mo3";
        // (FastTracker 2 counts afresh each time a row delay repeats the row.)
        let within = if exactly(module) { self.tick } else { ticks };
        match fx {
            Fx::SetVolume(p) if first => {
                state.volume = (p as i32).min(64);
                state.ft.quick = true;
            }
            Fx::SetPan(p) if first => state.pan = p as i32,
            Fx::PortaUp(p) => {
                let amount = recall(&mut state.mem_porta_up, p) as i32 * 4;
                if !first {
                    slide_pitch(state, amount);
                }
            }
            Fx::PortaDown(p) => {
                let amount = recall(&mut state.mem_porta_down, p) as i32 * 4;
                if !first {
                    slide_pitch(state, -amount);
                }
            }
            Fx::FinePortaUp(p) => {
                let amount = recall(&mut state.mem_fine_up, p) as i32 * 4;
                if first {
                    slide_pitch(state, amount);
                }
            }
            Fx::FinePortaDown(p) => {
                let amount = recall(&mut state.mem_fine_down, p) as i32 * 4;
                if first {
                    slide_pitch(state, -amount);
                }
            }
            Fx::ExtraFinePortaUp(p) => {
                let amount = recall(&mut state.mem_extra_fine_up, p) as i32;
                if first {
                    slide_pitch(state, amount);
                }
            }
            Fx::ExtraFinePortaDown(p) => {
                let amount = recall(&mut state.mem_extra_fine_down, p) as i32;
                if first {
                    slide_pitch(state, -amount);
                }
            }
            Fx::TonePorta(p) => self.fasttracker_glide(module.linear_slides, channel, p as u16, first),
            Fx::TonePortaVol(p) => {
                slide_volume(state, p, first);
                self.fasttracker_glide(module.linear_slides, channel, 0, first);
            }
            Fx::Vibrato(p) => {
                // (FastTracker takes the parameter up only on the ticks the
                // vibrato moves, after the first.)
                if !first || module.by_modplug() {
                    if p >> 4 != 0 {
                        state.vibrato_speed = p >> 4;
                    }
                    if p & 15 != 0 {
                        state.vibrato_depth = p & 15;
                    }
                }
                state.ft.vibrato = true;
                if !first && exactly(module) {
                    state.vibrate();
                }
            }
            Fx::VibratoVol(p) => {
                slide_volume(state, p, first);
                state.ft.vibrato = true;
                if !first && exactly(module) {
                    state.vibrate();
                }
            }
            Fx::Tremolo(p) => {
                if !first || !exactly(module) {
                    if p >> 4 != 0 {
                        state.tremolo_speed = p >> 4;
                    }
                    if p & 15 != 0 {
                        state.tremolo_depth = p & 15;
                    }
                }
                state.ft.tremolo = true;
            }
            Fx::VolSlide(p) => slide_volume(state, p, first),
            Fx::FineVolUp(p) => {
                let amount = recall(&mut state.mem_fine_vol_up, p) as i32;
                if first {
                    state.volume = (state.volume + amount).min(64);
                }
            }
            Fx::FineVolDown(p) => {
                let amount = recall(&mut state.mem_fine_vol_down, p) as i32;
                if first {
                    state.volume = (state.volume - amount).max(0);
                }
            }
            Fx::GlobalVolSlide(p) => {
                let p = recall(&mut state.mem_global_slide, p);
                if !first {
                    // The high nibble wins; the scale is FastTracker's 0..=64.
                    let step = if p >> 4 != 0 { (p >> 4) as i32 } else { -((p & 15) as i32) };
                    self.global_volume = (self.global_volume + step * 2).clamp(0, 128);
                }
            }
            Fx::PanSlide(p) => {
                let p = recall(&mut state.mem_pan_slide, p);
                if !first {
                    let step = if p >> 4 != 0 { (p >> 4) as i32 } else { -((p & 15) as i32) };
                    state.pan = (state.pan + step).clamp(0, 255);
                }
            }
            Fx::Offset(p) if due && !(glide_cell && delay == 0) => self.fasttracker_offset(song, channel, p),
            Fx::Arpeggio(p) if first => state.ft.arpeggio = p,
            Fx::Glissando(p) => state.ft.glissando = p != 0,
            Fx::VibratoWave(p) => state.vibrato_wave = p & 7,
            Fx::TremoloWave(p) => state.tremolo_wave = p & 7,
            // (FastTracker 2 retunes only a note that starts.)
            Fx::SetFinetune(_)
                if exactly(module) && !(LOWEST..=HIGHEST).contains(&(cell.note as i32 + state.ft.transpose as i32)) => {}
            Fx::SetFinetune(p) if first && is_note(cell.note) => {
                // The note beside it is retuned; its glide target is not.
                state.finetune = ((p as i32 - 8) * 16) as i8;
                if state.period != 0 {
                    state.period = period_in(module.linear_slides, state.note as i32 - 13, state.finetune as i32, self.quirks.has(Quirk::FinetuneEighths));
                    state.ft.heard = state.period;
                }
            }
            Fx::NoteCut(at) if within == at as u32 => {
                state.volume = 0;
                state.ft.quick = true;
            }
            // (`K00` in FastTracker 2 came with the note; and it counts only
            // to 31.)
            Fx::KeyOff(at)
                if if module.by_modplug() {
                    ticks == at as u32
                } else {
                    !first && within == at as u32 & 31
                } =>
            {
                let enveloped =
                    definition(module, state.instrument).is_some_and(|instrument| instrument.volume_envelope.enabled);
                if !enveloped {
                    // With no envelope the key-off silences the note,
                    // unless the cell brings a volume of its own, when it
                    // only starts the fade.
                    if at == 0 && !exactly(module) && (cell.instrument != 0 || cell.vol_cmd != VolCmd::None) {
                        self.voices[channel].fading = true;
                    } else {
                        state.volume = 0;
                        state.ft.quick = true;
                    }
                }
                self.fasttracker_release(song, channel);
            }
            Fx::EnvelopePosition(p) if first => {
                // FastTracker moves the panning envelope too only when the
                // volume envelope has a sustain point.
                let sustained = definition(module, state.instrument)
                    .is_some_and(|instrument| instrument.volume_envelope.sustain.is_some());
                let instrument = definition(module, state.instrument);
                let voice = &mut self.voices[channel];
                voice.volume_envelope.tick = p as u16;
                if sustained || !quirks.has(Quirk::EnvelopePositionNeedsSustain) {
                    voice.panning_envelope.tick = p as u16;
                }
                if let Some(instrument) = instrument {
                    if instrument.volume_envelope.enabled {
                        voice.ft2_volume.set_position(&instrument.volume_envelope, p);
                    }
                    if sustained {
                        voice.ft2_panning.set_position(&instrument.panning_envelope, p);
                    }
                }
            }
            Fx::Retrigger(every) => self.fasttracker_retrigger(song, channel, every as u32, ticks),
            Fx::MultiRetrigger(p) => {
                // Each half of the parameter has its own memory.
                let memory = state.mem_retrigger;
                let p = p | if p & 0xF0 == 0 { memory & 0xF0 } else { 0 } | if p & 0x0F == 0 { memory & 0x0F } else { 0 };
                state.mem_retrigger = p;
                self.fasttracker_multi_retrigger(song, channel, p, first);
            }
            Fx::Tremor(p) if first => {
                recall(&mut state.mem_tremor, p);
                state.ft.tremor |= 0x80;
                state.ft.tremor_row = true;
            }
            // The effects that steer the song are everyone's.
            Fx::Speed(_) | Fx::Tempo(_) | Fx::Jump(_) | Fx::Break(_) | Fx::PatternLoop(_) | Fx::PatternDelay(_) | Fx::GlobalVolume(_)
                if first =>
            {
                self.first_tick(song, channel);
            }
            _ => {}
        }

        self.fasttracker_oscillators(module, channel, first, ticks, speed);
    }

    /// This tick's tremolo, tremor, glissando, arpeggio and vibrato.
    fn fasttracker_oscillators(&mut self, module: &Module, channel: usize, first: bool, ticks: u32, speed: u32) {
        let quirks = self.quirks;
        let linear = module.linear_slides;
        let modplug = module.by_modplug();
        let exact = quirks.has(Quirk::FinetuneEighths);
        let sets_volume = self.fasttracker_sets_volume(module, channel);
        let state = &mut self.channels[channel];
        let cell = state.cell;

        state.tremolo_delta = 0;
        if exactly(module) {
            // FastTracker 2's tremolo sets the volume that is heard, which
            // then stays so until something else sets it.
            // (A key-off does so only with no envelope to release.)
            let enveloped =
                definition(module, state.instrument).is_some_and(|instrument| instrument.volume_envelope.enabled);
            let released = cell.note == NOTE_OFF && ticks % speed == state.delay;
            let cut = match state.fx {
                Fx::NoteCut(p) => ticks % speed == p as u32,
                Fx::KeyOff(p) => (released || ticks % speed == p as u32 & 31) && !enveloped,
                _ => released && !enveloped,
            };
            if sets_volume || cut || state.volume != state.ft.tremolo_base {
                state.ft.held_tremolo = 0;
            }
            if state.ft.tremolo && !first {
                let position = state.tremolo_position & 63;
                let size = match state.tremolo_wave & 3 {
                    0 => SINE[(position & 31) as usize],
                    1 => {
                        // (Its direction is read from the vibrato's place,
                        // by mistake.)
                                                let ramp = (position & 31) << 3;
                        if state.vibrato_position & 63 >= 32 { !ramp } else { ramp }
                    }
                    _ => 255,
                };
                let size = (size as i32 * state.tremolo_depth as i32) >> 6;
                let heard = (state.volume + if position >= 32 { -size } else { size }).clamp(0, 64);
                state.ft.held_tremolo = heard - state.volume;
                state.tremolo_position = state.tremolo_position.wrapping_add(state.tremolo_speed);
            }
            state.ft.tremolo_base = state.volume;
        } else if state.ft.tremolo {
            if state.volume > 0 {
                let position = state.tremolo_position as i32 & 63;
                let mut delta = modplug_waveform(state.tremolo_wave, position as u8, &mut self.random);
                if state.tremolo_wave & 3 == 1 && quirks.has(Quirk::TremoloRampFollowsVibrato) {
                    // FastTracker's ramp is a triangle of sorts whose
                    // direction is read from the vibrato's position.
                    let mut ramp = (position * 4) & 0x7F;
                    let mut vibrato = state.vibrato_position as i32;
                    if !first && state.ft.vibrato {
                        vibrato += state.vibrato_speed as i32;
                    }
                    if vibrato & 63 >= 32 {
                        ramp ^= 0x7F;
                    }
                    delta = if position >= 32 { -ramp } else { ramp };
                }
                state.tremolo_delta = delta * state.tremolo_depth as i32 / 32;
            }
            if !first {
                state.tremolo_position = state.tremolo_position.wrapping_add(state.tremolo_speed);
            }
        }

        if state.ft.tremor & 0x80 != 0 {
            if !first && state.ft.tremor_row {
                state.ft.tremor &= !0x20;
                state.ft.tremor = match state.ft.tremor {
                    // The silence is over, or the sound is.
                    0x80 => (state.mem_tremor >> 4) | 0xC0,
                    0xC0 => (state.mem_tremor & 15) | 0x80,
                    count => count - 1,
                };
            }
            if exactly(module) {
                if !first && state.ft.tremor_row {
                    state.ft.held_tremolo = if state.ft.tremor & 0xE0 == 0x80 { -state.volume } else { 0 };
                }
            } else if !first && state.ft.tremor_row || modplug {
                state.tremor_muted = state.ft.tremor & 0xE0 == 0x80;
            } else if sets_volume {
                state.tremor_muted = false;
            }
            state.ft.quick |= !exactly(module) || (!first && state.ft.tremor_row);
        } else {
            state.tremor_muted = false;
        }
        if exactly(module) {
            state.tremolo_delta = state.ft.held_tremolo;
        }

        state.vibrato_delta = 0;
        if state.period == 0 {
            return;
        }
        state.period = state.period.max(1);
        let finetune = state.finetune as i32;
        let mut period = state.period;
        // A glissando rounds a gliding note to the nearest semitone.
        if state.ft.glissando && state.ft.glided && !exactly(module) {
            period = period_in(linear, note_of(linear, period, finetune, exact) - 13, finetune, exact);
        }
        if state.ft.arpeggio != 0 && !quirks.has(Quirk::ArpeggioCountsDown) {
            // Base note, `x`, `y`, from the channel's note.
            let offset = match ticks % 3 {
                1 => (state.ft.arpeggio >> 4) as i32,
                2 => (state.ft.arpeggio & 15) as i32,
                _ => 0,
            };
            if offset != 0 {
                period = period_in(linear, state.note as i32 + offset - 13, finetune, exact);
            }
        } else if state.ft.arpeggio != 0 && !first {
            // FastTracker counts the row's ticks down, and looks the count
            // up in a table of sixteen: beyond it the answers are wrong.
            let countdown = speed - ticks % speed;
            let step = match countdown {
                _ if !quirks.has(Quirk::ArpeggioTableOverrun) => countdown % 3,
                17.. => 2,
                16 => 0,
                _ => countdown % 3,
            };
            let offset = match step {
                1 => (state.ft.arpeggio >> 4) as i32,
                2 => (state.ft.arpeggio & 15) as i32,
                _ => 0,
            };
            if step != 0 && exactly(module) {
                period = nearest_period(linear, period, finetune, offset);
            } else if step != 0 {
                // The arpeggio stands on the nearest note, whatever slides
                // have done to the pitch.
                let note = note_of(linear, period, finetune, exact) + offset;
                period = period_in(linear, note - 13, finetune, exact);
                // Past the top of its table (as FastTracker misjudges
                // it), the arpeggio reads the table's last entry: B-7 a
                // sixteenth of a semitone short of the next finetune.
                let index = (note - 13) * 16 + (finetune >> 3) + 16;
                if index >= ARPEGGIO_TOP {
                    period = period_in(linear, 95, 15 * 8, exact);
                }
            }
        }
        if exactly(module) {
            if state.ft.arpeggio != 0 && !first {
                state.ft.heard = period;
            }
            // (A vibrato past the top of the scale runs round sixteen bits.)
            let heard = if state.ft.wraps { state.ft.heard & 0xFFFF } else { state.ft.heard.max(1) };
            state.vibrato_delta = heard - state.period;
            return;
        }
        let fasttracker = !module.by_modplug();
        if fasttracker && !(state.ft.vibrato && !first) {
            // No vibrato moves the pitch this tick (FastTracker's never does
            // on a row's first): it keeps the last one's bend, unless an
            // arpeggio or a new period has taken its place.
            if state.ft.arpeggio != 0 && !first {
                state.ft.held_vibrato = 0;
            } else if state.period == state.ft.held_base {
                period += state.ft.held_vibrato;
            }
        } else if state.ft.vibrato {
            // A vibrato in both columns moves on twice a tick.
            let doubled = cell.vol_cmd == VolCmd::VibratoDepth && matches!(state.fx, Fx::Vibrato(_) | Fx::VibratoVol(_));
            if doubled && !first && !fasttracker {
                state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed);
            }
            let delta = if fasttracker {
                let delta = state.vibrato_bend();
                state.ft.held_vibrato = delta;
                state.ft.held_base = state.period;
                delta
            } else {
                let mut wave = modplug_waveform(state.vibrato_wave, state.vibrato_position & 63, &mut self.random);
                // FastTracker's ramp runs the other way up.
                if state.vibrato_wave & 3 == 1 {
                    wave = -wave;
                }
                wave * state.vibrato_depth as i32 / 16
            };
            if delta != 0 {
                period += delta;
                if delta > 0 {
                    period = period.min(LONGEST_PERIOD);
                }
            }
            if !first {
                state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed);
            }
        }
        // (Glissando and arpeggio leave the channel's own pitch alone, as
        // vibrato does: they are all this tick's bend.)
        state.vibrato_delta = period.max(1) - state.period;
    }

    /// The note, instrument and volume columns of a FastTracker cell, on
    /// the tick they take effect: the row's first, or a delayed note's.
    fn fasttracker_note(&mut self, song: &Song, channel: usize, first: bool) {
        let module = &song.module;
        let quirks = self.quirks;
        let state = &self.channels[channel];
        let cell = state.cell;
        let fx = state.fx;
        let mut note = cell.note;
        let mut number = cell.instrument as usize;
        // A glide; never beside a delayed note.
        let mut glide =
            state.delay == 0 && (matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_)) || cell.vol_cmd == VolCmd::TonePorta);

        if number != 0 {
            self.channels[channel].waiting_instrument = number;
        }
        if is_note(note) {
            // A note that the sample's relative note takes out of range
            // is no note at all.
            let state = &self.channels[channel];
            let mut transpose = state.ft.transpose as i32;
            let exact = !module.by_modplug();
            if exact && !glide && fx != Fx::KeyOff(0) {
                transpose = self.fasttracker_transpose(module, channel, note);
                let state = &mut self.channels[channel];
                state.ft.last = note;
                state.ft.transpose = transpose as i8;
            } else if number != 0 && !glide {
                if let Some(sample) = definition(module, number).and_then(|instrument| keyed(module, instrument, note)) {
                    transpose = module.samples[sample].relative_note as i32;
                }
            }
            // (FastTracker 2's glides reach a note higher.)
            let reach = (glide && exactly(module)) as i32;
            if !(LOWEST..=HIGHEST + reach).contains(&(note as i32 + transpose)) {
                note = 0;
                if exact && !glide && fx != Fx::KeyOff(0) && exactly(module) {
                    self.fasttracker_change(module, channel);
                }
            }
        }
        // `K00` takes the place of the note and instrument beside it.
        let modplug = module.by_modplug();
        if fx == Fx::KeyOff(0) && (modplug || !glide) {
            if !modplug {
                // FastTracker 2 releases the key first, which with no
                // envelope silences the note; a number then brings the
                // volume back.
                let enveloped = definition(module, self.channels[channel].instrument)
                    .is_some_and(|instrument| instrument.volume_envelope.enabled);
                let state = &mut self.channels[channel];
                if !enveloped {
                    state.volume = 0;
                    state.ft.quick = true;
                }
                if number != 0 {
                    (state.volume, state.pan) = state.ft.old.unwrap_or((0, 128));
                    state.ft.quick = true;
                }
                self.fasttracker_release(song, channel);
            }
            note = 0;
            number = 0;
        }

        // An instrument number on its own starts the envelopes over, and
        // any instrument number brings back the sample's own volume and
        // panning.
        let mut restart = note == 0 && number != 0;
        let mut reload = number != 0;
        let volume_before = self.channels[channel].volume;
        let mut keep = false;
        let enveloped = definition(module, self.channels[channel].instrument)
            .is_some_and(|instrument| instrument.volume_envelope.enabled);
        let own_volume = cell.vol_cmd == VolCmd::Volume || matches!(fx, Fx::SetVolume(_));
        if note == NOTE_OFF && number == 0 && !own_volume && !enveloped {
            // With no envelope to release, a key-off is a cut.
            self.channels[channel].volume = 0;
            self.channels[channel].ft.quick = true;
            note = 0;
            restart = false;
            if first && quirks.has(Quirk::KeyOffFades) {
                self.voices[channel].fading = true;
            }
            if quirks.has(Quirk::KeyOffFades) && exactly(module) {
                self.fasttracker_release(song, channel);
                if !first {
                    // (A delayed one presses the key again straight away.)
                    let voice = &mut self.voices[channel];
                    voice.restart_envelopes(fade_from(module, voice.instrument));
                    voice.restart_auto_vibrato(module);
                    (voice.key_off, voice.fading, voice.fade) = (false, false, 65536);
                }
            }
            // FastTracker 2 starts the tremor over for a delayed one.
            if !first && !module.by_modplug() {
                self.channels[channel].start_over(module);
            }
        } else if !first && quirks.has(Quirk::DelayedNoteRetriggers) {
            // FastTracker: whatever is delayed, the envelopes start over.
            // With no note the last one plays again; a key-off releases
            // nothing.
            restart = true;
            glide = false;
            // (The tremor starts over with them.)
            if !module.by_modplug() {
                self.channels[channel].start_over(module);
            }
            let state = &self.channels[channel];
            if note == 0 && !module.by_modplug() {
                note = self.fasttracker_again(module, channel);
                if note == 0 && self.channels[channel].ft.last != 0 && exactly(module) {
                    self.fasttracker_change(module, channel);
                }
            } else if note == 0 {
                note = if state.note == 0 { 0 } else { (state.note as i32 - state.ft.transpose as i32).clamp(0, 255) as u8 };
            } else if !is_note(note) {
                note = 0;
                // (FastTracker 2 brings the volume back only for a number.)
                reload |= module.by_modplug();
            } else if number != 0 {
                keep = true;
            }
            self.channels[channel].ft.started = is_note(note);
        }

        let fasttracker = !module.by_modplug();
        if reload && note == 0 && fasttracker {
            // FastTracker 2: what the last note started with.
            let state = &mut self.channels[channel];
            let (volume, pan) = state.ft.old.unwrap_or((0, 128));
            state.volume = volume;
            state.pan = pan;
            state.ft.quick = true;
        } else if reload {
            let state = &mut self.channels[channel];
            if let Some(sample) = state.sample_number.checked_sub(1).and_then(|index| module.samples.get(index)) {
                state.volume = sample.volume as i32;
                state.ft.quick = true;
                if let Some(pan) = sample.panning {
                    state.pan = pan as i32;
                }
            }
        }
        // An instrument number stops a tremor, unless beside a key-off,
        // which FastTracker 2 starts nothing over for.
        if number != 0 && (note != NOTE_OFF || module.by_modplug()) {
            self.channels[channel].start_over(module);
        }
        // (Beside a delay FastTracker 2 starts the note first, and then the
        // envelopes of its instrument.)
        let later = restart && !first && exactly(module);
        if restart && !later {
            let voice = &mut self.voices[channel];
            voice.restart_envelopes(fade_from(module, voice.instrument));
            voice.restart_auto_vibrato(module);
            voice.fading = false;
            voice.fade = 65536;
            if quirks.has(Quirk::KeyOffFades) {
                voice.key_off = false;
            }
        }
        // The number waits for a note to take it up.
        if restart && !keep {
            number = 0;
        }
        if note > 120 {
            number = 0;
        }
        if is_note(note) {
            self.channels[channel].pattern_note = note;
        }

        // FastTracker 2: a glide plays on with the instrument it has, tuning
        // and all, even if that is none. The next note to start takes up the
        // number.
        let holds = glide && exactly(module);
        if number != 0 && !holds {
            self.fasttracker_instrument(song, channel, number, glide, true, true);
            self.channels[channel].waiting_instrument = 0;
        }
        if note != 0 {
            let state = &self.channels[channel];
            let waiting = state.waiting_instrument;
            if number == 0 && waiting != 0 && is_note(note) && !holds {
                // A number that came without a note: its instrument now,
                // but not its volume, nor new envelopes.
                // (FastTracker 2 leaves even a fresh channel's volume
                // alone; ModPlug Tracker gave it the sample's.)
                let unused = state.sample_number == 0
                    && state.instrument == 0
                    && module.by_modplug();
                self.fasttracker_instrument(song, channel, waiting, glide, unused, false);
                self.channels[channel].waiting_instrument = 0;
            }
            self.fasttracker_play(song, channel, note, glide, false);
            if glide && number != 0 {
                let voice = &mut self.voices[channel];
                voice.restart_envelopes(fade_from(module, voice.instrument));
                voice.restart_auto_vibrato(module);
                if holds {
                    voice.key_off = false;
                }
            }
        }
        if later {
            let voice = &mut self.voices[channel];
            voice.restart_envelopes(fade_from(module, voice.instrument));
            voice.restart_auto_vibrato(module);
            (voice.fading, voice.fade) = (false, 65536);
            if quirks.has(Quirk::KeyOffFades) {
                voice.key_off = false;
            }
        }
        if reload && fasttracker {
            // FastTracker 2: a number brings back what the last note to
            // start did so with, the note beside it included.
            let state = &mut self.channels[channel];
            (state.volume, state.pan) = state.ft.old.unwrap_or((0, 128));
            state.ft.quick = true;
        }

        let state = &mut self.channels[channel];
        let starts = cell.note != NOTE_OFF && state.ft.started;
        match cell.vol_cmd {
            VolCmd::Volume => {
                state.volume = (cell.vol as i32).min(64);
                // (FastTracker 2 spreads one delayed beside a key-off over
                // the tick, unless the key-off cut the note.)
                let released = !first && cell.note == NOTE_OFF && enveloped;
                state.ft.quick |= !released || !own(module);
            }
            VolCmd::Panning => {
                if exactly(module) && !first && !starts && cell.instrument == 0 {
                    state.ft.held_pan.get_or_insert(state.pan);
                }
                state.pan = (cell.vol as i32 * 4).min(255);
            }
            _ => {}
        }
        if cell.instrument != 0 {
            state.ft.held_pan = None;
        }
        if state.volume != volume_before && !self.fasttracker_touched(song, channel) {
            self.channels[channel].ft.held.get_or_insert(volume_before);
        }
    }

    /// A note too high or low to start still takes up the instrument last
    /// named in FastTracker 2: its envelopes, its fade and its vibrato, over
    /// the sample that sounds.
    fn fasttracker_change(&mut self, module: &Module, channel: usize) {
        let state = &mut self.channels[channel];
        if state.waiting_instrument == 0 {
            return;
        }
        let named = definition(module, state.waiting_instrument);
        state.instrument = if named.is_some() { state.waiting_instrument } else { 0 };
        let voice = &mut self.voices[channel];
        voice.instrument = state.instrument;
        voice.vibrato_sample = named.and_then(|instrument| {
            instrument.keymap.iter().find_map(|&(_, sample)| (sample as usize).checked_sub(1)).filter(|&sample| sample < module.samples.len())
        });
    }

    /// The note a retrigger starts again, 0 for none.
    fn fasttracker_again(&self, module: &Module, channel: usize) -> u8 {
        let state = &self.channels[channel];
        if module.by_modplug() {
            return state.pattern_note;
        }
        let last = state.ft.last;
        let real = last as i32 + self.fasttracker_transpose(module, channel, last);
        if last != 0 && (LOWEST..=HIGHEST).contains(&real) { last } else { 0 }
    }

    /// The relative note FastTracker 2 adds to `note` on the instrument the
    /// channel last named, whether or not a note has taken it up.
    fn fasttracker_transpose(&self, module: &Module, channel: usize, note: u8) -> i32 {
        let state = &self.channels[channel];
        let number = if state.waiting_instrument != 0 { state.waiting_instrument } else { state.instrument };
        definition(module, number)
            .and_then(|instrument| keyed(module, instrument, note))
            .map_or(0, |sample| module.samples[sample].relative_note as i32)
    }

    /// Takes up an instrument for the note the channel remembers. With
    /// `volume` the sample's volume and panning come with it; with
    /// `envelopes` they start over.
    fn fasttracker_instrument(&mut self, song: &Song, channel: usize, number: usize, glide: bool, volume: bool, envelopes: bool) {
        let module = &song.module;
        let quirks = self.quirks;
        let state = &self.channels[channel];
        let from_cell = state.cell.instrument != 0;
        let named = definition(module, number);
        let mut instrument = if named.is_some() { number } else { 0 };
        let mut sample = match named {
            Some(named) if is_note(state.pattern_note) => keyed(module, named, state.pattern_note),
            _ => None,
        };
        let current = state.sample_number.checked_sub(1);
        let instrument_changed = instrument != state.instrument;
        let sample_changed = current.is_some() && sample != current;
        // A glide to another sample of the same instrument takes its volume
        // and nothing else.
        let volume_only = sample_changed && glide && !instrument_changed && named.is_some();
        // A glide keeps the instrument and sample it has: the new number
        // brings back the old one's settings.
        if (instrument_changed || sample_changed) && glide && (state.instrument != 0 || current.is_some()) {
            instrument = state.instrument;
            sample = current;
        }
        let state = &mut self.channels[channel];
        let voice = &mut self.voices[channel];
        state.instrument = instrument;
        voice.instrument = instrument;
        if volume {
            state.volume = sample.map_or(0, |index| module.samples[index].volume as i32);
            state.ft.quick = true;
        }
        if volume_only {
            return;
        }
        state.waiting_instrument = 0;
        if volume {
            if let Some(pan) = sample.and_then(|index| module.samples[index].panning) {
                state.pan = pan as i32;
            }
        }
        if envelopes {
            if instrument != 0 || exactly(module) {
                voice.restart_envelopes(fade_from(module, instrument));
            }
            if exactly(module) {
                voice.fade = 65536;
            }
            voice.restart_auto_vibrato(module);
        }
        let Some(sample) = sample else {
            state.sample_number = 0;
            return;
        };
        if glide && Some(sample) == current {
            // A glide with no instrument number of its own leaves a
            // released key released.
            if from_cell {
                voice.key_off = false;
                voice.fading = false;
            }
        } else {
            // (FastTracker 2 presses the key again only for a number in
            // the cell; one taken up from an earlier row leaves the note
            // released.)
            if from_cell || module.by_modplug() {
                voice.key_off = false;
                voice.fading = false;
            }
            if instrument != 0 {
                voice.panning_envelope_on = true;
            }
        }
        state.sample_number = sample + 1;
        state.sample = sample;
        // (A finetune set by `E5x` outlasts a glide.)
        if !glide || sample_changed {
            state.finetune = finetune_of(&module.samples[sample], quirks);
        }
        state.ft.transpose = module.samples[sample].relative_note;
    }

    /// Plays a note on the channel's instrument, or glides to it, or, for
    /// a key-off, releases the key. `renew` starts the envelopes over, as
    /// `E9x` does.
    fn fasttracker_play(&mut self, song: &Song, channel: usize, note: u8, glide: bool, renew: bool) {
        let module = &song.module;
        if note == 0 {
            return;
        }
        if !is_note(note) {
            return self.fasttracker_release(song, channel);
        }
        let state = &self.channels[channel];
        let from_cell = state.cell.instrument != 0;
        let named = definition(module, state.instrument);
        let fasttracker = !module.by_modplug();
        // A key the instrument leaves empty has no sample; nor, in
        // FastTracker 2, has an instrument that is not there.
        let sample = match named {
            Some(named) => keyed(module, named, note),
            None if fasttracker => None,
            None => state.sample_number.checked_sub(1),
        };

        let voice = &self.voices[channel];
        let sounding = voice.active && !voice.dying && state.period != 0;

        let state = &mut self.channels[channel];
        if fasttracker && !glide {
            // (A MOD's samples have no panning; its channels do.)
            let side = module.channel_settings.get(channel).map_or(128, |setting| setting.pan as i32);
            state.ft.old = Some(sample.map_or((0, side), |index| {
                let sample = &module.samples[index];
                (sample.volume as i32, sample.panning.map_or(side, |pan| pan as i32))
            }));
        }
        if !glide {
            if let Some(sample) = sample {
                state.ft.transpose = module.samples[sample].relative_note;
                state.finetune = finetune_of(&module.samples[sample], self.quirks);
            } else if fasttracker {
                (state.ft.transpose, state.finetune) = (0, 0);
            }
        }
        if glide && fasttracker && self.quirks.has(Quirk::GlideArrivesFromBelow) {
            // FastTracker 2 aims the glide whether or not anything sounds,
            // and changes nothing else for the note.
            let real = note as i32 + state.ft.transpose as i32;
            let reach = exactly(module) as i32;
            if (LOWEST..=HIGHEST + reach).contains(&real) {
                let exact = self.quirks.has(Quirk::FinetuneEighths);
                let index = (real - 12) * 16 + (state.finetune as i32 >> 3);
                state.target_period = if exactly(module) {
                    if index < 0 { state.target_period } else { entry(module.linear_slides, index) }
                } else {
                    period_in(module.linear_slides, real - 13, state.finetune as i32, exact)
                };
                state.ft.glide_way = match state.target_period.cmp(&state.period) {
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                    std::cmp::Ordering::Less => 2,
                };
            }
            if from_cell {
                let voice = &mut self.voices[channel];
                voice.fading = false;
                voice.fade = 65536;
            }
            return;
        }
        if glide && !sounding {
            // Nothing to glide from: the note is not played at all.
            state.period = 0;
            self.voices[channel].dying = true;
            return;
        }
        let real = (note as i32 + state.ft.transpose as i32).clamp(LOWEST, HIGHEST);
        state.note = real as u8;
        if !glide {
            state.waiting_instrument = 0;
        }
        let period = period_in(module.linear_slides, real - 13, state.finetune as i32, self.quirks.has(Quirk::FinetuneEighths));
        if renew && !glide && named.is_some() {
            let instrument = state.instrument;
            self.voices[channel].restart_envelopes(fade_from(module, instrument));
        }
        let Some(sample) = sample else {
            // No sample to play: the note is silence, the one before it
            // fading out over a few milliseconds as FastTracker's mixer
            // fades any note it stops.
            if !glide {
                // (FastTracker 2 gives the channel the note's pitch even so,
                // which a glide then sets out from. The note fading out
                // keeps its own.)
                if fasttracker {
                    if real != LOWEST {
                        state.period = period;
                        state.ft.held_vibrato = 0;
                        state.ft.heard = period;
                    }
                    self.fasttracker_start(song, channel, None);
                }
                self.voices[channel].dying = true;
            }
            return;
        };
        // FastTracker 2's note 0, one below its lowest, starts the sample at
        // the pitch the channel already had.
        let pitchless = fasttracker && !glide && real == LOWEST && state.period != 0;
        if (!glide && !pitchless) || state.period == 0 {
            state.period = period;
            state.ft.held_vibrato = 0;
            state.ft.heard = period;
        }
        if glide {
            // Only a glide's note is somewhere to glide to: a plain note
            // leaves the last target standing.
            state.target_period = period;
            state.ft.glide_arrived = false;
        } else {
            state.sample_number = sample + 1;
            state.sample = sample;
            state.ft.glided = false;
            if !exactly(module) {
                state.restart_waves();
            }
            self.fasttracker_start(song, channel, Some(sample));
        }
        let voice = &mut self.voices[channel];
        // Only an instrument number in the cell ends a fade...
        if from_cell {
            voice.fading = false;
            voice.fade = 65536;
        }
        // ...and presses the key again: FastTracker 2 leaves a note with
        // no number released, fading on. (ModPlug Tracker pressed the key
        // again for any note that is not a glide.)
        let modplug = module.by_modplug();
        if !glide && (from_cell || modplug) {
            voice.key_off = false;
        }
        if renew {
            voice.restart_auto_vibrato(module);
        }
    }

    /// Starts the channel's sample from its top. The new voice takes over
    /// what the channel carries from note to note. With no sample it is
    /// silent.
    fn fasttracker_start(&mut self, song: &Song, channel: usize, sample: Option<usize>) {
        self.channels[channel].ft.held_pan = None;
        let state = &self.channels[channel];
        let old = &self.voices[channel];
        // FastTracker 2's mixer has two voices for a channel, and a new note
        // takes the one that is not sounding. A second start within a tick
        // (a note with `R`) so takes back the first's: the note there is
        // gone at once, and the new one sets out from its volume.
        let again = own(&song.module) && old.active && old.fresh;
        let still = |gains: Gains| Gains { target_left: gains.left, target_right: gains.right, ramp: 0, ..gains };
        let voice = Voice {
            gains: if again { old.outgoing } else { Gains::default() },
            outgoing: still(old.gains),
            active: sample.and_then(|sample| song.waves.get(sample)).is_some_and(|wave| !wave.main.is_empty()),
            foreground: true,
            channel,
            sample: sample.unwrap_or(0),
            instrument: state.instrument,
            pattern_note: state.pattern_note,
            fresh: true,
            cutoff: state.cutoff,
            resonance: state.resonance,
            volume_envelope: old.volume_envelope,
            panning_envelope: old.panning_envelope,
            ft2_volume: old.ft2_volume,
            ft2_panning: old.ft2_panning,
            volume_envelope_on: true,
            panning_envelope_on: old.panning_envelope_on,
            pitch_envelope_on: true,
            key_off: old.key_off,
            fading: old.fading,
            fade: old.fade,
            fade_step: old.fade_step,
            vibrato_position: old.vibrato_position,
            vibrato_depth: old.vibrato_depth,
            vibrato_swept: old.vibrato_swept,
            vibrato_step: old.vibrato_step,
            ..Voice::default()
        };
        if again {
            for other in &mut self.voices {
                // (One stopped on an earlier tick aims for silence.)
                let sounding = other.gains.target_left != 0.0 || other.gains.target_right != 0.0;
                if other.active && other.dying && !other.foreground && other.channel == channel && sounding {
                    other.active = false;
                }
            }
        }
        self.displace(&song.module, channel);
        self.voices[channel] = voice;
    }

    /// Releases the channel's key.
    fn fasttracker_release(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let instrument = definition(module, self.channels[channel].instrument);
        let voice = &mut self.voices[channel];
        voice.key_off = true;
        let Some(instrument) = instrument else {
            if exactly(module) {
                // (Its empty stand-in for a missing one has a point at 0.)
                voice.ft2_panning.release(&Envelope::default());
                voice.fading = true;
            }
            return;
        };
        if !module.by_modplug() {
            // FastTracker 2 pulls the counts back (the panning envelope's
            // only when it is off, a slip of its own), and fades any
            // released note.
            if !instrument.panning_envelope.enabled {
                voice.ft2_panning.release(&instrument.panning_envelope);
            }
            if instrument.volume_envelope.enabled {
                voice.ft2_volume.release(&instrument.volume_envelope);
            }
            voice.fading = true;
            return;
        }
        // The fade is what ends a note without an envelope; with one, the
        // fade runs beside it.
        if !instrument.volume_envelope.enabled || (voice.active && instrument.fadeout != 0) {
            voice.fading = true;
        }
    }

    /// `9xx` beside the note just started.
    fn fasttracker_offset(&mut self, song: &Song, channel: usize, parameter: u8) {
        let state = &mut self.channels[channel];
        let exact = exactly(&song.module);
        // (FastTracker 2 gets here only with a note that starts.)
        let real = state.cell.note as i32 + state.ft.transpose as i32;
        let noted = is_note(state.cell.note) && (!exact || (LOWEST..=HIGHEST).contains(&real));
        // Only an offset beside a note is remembered.
        let parameter = if parameter != 0 && noted {
            state.mem_offset = parameter;
            parameter
        } else {
            state.mem_offset
        };
        let voice = &mut self.voices[channel];
        if !noted || !voice.active {
            return;
        }
        let offset = (parameter as u32) << 8;
        let frames = song.sample_frames(voice.sample);
        let loop_ = song.module.samples.get(voice.sample).map(|sample| sample.loop_).unwrap_or_default();
        let end = if loop_.is_active() { loop_.end.min(frames) } else { frames };
        if offset >= end {
            // Past the end: the note is not played.
            voice.active = false;
            if !exact {
                state.period = 0;
            }
        } else {
            voice.cursor.position = (offset as u64) << FRAC_BITS;
        }
    }

    /// Tone portamento: sets the speed, and after the first tick moves
    /// the pitch towards the target.
    fn fasttracker_glide(&mut self, linear: bool, channel: usize, speed: u16, first: bool) {
        let sticks = self.quirks.has(Quirk::GlideArrivesFromBelow);
        let state = &mut self.channels[channel];
        state.ft.glided = true;
        if speed != 0 {
            state.ft.glide_speed = speed;
        }
        if first || (!state.ft.exact && (state.period == 0 || state.target_period == 0)) {
            return;
        }
        let step = state.ft.glide_speed as i32 * 4;
        let target = state.target_period;
        if sticks && state.ft.wraps {
            // Sixteen-bit periods, compared with their signs on the way up
            // the scale and without on the way down. Once there, glides to
            // the same note go downwards.
            let period = match state.ft.glide_way {
                0 => return,
                1 => state.period.wrapping_add(step) & 0xFFFF,
                _ => state.period.wrapping_sub(step) & 0xFFFF,
            };
            let there = match state.ft.glide_way {
                1 => period >= target,
                _ => period as i16 <= target as i16,
            };
            state.period = if there { target } else { period };
            if there {
                state.ft.glide_way = 1;
            }
            state.ft.heard = state.period;
            if state.ft.glissando {
                state.ft.heard = nearest_period(linear, state.period, state.finetune as i32, 0);
            }
            return;
        }
        if state.period < target || state.ft.glide_arrived {
            slide_pitch(state, -step);
            state.period = state.period.min(target);
        } else if state.period > target {
            slide_pitch(state, step);
            state.period = state.period.max(target);
            // FastTracker: having come up to the note, later glides to
            // the same note take the downward path.
            if state.period == target && sticks {
                state.ft.glide_arrived = true;
            }
        }
    }

    /// `E9x`: the note again every so many ticks, envelopes and all.
    fn fasttracker_retrigger(&mut self, song: &Song, channel: usize, every: u32, ticks: u32) {
        if exactly(&song.module) {
            // FastTracker 2 starts the note and all that goes with it over,
            // even one whose key was released. (`E90` is a note's own row.)
            let tick = self.tick;
            if if every == 0 { ticks == 0 } else { ticks != 0 && tick % every == 0 } {
                self.fasttracker_start_again(song, channel);
                let state = &mut self.channels[channel];
                if every == 0 && state.cell.instrument != 0 {
                    // The number beside it brings the volume of what has
                    // just started, unless the volume column has its own.
                    let (volume, pan) = state.ft.old.unwrap_or((0, 128));
                    if !matches!(state.cell.vol_cmd, VolCmd::Volume | VolCmd::FineUp | VolCmd::FineDown) {
                        state.volume = volume;
                    }
                    if state.cell.vol_cmd != VolCmd::Panning {
                        state.pan = pan;
                    }
                }
                if every != 0 {
                    self.channels[channel].start_over(&song.module);
                    let voice = &mut self.voices[channel];
                    voice.restart_envelopes(fade_from(&song.module, voice.instrument));
                    voice.restart_auto_vibrato(&song.module);
                    (voice.key_off, voice.fading, voice.fade) = (false, false, 65536);
                }
            }
            return;
        }
        let state = &mut self.channels[channel];
        let mut count = state.retrigger_count;
        let mut due = false;
        if ticks != 0 {
            due = ticks % every.max(1) == 0;
            count += 1;
            due |= count >= every;
        } else {
            count = 0;
        }
        // `E90` plays the note again at once, and once.
        if every == 0 {
            due = ticks == 0;
        }
        if due {
            let number = state.cell.instrument as usize;
            let note = self.fasttracker_again(&song.module, channel);
            if number != 0 {
                self.fasttracker_instrument(song, channel, number, false, false, true);
            }
            let fading = self.voices[channel].fading;
            self.fasttracker_play(song, channel, note, false, true);
            self.voices[channel].fading |= fading;
            count = 0;
        }
        self.channels[channel].retrigger_count = count;
    }

    /// Starts the last note again as FastTracker 2 does: on the instrument
    /// last named, be it rows ago, its envelopes and fade-out running on.
    fn fasttracker_start_again(&mut self, song: &Song, channel: usize) {
        let note = self.fasttracker_again(&song.module, channel);
        let (volume, pan) = (self.channels[channel].volume, self.channels[channel].pan);
        let voice = &self.voices[channel];
        let (key_off, fading, fade) = (voice.key_off, voice.fading, voice.fade);
        let waiting = self.channels[channel].waiting_instrument;
        if note != 0 && waiting != 0 {
            self.channels[channel].pattern_note = note;
            self.fasttracker_instrument(song, channel, waiting, false, false, false);
            self.channels[channel].waiting_instrument = 0;
        }
        self.fasttracker_play(song, channel, note, false, false);
        let voice = &mut self.voices[channel];
        (voice.key_off, voice.fading, voice.fade) = (key_off, fading, fade);
        let state = &mut self.channels[channel];
        (state.volume, state.pan) = (volume, pan);
        state.ft.quick |= note != 0;
        if note != 0 {
            state.ft.held_pan = None;
        }
    }

    /// `Rxy`: the note again every `y` ticks with a change of volume. The
    /// count of ticks runs on from row to row.
    fn fasttracker_multi_retrigger(&mut self, song: &Song, channel: usize, parameter: u8, first: bool) {
        if exactly(&song.module) {
            return self.fasttracker_multi_retrigger_exactly(song, channel, parameter, first);
        }
        let odd = self.quirks.has(Quirk::RetriggerFirstTick);
        let state = &mut self.channels[channel];
        let cell = state.cell;
        let interval = (parameter & 15) as u32;
        let mut count = state.retrigger_count;
        if first && odd {
            // FastTracker: an instrument number sets the count back, and a
            // volume in the volume column puts the first tick's work off.
            if cell.instrument != 0 && (is_note(cell.note) || cell.note == 0) {
                count = 1;
            }
            if cell.vol_cmd == VolCmd::Volume && cell.vol != 0 {
                state.retrigger_count = count;
                return;
            }
        }
        if count >= interval && (!first || !is_note(cell.note)) {
            count = 0;
            let mut volume = state.volume;
            // A volume in the volume column takes the change's place.
            if cell.vol_cmd != VolCmd::Volume {
                volume = match parameter >> 4 {
                    1 => volume - 1,
                    2 => volume - 2,
                    3 => volume - 4,
                    4 => volume - 8,
                    5 => volume - 16,
                    6 => volume * 5 / 8,
                    7 => volume / 2,
                    9 => volume + 1,
                    10 => volume + 2,
                    11 => volume + 4,
                    12 => volume + 8,
                    13 => volume + 16,
                    14 => volume * 3 / 2,
                    15 => volume * 2,
                    _ => volume,
                }
                .clamp(0, 64);
            }
            let note = self.fasttracker_again(&song.module, channel);
            let fading = self.voices[channel].fading;
            self.fasttracker_play(song, channel, note, false, false);
            self.voices[channel].fading |= fading;
            self.channels[channel].volume = volume;
        }
        self.channels[channel].retrigger_count = count + 1;
    }

    /// `Rxy` as FastTracker 2 has it.
    fn fasttracker_multi_retrigger_exactly(&mut self, song: &Song, channel: usize, parameter: u8, first: bool) {
        let state = &mut self.channels[channel];
        let cell = state.cell;
        // What the volume column came to, other than nothing, puts the
        // first tick's work off.
        let column = match cell.vol_cmd {
            VolCmd::None => 0,
            VolCmd::Volume | VolCmd::VibratoSpeed | VolCmd::Panning => cell.vol as i32,
            VolCmd::FineUp | VolCmd::FineDown => state.volume,
            _ => 1,
        };
        if first && column != 0 {
            return;
        }
        state.retrigger_count += 1;
        if state.retrigger_count < (parameter & 15) as u32 {
            return;
        }
        state.retrigger_count = 0;
        let volume = state.volume;
        let volume = match parameter >> 4 {
            1 => volume - 1,
            2 => volume - 2,
            3 => volume - 4,
            4 => volume - 8,
            5 => volume - 16,
            6 => (volume >> 1) + (volume >> 3) + (volume >> 4),
            7 => volume >> 1,
            9 => volume + 1,
            10 => volume + 2,
            11 => volume + 4,
            12 => volume + 8,
            13 => volume + 16,
            14 => (volume >> 1) + volume,
            15 => volume + volume,
            _ => volume,
        };
        let starts = self.fasttracker_again(&song.module, channel) != 0;
        self.fasttracker_start_again(song, channel);
        let state = &mut self.channels[channel];
        state.volume = volume.clamp(0, 64);
        state.ft.held_tremolo = 0;
        state.ft.quick = true;
        match cell.vol_cmd {
            VolCmd::Volume => state.volume = (cell.vol as i32).min(64),
            VolCmd::Panning => {
                if exactly(&song.module) && !starts {
                    state.ft.held_pan.get_or_insert(state.pan);
                }
                state.pan = (cell.vol as i32 * 4).min(255);
            }
            _ => {}
        }
    }
}

impl super::Channel {
    /// How far FastTracker's vibrato bends the period where it stands.
    fn vibrato_bend(&self) -> i32 {
        let position = self.vibrato_position & 63;
        let falling = position >= 32;
        let size = match self.vibrato_wave & 3 {
            0 => SINE[(position & 31) as usize],
            1 if falling => !((position & 31) << 3),
            1 => (position & 31) << 3,
            _ => 255,
        };
        let size = ((size as u32 * self.vibrato_depth as u32) >> 5) as u8 as i32;
        if falling { -size } else { size }
    }

    /// A tick of FastTracker 2's vibrato.
    fn vibrate(&mut self) {
        self.ft.heard = self.period + self.vibrato_bend();
        self.vibrato_position = self.vibrato_position.wrapping_add(self.vibrato_speed);
    }

    /// What an instrument number, a delayed note and `E9x` start over: the
    /// tremor and, in FastTracker 2, the vibrato, the tremolo and `Rxy`'s
    /// count. (There a note alone starts none of them over.)
    fn start_over(&mut self, module: &Module) {
        self.ft.tremor = 0x20;
        if exactly(module) {
            self.restart_waves();
            self.retrigger_count = 0;
        }
    }

    fn restart_waves(&mut self) {
        if self.vibrato_wave < 4 {
            self.vibrato_position = 0;
        }
        if self.tremolo_wave < 4 {
            self.tremolo_position = 0;
        }
    }
}

/// A pitch slide of `amount` (positive raises the pitch), within the
/// range FastTracker's periods have.
fn slide_pitch(state: &mut super::Channel, amount: i32) {
    move_pitch(state, amount);
    state.ft.heard = state.period;
}

fn move_pitch(state: &mut super::Channel, amount: i32) {
    // (FastTracker 2 slides a channel's pitch before it has had a note, too.)
    if (state.period == 0 && !state.ft.exact) || amount == 0 {
        return;
    }
    if state.ft.wraps {
        // FastTracker 2 keeps the period in sixteen bits and tests the
        // limits as if it were signed, so a long enough slide down runs
        // past the bottom and on round, and one up from there stops dead.
        let period = (state.period as u16).wrapping_sub(amount as u16);
        state.period = if amount > 0 && (period as i16) < 1 {
            1
        } else if amount < 0 && period as i16 > LONGEST_PERIOD as i16 {
            LONGEST_PERIOD
        } else {
            period as i32
        };
        return;
    }
    state.period -= amount;
    if amount < 0 {
        state.period = state.period.min(LONGEST_PERIOD);
    }
    state.period = state.period.max(1);
}

/// `Axy` and the slides of `5xy` and `6xy`: up by the high nibble, else
/// down by the low, on every tick but the first.
fn slide_volume(state: &mut super::Channel, parameter: u8, first: bool) {
    let parameter = recall(&mut state.mem_vol_slide, parameter);
    if !first {
        let step = if parameter >> 4 != 0 { (parameter >> 4) as i32 } else { -((parameter & 15) as i32) };
        state.volume = (state.volume + step).clamp(0, 64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind, Pattern, Sample};
    use crate::player::Amiga;

    /// A one-channel XM song: instrument 1 plays a looped sine (sample 1)
    /// on every key, down a single pattern of `cells`.
    fn song(cells: Vec<Cell>) -> Module {
        let mut module = Module::new(Format::Xm);
        module.tracker = "FastTracker v2.00".into();
        module.pan_law = PanLaw::EqualPower;
        module.channels = 1;
        module.channel_settings = vec![Default::default()];
        module.use_instruments = true;
        module.linear_slides = true;
        let sine: Vec<i16> =
            (0..64).map(|i| ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 20000.0) as i16).collect();
        module.samples.push(Sample {
            data: sine,
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 64 },
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            panning: Some(128),
            ..Sample::default()
        });
        let mut instrument = Instrument::default();
        for (index, entry) in instrument.keymap.iter_mut().enumerate() {
            *entry = (index as u8 + 1, 1);
        }
        module.instruments.push(instrument);
        module.patterns.push(Pattern { rows: cells.len(), cells });
        module.orders = vec![0];
        module
    }

    fn player(module: Module) -> Player {
        let mut player = Player::new(Song::new(module), 48_000);
        player.set_amiga(Amiga::Off);
        player
    }

    /// The loudest sample on each side over `frames`.
    fn peaks(player: &mut Player, frames: usize) -> (f32, f32) {
        let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
        player.render(&mut left, &mut right, None);
        let peak = |side: &[f32]| side.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        (peak(&left), peak(&right))
    }

    fn cell(note: u8, instrument: u8) -> Cell {
        Cell { note, instrument, ..Cell::default() }
    }

    fn play(cells: Vec<Cell>) -> Player {
        player(song(cells))
    }

    /// Frames in a row: six ticks at 125 beats a minute.
    const ROW: usize = 960 * 6;

    /// `K00` beside an instrument number releases the key, which silences
    /// a note with no envelope, and then brings the volume back.
    #[test]
    fn a_key_off_at_once_beside_a_number_keeps_the_note_sounding() {
        let off = |instrument| Cell { instrument, effect: 20, ..Cell::default() };
        let mut player = play(vec![cell(49, 1), off(1), off(0), Cell::default()]);
        peaks(&mut player, ROW + 960);
        assert_eq!(player.channels[0].volume, 64);
        assert!(peaks(&mut player, 960).0 > 0.05);
        peaks(&mut player, ROW);
        assert_eq!(player.channels[0].volume, 0);
    }

    /// A delayed cell with no note plays the last note again, and one that
    /// was a glide's or stood beside a `K00` is not the last.
    #[test]
    fn a_retrigger_plays_the_last_note_that_was_played() {
        let mut player = play(vec![
            cell(49, 1),
            Cell { effect: 3, param: 1, ..cell(61, 0) },
            Cell { effect: 20, ..cell(56, 0) },
            Cell { effect: 14, param: 0xD1, ..cell(0, 1) },
        ]);
        peaks(&mut player, ROW * 3 + 960 * 3);
        assert_eq!(player.channels[0].ft.last, 49);
        assert_eq!(player.channels[0].pattern_note, 49);
    }

    /// The channel's sounding period on each of the first `count` ticks
    /// (a tick is 960 frames at 125 beats a minute and 48 kHz).
    fn periods(player: &mut Player, count: usize) -> Vec<i32> {
        let (mut left, mut right) = (vec![0.0; 960], vec![0.0; 960]);
        (0..count)
            .map(|_| {
                player.render(&mut left, &mut right, None);
                let state = &player.channels[0];
                state.period + state.vibrato_delta
            })
            .collect()
    }

    #[test]
    fn fasttracker_keeps_what_was_heard_last() {
        // Each tick's volume, or period, as the voice has it.
        let ticks = |cells: Vec<Cell>, count: usize| {
            let mut player = play(cells);
            (0..count)
                .map(|_| {
                    peaks(&mut player, 960);
                    let state = &player.channels[0];
                    (state.volume + state.tremolo_delta, state.period + state.vibrato_delta)
                })
                .collect::<Vec<_>>()
        };
        let fx = |effect: u8, param: u8| Cell { effect, param, ..Cell::default() };
        let half = Cell { vol_cmd: VolCmd::Volume, vol: 32, ..cell(49, 1) };
        // A tremolo's last volume stays after it, until one is set.
        let tremolo = ticks(vec![half, fx(7, 0x4F), Cell::default(), fx(12, 32)], 24);
        assert!(tremolo[11].0 != 32);
        assert!(tremolo[12..18].iter().all(|tick| tick.0 == tremolo[11].0));
        assert_eq!(tremolo[18].0, 32);
        // A slide in the effect column overrides the volume column's vibrato.
        let vibrato = |effect, param| Cell { vol_cmd: VolCmd::VibratoDepth, vol: 15, effect, param, ..Cell::default() };
        let speed = Cell { vol_cmd: VolCmd::VibratoSpeed, vol: 8, ..cell(49, 1) };
        let alone = ticks(vec![speed, vibrato(0, 0)], 12);
        let beside = ticks(vec![speed, vibrato(1, 1)], 12);
        assert!(alone[8].1 != alone[0].1);
        assert_eq!(beside[8].1, beside[0].1 - 2 * 4);
        // `R6y` leaves 44 of 64, not two thirds nor five eighths.
        assert_eq!(ticks(vec![cell(49, 1), fx(27, 0x66)], 12)[11].0, 44);
        // A slide in the volume column is not `A00`'s to remember.
        let down = Cell { vol_cmd: VolCmd::SlideDown, vol: 2, ..Cell::default() };
        assert_eq!(ticks(vec![cell(49, 1), down, fx(10, 0), Cell::default()], 18)[17].0, 54);
    }

    #[test]
    fn arpeggio_order() {
        let mut cells = vec![Cell { effect: 0, param: 0x37, ..cell(61, 1) }];
        cells.resize(8, Cell::default());
        let base = period_of(true, 61 - 13, 0);
        let (x, y) = (period_of(true, 61 + 3 - 13, 0), period_of(true, 61 + 7 - 13, 0));
        // FastTracker counts down from the row's six ticks: y before x.
        let mut ft2 = player(song(cells.clone()));
        assert_eq!(periods(&mut ft2, 6), vec![base, y, x, base, y, x]);
        // Other trackers count up.
        let mut module = song(cells);
        module.quirks.unset(Quirk::ArpeggioCountsDown);
        let mut other = player(module);
        assert_eq!(periods(&mut other, 6), vec![base, x, y, base, x, y]);
    }

    /// A module of one level part, at `level` out of 1, for each number.
    fn levels(cells: Vec<Cell>, levels: &[f32]) -> Module {
        let mut module = song(cells);
        let (sample, instrument) = (module.samples[0].clone(), module.instruments[0].clone());
        (module.samples, module.instruments) = (Vec::new(), Vec::new());
        for (index, level) in levels.iter().enumerate() {
            module.samples.push(Sample { data: vec![(level * 32767.0) as i16; 64], ..sample.clone() });
            let mut instrument = instrument.clone();
            instrument.keymap.iter_mut().for_each(|key| key.1 = index as u8 + 1);
            module.instruments.push(instrument);
        }
        module
    }

    /// The left side's sample after each of `frames` more.
    fn after(player: &mut Player, frames: &[usize]) -> Vec<f32> {
        let mut at = |frames: usize| {
            let (mut left, mut right) = (vec![0.0; frames], vec![0.0; frames]);
            player.render(&mut left, &mut right, None);
            left[frames - 1]
        };
        frames.iter().map(|&frames| at(frames)).collect()
    }

    #[test]
    fn a_note_started_twice_in_a_tick_sets_out_from_the_last_ones_volume() {
        // Measured on FastTracker 2.09 at 44,000 Hz: from a level part at
        // 64 to one the other way up at 16, with `R01`, the output leaps
        // from 64 to -64 and is at -59.0, -37.2 and -15.6 after 20, 120 and
        // 220 frames. Without the `R` it goes from 64 through 56.4 and 20.2.
        let measure = |effect: u8| {
            let mut module = levels(vec![cell(49, 1), Cell { effect, param: effect.min(1), ..cell(49, 2) }], &[0.75, -0.75]);
            module.samples[1].volume = 16;
            let mut player = Player::new(Song::new(module), 44_000);
            player.set_amiga(Amiga::Off);
            let full = after(&mut player, &[880 * 6])[0] / 64.0;
            after(&mut player, &[20, 100, 100]).iter().map(|level| level / full).collect::<Vec<f32>>()
        };
        for (effect, real) in [(27, [-59.0, -37.2, -15.6]), (0, [56.4, 20.2, -15.5])] {
            let levels = measure(effect);
            let near = levels.iter().zip(real).all(|(level, real)| (level - real).abs() < 1.0);
            assert!(near, "{effect}: {levels:?}, not {real:?}");
        }
    }

    #[test]
    fn a_stopped_note_fades_out_at_the_pitch_it_had() {
        // As FastTracker 2.09 plays it: the automatic vibrato stops with
        // the note.
        let mut module = song(vec![cell(49, 1), cell(61, 1)]);
        module.samples[0].vibrato = crate::module::AutoVibrato { depth: 15, rate: 40, ..Default::default() };
        let old = |module: Module| {
            let mut player = player(module);
            peaks(&mut player, ROW);
            let before = player.voices[0].cursor.increment;
            peaks(&mut player, 10);
            let voice = player.voices.iter().find(|voice| voice.active && voice.dying).unwrap();
            (before, voice.cursor.increment)
        };
        let (before, fading) = old(module.clone());
        assert_eq!(fading, before);
        module.tracker = "ModPlug Tracker 1.0 - 1.16".into();
        let (before, fading) = old(module);
        assert_ne!(fading, before);
    }

    #[test]
    fn a_volume_beside_a_delayed_key_off_comes_over_the_whole_tick() {
        // In FastTracker 2.09 a volume of 32 beside `ED1` and a key-off,
        // after one of 0, is near an eighth of the way after an eighth of
        // the tick. (A quick change is there within 5 ms, a quarter.)
        let zero = Cell { vol_cmd: VolCmd::Volume, vol: 0, ..Cell::default() };
        let back = Cell { note: NOTE_OFF, vol_cmd: VolCmd::Volume, vol: 32, effect: 14, param: 0xD1, ..Cell::default() };
        let mut module = levels(vec![cell(49, 1), zero, back], &[0.75]);
        let point = |tick| crate::module::EnvelopePoint { tick, value: 64 };
        module.instruments[0].volume_envelope =
            Envelope { enabled: true, points: vec![point(0), point(1)], sustain: Some((1, 1)), ..Envelope::default() };
        let mut player = player(module);
        after(&mut player, &[ROW * 2 + 960]);
        let levels = after(&mut player, &[120, 120, 720]);
        for (level, share) in levels.iter().zip([0.125, 0.25, 1.0]) {
            assert!((level / levels[2] - share).abs() < 0.02, "{levels:?}");
        }
    }

    #[test]
    fn an_envelope_loop_that_ends_before_it_starts_leaps_ahead() {
        use crate::module::EnvelopePoint;
        // Measured on a note held in FastTracker 2.09 (and 2.06): the
        // volume goes up to point 1, then on from point 3.
        let points = [(0, 48), (4, 64), (8, 44), (14, 8), (24, 22), (32, 8)];
        let envelope = Envelope {
            enabled: true,
            points: points.into_iter().map(|(tick, value)| EnvelopePoint { tick, value }).collect(),
            loop_: Some((3, 1)),
            ..Envelope::default()
        };
        let mut state = Ft2Envelope::default();
        state.restart();
        let levels: Vec<i32> = (0..24).map(|_| state.step(&envelope, true) >> 8).collect();
        assert_eq!(levels, [48, 52, 56, 60, 8, 9, 10, 12, 13, 14, 16, 17, 19, 20, 22, 20, 18, 16, 15, 13, 11, 9, 8, 8]);

        // The loop lasts in a file FastTracker 2 saved, and no other.
        let mut module = song(vec![cell(61, 1)]);
        module.instruments[0].volume_envelope = envelope;
        let kept = |module: &Module| Song::new(module.clone()).module.instruments[0].volume_envelope.loop_;
        assert_eq!(kept(&module), Some((3, 1)));
        module.tracker = "OpenMPT 1.17.02.53".into();
        assert_eq!(kept(&module), None);
    }

    #[test]
    fn fasttracker_envelopes_step_by_whole_deltas_and_carry_across_instruments() {
        use crate::module::{Envelope, EnvelopePoint};
        let envelope = |points: &[(u16, u8)]| Envelope {
            enabled: true,
            points: points.iter().map(|&(tick, value)| EnvelopePoint { tick, value }).collect(),
            ..Envelope::default()
        };
        // 64 down to 0 over ten ticks: a step of -16384 / 10, the
        // remainder dropped, in 8.8 fixed point.
        let falling = envelope(&[(0, 64), (10, 0)]);
        let mut state = Ft2Envelope::default();
        state.restart();
        let values: Vec<i32> = (0..4).map(|_| state.step(&falling, true)).collect();
        assert_eq!(values, [16384, 16384 - 1638, 16384 - 2 * 1638, 16384 - 3 * 1638]);
        // Another instrument's envelope, its points behind the count: the
        // old step runs on, through what would have been its end.
        let flat = envelope(&[(0, 32), (2, 32)]);
        let values: Vec<i32> = (0..2).map(|_| state.step(&flat, true)).collect();
        assert_eq!(values, [16384 - 4 * 1638, 16384 - 5 * 1638]);
    }

    #[test]
    fn fasttracker_hands_a_voice_the_global_volume_only_when_touching_it() {
        // Channel 0 plays; channel 1 sets the global volume to nothing.
        let mut module = song(Vec::new());
        module.channels = 2;
        module.channel_settings = vec![Default::default(); 2];
        let global_off = Cell { effect: 16, param: 0, ..Cell::default() };
        let volume = Cell { vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() };
        let mut cells = vec![cell(61, 1), global_off, Cell::default(), Cell::default(), volume, Cell::default()];
        cells.resize(16, Cell::default());
        module.patterns[0] = Pattern { rows: 8, cells };
        let mut ft2 = player(module.clone());
        // The voice was handed its volume before the change: it plays on.
        assert!(peaks(&mut ft2, 960 * 12).0 > 0.1);
        // Its own volume touched again, it takes up the new global volume.
        peaks(&mut ft2, 960 * 2);
        assert_eq!(peaks(&mut ft2, 960 * 4), (0.0, 0.0));
        // Other trackers silence it at once.
        module.tracker = "ModPlug Tracker 1.16".into();
        let mut modplug = player(module);
        peaks(&mut modplug, 960 * 2);
        assert_eq!(peaks(&mut modplug, 960 * 4), (0.0, 0.0));
    }

    #[test]
    fn a_number_before_any_note_gives_fasttracker_no_volume() {
        // An instrument number alone, then a note with none: FastTracker 2
        // restores the volume of the last note started, and there was none.
        let mut cells = vec![cell(0, 1), Cell::default(), cell(61, 0)];
        cells.resize(8, Cell::default());
        let mut ft2 = player(song(cells.clone()));
        let (left, right) = peaks(&mut ft2, 960 * 6 * 4);
        assert_eq!((left, right), (0.0, 0.0));
        // ModPlug Tracker gave the fresh channel the sample's volume.
        let mut module = song(cells);
        module.tracker = "ModPlug Tracker 1.16".into();
        let mut modplug = player(module);
        assert!(peaks(&mut modplug, 960 * 6 * 4).0 > 0.1);
    }

    #[test]
    fn a_vibrato_leaves_its_bend_until_fasttracker_clears_it() {
        let depth = |cell: Cell| Cell { vol_cmd: VolCmd::VibratoDepth, vol: 15, ..cell };
        let cells = vec![
            Cell { effect: 4, param: 0x8F, ..cell(61, 1) },
            depth(Cell::default()),
            Cell::default(),
            Cell { effect: 4, param: 0, ..Cell::default() },
        ];
        let base = period_of(true, 61 - 13, 0);
        let mut ft2 = player(song(cells));
        let periods = periods(&mut ft2, 24);
        // No vibrato moves the pitch on a row's first tick.
        assert_eq!(periods[0], base);
        // After an effect-column vibrato the next row starts from the note...
        assert_eq!(periods[6], base);
        assert_ne!(periods[11], base);
        // ...but after a volume-column one the bend stays, through an empty
        // row and the first tick of the next vibrato.
        assert!(periods[12..=18].iter().all(|&period| period == periods[11]), "{periods:?}");
    }

    fn frequency_at(module: &Module, period: f64, quirks: Quirks) -> Option<f64> {
        frequency(module, period, quirks, 48_000)
    }

    #[test]
    fn pitch_by_fasttrackers_tables() {
        let mut module = song(vec![Cell::default()]);
        let xm = Quirks::of(Format::Xm);
        // FastTracker 2 steps through C-4 by a whole number of 65536ths at
        // its mixing rate...
        let step = |hertz: f64| hertz * 65536.0 / 48_000.0;
        assert_eq!(step(frequency_at(&module, 4608.0, xm).unwrap()), 11_418.0);
        // ...and a period past the bottom of its range wraps round.
        assert_eq!(step(frequency_at(&module, 9216.0, xm).unwrap()), 178.0);
        assert_eq!(frequency_at(&module, 9708.0, xm), Some(0.0));
        // ModPlug Tracker's own XMs count as libopenmpt does.
        module.tracker = "ModPlug Tracker".into();
        // C-4 is 8363 Hz; a period up is a 768th of an octave down, from
        // a table of whole numbers, in sixteenths of a hertz.
        assert_eq!(frequency_at(&module, 4608.0, xm), Some(8363.0));
        assert_eq!(frequency_at(&module, 4609.0, xm), Some(((534_749u64 << 6) >> 8) as f64 / 16.0));
        // Parts of a period do not count.
        assert_eq!(frequency_at(&module, 4608.9, xm), frequency_at(&module, 4608.0, xm));
        // Below the lowest octave FastTracker's octave shift wraps round;
        // without the quirk the pitch goes on down, and then stops.
        assert_eq!(frequency_at(&module, 9983.0, xm), frequency_at(&module, 9983.0, Quirks::none()));
        assert_ne!(frequency_at(&module, 10_000.0, xm), frequency_at(&module, 10_000.0, Quirks::none()));
        assert!(frequency_at(&module, 10_000.0, Quirks::none()).unwrap() < 100.0);
        assert_eq!(frequency_at(&module, 29.0 * 768.0 + 1.0, Quirks::none()), Some(0.0));
        // Amiga periods divide the clock, the remainder dropped.
        module.linear_slides = false;
        assert_eq!(frequency_at(&module, 1712.0, xm), Some(8363.0));
        assert_eq!(frequency_at(&module, 1000.0, xm), Some(((8363 * 1712 * 16) / 1000) as f64 / 16.0));
        // Other formats keep their own reckoning.
        module.type_name = "dbm".into();
        assert_eq!(frequency_at(&module, 1712.0, xm), None);
    }

    #[test]
    fn auto_vibrato_moves_whole_periods() {
        // A shallow automatic vibrato bends by less than a period, which
        // FastTracker's sums round down: the pitch dips by one for nearly
        // half the cycle and rises by one only at the very top.
        let mut module = song(vec![cell(61, 1)]);
        module.samples[0].vibrato = crate::module::AutoVibrato { waveform: 0, sweep: 0, depth: 1, rate: 16 };
        let mut voice = Voice::default();
        let bends: Vec<f64> = (0..16).map(|_| voice.auto_vibrato(Format::Xm, &module.samples[0])).collect();
        assert_eq!(bends, [-1.0, -1.0, -1.0, -1.0, -1.0, -1.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]);
        module.samples[0].vibrato.depth = 15;
        let bends: Vec<f64> = (0..16).map(|_| voice.auto_vibrato(Format::Xm, &module.samples[0])).collect();
        assert!(bends.iter().all(|bend| bend.fract() == 0.0) && bends.iter().any(|&bend| bend != 0.0), "{bends:?}");
    }

    #[test]
    fn a_note_on_an_instrument_that_is_not_there_is_silence() {
        let mut cells = vec![cell(61, 1), Cell::default(), cell(61, 5), Cell::default()];
        cells.resize(8, Cell::default());
        let mut missing = player(song(cells));
        let (left, _) = peaks(&mut missing, 960 * 6);
        assert!(left > 0.05);
        // The old note fades out within the row.
        peaks(&mut missing, 960 * 9);
        let (left, right) = peaks(&mut missing, 960 * 3 * 2);
        assert!(left < 1e-4 && right < 1e-4, "{left} {right}");
        // So is one on a key its instrument leaves empty.
        let mut cells = vec![cell(61, 1), Cell::default(), cell(73, 1), Cell::default()];
        cells.resize(8, Cell::default());
        let mut module = song(cells);
        module.instruments[0].keymap[72].1 = 0;
        let mut empty = player(module);
        peaks(&mut empty, 960 * 15);
        let (left, right) = peaks(&mut empty, 960 * 3 * 2);
        assert!(left < 1e-4 && right < 1e-4, "{left} {right}");
    }

    #[test]
    fn finetune_in_eighths() {
        // A finetune of 13 128ths of a semitone: FastTracker hears 8 of
        // them; without the quirk all 13 count.
        let mut module = song(vec![cell(61, 1)]);
        module.samples[0].finetune = 13;
        let mut ft2 = player(module.clone());
        assert_eq!(periods(&mut ft2, 1), vec![4608 - 4]);
        module.quirks.unset(Quirk::FinetuneEighths);
        let mut fine = player(module);
        assert_eq!(periods(&mut fine, 1), vec![4608 - 6]);
    }

    #[test]
    fn a_key_off_without_envelope_fades() {
        // A key-off cuts a note with no volume envelope; FastTracker also
        // starts its fade, so the slide up after it brings nothing back.
        let slide = Cell { effect: 0xA, param: 0xF0, ..Cell::default() };
        let mut cells = vec![cell(61, 1), Cell { note: NOTE_OFF, ..Cell::default() }, slide, slide];
        cells.resize(8, Cell::default());
        let mut module = song(cells);
        module.instruments[0].fadeout = 65536;
        let mut ft2 = player(module.clone());
        peaks(&mut ft2, 960 * 12);
        assert!(peaks(&mut ft2, 960 * 12).0 < 1e-4);
        module.quirks.unset(Quirk::KeyOffFades);
        let mut other = player(module);
        peaks(&mut other, 960 * 12);
        assert!(peaks(&mut other, 960 * 12).0 > 0.05);
    }

    #[test]
    fn balance_keeps_the_near_side_whole() {
        // OpenMPT 1.17's levels: in the centre both sides are whole; panned
        // a quarter of the way left, the left stays whole and the right
        // drops to half.
        let level = |pan: u8, law: PanLaw| {
            let mut cells = vec![Cell { vol_cmd: VolCmd::Panning, vol: pan, ..cell(61, 1) }];
            cells.resize(8, Cell::default());
            let mut module = song(cells);
            module.pan_law = law;
            let mut player = player(module);
            peaks(&mut player, 4_000)
        };
        let (left, right) = level(32, PanLaw::Balance);
        let (linear, _) = level(32, PanLaw::Linear);
        assert!((left - right).abs() < 0.01 * left, "{left} {right}");
        assert!((left - 2.0 * linear).abs() < 0.02 * left, "{left} {linear}");
        let (left, right) = level(16, PanLaw::Balance);
        assert!((right / left - 0.5).abs() < 0.03, "{left} {right}");
    }
}
