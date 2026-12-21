//! The echo some channels are sent through (see [`crate::module::Echo`]).

use crate::module::Echo as Settings;

pub(super) struct Echo {
    /// Delay, feedback, mix and cross.
    settings: [u8; 4],
    /// Which channels feed it now.
    pub on: Vec<bool>,
    rate: u32,
    /// Left and right, interleaved.
    line: Vec<f32>,
    write: usize,
    delay: usize,
    /// What the input and the line's output are worth: in the output
    /// (`dry`, `wet`), and back into the line on their own side and the
    /// other (input, then line).
    dry: f32,
    wet: f32,
    input_same: f32,
    input_other: f32,
    line_same: f32,
    line_other: f32,
    /// The voices sent to it in the current chunk.
    pub send_left: Vec<f32>,
    pub send_right: Vec<f32>,
    /// Some voice was sent to it in the current chunk.
    pub fed: bool,
    /// Frames run since it was last fed.
    unfed: u64,
    /// Asleep, after long enough unfed with the output silent, until fed
    /// again.
    asleep: bool,
}

impl Echo {
    pub fn new(settings: &Settings, channels: usize, chunk: usize) -> Echo {
        let mut on = settings.channels.clone();
        on.resize(channels, false);
        let mut echo = Echo {
            settings: [settings.delay, settings.feedback, settings.mix, settings.cross],
            on,
            rate: 0,
            line: Vec::new(),
            write: 0,
            delay: 0,
            dry: 0.0,
            wet: 0.0,
            input_same: 0.0,
            input_other: 0.0,
            line_same: 0.0,
            line_other: 0.0,
            send_left: vec![0.0; chunk],
            send_right: vec![0.0; chunk],
            fed: false,
            unfed: 0,
            asleep: false,
        };
        echo.recalculate();
        echo
    }

    /// Changes setting `which` (delay, feedback, mix, cross) to `value`.
    pub fn set(&mut self, which: usize, value: u8) {
        if let Some(setting) = self.settings.get_mut(which) {
            *setting = value;
            self.recalculate();
        }
    }

    fn recalculate(&mut self) {
        let [delay, feedback, mix, cross] = self.settings.map(|value| value as i32);
        let delay = if delay == 0 { 167 } else { delay } as u64;
        self.delay = ((delay * self.rate as u64 + 250) / 500) as usize;
        self.wet = mix as f32 / 256.0;
        self.dry = (256 - mix) as f32 / 256.0;
        self.line_other = (cross * feedback) as f32 / 65536.0;
        self.input_other = (cross * (256 - feedback)) as f32 / 65536.0;
        self.line_same = ((cross - 256) * feedback) as f32 / 65536.0;
        self.input_same = ((cross - 256) * (feedback - 256)) as f32 / 65536.0;
    }

    /// Empties the delay line, sized for `rate`.
    pub fn clear(&mut self, rate: u32) {
        self.rate = rate;
        let frames = (rate >> 1) as usize + (rate >> 6) as usize;
        self.line.clear();
        self.line.resize(frames * 2, 0.0);
        self.write = 0;
        self.unfed = 0;
        self.asleep = false;
        self.recalculate();
    }

    /// Runs the send buffers through the echo and adds the result to
    /// `left` and `right` (which hold the rest of the mix), then empties
    /// them. Four seconds after it was last fed, a chunk of silence from
    /// the whole mix puts it to sleep until it is fed again.
    pub fn process(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]) {
        if rate != self.rate {
            self.clear(rate);
        }
        if std::mem::take(&mut self.fed) {
            self.unfed = 0;
            self.asleep = false;
        }
        let count = left.len().min(right.len()).min(self.send_left.len());
        let frames = self.line.len() / 2;
        if self.asleep || frames == 0 || self.delay > frames {
            return;
        }
        for i in 0..count {
            let read = if self.write >= self.delay { self.write - self.delay } else { self.write + frames - self.delay };
            let (l, r) = (self.send_left[i], self.send_right[i]);
            let (delayed_l, delayed_r) = (self.line[read * 2], self.line[read * 2 + 1]);
            let mut into_l = l * self.input_same + r * self.input_other + delayed_l * self.line_same + delayed_r * self.line_other;
            let mut into_r = r * self.input_same + l * self.input_other + delayed_r * self.line_same + delayed_l * self.line_other;
            if into_l.abs() < 1e-24 {
                into_l = 0.0;
            }
            if into_r.abs() < 1e-24 {
                into_r = 0.0;
            }
            self.line[self.write * 2] = into_l;
            self.line[self.write * 2 + 1] = into_r;
            self.write += 1;
            if self.write == frames {
                self.write = 0;
            }
            left[i] += l * self.dry + delayed_l * self.wet;
            right[i] += r * self.dry + delayed_r * self.wet;
        }
        self.send_left[..count].fill(0.0);
        self.send_right[..count].fill(0.0);
        self.unfed += count as u64;
        if self.unfed >= 4 * rate as u64 {
            let quiet = |side: &[f32]| side[..count].iter().all(|value| value.abs() < f32::EPSILON);
            if quiet(left) && quiet(right) {
                self.asleep = true;
            } else {
                self.unfed = 0;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(delay: u8, feedback: u8, mix: u8, cross: u8) -> Settings {
        Settings { delay, feedback, mix, cross, channels: vec![true] }
    }

    #[test]
    fn an_impulse_comes_back_after_the_delay() {
        // 10 ms at 1000 Hz: 10 frames. Half wet, no feedback, no cross.
        let mut echo = Echo::new(&settings(5, 0, 128, 0), 1, 32);
        echo.send_left[0] = 1.0;
        echo.fed = true;
        let (mut left, mut right) = (vec![0.0; 32], vec![0.0; 32]);
        echo.process(1000, &mut left, &mut right);
        assert_eq!(left[0], 0.5);
        assert_eq!(left[10], 0.5);
        assert!(left.iter().enumerate().all(|(i, v)| i == 0 || i == 10 || *v == 0.0));
        assert!(right.iter().all(|v| *v == 0.0));
        assert!(echo.send_left.iter().all(|v| *v == 0.0));
    }

    #[test]
    fn feedback_repeats_and_cross_swaps_sides() {
        // Full cross and some feedback: the repeat goes right, then left.
        let mut echo = Echo::new(&settings(5, 128, 255, 255), 1, 32);
        echo.send_left[0] = 1.0;
        let (mut left, mut right) = (vec![0.0; 32], vec![0.0; 32]);
        echo.process(1000, &mut left, &mut right);
        assert!(right[10] > 0.0 && left[10].abs() < right[10] / 100.0);
        assert!(left[20] > 0.0 && left[20] < right[10]);
    }

    #[test]
    fn it_sleeps_after_four_seconds_unfed_and_silent() {
        let mut echo = Echo::new(&settings(5, 0, 128, 0), 1, 500);
        echo.send_left[0] = 1.0;
        echo.fed = true;
        let run = |echo: &mut Echo| {
            let (mut left, mut right) = (vec![0.0; 500], vec![0.0; 500]);
            echo.process(1000, &mut left, &mut right);
        };
        for _ in 0..7 {
            run(&mut echo);
        }
        assert!(!echo.asleep);
        run(&mut echo);
        assert!(echo.asleep);
        echo.fed = true;
        run(&mut echo);
        assert!(!echo.asleep && echo.unfed == 500);
    }

    #[test]
    fn settings_change_and_unknown_ones_are_ignored() {
        let mut echo = Echo::new(&settings(0, 0, 0, 0), 2, 8);
        assert_eq!(echo.on, [true, false]);
        echo.clear(1000);
        assert_eq!(echo.delay, 334);
        echo.set(0, 100);
        assert_eq!(echo.delay, 200);
        echo.set(7, 1);
        assert_eq!(echo.settings, [100, 0, 0, 0]);
    }
}
