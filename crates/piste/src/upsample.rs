//! From the rate a tracker mixed at to the listener's.
//!
//! In straight lines from frame to frame. A card's converter holds each value
//! until the next, and what filter follows differs from card to card; this
//! lies between a bare converter and a filtered one, and is what DOSBox-X
//! does, whose recordings it matches band by band.

/// Turns blocks at one rate into blocks at a higher one.
pub(crate) struct Upsampler {
    from: u32,
    to: u32,
    /// Left, right and then each channel by itself, if those are asked for.
    /// The first frame is the one the next to be heard is at or after.
    planes: Vec<Vec<f32>>,
    /// How far past that first place the next frame is, in `to`ths of one.
    ahead: u32,
    /// Where the song ended, in frames of `planes`.
    end: Option<usize>,
}

impl Upsampler {
    /// `from` is to be below `to`.
    pub(crate) fn new(from: u32, to: u32) -> Upsampler {
        let mut upsampler = Upsampler { from, to, planes: vec![Vec::new(); 2], ahead: 0, end: None };
        upsampler.clear();
        upsampler
    }

    /// Forgets what came before: the next frame asked for is the source's
    /// next.
    pub(crate) fn clear(&mut self) {
        for plane in &mut self.planes {
            plane.clear();
        }
        (self.ahead, self.end) = (0, None);
    }

    pub(crate) fn leads_to(&self, rate: u32) -> bool {
        self.to == rate
    }

    /// A number of the source's frames, in the listener's.
    pub(crate) fn scaled(&self, frames: u64) -> u64 {
        (frames * self.to as u64 + self.from as u64 / 2) / self.from as u64
    }

    /// Fills `left`, `right` and, plane after plane, `taps` from `source`,
    /// which is asked for as much as is needed, and says how much it had: less
    /// only at the end. So does this.
    pub(crate) fn render(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        taps: Option<&mut [f32]>,
        mut source: impl FnMut(&mut [f32], &mut [f32], Option<&mut [f32]>) -> usize,
    ) -> usize {
        let frames = left.len().min(right.len());
        if frames == 0 {
            return 0;
        }
        let (from, to) = (self.from as u64, self.to as u64);
        let place = |frame: usize| self.ahead as u64 + frame as u64 * from;
        let held = self.planes[0].len();
        let channels = taps.as_ref().map_or(0, |taps| taps.len() / frames);
        self.planes.resize_with(2 + channels, || vec![0.0; held]);

        let wanted = (place(frames - 1) / to) as usize + 2;
        if let Some(more) = wanted.checked_sub(held).filter(|&more| more > 0) {
            for plane in &mut self.planes {
                plane.resize(wanted, 0.0);
            }
            if self.end.is_none() {
                let (sides, apart) = self.planes.split_at_mut(2);
                let (first, second) = sides.split_at_mut(1);
                let mut mixed = vec![0.0; channels * more];
                let taps = (channels > 0).then_some(&mut mixed[..]);
                let had = source(&mut first[0][held..], &mut second[0][held..], taps);
                for (plane, mixed) in apart.iter_mut().zip(mixed.chunks_exact(more)) {
                    plane[held..].copy_from_slice(mixed);
                }
                self.end = (had < more).then_some(held + had);
            }
        }

        let count = match self.end {
            Some(end) => ((end as u64 * to).saturating_sub(self.ahead as u64).div_ceil(from) as usize).min(frames),
            None => frames,
        };
        let fill = |plane: &[f32], out: &mut [f32]| {
            for (frame, out) in out[..count].iter_mut().enumerate() {
                let place = place(frame);
                let (whole, part) = ((place / to) as usize, (place % to) as f32 / to as f32);
                let (value, next) = (plane[whole], plane[whole + 1]);
                *out = value + (next - value) * part;
            }
            out[count..].fill(0.0);
        };
        fill(&self.planes[0], &mut left[..frames]);
        fill(&self.planes[1], &mut right[..frames]);
        if let Some(taps) = taps {
            for (plane, out) in self.planes[2..].iter().zip(taps.chunks_exact_mut(frames)) {
                fill(plane, out);
            }
        }

        let next = place(count);
        let gone = ((next / to) as usize).min(self.planes[0].len());
        self.ahead = (next % to) as u32;
        for plane in &mut self.planes {
            plane.drain(..gone);
        }
        self.end = self.end.map(|end| end.saturating_sub(gone));
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source of a sine at `hertz`, `length` frames long.
    fn play(hertz: f64, from: u32, to: u32, length: usize, blocks: &[usize]) -> Vec<f32> {
        let mut upsampler = Upsampler::new(from, to);
        let (mut at, mut heard) = (0, Vec::new());
        for &block in blocks {
            let (mut left, mut right) = (vec![0.0; block], vec![0.0; block]);
            let mut taps = vec![0.0; block];
            let count = upsampler.render(&mut left, &mut right, Some(&mut taps), |left, right, taps| {
                let count = left.len().min(length - at);
                for (frame, out) in left[..count].iter_mut().enumerate() {
                    *out = ((at + frame) as f64 / from as f64 * hertz * std::f64::consts::TAU).sin() as f32;
                }
                right.copy_from_slice(left);
                taps.unwrap().copy_from_slice(left);
                at += count;
                count
            });
            assert_eq!((&left, &left), (&right, &taps));
            heard.extend_from_slice(&left[..count]);
        }
        heard
    }

    #[test]
    fn a_tone_comes_through_in_time() {
        let heard = play(200.0, 19_294, 48_000, 19_294, &[24_000]);
        assert_eq!(heard.len(), 24_000);
        for (frame, value) in heard.iter().enumerate() {
            let wanted = (frame as f64 / 240.0 * std::f64::consts::TAU).sin() as f32;
            assert!((value - wanted).abs() < 2e-3, "{frame}: {value} for {wanted}");
        }
    }

    #[test]
    fn blocks_of_any_size_add_up_to_the_same() {
        let whole = play(3000.0, 21_739, 48_000, 21_739, &[4000]);
        assert_eq!(play(3000.0, 21_739, 48_000, 21_739, &[1, 7, 960, 2, 1030, 2000]), whole);
    }

    #[test]
    fn it_ends_where_the_source_does() {
        // A second is a second.
        assert_eq!(play(100.0, 20_000, 48_000, 20_000, &[30_000, 30_000, 100]).len(), 48_000);
        assert_eq!(play(100.0, 20_000, 48_000, 20_000, &[47_999, 100, 100]).len(), 48_000);
    }
}
