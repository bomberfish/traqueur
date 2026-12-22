//! What is heard under a dragged seek bar: short pieces of the song from
//! wherever the pointer is, each crossfaded into the next. With the pointer
//! still the song plays on from there for a moment, then fades out.

use piste::Player;

/// Seconds a piece plays before the pointer's next move cuts it off.
const PIECE: f64 = 0.035;
/// Seconds of the crossfade from one piece into the next.
const FADE: f64 = 0.01;
/// Seconds the pointer may rest before the sound fades, and the fade.
const HOLD: f64 = 0.25;
const FADE_OUT: f64 = 0.25;

pub struct Scrubber {
    /// Where the pointer is, in song seconds.
    target: f64,
    /// It has moved since the piece playing began.
    moved: bool,
    /// The drag is over: play on from the target.
    releasing: bool,
    /// Frames since the pointer moved, since the piece began and of its
    /// crossfade done.
    still: usize,
    age: usize,
    fade: usize,
    /// The gain, which fades while the pointer rests.
    level: f32,
    /// How the piece before would have gone on.
    tail: [Vec<f32>; 2],
}

impl Scrubber {
    pub fn new(target: f64) -> Scrubber {
        Scrubber {
            target,
            moved: true,
            releasing: false,
            still: 0,
            // Nothing to wait for: the first piece starts at once.
            age: usize::MAX / 2,
            fade: usize::MAX / 2,
            level: 1.0,
            tail: Default::default(),
        }
    }

    pub fn target(&self) -> f64 {
        self.target
    }

    pub fn move_to(&mut self, target: f64) {
        self.releasing = false;
        if target != self.target {
            self.target = target;
            self.moved = true;
            self.still = 0;
        }
    }

    /// Ends the drag: what follows starts exactly at `target`.
    pub fn release(&mut self, target: f64) {
        self.target = target;
        self.moved = true;
        self.releasing = true;
        self.still = 0;
    }

    /// Released and crossfaded: the player can carry on by itself.
    pub fn done(&self, rate: u32) -> bool {
        self.releasing && !self.moved && self.fade >= frames(FADE, rate)
    }

    /// Fills `left` and `right`, moving the player about as need be.
    pub fn render(&mut self, player: &mut Player, left: &mut [f32], right: &mut [f32], mut taps: Option<&mut [f32]>) {
        let rate = player.rate();
        let (piece, fade, hold) = (frames(PIECE, rate), frames(FADE, rate), frames(HOLD, rate));
        if self.moved && (self.releasing || self.age >= piece) {
            for side in &mut self.tail {
                side.clear();
                side.resize(fade, 0.0);
            }
            let [tail_left, tail_right] = &mut self.tail;
            if self.level > 0.0 {
                player.render(tail_left, tail_right, None);
                for value in tail_left.iter_mut().chain(tail_right.iter_mut()) {
                    *value *= self.level;
                }
            }
            player.seek_exact(self.target);
            (self.moved, self.age, self.fade) = (false, 0, 0);
        }

        let resting = !self.releasing && self.still >= hold;
        if resting && self.level == 0.0 && self.fade >= fade {
            // Faded out: nothing to play until the pointer moves.
            left.fill(0.0);
            right.fill(0.0);
            if let Some(taps) = taps.as_deref_mut() {
                taps.fill(0.0);
            }
        } else {
            // (Past the song's end it is silent.)
            player.render(left, right, taps);
        }

        let (up, down) = (1.0 / fade as f32, 1.0 / frames(FADE_OUT, rate) as f32);
        for index in 0..left.len() {
            self.level = if self.releasing || self.still.saturating_add(index) < hold {
                (self.level + up).min(1.0)
            } else {
                (self.level - down).max(0.0)
            };
            let at = self.fade.saturating_add(index);
            let (mut new, mut old) = (self.level, [0.0; 2]);
            if at < fade {
                // Raised cosines, which add to one.
                let weight = (std::f32::consts::FRAC_PI_2 * (at as f32 + 0.5) / fade as f32).sin().powi(2);
                new *= weight;
                old = [self.tail[0][at] * (1.0 - weight), self.tail[1][at] * (1.0 - weight)];
            }
            left[index] = left[index] * new + old[0];
            right[index] = right[index] * new + old[1];
        }
        self.still = self.still.saturating_add(left.len());
        self.age = self.age.saturating_add(left.len());
        self.fade = self.fade.saturating_add(left.len());
    }
}

fn frames(seconds: f64, rate: u32) -> usize {
    (seconds * rate as f64) as usize
}

#[cfg(test)]
mod tests {
    use piste::module::{Cell, Format, Loop, LoopKind, Module, Pattern, Sample};
    use piste::{Amiga, Song};

    use super::*;

    const RATE: u32 = 48_000;
    const BLOCK: usize = 256;

    /// One channel holding a looped sine for about half a minute.
    fn player() -> Player {
        let mut module = Module::new(Format::It);
        module.channels = 1;
        module.channel_settings = vec![Default::default()];
        let data = (0..64).map(|i| ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 12000.0) as i16).collect();
        let loop_ = Loop { kind: LoopKind::Forward, start: 0, end: 64 };
        module.samples = vec![Sample { data, loop_, c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() }];
        let mut cells = vec![Cell::default(); 64];
        cells[0] = Cell { note: 61, instrument: 1, ..Cell::default() };
        module.orders = vec![0; 4];
        module.patterns = vec![Pattern { rows: 64, cells }];
        let mut player = Player::new(Song::new(module), RATE);
        player.set_amiga(Amiga::Off);
        player
    }

    fn block(scrubber: &mut Scrubber, player: &mut Player, out: &mut Vec<f32>) {
        let (mut left, mut right) = (vec![0.0; BLOCK], vec![0.0; BLOCK]);
        scrubber.render(player, &mut left, &mut right, None);
        out.extend(left);
    }

    /// The largest step between neighbouring samples.
    fn steepest(samples: &[f32]) -> f32 {
        samples.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn a_sweep_has_no_breaks() {
        let mut played = player();
        let mut plain = vec![0.0; RATE as usize];
        played.render(&mut plain, &mut vec![0.0; RATE as usize], None);
        let smooth = steepest(&plain);
        let loudest = plain.iter().fold(0.0f32, |most, sample| most.max(sample.abs()));

        let mut player = player();
        let mut out = Vec::new();
        player.render(&mut vec![0.0; 1000], &mut vec![0.0; 1000], None);
        let mut scrubber = Scrubber::new(5.0);
        // Forwards, backwards, in jumps, then at rest, then let go.
        for step in 0..600 {
            let at = match step {
                0..200 => 5.0 + step as f64 * 0.0137,
                200..300 => 8.0 - (step - 200) as f64 * 0.0291,
                300..400 => (step * 7919 % 2000) as f64 * 0.01,
                _ => 12.3456,
            };
            scrubber.move_to(at);
            block(&mut scrubber, &mut player, &mut out);
        }
        scrubber.release(7.0123);
        while !scrubber.done(RATE) {
            block(&mut scrubber, &mut player, &mut out);
        }
        // Crossfading two pieces of a tone is at most a little steeper.
        assert!(steepest(&out) < smooth + loudest * 0.02, "{} against {smooth}", steepest(&out));
        // At rest it has faded out.
        assert!(out[590 * BLOCK..600 * BLOCK].iter().all(|&sample| sample == 0.0));
        // And moving again is heard.
        assert!(out[..200 * BLOCK].iter().any(|sample| sample.abs() > loudest * 0.5));
    }

    #[test]
    fn release_carries_on_from_the_pointer() {
        let (mut player, mut other) = (player(), player());
        let mut scrubber = Scrubber::new(2.0);
        let mut out = Vec::new();
        block(&mut scrubber, &mut player, &mut out);
        scrubber.release(9.87654);
        out.clear();
        while !scrubber.done(RATE) {
            block(&mut scrubber, &mut player, &mut out);
        }
        other.seek_exact(9.87654);
        let mut wanted = vec![0.0; out.len()];
        other.render(&mut wanted, &mut vec![0.0; out.len()], None);
        // Past the crossfade, the very samples.
        let from = frames(FADE, RATE);
        for (index, (got, wanted)) in out.iter().zip(&wanted).enumerate().skip(from) {
            assert!((got - wanted).abs() < 1e-6, "frame {index}");
        }
    }
}
