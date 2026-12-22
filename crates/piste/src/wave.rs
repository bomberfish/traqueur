//! Samples prepared for playback.
//!
//! The mixer's inner loop reads a few frames either side of the play
//! position and must not be slowed by loop or direction checks. So each
//! sample is laid out once, at load, as a buffer the loop can run straight
//! through: ping-pong loops are unrolled into forward loops, and a few
//! guard frames after the end continue the loop (or silence), so reads past
//! the loop point see what will play next.

use crate::mixer::FRAC_BITS;
use crate::module::{Loop, LoopKind, Sample};

/// Frames kept before the first playable frame.
pub(crate) const GUARD_BEFORE: usize = 4;
/// Frames kept after the last playable frame.
pub(crate) const GUARD_AFTER: usize = 8;
/// Frames of its last value that a sample which rests on it goes round.
const REST: u32 = 64;

/// One playable layout of a sample.
#[derive(Clone, Debug, Default)]
pub(crate) struct Wave {
    /// `GUARD_BEFORE` frames, the playable frames, `GUARD_AFTER` frames.
    /// For a stereo sample this is the left channel.
    pub data: Vec<i16>,
    /// The right channel laid out the same way; empty for a mono sample.
    pub right: Vec<i16>,
    /// Playable frames when the wave does not loop.
    pub end: u32,
    /// The loop, in playable frames; `loop_end == 0` when there is none.
    pub loop_start: u32,
    pub loop_end: u32,
    /// The loop is only one value, over and over: see [`Prepared::rest`].
    pub rests: bool,
}

impl Wave {
    pub fn is_empty(&self) -> bool {
        self.end == 0
    }

    pub fn loops(&self) -> bool {
        self.loop_end > self.loop_start
    }

    pub fn is_stereo(&self) -> bool {
        !self.right.is_empty()
    }

    /// Has a sample without a loop go on at one value, or its last, instead
    /// of ending: a loop of nothing else.
    fn rest(&mut self, on: Option<i16>) {
        if self.loops() || self.is_empty() {
            return;
        }
        let end = GUARD_BEFORE + self.end as usize;
        for data in [&mut self.data, &mut self.right].into_iter().filter(|data| data.len() >= end) {
            data.truncate(end);
            let last = on.unwrap_or(data[end - 1]);
            data.extend(std::iter::repeat_n(last, REST as usize + GUARD_AFTER));
        }
        (self.loop_start, self.loop_end) = (self.end, self.end + REST);
        self.end = self.loop_end;
        self.rests = true;
    }

    /// Whether a frame is past the last of a sample that does not loop.
    pub fn is_past(&self, frame: u32) -> bool {
        if self.rests { frame >= self.loop_start } else { !self.loops() && frame >= self.end }
    }

    /// Lays out a sample's channels with `loop_` applied.
    fn build_stereo(left: &[i16], right: &[i16], loop_: Loop, turn: Turn) -> Wave {
        let mut wave = Wave::build_turning(left, loop_, turn);
        if right.len() == left.len() && !right.is_empty() {
            wave.right = Wave::build_turning(right, loop_, turn).data;
        }
        wave
    }

    /// Lays out `frames` with `loop_` applied. Frames after a loop's end are
    /// never reached, so they are dropped.
    #[cfg(test)]
    fn build(frames: &[i16], loop_: Loop) -> Wave {
        Wave::build_turning(frames, loop_, Turn::AtEnd)
    }

    fn build_turning(frames: &[i16], loop_: Loop, turn: Turn) -> Wave {
        let length = frames.len() as u32;
        let (start, end) = (loop_.start.min(length), loop_.end.min(length));
        let active = loop_.kind != LoopKind::None && end > start && end - start >= 1;

        let mut data = Vec::new();
        if !active {
            data.reserve(frames.len() + GUARD_BEFORE + GUARD_AFTER);
            let first = frames.first().copied().unwrap_or(0);
            data.extend(std::iter::repeat_n(first, GUARD_BEFORE));
            data.extend_from_slice(frames);
            data.extend(std::iter::repeat_n(0, GUARD_AFTER));
            return Wave { data, end: length, ..Wave::default() };
        }

        // The loop as it plays, as a forward run of frames.
        let body = &frames[start as usize..end as usize];
        if loop_.kind == LoopKind::PingPong && turn == Turn::OnLastFrame {
            return Wave::build_impulse(frames, start, end);
        }
        let mut unrolled: Vec<i16> = body.to_vec();
        if loop_.kind == LoopKind::PingPong {
            // The way back mirrors the position about the loop's end: the
            // frame at the end itself (held from the last one), then back
            // down to the frame after the start, where the forward run
            // resumes. A cycle is exactly twice the loop.
            unrolled.push(body[body.len() - 1]);
            unrolled.extend(body[1..].iter().rev());
        }
        let loop_len = unrolled.len();

        data.reserve(start as usize + loop_len + GUARD_BEFORE + GUARD_AFTER);
        // What precedes frame 0: silence-like, or the loop's tail when the
        // loop starts at 0 and frame 0 really is preceded by it.
        for index in 0..GUARD_BEFORE {
            let value = if start == 0 {
                unrolled[(loop_len * GUARD_BEFORE + index - GUARD_BEFORE) % loop_len]
            } else {
                frames[0]
            };
            data.push(value);
        }
        data.extend_from_slice(&frames[..start as usize]);
        data.extend_from_slice(&unrolled);
        for index in 0..GUARD_AFTER {
            data.push(unrolled[index % loop_len]);
        }
        Wave { data, right: Vec::new(), end: start + loop_len as u32, loop_start: start, loop_end: start + loop_len as u32, rests: false }
    }

    /// Impulse Tracker's ping-pong loop, frame for frame as its mixers
    /// play it. The position turns about the loop's end on the way up and
    /// half a frame above its start on the way down, a cycle of one frame
    /// less than twice the loop. Each frame is read with the one after it
    /// in the sample, whichever way the loop is going: at the top that is
    /// the frame after the loop or, at the sample's end, the padding the
    /// drivers put there, a copy of the frame two before the end.
    ///
    /// Laid out as the first run up, then the cycle from the top turn:
    /// that padding frame, down to the frame after the start, which comes
    /// twice, and up again to the last.
    fn build_impulse(frames: &[i16], start: u32, end: u32) -> Wave {
        let body = &frames[start as usize..end as usize];
        let length = body.len();
        let top = match frames.get(end as usize) {
            Some(&after) => after,
            None if length >= 2 => body[length - 2],
            None => 0,
        };
        let mut cycle = Vec::with_capacity(2 * length - 1);
        cycle.push(top);
        cycle.extend(body[1..].iter().rev());
        cycle.extend_from_slice(&body[1..]);

        let mut data = Vec::with_capacity(start as usize + length + cycle.len() + GUARD_BEFORE + GUARD_AFTER);
        data.extend(std::iter::repeat_n(frames[0], GUARD_BEFORE));
        data.extend_from_slice(&frames[..end as usize]);
        data.extend_from_slice(&cycle);
        for index in 0..GUARD_AFTER {
            data.push(cycle[index % cycle.len()]);
        }
        let loop_start = end;
        let loop_end = end + cycle.len() as u32;
        Wave { data, right: Vec::new(), end: loop_end, loop_start, loop_end, rests: false }
    }

    /// For a position in an unrolled ping-pong loop laid out with `turn`,
    /// the position in the sample as loaded, and whether it is on its way
    /// back.
    fn fold(&self, position: u64, turn: Turn) -> (u64, bool) {
        const ONE: u64 = 1 << FRAC_BITS;
        let fixed = |frames: u32| (frames as u64) << FRAC_BITS;
        if !self.loops() {
            return (position, false);
        }
        match turn {
            Turn::AtEnd => {
                let turn = fixed(self.loop_end) - (fixed(self.loop_end) - fixed(self.loop_start)) / 2;
                if position >= turn { ((2 * turn).saturating_sub(position + ONE), true) } else { (position, false) }
            }
            Turn::OnLastFrame => {
                // `loop_start` is the loop's end; the cycle is 2 * length - 1.
                let length = (self.loop_end - self.loop_start).div_ceil(2);
                let end = fixed(self.loop_start);
                if position < end {
                    return (position, false);
                }
                let into = position - end;
                if into + ONE / 2 < fixed(length) {
                    (end.saturating_sub(into).min(end - ONE), true)
                } else {
                    (end - fixed(length) + (into + ONE - fixed(length)), false)
                }
            }
        }
    }
}

/// Where a ping-pong loop turns back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Turn {
    /// At the loop's end, as if a mirror stood there.
    #[default]
    AtEnd,
    /// On the loop's last frame, which is then not played twice (Impulse
    /// Tracker's own mixer).
    OnLastFrame,
}

/// Which way a voice plays its sample, and so which layout it reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Forwards, through `main` (or `sustain`).
    #[default]
    Forwards,
    /// Backwards, looping backwards through the sample's loop.
    Backwards,
    /// Backwards through the whole sample, once, its loop ignored.
    Whole,
    /// Backwards through the whole sample, then on to and fro over all
    /// of it.
    Bouncing,
    /// Forwards, through a sustain loop of the other kind: to and fro for
    /// one that starts over, and the other way about (UltraTracker).
    Turned,
}

/// A sample laid out backwards: playing these forwards plays it in
/// reverse. Only songs with effects that play backwards have them.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reversed {
    /// The loop mirrored, for [`Layout::Backwards`].
    looped: Wave,
    /// No loop, for [`Layout::Whole`].
    whole: Wave,
    /// A ping-pong loop over everything, for [`Layout::Bouncing`].
    bouncing: Wave,
    /// For [`Layout::Turned`], forwards; empty unless `held`.
    turned: Wave,
    /// `looped` is through the sample's sustain loop, not its other.
    held: bool,
}

/// A sample's playback layouts.
#[derive(Clone, Debug, Default)]
pub(crate) struct Prepared {
    /// What plays once the key is released, or always when there is no
    /// sustain loop.
    pub main: Wave,
    /// What plays while the key is held, when the sample has a sustain loop.
    pub sustain: Option<Wave>,
    /// The loops in the original sample, to translate a position in
    /// `sustain` back into `main` on release.
    sustain_loop: Loop,
    main_loop: Loop,
    turn: Turn,
    /// Frames in the sample as loaded.
    pub frames: u32,
    /// The backwards layouts, when the song may want them.
    reversed: Option<Box<Reversed>>,
}

impl Prepared {
    /// Builds the layouts and takes the sample's raw data, so the frames are
    /// held once.
    #[cfg(test)]
    pub fn take(sample: &mut Sample) -> Prepared {
        Prepared::take_turning(sample, Turn::AtEnd)
    }

    /// The same, with the ping-pong loops turning as `turn` says.
    #[cfg(test)]
    pub fn take_turning(sample: &mut Sample, turn: Turn) -> Prepared {
        Prepared::take_with(sample, turn, false, false)
    }

    /// The same, with the backwards layouts too if `backwards`: through the
    /// sustain loop if `held`.
    pub fn take_with(sample: &mut Sample, turn: Turn, backwards: bool, held: bool) -> Prepared {
        let frames = std::mem::take(&mut sample.data);
        let right = std::mem::take(&mut sample.right);
        let length = frames.len() as u32;
        let reversed = (backwards && length > 0).then(|| {
            let mirrored: Vec<i16> = frames.iter().rev().copied().collect();
            let mirrored_right: Vec<i16> = right.iter().rev().copied().collect();
            let loop_ = if held { sample.sustain } else { sample.loop_ };
            let kind = match loop_.kind {
                LoopKind::PingPong => LoopKind::Forward,
                LoopKind::Forward => LoopKind::PingPong,
                LoopKind::None => LoopKind::None,
            };
            let looped = if loop_.is_active() && loop_.end <= length {
                Loop { start: length - loop_.end, end: length - loop_.start, ..loop_ }
            } else {
                Loop::default()
            };
            let everything = Loop { kind: LoopKind::PingPong, start: 0, end: length };
            Box::new(Reversed {
                looped: Wave::build_stereo(&mirrored, &mirrored_right, looped, turn),
                whole: Wave::build_stereo(&mirrored, &mirrored_right, Loop::default(), turn),
                bouncing: Wave::build_stereo(&mirrored, &mirrored_right, everything, turn),
                turned: if held { Wave::build_stereo(&frames, &right, Loop { kind, ..loop_ }, turn) } else { Wave::default() },
                held,
            })
        });
        let main = Wave::build_stereo(&frames, &right, sample.loop_, turn);
        let sustain_valid = sample.sustain.is_active() && sample.sustain.end <= length;
        let sustain = sustain_valid.then(|| Wave::build_stereo(&frames, &right, sample.sustain, turn));
        let clamped = |loop_: Loop| Loop { start: loop_.start.min(length), end: loop_.end.min(length), ..loop_ };
        Prepared {
            main_loop: if main.loops() { clamped(sample.loop_) } else { Loop::default() },
            main,
            sustain,
            sustain_loop: if sustain_valid { sample.sustain } else { Loop::default() },
            turn,
            frames: length,
            reversed,
        }
    }

    /// Has the sample rest where it would end, as a Gravis Ultrasound's voices
    /// do: on a value, or its last.
    pub fn rest(&mut self, on: Option<i16>) {
        self.main.rest(on);
        if let Some(reversed) = &mut self.reversed {
            reversed.whole.rest(on);
            reversed.looped.rest(on);
        }
    }

    /// The layout a voice reads: `main`, `sustain` while that is held, or
    /// a backwards one (`main` if the song has none).
    pub fn wave(&self, in_sustain: bool, layout: Layout) -> &Wave {
        match (layout, &self.reversed, &self.sustain) {
            (Layout::Forwards, _, Some(sustain)) if in_sustain => sustain,
            (Layout::Forwards, _, _) | (_, None, _) => &self.main,
            (Layout::Backwards, Some(reversed), _) => &reversed.looped,
            (Layout::Whole, Some(reversed), _) => &reversed.whole,
            (Layout::Bouncing, Some(reversed), _) => &reversed.bouncing,
            (Layout::Turned, Some(reversed), _) => &reversed.turned,
        }
    }

    /// Whether the backwards layouts were made.
    pub fn has_reversed(&self) -> bool {
        self.reversed.is_some()
    }

    /// A position (frames with `FRAC_BITS` fractional bits) in the `main`
    /// layout or a backwards one, as a frame of the sample as loaded.
    fn to_original(&self, position: u64, layout: Layout) -> u64 {
        const ONE: u64 = 1 << FRAC_BITS;
        let fixed = |frames: u32| (frames as u64) << FRAC_BITS;
        let wave = self.wave(false, layout);
        let ping_pong = match layout {
            Layout::Backwards if self.reversed.as_ref().is_some_and(|reversed| reversed.held) => {
                self.sustain_loop.kind == LoopKind::PingPong
            }
            Layout::Forwards | Layout::Backwards => self.main_loop.kind == LoopKind::PingPong,
            Layout::Turned => self.sustain_loop.kind == LoopKind::Forward,
            Layout::Whole => false,
            Layout::Bouncing => true,
        };
        // A run back through an unrolled ping-pong loop, folded over.
        let folded = if ping_pong { wave.fold(position, self.turn).0 } else { position };
        match layout {
            Layout::Forwards | Layout::Turned => folded,
            _ => fixed(self.frames).saturating_sub(folded + ONE),
        }
    }

    /// The position in `to` of a voice at `position` in `from`, playing
    /// the same frame the other way round.
    pub fn turn_around(&self, position: u64, from: Layout, to: Layout) -> u64 {
        const ONE: u64 = 1 << FRAC_BITS;
        let original = self.to_original(position, from);
        let frames = (self.frames as u64) << FRAC_BITS;
        match to {
            Layout::Forwards | Layout::Turned => original,
            _ => frames.saturating_sub(original + ONE),
        }
    }

    /// Where playback continues in `main` after leaving `sustain` at
    /// `position` (frames with `FRAC_BITS` fractional bits).
    ///
    /// A note that was on its way back through a ping-pong sustain loop
    /// turns forward, unless the sample's own loop is ping-pong too: then
    /// it keeps going backwards, as Impulse Tracker's does.
    pub fn release_position(&self, position: u64) -> u64 {
        let fixed = |frames: u32| (frames as u64) << FRAC_BITS;
        // Back to a position in the sample as loaded, and a direction.
        let (start, end) = (self.sustain_loop.start, self.sustain_loop.end);
        let (mut original, mut backwards) = (position, false);
        if self.turn == Turn::OnLastFrame && self.sustain_loop.kind == LoopKind::PingPong {
            if let Some(sustain) = &self.sustain {
                (original, backwards) = sustain.fold(position, self.turn);
            }
        } else if end > start && position >= fixed(end) {
            original = fixed(end).saturating_sub(position - fixed(end)).max(fixed(start));
            backwards = true;
        }
        if !self.main.loops() || self.main.rests {
            return original;
        }

        // Then into the sample's own loop.
        let (start, end) = (self.main_loop.start, self.main_loop.end);
        let length = fixed(end - start);
        if original > fixed(end) {
            original = fixed(start) + (original - fixed(end)) % length;
        }
        if self.main_loop.kind != LoopKind::PingPong || !backwards {
            return original;
        }
        if original < fixed(start) {
            // Below the loop there is nowhere to go back to: it turns at
            // once, as it would at the loop's start.
            let turned = 2 * fixed(start) - original;
            return if turned >= (fixed(start) + fixed(end)) / 2 { fixed(start) } else { turned };
        }
        // The mirrored half of the unrolled loop is the way back: a frame
        // so far below the loop's end sits as far past it.
        (2 * fixed(end)).saturating_sub(original)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames() -> Vec<i16> {
        (0..10).collect()
    }

    #[test]
    fn unlooped_waves_are_padded() {
        let wave = Wave::build(&frames(), Loop::default());
        assert_eq!(wave.end, 10);
        assert!(!wave.loops());
        assert_eq!(wave.data.len(), 10 + GUARD_BEFORE + GUARD_AFTER);
        assert_eq!(&wave.data[..GUARD_BEFORE], &[0; GUARD_BEFORE]);
        assert_eq!(wave.data[GUARD_BEFORE + 9], 9);
        assert_eq!(wave.data[GUARD_BEFORE + 10], 0);
    }

    #[test]
    fn forward_loops_continue_into_the_guard() {
        let wave = Wave::build(&frames(), Loop { kind: LoopKind::Forward, start: 4, end: 8 });
        assert_eq!((wave.loop_start, wave.loop_end, wave.end), (4, 8, 8));
        let playable = &wave.data[GUARD_BEFORE..];
        assert_eq!(&playable[..8], &[0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(&playable[8..16], &[4, 5, 6, 7, 4, 5, 6, 7]);
    }

    #[test]
    fn ping_pong_loops_are_unrolled() {
        let wave = Wave::build(&frames(), Loop { kind: LoopKind::PingPong, start: 2, end: 5 });
        assert_eq!((wave.loop_start, wave.loop_end), (2, 8));
        let playable = &wave.data[GUARD_BEFORE..];
        assert_eq!(&playable[..8], &[0, 1, 2, 3, 4, 4, 4, 3]);
        assert_eq!(&playable[8..11], &[2, 3, 4]);
    }

    #[test]
    fn a_loop_from_zero_is_preceded_by_its_own_tail() {
        let wave = Wave::build(&frames(), Loop { kind: LoopKind::Forward, start: 0, end: 3 });
        assert_eq!(&wave.data[..GUARD_BEFORE], &[2, 0, 1, 2]);
    }

    #[test]
    fn stereo_samples_keep_both_channels() {
        let mut sample = Sample {
            data: frames(),
            right: frames().iter().map(|frame| -frame).collect(),
            loop_: Loop { kind: LoopKind::PingPong, start: 2, end: 5 },
            ..Sample::default()
        };
        let prepared = Prepared::take(&mut sample);
        assert!(prepared.main.is_stereo());
        assert_eq!(prepared.main.right.len(), prepared.main.data.len());
        let (left, right) = (&prepared.main.data[GUARD_BEFORE..], &prepared.main.right[GUARD_BEFORE..]);
        assert_eq!(&left[..8], &[0, 1, 2, 3, 4, 4, 4, 3]);
        assert_eq!(&right[..8], &[0, -1, -2, -3, -4, -4, -4, -3]);
    }

    #[test]
    fn release_maps_back_into_the_sample() {
        let mut sample = Sample {
            data: frames(),
            sustain: Loop { kind: LoopKind::PingPong, start: 2, end: 5 },
            ..Sample::default()
        };
        let prepared = Prepared::take(&mut sample);
        assert!(sample.data.is_empty());
        assert_eq!(prepared.frames, 10);
        let released = |position: u32| (prepared.release_position((position as u64) << FRAC_BITS) >> FRAC_BITS) as u32;
        assert_eq!(released(3), 3);
        // Position 5 in the sustain wave is the mirror itself, past frame 4.
        assert_eq!(released(5), 5);
        assert_eq!(released(6), 4);
        assert_eq!(released(7), 3);
    }

    #[test]
    fn impulse_tracker_turns_about_the_end_and_half_a_frame_above_the_start() {
        // Up through 2, 3, 4; then the cycle: frame 5, read beside frame 4
        // at the top turn, back down to 3, which comes twice, and up to 4.
        let wave = Wave::build_turning(&frames(), Loop { kind: LoopKind::PingPong, start: 2, end: 5 }, Turn::OnLastFrame);
        assert_eq!((wave.loop_start, wave.loop_end, wave.end), (5, 10, 10));
        let playable = &wave.data[GUARD_BEFORE..];
        assert_eq!(&playable[..10], &[0, 1, 2, 3, 4, 5, 4, 3, 3, 4]);
        assert_eq!(&playable[10..15], &[5, 4, 3, 3, 4]);
        // At the sample's end, the padding is the frame two before it.
        let wave = Wave::build_turning(&frames(), Loop { kind: LoopKind::PingPong, start: 6, end: 10 }, Turn::OnLastFrame);
        assert_eq!(&wave.data[GUARD_BEFORE + 10..GUARD_BEFORE + 17], &[8, 9, 8, 7, 7, 8, 9]);
    }

    #[test]
    fn backwards_layouts_mirror_the_sample() {
        let mut sample = Sample { data: frames(), loop_: Loop { kind: LoopKind::Forward, start: 2, end: 6 }, ..Sample::default() };
        let prepared = Prepared::take_with(&mut sample, Turn::AtEnd, true, false);
        assert!(prepared.has_reversed());
        // The loop, mirrored: frames 5, 4, 3, 2 over and over.
        let looped = prepared.wave(false, Layout::Backwards);
        assert_eq!((looped.loop_start, looped.loop_end), (4, 8));
        assert_eq!(&looped.data[GUARD_BEFORE..GUARD_BEFORE + 12], &[9, 8, 7, 6, 5, 4, 3, 2, 5, 4, 3, 2]);
        // The whole sample once, and to and fro.
        let whole = prepared.wave(false, Layout::Whole);
        assert_eq!((whole.end, whole.loops()), (10, false));
        assert_eq!(whole.data[GUARD_BEFORE], 9);
        assert!(prepared.wave(false, Layout::Bouncing).loops());
        // Frame 3 forwards is frame 3 backwards, at position 6.
        let at = |frame: u64| frame << FRAC_BITS;
        assert_eq!(prepared.turn_around(at(3), Layout::Forwards, Layout::Backwards), at(6));
        assert_eq!(prepared.turn_around(at(6), Layout::Backwards, Layout::Forwards), at(3));
        // Without the effects that want them, there are none.
        let mut sample = Sample { data: frames(), ..Sample::default() };
        let plain = Prepared::take_with(&mut sample, Turn::AtEnd, false, false);
        assert!(!plain.has_reversed());
        assert_eq!(plain.wave(false, Layout::Backwards).data, plain.main.data);
    }

    #[test]
    fn release_keeps_going_backwards_through_a_ping_pong_loop() {
        // Sustain loop over frames 6..9, the sample's own over 2..8.
        let mut sample = Sample {
            data: frames(),
            sustain: Loop { kind: LoopKind::PingPong, start: 6, end: 9 },
            loop_: Loop { kind: LoopKind::PingPong, start: 2, end: 8 },
            ..Sample::default()
        };
        let prepared = Prepared::take_turning(&mut sample, Turn::OnLastFrame);
        let released = |position: u32| (prepared.release_position((position as u64) << FRAC_BITS) >> FRAC_BITS) as u32;
        // Forwards at frame 7: carries on forwards.
        assert_eq!(released(7), 7);
        // The sustain wave runs up to frame 8, then 9 (the frame after the
        // loop), 8, 7, 7, 8. Position 11 is frame 7 on the way back, which
        // in the main wave (up to 7, then 8, 7, 6, ...) is position 9.
        assert_eq!(released(11), 9);
        assert_eq!(prepared.main.data[GUARD_BEFORE + 9], 7);
    }
}
