//! A sounding note: the mixer's cursor and gains, plus the envelope, fade
//! and automatic-vibrato state that carry on after its channel moves on.

use crate::mixer::{Cursor, Filter, Gains};
use crate::module::{Envelope, Format, Module, NewNoteAction, Sample};
use crate::song::Song;

/// A position in an envelope.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct EnvelopeCursor {
    pub tick: u16,
    pub ended: bool,
}

impl EnvelopeCursor {
    /// The envelope's value now (0.0..=64.0), then moves on a tick. Also
    /// returns whether the envelope has run to its end.
    pub fn step(&mut self, envelope: &Envelope, released: bool, fasttracker: bool, skips: bool) -> (f32, bool) {
        let points = &envelope.points;
        let Some(last) = points.last() else { return (64.0, true) };
        if !fasttracker {
            if skips {
                self.skip_to_point(envelope);
            }
            return self.step_impulse(envelope, released);
        }

        let value = value_at(envelope, self.tick);
        if self.ended {
            return (value, true);
        }

        // FastTracker moves on, then looks where it has landed: a position
        // that lands on the loop's end is the loop's start on the same
        // tick, so the end point itself is never heard and a cycle lasts
        // exactly the distance between the two points.
        let mut next = self.tick.saturating_add(1);
        let held = !released && envelope.sustain.is_some();
        if let Some((start, end)) = envelope.loop_ {
            // Except that a loop ending where the sustain does lets go of
            // the envelope once the key has been released.
            let escape = released && envelope.sustain.is_some_and(|(_, sustain_end)| sustain_end == end);
            if next == points[end as usize].tick && !escape {
                next = points[start as usize].tick;
            }
        }
        if held {
            if let Some((start, end)) = envelope.sustain {
                if next == points[end as usize].tick.saturating_add(1) {
                    next = points[start as usize].tick;
                }
            }
            self.tick = next;
        } else if next > last.tick {
            self.tick = last.tick;
            self.ended = true;
        } else {
            self.tick = next;
        }
        (value, self.ended)
    }
}

impl EnvelopeCursor {
    /// The value last read from an Impulse Tracker envelope that is not
    /// moving, or `None` if it has not been read at all.
    pub fn held(&self, envelope: &Envelope) -> Option<f32> {
        (self.tick > 0 && !envelope.points.is_empty()).then(|| value_at_impulse(envelope, self.tick - 1))
    }

    /// Moves from the tick before a point to the point itself, unless
    /// there is a point on that tick as well.
    fn skip_to_point(&mut self, envelope: &Envelope) {
        let after = envelope.points.iter().find(|point| point.tick >= self.tick);
        if after.is_some_and(|point| self.tick > 0 && point.tick == self.tick + 1) {
            self.tick += 1;
        }
    }

    /// Impulse Tracker's envelope clock. `tick` is the position the next
    /// tick will read. While the key is held the sustain loop is all there
    /// is; after that the envelope's own loop takes over, and a position
    /// past either loop's end goes back to its start, however far past.
    /// The envelope has ended on the tick after its last point was read.
    fn step_impulse(&mut self, envelope: &Envelope, released: bool) -> (f32, bool) {
        let points = &envelope.points;
        let Some(last) = points.last() else { return (64.0, true) };
        let tick_of = |index: u8| points.get(index as usize).map_or(last.tick, |point| point.tick);
        let mut position = self.tick;
        let mut ended = false;
        let (start, end) = match (envelope.sustain, envelope.loop_) {
            (Some((start, end)), _) if !released => (tick_of(start), tick_of(end).saturating_add(1)),
            (_, Some((start, end))) => (tick_of(start), tick_of(end).saturating_add(1)),
            _ => {
                ended = position >= last.tick;
                (last.tick, last.tick)
            }
        };
        if position >= end {
            position = start;
        }
        self.tick = position.saturating_add(1);
        self.ended = ended;
        (value_at_impulse(envelope, position), ended)
    }
}

/// An Impulse Tracker envelope's value at a tick. Where two points share
/// a tick, the first of them is the value on that tick.
fn value_at_impulse(envelope: &Envelope, tick: u16) -> f32 {
    let points = &envelope.points;
    let Some(last) = points.last() else { return 64.0 };
    let Some(index) = points.iter().position(|point| point.tick >= tick) else { return last.value as f32 };
    let b = points[index];
    if b.tick == tick || index == 0 {
        return b.value as f32;
    }
    let a = points[index - 1];
    // Counted in 65536ths, by a step whose own remainder is dropped.
    let step = ((b.value as i32 - a.value as i32) << 16) / (b.tick - a.tick).max(1) as i32;
    (((a.value as i32) << 16) + step * (tick - a.tick) as i32) as f32 / 65536.0
}

/// An envelope's value at a tick, between the two points around it.
fn value_at(envelope: &Envelope, tick: u16) -> f32 {
    let points = &envelope.points;
    let Some(last) = points.last() else { return 64.0 };
    let after = points.iter().position(|point| point.tick > tick);
    match after {
        Some(0) => points[0].value as f32,
        Some(index) => {
            let (a, b) = (points[index - 1], points[index]);
            let span = (b.tick - a.tick).max(1) as f32;
            let along = (tick - a.tick) as f32 / span;
            a.value as f32 + (b.value as f32 - a.value as f32) * along
        }
        None => last.value as f32,
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Voice {
    pub active: bool,
    /// Still under its channel's control; otherwise it plays out alone.
    pub foreground: bool,
    /// Fading out fast, then free.
    pub dying: bool,
    /// Dying and already silent when the tick began: it runs on, unheard,
    /// to the tick's end (Impulse Tracker's channels do, and where one
    /// stops matters if its sample is taken up again).
    pub stopping: bool,
    /// Just started: its first ramp is the short one.
    pub fresh: bool,
    /// It was, as this tick began.
    pub started: bool,
    /// In FastTracker 2, the gains of the note it took over from.
    pub outgoing: Gains,
    /// On a Gravis Ultrasound, the balance the note started with.
    pub balance: Option<u8>,
    /// On a Gravis Ultrasound, the whole sample the voice had reached as
    /// the last tick began.
    pub reached: u64,
    /// The volume it was last set to there, 0 to 64.
    pub volume_set: u8,
    /// Frames until it starts to sound, on a card that takes its time.
    pub late: u32,
    /// The card's own volume an X-Tracker track's voice was last sent to.
    pub card_volume: u16,
    /// Scream Tracker's note cut: the voice stands still until its pitch
    /// (period, vibrato and arpeggio) next changes from this.
    pub halted: Option<(i32, i32, i32)>,
    /// The pattern channel it belongs to.
    pub channel: usize,
    pub sample: usize,
    /// One-based; 0 when the module has no instruments.
    pub instrument: usize,
    /// The instrument whose global volume the note keeps, where that is
    /// not `instrument`: Impulse Tracker works a note's level out as it
    /// starts.
    pub level_instrument: Option<usize>,
    /// Impulse Tracker, for a note let go: the note and instrument number
    /// it goes by in duplicate checks, and whether one has dealt with it.
    pub known_as: (u8, usize),
    pub checked: bool,
    /// The level the mixer last worked out, 0 to 128 as Impulse Tracker
    /// counts it, before any muting: macros can send it (`u`).
    pub final_volume: u8,
    pub pattern_note: u8,
    /// Frames until what the tick has for it happens: until then a new note
    /// is silent, and one that is ending goes on as it was (PolyTracker).
    pub wait: u32,
    /// The pitch the card is yet to be told of, if any (as the cursor's
    /// increment), and the frames until it is.
    pub coming: Option<u64>,
    pub turn: u32,
    /// Playing the sample's sustain layout.
    pub in_sustain: bool,
    /// Which way it plays the sample.
    pub layout: crate::wave::Layout,
    pub cursor: Cursor,
    pub gains: Gains,
    pub filter: Filter,
    /// The voice as an Amiga sound channel, when Paula is being imitated.
    pub paula: crate::paula::Channel,
    /// Its place in the stereo field, kept while its level is zero.
    pub paula_pan: (f32, f32),
    /// Its place in the volume table of a tracker mixing in eight bits.
    pub quiet: super::soundblaster::Quiet,
    /// ProTracker's own songs: the block of sample the chip is on, and the
    /// one it goes on to at its end, over and over.
    pub block: Option<super::protracker::Block>,
    pub next_block: super::protracker::Block,
    /// ProTracker: the sample to take over when this one's loop ends.
    pub swap: Option<usize>,
    /// Frames to go until it does, when that falls in this chunk.
    pub swap_due: u32,
    /// How far past the old sample's end the cursor will then be.
    pub swap_past: u64,

    pub period: i32,
    pub arpeggio: i32,
    pub c5_speed: u32,
    pub volume: i32,
    pub channel_volume: i32,
    pub pan: i32,
    pub pan_offset: i32,
    pub volume_swing: i32,
    /// Impulse Tracker's: what it made of the sample's and instrument's
    /// volumes, of 128.
    pub varied_volume: Option<i32>,
    pub surround: bool,
    pub cutoff: u8,
    pub resonance: u8,

    pub volume_envelope: EnvelopeCursor,
    pub panning_envelope: EnvelopeCursor,
    /// FastTracker 2's own envelope state, for its files.
    pub ft2_volume: super::fasttracker::Ft2Envelope,
    pub ft2_panning: super::fasttracker::Ft2Envelope,
    pub pitch_envelope: EnvelopeCursor,
    pub volume_envelope_on: bool,
    pub panning_envelope_on: bool,
    pub pitch_envelope_on: bool,
    pub key_off: bool,
    /// `key_off` as it stood at the end of the last tick.
    pub was_key_off: bool,
    pub fading: bool,
    /// 65536 down to 0.
    pub fade: i32,
    /// FastTracker 2's fade-out per tick, taken from the instrument when
    /// the envelopes last started over (none: the instrument's own).
    pub fade_step: Option<u32>,
    /// Extra fade per tick for auditioned notes, which have no key to release.
    pub audition_fade: i32,
    pub new_note_action: NewNoteAction,

    pub vibrato_position: u8,
    pub vibrato_depth: u32,
    /// Whether a FastTracker automatic vibrato has swept in all the way.
    pub vibrato_swept: bool,
    /// FastTracker 2: how much the depth grows a tick, 0 when it has got
    /// there. It is the channel's, and stands until an instrument number
    /// starts the vibrato over.
    pub vibrato_step: Option<u32>,
    /// The sample whose automatic vibrato is in force, if not its own.
    pub vibrato_sample: Option<usize>,

    /// Where the voice is in its instrument's scripts, if it has any.
    pub synth: super::synth::SynthVoice,
}

impl Voice {
    /// Counts off some frames of its wait, which is no shorter unless over.
    /// Returns whether they were waited.
    #[inline]
    pub fn wait_for(&mut self, frames: usize) -> bool {
        if self.wait == 0 {
            return false;
        }
        self.wait = self.wait.saturating_sub(frames as u32);
        true
    }

    /// Keeps to the pitch it had, for some frames more.
    pub fn turn_after(&mut self, frames: u32, before: u64) {
        if frames > 0 && before != self.cursor.increment {
            (self.coming, self.turn) = (Some(self.cursor.increment), frames);
            self.cursor.increment = before;
        }
    }

    /// Counts off some frames of that, which is no shorter unless over.
    #[inline]
    pub fn turn_for(&mut self, frames: usize) {
        if self.turn == 0 {
            if let Some(increment) = self.coming.take() {
                self.cursor.increment = increment;
            }
        }
        self.turn = self.turn.saturating_sub(frames as u32);
    }

    /// Past its sample's end, going round the silence ProTracker leaves the
    /// chip on.
    pub fn resting(&self) -> bool {
        self.block.is_some_and(|block| block.sample.is_none())
    }

    /// Silences the note for good: Impulse Tracker's cut is a fade that
    /// is over at once.
    pub fn cut(&mut self) {
        self.dying = true;
        self.fading = true;
        self.fade = 0;
    }

    /// Starts all three envelopes over.
    pub fn reset_envelopes(&mut self) {
        self.volume_envelope = EnvelopeCursor::default();
        self.panning_envelope = EnvelopeCursor::default();
        self.pitch_envelope = EnvelopeCursor::default();
    }

    /// Releases the key: leaves the sustain loop and, where the format
    /// says so, starts the fade-out.
    pub fn release(&mut self, song: &Song, module: &Module) {
        self.key_off = true;
        if self.in_sustain {
            if let Some(prepared) = song.waves.get(self.sample) {
                self.cursor.position = prepared.release_position(self.cursor.position);
            }
            self.in_sustain = false;
        }
        let envelope = self.instrument.checked_sub(1).and_then(|index| module.instruments.get(index));
        match module.format {
            Format::Xm => self.fading = true,
            Format::It => {
                // Without an envelope to finish, or with one that loops for
                // ever, the fade is what ends the note.
                if let Some(instrument) = envelope {
                    let volume = &instrument.volume_envelope;
                    if !self.volume_envelope_on || (volume.loop_.is_some() && instrument.fadeout != 0) {
                        self.fading = true;
                    }
                }
            }
            _ => {}
        }
    }

    /// Impulse Tracker's automatic vibrato, as a slide in sixty-fourths of
    /// a semitone: it moves on, then reads its wave.
    pub fn auto_vibrato_impulse(&mut self, sample: &Sample, random: &mut u32) -> i32 {
        let vibrato = sample.vibrato;
        if vibrato.depth == 0 {
            return 0;
        }
        self.vibrato_depth += vibrato.sweep as u32;
        if self.vibrato_depth >> 8 > vibrato.depth as u32 {
            self.vibrato_depth = (vibrato.depth as u32) << 8 | self.vibrato_depth & 0xFF;
        }
        if vibrato.rate == 0 {
            return 0;
        }
        if vibrato.waveform & 3 != 3 {
            self.vibrato_position = self.vibrato_position.wrapping_add(vibrato.rate);
        }
        let value = crate::tables::impulse_waveform(vibrato.waveform, self.vibrato_position, random);
        (value * (self.vibrato_depth >> 8) as i32) >> 6
    }

    /// This tick's automatic vibrato, in sixty-fourths of a semitone;
    /// positive lowers the pitch.
    pub fn auto_vibrato(&mut self, format: Format, sample: &Sample) -> f64 {
        let vibrato = sample.vibrato;
        if vibrato.depth == 0 {
            return 0.0;
        }
        let full = (vibrato.depth as u32) << 8;
        match format {
            Format::Xm => {
                // The depth sweeps in over `sweep` ticks, for as long as the
                // key is held.
                // (Let go of halfway, FastTracker 2 takes the size of a
                // step for the depth.)
                let depth = if let Some(step) = self.vibrato_step {
                    if step == 0 {
                        self.vibrato_depth
                    } else if self.key_off {
                        step
                    } else {
                        self.vibrato_depth += step;
                        if self.vibrato_depth >> 8 > vibrato.depth as u32 {
                            (self.vibrato_depth, self.vibrato_step) = (full, Some(0));
                        }
                        self.vibrato_depth
                    }
                } else if vibrato.sweep == 0 {
                    self.vibrato_depth = full;
                    full
                } else if self.vibrato_swept {
                    self.vibrato_depth
                } else if !self.key_off {
                    let mut depth = self.vibrato_depth + full / vibrato.sweep as u32;
                    if depth >> 8 > vibrato.depth as u32 {
                        depth = full;
                        self.vibrato_swept = true;
                    }
                    self.vibrato_depth = depth;
                    depth
                } else {
                    full / vibrato.sweep as u32
                };
                self.vibrato_position = self.vibrato_position.wrapping_add(vibrato.rate);
                let position = self.vibrato_position as i32;
                // FastTracker's tables: the sine starts downwards.
                let value = match vibrato.waveform & 3 {
                    0 => -(64.0 * (self.vibrato_position as f64 * std::f64::consts::TAU / 256.0).sin()).round() as i32,
                    1 => {
                        if position > 127 {
                            64
                        } else {
                            -64
                        }
                    }
                    2 => (((position >> 1) + 64) & 127) - 64,
                    _ => ((64 - (position >> 1)) & 127) - 64,
                };
                // A whole period, rounded down.
                ((value * 4 * depth as i32) >> 16) as f64
            }
            Format::It => {
                if vibrato.rate == 0 {
                    return 0.0;
                }
                // The depth creeps up by `sweep` 256ths a tick, and only
                // its whole part counts.
                self.vibrato_depth = (self.vibrato_depth + vibrato.sweep as u32).min(full);
                let depth = (self.vibrato_depth >> 8) as i32;
                let position = self.vibrato_position;
                self.vibrato_position = position.wrapping_add(vibrato.rate);
                let value = match vibrato.waveform & 7 {
                    0 => ((position as f64 * std::f64::consts::TAU / 256.0).sin() * 64.0).round() as i32,
                    1 => 64 - (position as i32 + 1) / 2,
                    // The square wave swings one way only.
                    2 => {
                        if position < 128 {
                            64
                        } else {
                            0
                        }
                    }
                    4 => (position as i32 + 1) / 2 - 64,
                    // A cheap stand-in for IT's random waveform.
                    _ => ((position as i32).wrapping_mul(73) & 127) - 64,
                };
                // Positive raises the pitch, which is a smaller period.
                -((value * depth / 64) as f64)
            }
            _ => 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::EnvelopePoint;

    fn envelope(points: &[(u16, u8)]) -> Envelope {
        Envelope {
            enabled: true,
            points: points.iter().map(|(tick, value)| EnvelopePoint { tick: *tick, value: *value }).collect(),
            ..Envelope::default()
        }
    }

    #[test]
    fn envelopes_interpolate_and_end() {
        let envelope = envelope(&[(0, 64), (4, 0)]);
        let mut cursor = EnvelopeCursor::default();
        let values: Vec<f32> = (0..6).map(|_| cursor.step(&envelope, false, false, false).0).collect();
        assert_eq!(values, [64.0, 48.0, 32.0, 16.0, 0.0, 0.0]);
        assert!(cursor.ended);
    }

    #[test]
    fn sustain_holds_until_release() {
        let mut envelope = envelope(&[(0, 0), (2, 64), (6, 0)]);
        envelope.sustain = Some((1, 1));
        let mut cursor = EnvelopeCursor::default();
        for _ in 0..10 {
            cursor.step(&envelope, false, true, false);
        }
        assert_eq!(cursor.tick, 2);
        assert_eq!(cursor.step(&envelope, true, true, false).0, 64.0);
        assert_eq!(cursor.step(&envelope, true, true, false).0, 48.0);
    }

    #[test]
    fn fasttracker_loops_last_the_distance_between_their_points() {
        // A decaying echo, looped: 64 to 0 over four ticks, again and again.
        let mut envelope = envelope(&[(0, 64), (4, 0)]);
        envelope.loop_ = Some((0, 1));
        let mut cursor = EnvelopeCursor::default();
        let values: Vec<f32> = (0..9).map(|_| cursor.step(&envelope, true, true, false).0).collect();
        // The end point shares its tick with the start: a cycle is 4 ticks.
        assert_eq!(values, [64.0, 48.0, 32.0, 16.0, 64.0, 48.0, 32.0, 16.0, 64.0]);
    }

    #[test]
    fn impulse_tracker_envelopes_end_on_their_last_point() {
        // Impulse Tracker learns that the envelope has ended as it reads
        // the last point.
        let envelope = envelope(&[(0, 64), (2, 0)]);
        let mut cursor = EnvelopeCursor::default();
        let steps: Vec<(f32, bool)> = (0..4).map(|_| cursor.step(&envelope, false, false, false)).collect();
        assert_eq!(steps, [(64.0, false), (32.0, false), (0.0, true), (0.0, true)]);
    }

    #[test]
    fn two_points_on_one_tick_give_impulse_tracker_the_first() {
        let envelope = envelope(&[(0, 64), (0, 40), (4, 0)]);
        let mut cursor = EnvelopeCursor::default();
        let values: Vec<f32> = (0..3).map(|_| cursor.step(&envelope, false, false, false).0).collect();
        assert_eq!(values, [64.0, 30.0, 20.0]);
    }

    #[test]
    fn impulse_tracker_envelopes_go_back_to_a_loop_they_are_past() {
        // A sustain loop on the last point and a loop over the first two:
        // once released, the envelope is past its loop and returns to it.
        let mut envelope = envelope(&[(0, 64), (2, 32), (6, 0)]);
        envelope.sustain = Some((2, 2));
        envelope.loop_ = Some((0, 1));
        let mut cursor = EnvelopeCursor::default();
        for _ in 0..12 {
            cursor.step(&envelope, false, false, false);
        }
        assert_eq!(cursor.step(&envelope, false, false, false).0, 0.0);
        let values: Vec<f32> = (0..4).map(|_| cursor.step(&envelope, true, false, false).0).collect();
        assert_eq!(values, [64.0, 48.0, 32.0, 64.0]);
    }

    #[test]
    fn loops_repeat() {
        let mut envelope = envelope(&[(0, 0), (2, 64), (4, 0)]);
        envelope.loop_ = Some((0, 1));
        let mut cursor = EnvelopeCursor::default();
        let values: Vec<f32> = (0..7).map(|_| cursor.step(&envelope, false, false, false).0).collect();
        assert_eq!(values, [0.0, 32.0, 64.0, 0.0, 32.0, 64.0, 0.0]);
        assert!(!cursor.ended);
    }

    #[test]
    fn impulse_tracker_2_14_envelopes_skip_the_tick_before_a_point() {
        // The levels a note held in the program itself had, tick by tick.
        let points = [(0, 64), (3, 64), (6, 15), (12, 28), (16, 14)];
        let envelope = Envelope {
            enabled: true,
            points: points.into_iter().map(|(tick, value)| EnvelopePoint { tick, value }).collect(),
            sustain: Some((2, 4)),
            ..Envelope::default()
        };
        let levels = |skips: bool| {
            let mut cursor = EnvelopeCursor::default();
            (0..14).map(|_| cursor.step(&envelope, false, false, skips).0.round() as i32).collect::<Vec<_>>()
        };
        assert_eq!(levels(true), [64, 64, 64, 48, 15, 17, 19, 21, 24, 28, 25, 21, 14, 15]);
        assert_eq!(levels(false), [64, 64, 64, 64, 48, 31, 15, 17, 19, 21, 24, 26, 28, 25]);
    }
}
