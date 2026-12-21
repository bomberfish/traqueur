//! Lookup tables: note periods, oscillator waveforms, resampling kernels.

use std::sync::OnceLock;

/// Scream Tracker's periods for the twelve notes of an octave; every Amiga
/// period in the player is derived from these.
pub(crate) const OCTAVE_PERIODS: [u32; 12] = [1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907];

/// The clock all Amiga-style periods divide: 8363 Hz at period 1712.
pub(crate) const PERIOD_CLOCK: f64 = 14_317_056.0;

/// One cycle of a sine in 256 steps, amplitude 127.
pub(crate) fn sine(position: u8) -> i32 {
    static TABLE: OnceLock<[i8; 256]> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut table = [0i8; 256];
        for (index, value) in table.iter_mut().enumerate() {
            *value = ((index as f64 * std::f64::consts::TAU / 256.0).sin() * 127.0).round() as i8;
        }
        table
    });
    table[position as usize] as i32
}

/// An oscillator waveform sampled at `position` (0..=255), amplitude 127.
/// 0 sine, 1 ramp down, 2 square, 3 random.
pub(crate) fn waveform(kind: u8, position: u8, random: &mut u32) -> i32 {
    match kind & 3 {
        0 => sine(position),
        1 => 127 - position as i32,
        2 => {
            if position < 128 {
                127
            } else {
                -127
            }
        }
        _ => {
            // xorshift32
            *random ^= *random << 13;
            *random ^= *random >> 17;
            *random ^= *random << 5;
            (*random & 0xFF) as i32 - 128
        }
    }
}

/// Volume change applied by the multi-retrigger effects (`Rxy`, `Qxy`).
pub(crate) fn retrigger_volume(kind: u8, volume: i32) -> i32 {
    match kind & 15 {
        1 => volume - 1,
        2 => volume - 2,
        3 => volume - 4,
        4 => volume - 8,
        5 => volume - 16,
        6 => volume * 2 / 3,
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
    .clamp(0, 64)
}

/// Portamento amounts for IT's volume-column `Gx`.
pub(crate) const IT_VOLUME_PORTA: [u8; 10] = [0, 1, 4, 8, 16, 32, 64, 96, 128, 255];

pub(crate) const SINC_TAPS: usize = 8;
pub(crate) const SINC_PHASES: usize = 512;

/// Windowed-sinc kernels: 512 phases of 8 taps, at three cutoffs. The
/// narrower ones are used when a sample is played well above its own rate,
/// to keep what would alias out of the mix.
pub(crate) struct Sinc {
    pub tables: [Vec<[f32; SINC_TAPS]>; 3],
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let mut k = 1.0;
    while term > 1e-12 * sum {
        term *= (x / (2.0 * k)) * (x / (2.0 * k));
        sum += term;
        k += 1.0;
    }
    sum
}

pub(crate) fn sinc() -> &'static Sinc {
    static SINC: OnceLock<Sinc> = OnceLock::new();
    SINC.get_or_init(|| {
        let build = |cutoff: f64| {
            let beta = 8.6;
            let half = SINC_TAPS as f64 / 2.0;
            (0..SINC_PHASES)
                .map(|phase| {
                    let fraction = phase as f64 / SINC_PHASES as f64;
                    let mut taps = [0.0f64; SINC_TAPS];
                    let mut sum = 0.0;
                    for (tap, weight) in taps.iter_mut().enumerate() {
                        // Tap `tap` sits at offset (tap - 3) from the sample
                        // just before the position being interpolated.
                        let x = tap as f64 - (half - 1.0) - fraction;
                        let ideal = if x.abs() < 1e-9 {
                            cutoff
                        } else {
                            (std::f64::consts::PI * x * cutoff).sin() / (std::f64::consts::PI * x)
                        };
                        let ratio = x / half;
                        let window = if ratio.abs() >= 1.0 {
                            0.0
                        } else {
                            bessel_i0(beta * (1.0 - ratio * ratio).sqrt()) / bessel_i0(beta)
                        };
                        *weight = ideal * window;
                        sum += *weight;
                    }
                    // Unity gain at DC for every phase.
                    let mut out = [0.0f32; SINC_TAPS];
                    for (slot, weight) in out.iter_mut().zip(taps) {
                        *slot = (weight / sum) as f32;
                    }
                    out
                })
                .collect::<Vec<_>>()
        };
        Sinc { tables: [build(1.0), build(0.75), build(0.5)] }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_is_a_sine() {
        assert_eq!(sine(0), 0);
        assert_eq!(sine(64), 127);
        assert_eq!(sine(128), 0);
        assert_eq!(sine(192), -127);
    }

    #[test]
    fn sinc_phases_sum_to_one_and_pass_through_at_phase_zero() {
        let sinc = sinc();
        for table in &sinc.tables {
            for taps in table {
                let sum: f32 = taps.iter().sum();
                assert!((sum - 1.0).abs() < 1e-5);
            }
        }
        // At phase 0 the full-band kernel is (nearly) the sample itself.
        let centre = sinc.tables[0][0];
        assert!(centre[3] > 0.99, "{centre:?}");
    }

    #[test]
    fn retrigger_volumes() {
        assert_eq!(retrigger_volume(0, 40), 40);
        assert_eq!(retrigger_volume(5, 10), 0);
        assert_eq!(retrigger_volume(7, 40), 20);
        assert_eq!(retrigger_volume(15, 40), 64);
    }
}
