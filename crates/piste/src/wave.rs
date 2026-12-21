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
            return Wave { data, right: Vec::new(), end: length, loop_start: 0, loop_end: 0 };
        }

        // The loop as it plays, as a forward run of frames.
        let body = &frames[start as usize..end as usize];
        let mut unrolled: Vec<i16> = body.to_vec();
        if loop_.kind == LoopKind::PingPong {
            // The way back mirrors the position about the loop's end: the
            // frame at the end itself (held from the last one), then back
            // down to the frame after the start, where the forward run
            // resumes. A cycle is exactly twice the loop. Impulse Tracker
            // turns on the last frame instead, a cycle one frame shorter.
            if turn == Turn::AtEnd {
                unrolled.push(body[body.len() - 1]);
            }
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
        Wave { data, right: Vec::new(), end: start + loop_len as u32, loop_start: start, loop_end: start + loop_len as u32 }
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
}

impl Prepared {
    /// Builds the layouts and takes the sample's raw data, so the frames are
    /// held once.
    #[cfg(test)]
    pub fn take(sample: &mut Sample) -> Prepared {
        Prepared::take_turning(sample, Turn::AtEnd)
    }

    /// The same, with the ping-pong loops turning as `turn` says.
    pub fn take_turning(sample: &mut Sample, turn: Turn) -> Prepared {
        let frames = std::mem::take(&mut sample.data);
        let right = std::mem::take(&mut sample.right);
        let length = frames.len() as u32;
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
        }
    }

    /// Where playback continues in `main` after leaving `sustain` at
    /// `position` (frames with `FRAC_BITS` fractional bits).
    ///
    /// A note that was on its way back through a ping-pong sustain loop
    /// turns forward, unless the sample's own loop is ping-pong too: then
    /// it keeps going backwards, as Impulse Tracker's does.
    pub fn release_position(&self, position: u64) -> u64 {
        const ONE: u64 = 1 << FRAC_BITS;
        let fixed = |frames: u32| (frames as u64) << FRAC_BITS;
        // The frame a turn mirrors positions about.
        let mirror = |end: u32| match self.turn {
            Turn::AtEnd => fixed(end),
            Turn::OnLastFrame => fixed(end) - ONE,
        };

        // Back to a position in the sample as loaded, and a direction.
        let (start, end) = (self.sustain_loop.start, self.sustain_loop.end);
        let (mut original, mut backwards) = (position, false);
        if end > start && position >= fixed(end) {
            original = mirror(end).saturating_sub(position - fixed(end)).max(fixed(start));
            backwards = true;
        }
        if !self.main.loops() {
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
        // The mirrored half of the unrolled loop is the way back.
        (fixed(end) + mirror(end)).saturating_sub(original)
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
    fn impulse_tracker_turns_on_the_last_frame() {
        let wave = Wave::build_turning(&frames(), Loop { kind: LoopKind::PingPong, start: 2, end: 5 }, Turn::OnLastFrame);
        assert_eq!((wave.loop_start, wave.loop_end), (2, 7));
        let playable = &wave.data[GUARD_BEFORE..];
        assert_eq!(&playable[..7], &[0, 1, 2, 3, 4, 4, 3]);
        assert_eq!(&playable[7..10], &[2, 3, 4]);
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
        // Position 10 of the sustain wave is frame 7 on the way back, which
        // in the main wave (2..8, then 7, 6, 5, 4, 3) is position 8.
        assert_eq!(released(10), 8);
        assert_eq!(prepared.main.data[GUARD_BEFORE + 8], 7);
    }
}
