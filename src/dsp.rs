//! Signal processing for the visualisers.

use std::sync::Arc;

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

pub const FFT_SIZE: usize = 4096;

/// A log-frequency spectrum analyser with ballistics.
pub struct Spectrum {
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    buffer: Vec<Complex32>,
    scratch: Vec<Complex32>,
    /// Smoothed level per band, 0.0..=1.0.
    pub bands: Vec<f32>,
    /// Slowly falling peak per band.
    pub peaks: Vec<f32>,
}

impl Spectrum {
    pub fn new() -> Spectrum {
        let fft = FftPlanner::new().plan_fft_forward(FFT_SIZE);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        // Hann window, normalised so a full-scale sine reads 0 dB.
        let window = (0..FFT_SIZE)
            .map(|i| {
                let phase = i as f32 / (FFT_SIZE - 1) as f32 * std::f32::consts::TAU;
                (0.5 - 0.5 * phase.cos()) * 2.0 / (FFT_SIZE as f32 * 0.5)
            })
            .collect();
        Spectrum {
            fft,
            window,
            buffer: vec![Complex32::default(); FFT_SIZE],
            scratch,
            bands: Vec::new(),
            peaks: Vec::new(),
        }
    }

    /// Analyses `samples` (the newest `FFT_SIZE` mono samples) into `count`
    /// bands spanning 30 Hz to 18 kHz. `dt` is the time since the last
    /// update, for the fall rates.
    pub fn update(&mut self, samples: &[f32], rate: u32, count: usize, dt: f32) {
        if self.bands.len() != count {
            self.bands = vec![0.0; count];
            self.peaks = vec![0.0; count];
        }
        if samples.len() < FFT_SIZE || count == 0 {
            return;
        }
        for ((slot, sample), window) in self.buffer.iter_mut().zip(samples).zip(&self.window) {
            *slot = Complex32::new(sample * window, 0.0);
        }
        self.fft.process_with_scratch(&mut self.buffer, &mut self.scratch);

        let nyquist = rate as f32 / 2.0;
        let (low, high) = (30.0f32, 18_000.0f32.min(nyquist * 0.98));
        let bin_hz = rate as f32 / FFT_SIZE as f32;
        let fall = (dt * 1.6).min(1.0);
        let peak_fall = dt * 0.35;
        for band in 0..count {
            let from = low * (high / low).powf(band as f32 / count as f32);
            let to = low * (high / low).powf((band + 1) as f32 / count as f32);
            let first = ((from / bin_hz) as usize).max(1);
            let last = ((to / bin_hz).ceil() as usize).clamp(first + 1, FFT_SIZE / 2);
            let magnitude =
                self.buffer[first..last].iter().map(|bin| bin.norm()).fold(0.0f32, f32::max);
            // Tilt upwards 3 dB/octave so music reads roughly flat.
            let tilt = (from / 1000.0).max(0.03).log2() * 3.0;
            let decibels = 20.0 * magnitude.max(1e-9).log10() + tilt;
            let level = ((decibels + 72.0) / 72.0).clamp(0.0, 1.0);

            let current = &mut self.bands[band];
            *current = if level > *current { level } else { (*current - fall).max(level) };
            let peak = &mut self.peaks[band];
            *peak = if *current >= *peak { *current } else { (*peak - peak_fall).max(*current) };
        }
    }

    /// Lets the display fall to rest when nothing is playing.
    pub fn decay(&mut self, dt: f32) {
        for band in &mut self.bands {
            *band = (*band - dt * 1.6).max(0.0);
        }
        for peak in &mut self.peaks {
            *peak = (*peak - dt * 0.35).max(0.0);
        }
    }
}

impl Default for Spectrum {
    fn default() -> Self {
        Self::new()
    }
}

/// Points kept of the last waveform drawn, to hold the next one against.
const MEMORY_POINTS: usize = 96;

/// Finds where to start drawing so a waveform stands still from one frame
/// to the next.
///
/// `samples` holds the display window plus slack on both sides. Candidates
/// are the rising zero crossings of a smoothed copy (so the fundamental
/// wins over harmonics); each is scored by how strongly the wave swings
/// through it, how near the middle it is, and above all how well the
/// window it would give matches `memory`, a thumbnail of what was drawn
/// last time. The match is what keeps complex waves, with several
/// crossings a cycle, locked to the same one.
///
/// Returns the offset to draw from, in `0..=samples.len() - window`, and
/// the fraction of a sample (-1.0..=0.0) by which the true crossing lies
/// before the middle of that window, for sub-sample placement.
pub fn trigger(samples: &[f32], window: usize, scratch: &mut Vec<f32>, memory: &mut Vec<f32>) -> (usize, f32) {
    let slack = samples.len().saturating_sub(window);
    if slack == 0 || window < MEMORY_POINTS {
        return (0, 0.0);
    }
    let centre = slack / 2;

    // A short box filter approximates a gentle low-pass.
    let radius = (window / 48).clamp(1, 24);
    scratch.clear();
    scratch.resize(samples.len(), 0.0);
    let mut sum = 0.0f32;
    let mut mean = 0.0f32;
    for (index, sample) in samples.iter().enumerate() {
        sum += sample;
        if index >= radius * 2 + 1 {
            sum -= samples[index - radius * 2 - 1];
        }
        scratch[index.saturating_sub(radius)] = sum / (radius * 2 + 1) as f32;
        mean += sample;
    }
    mean /= samples.len() as f32;

    let peak = scratch.iter().fold(0.0f32, |peak, sample| peak.max((sample - mean).abs()));
    if peak < 1e-5 {
        memory.clear();
        return (centre, 0.0);
    }

    let step = window / MEMORY_POINTS;
    let remembered = memory.len() == MEMORY_POINTS;
    let memory_energy: f32 = memory.iter().map(|value| value * value).sum();

    // A crossing sits mid-window on screen, so look half a window ahead.
    let half = window / 2;
    let reach = (window / 6).max(4);
    let mut best = centre;
    let mut best_score = f32::MIN;
    for offset in 0..slack {
        let at = offset + half;
        if at < reach || at + reach >= scratch.len() {
            continue;
        }
        let (before, after) = (scratch[at - 1] - mean, scratch[at] - mean);
        if !(before < 0.0 && after >= 0.0) {
            continue;
        }
        let rise = scratch[at..at + reach].iter().fold(f32::MIN, |m, s| m.max(*s - mean));
        let dip = scratch[at - reach..at].iter().fold(f32::MAX, |m, s| m.min(*s - mean));
        let swing = (rise - dip) / (2.0 * peak);
        let distance = (offset as f32 - centre as f32).abs() / centre.max(1) as f32;
        let mut score = swing - distance * 0.25;
        if remembered && memory_energy > 1e-9 {
            let (mut dot, mut energy) = (0.0f32, 0.0f32);
            for (point, value) in memory.iter().enumerate() {
                let sample = samples[offset + point * step] - mean;
                dot += sample * value;
                energy += sample * sample;
            }
            if energy > 1e-12 {
                score += 2.0 * dot / (energy * memory_energy).sqrt();
            }
        }
        if score > best_score {
            best_score = score;
            best = offset;
        }
    }

    // Where between two samples the wave actually crosses.
    let at = best + half;
    let (before, after) = (scratch[at - 1] - mean, scratch[at] - mean);
    let phase = if before < 0.0 && after > before { -(after / (after - before)).clamp(0.0, 1.0) } else { 0.0 };

    // Remember this window, easing so the picture can still evolve.
    let scale = 1.0 / peak;
    if !remembered {
        memory.clear();
        memory.extend((0..MEMORY_POINTS).map(|point| (samples[best + point * step] - mean) * scale));
    } else {
        for (point, value) in memory.iter_mut().enumerate() {
            *value += ((samples[best + point * step] - mean) * scale - *value) * 0.35;
        }
    }
    (best, phase)
}

/// Smooths `samples` with two passes of an average over `radius` to either
/// side, which moves nothing sideways. Fewer are averaged at the ends.
pub fn smooth(samples: &mut [f32], radius: usize, scratch: &mut Vec<f32>) {
    for _ in 0..2 {
        scratch.clear();
        scratch.extend_from_slice(samples);
        let mut sum: f64 = scratch.iter().take(radius).map(|&sample| sample as f64).sum();
        let mut count = scratch.len().min(radius);
        for (index, out) in samples.iter_mut().enumerate() {
            if let Some(&next) = scratch.get(index + radius) {
                sum += next as f64;
                count += 1;
            }
            if index > radius {
                sum -= scratch[index - radius - 1] as f64;
                count -= 1;
            }
            *out = (sum / count as f64) as f32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smoothing_is_even_and_keeps_a_level() {
        let mut scratch = Vec::new();
        let mut level = vec![0.5; 20];
        smooth(&mut level, 3, &mut scratch);
        assert!(level.iter().all(|value| (value - 0.5).abs() < 1e-6));
        let mut click = vec![0.0; 21];
        click[10] = 9.0;
        smooth(&mut click, 1, &mut scratch);
        for (value, wanted) in click[7..14].iter().zip([0.0, 1.0, 2.0, 3.0, 2.0, 1.0, 0.0]) {
            assert!((value - wanted).abs() < 1e-6, "{click:?}");
        }
        // Wider than what there is.
        for length in 0..4 {
            let mut short = vec![1.0; length];
            smooth(&mut short, 10, &mut scratch);
            assert_eq!(short, vec![1.0; length]);
        }
    }

    #[test]
    fn trigger_locks_onto_a_sine() {
        let window = 512;
        let mut scratch = Vec::new();
        let mut memory = Vec::new();
        let mut phases = Vec::new();
        // The same sine captured at different moments should start at the
        // same phase once triggered.
        for shift in [0usize, 37, 91, 160] {
            let samples: Vec<f32> = (0..window * 2)
                .map(|i| ((i + shift) as f32 * std::f32::consts::TAU / 100.0).sin())
                .collect();
            let (offset, phase) = trigger(&samples, window, &mut scratch, &mut memory);
            assert!(offset <= window);
            assert!((-1.0..=0.0).contains(&phase));
            phases.push((offset + shift) % 100);
        }
        let spread = phases.iter().max().unwrap() - phases.iter().min().unwrap();
        assert!(spread <= 2 || spread >= 98, "phases {phases:?}");
    }

    #[test]
    fn trigger_holds_a_wave_with_several_crossings_a_cycle() {
        // Two harmonics give two rising crossings per cycle of 200; the
        // memory of the first frame must keep later frames on the same one.
        let window = 600;
        let wave = |i: usize| {
            let t = i as f32 * std::f32::consts::TAU / 200.0;
            t.sin() * 0.6 + (2.0 * t + 0.4).sin()
        };
        let mut scratch = Vec::new();
        let mut memory = Vec::new();
        let mut phases = Vec::new();
        for shift in [0usize, 13, 57, 101, 150, 188, 233] {
            let samples: Vec<f32> = (0..window * 2).map(|i| wave(i + shift)).collect();
            let (offset, _) = trigger(&samples, window, &mut scratch, &mut memory);
            phases.push((offset + shift) % 200);
        }
        let first = phases[0] as i32;
        for phase in &phases {
            let difference = (*phase as i32 - first).rem_euclid(200);
            assert!(difference <= 3 || difference >= 197, "phases {phases:?}");
        }
    }

    #[test]
    fn spectrum_finds_a_tone() {
        let mut spectrum = Spectrum::new();
        let rate = 48_000;
        let samples: Vec<f32> = (0..FFT_SIZE)
            .map(|i| (i as f32 * std::f32::consts::TAU * 1000.0 / rate as f32).sin())
            .collect();
        spectrum.update(&samples, rate, 48, 0.016);
        let loudest = spectrum
            .bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(index, _)| index)
            .unwrap();
        // 1 kHz sits a little past halfway on a 30 Hz..18 kHz log axis.
        let expected = ((1000.0f32 / 30.0).ln() / (18_000.0f32 / 30.0).ln() * 48.0) as usize;
        assert!(loudest.abs_diff(expected) <= 1, "{loudest} vs {expected}");
        assert!(spectrum.bands[loudest] > 0.9);
    }
}
