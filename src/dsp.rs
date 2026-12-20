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

/// Finds where to start drawing so a periodic waveform stands still.
///
/// `samples` holds the display window plus slack on both sides. Returns an
/// offset in `0..=samples.len() - window`: the rising zero crossing nearest
/// the centre whose following swing is strong, judged on a smoothed copy so
/// the fundamental wins over harmonics.
pub fn trigger(samples: &[f32], window: usize, scratch: &mut Vec<f32>) -> usize {
    let slack = samples.len().saturating_sub(window);
    if slack == 0 || window < 8 {
        return 0;
    }
    let centre = slack / 2;

    // Two passes of a short box filter approximate a gentle low-pass.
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
        return centre;
    }

    // A crossing sits mid-window on screen, so look half a window ahead.
    let half = window / 2;
    let reach = (window / 6).max(4);
    let mut best = centre;
    let mut best_score = f32::MIN;
    for offset in 0..slack {
        let at = offset + half;
        if at == 0 || at + reach >= scratch.len() || at < reach {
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
        let score = swing - distance * 0.25;
        if score > best_score {
            best_score = score;
            best = offset;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_locks_onto_a_sine() {
        let window = 512;
        let mut scratch = Vec::new();
        let mut phases = Vec::new();
        // The same sine captured at different moments should start at the
        // same phase once triggered.
        for shift in [0usize, 37, 91, 160] {
            let samples: Vec<f32> = (0..window * 2)
                .map(|i| ((i + shift) as f32 * std::f32::consts::TAU / 100.0).sin())
                .collect();
            let offset = trigger(&samples, window, &mut scratch);
            assert!(offset <= window);
            phases.push((offset + shift) % 100);
        }
        let spread = phases.iter().max().unwrap() - phases.iter().min().unwrap();
        assert!(spread <= 2 || spread >= 98, "phases {phases:?}");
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
