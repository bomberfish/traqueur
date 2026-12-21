//! Lookup tables: note periods, oscillator waveforms, resampling kernels.

use std::sync::OnceLock;

/// Scream Tracker's periods for the twelve notes of an octave; every Amiga
/// period in the player is derived from these.
pub(crate) const OCTAVE_PERIODS: [u32; 12] = [1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907];

/// The clock all Amiga-style periods divide: 8363 Hz at period 1712.
pub(crate) const PERIOD_CLOCK: f64 = 14_317_056.0;

/// The same for MOD files, which play at a PAL Amiga's rate: 8287 Hz at
/// period 1712 (ProTracker's 428).
pub(crate) const PAL_CLOCK: f64 = 3_546_895.0 * 4.0;

/// ProTracker's periods at finetune 0 over six octaves, from two octaves
/// below its own lowest. Each octave was rounded on its own, so they are
/// not exact halves of one another.
pub(crate) const PROTRACKER_NOTES: [u16; 72] = [
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907, 856, 808, 762, 720, 678, 640, 604,
    570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, 214, 202, 190, 180,
    170, 160, 151, 143, 135, 127, 120, 113, 107, 101, 95, 90, 85, 80, 75, 71, 67, 63, 60, 56, 53, 50, 47, 45,
    42, 40, 37, 35, 33, 31, 30, 28,
];

/// ProTracker's period tables for one octave, doubled, at each finetune:
/// rows 0..=7 are finetunes 0..=7 and rows 8..=15 are -8..=-1.
pub(crate) const PROTRACKER_PERIODS: [[u16; 12]; 16] = [
    [1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907],
    [1700, 1604, 1514, 1430, 1348, 1274, 1202, 1134, 1070, 1010, 954, 900],
    [1688, 1592, 1504, 1418, 1340, 1264, 1194, 1126, 1064, 1004, 948, 894],
    [1676, 1582, 1492, 1408, 1330, 1256, 1184, 1118, 1056, 996, 940, 888],
    [1664, 1570, 1482, 1398, 1320, 1246, 1176, 1110, 1048, 990, 934, 882],
    [1652, 1558, 1472, 1388, 1310, 1238, 1168, 1102, 1040, 982, 926, 874],
    [1640, 1548, 1460, 1378, 1302, 1228, 1160, 1094, 1032, 974, 920, 868],
    [1628, 1536, 1450, 1368, 1292, 1220, 1150, 1086, 1026, 968, 914, 862],
    [1814, 1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960],
    [1800, 1700, 1604, 1514, 1430, 1350, 1272, 1202, 1134, 1070, 1010, 954],
    [1788, 1688, 1592, 1504, 1418, 1340, 1264, 1194, 1126, 1064, 1004, 948],
    [1774, 1676, 1582, 1492, 1408, 1330, 1256, 1184, 1118, 1056, 996, 940],
    [1762, 1664, 1570, 1482, 1398, 1320, 1246, 1176, 1110, 1048, 988, 934],
    [1750, 1652, 1558, 1472, 1388, 1310, 1238, 1168, 1102, 1040, 982, 926],
    [1736, 1640, 1548, 1460, 1378, 1302, 1228, 1160, 1094, 1032, 974, 920],
    [1724, 1628, 1536, 1450, 1368, 1292, 1220, 1150, 1086, 1026, 968, 914],
];

/// ProTracker's own period table over its three octaves (C-1 to B-3), at
/// each finetune in the same order as above. Each finetune's octaves were
/// rounded on their own, so they are not exact halves of one another.
pub(crate) const PROTRACKER_FINETUNED: [[u16; 36]; 16] = [
    [856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, 214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113],
    [850, 802, 757, 715, 674, 637, 601, 567, 535, 505, 477, 450, 425, 401, 379, 357, 337, 318, 300, 284, 268, 253, 239, 225, 213, 201, 189, 179, 169, 159, 150, 142, 134, 126, 119, 113],
    [844, 796, 752, 709, 670, 632, 597, 563, 532, 502, 474, 447, 422, 398, 376, 355, 335, 316, 298, 282, 266, 251, 237, 224, 211, 199, 188, 177, 167, 158, 149, 141, 133, 125, 118, 112],
    [838, 791, 746, 704, 665, 628, 592, 559, 528, 498, 470, 444, 419, 395, 373, 352, 332, 314, 296, 280, 264, 249, 235, 222, 209, 198, 187, 176, 166, 157, 148, 140, 132, 125, 118, 111],
    [832, 785, 741, 699, 660, 623, 588, 555, 524, 495, 467, 441, 416, 392, 370, 350, 330, 312, 294, 278, 262, 247, 233, 220, 208, 196, 185, 175, 165, 156, 147, 139, 131, 124, 117, 110],
    [826, 779, 736, 694, 655, 619, 584, 551, 520, 491, 463, 437, 413, 390, 368, 347, 328, 309, 292, 276, 260, 245, 232, 219, 206, 195, 184, 174, 164, 155, 146, 138, 130, 123, 116, 109],
    [820, 774, 730, 689, 651, 614, 580, 547, 516, 487, 460, 434, 410, 387, 365, 345, 325, 307, 290, 274, 258, 244, 230, 217, 205, 193, 183, 172, 163, 154, 145, 137, 129, 122, 115, 109],
    [814, 768, 725, 684, 646, 610, 575, 543, 513, 484, 457, 431, 407, 384, 363, 342, 323, 305, 288, 272, 256, 242, 228, 216, 204, 192, 181, 171, 161, 152, 144, 136, 128, 121, 114, 108],
    [907, 856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, 214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120],
    [900, 850, 802, 757, 715, 675, 636, 601, 567, 535, 505, 477, 450, 425, 401, 379, 357, 337, 318, 300, 284, 268, 253, 238, 225, 212, 200, 189, 179, 169, 159, 150, 142, 134, 126, 119],
    [894, 844, 796, 752, 709, 670, 632, 597, 563, 532, 502, 474, 447, 422, 398, 376, 355, 335, 316, 298, 282, 266, 251, 237, 223, 211, 199, 188, 177, 167, 158, 149, 141, 133, 125, 118],
    [887, 838, 791, 746, 704, 665, 628, 592, 559, 528, 498, 470, 444, 419, 395, 373, 352, 332, 314, 296, 280, 264, 249, 235, 222, 209, 198, 187, 176, 166, 157, 148, 140, 132, 125, 118],
    [881, 832, 785, 741, 699, 660, 623, 588, 555, 524, 494, 467, 441, 416, 392, 370, 350, 330, 312, 294, 278, 262, 247, 233, 220, 208, 196, 185, 175, 165, 156, 147, 139, 131, 123, 117],
    [875, 826, 779, 736, 694, 655, 619, 584, 551, 520, 491, 463, 437, 413, 390, 368, 347, 328, 309, 292, 276, 260, 245, 232, 219, 206, 195, 184, 174, 164, 155, 146, 138, 130, 123, 116],
    [868, 820, 774, 730, 689, 651, 614, 580, 547, 516, 487, 460, 434, 410, 387, 365, 345, 325, 307, 290, 274, 258, 244, 230, 217, 205, 193, 183, 172, 163, 154, 145, 137, 129, 122, 115],
    [862, 814, 768, 725, 684, 646, 610, 575, 543, 513, 484, 457, 431, 407, 384, 363, 342, 323, 305, 288, 272, 256, 242, 228, 216, 203, 192, 181, 171, 161, 152, 144, 136, 128, 121, 114],
];

/// FastTracker 2's Amiga period table: an octave in steps of an eighth of a
/// semitone, starting one semitone below C so finetune can reach down.
pub(crate) const FASTTRACKER_PERIODS: [u16; 104] = [
    907, 900, 894, 887, 881, 875, 868, 862, 856, 850, 844, 838, 832, 826, 820, 814, 808, 802, 796, 791, 785,
    779, 774, 768, 762, 757, 752, 746, 741, 736, 730, 725, 720, 715, 709, 704, 699, 694, 689, 684, 678, 675,
    670, 665, 660, 655, 651, 646, 640, 636, 632, 628, 623, 619, 614, 610, 604, 601, 597, 592, 588, 584, 580,
    575, 570, 567, 563, 559, 555, 551, 547, 543, 538, 535, 532, 528, 524, 520, 516, 513, 508, 505, 502, 498,
    494, 491, 487, 484, 480, 477, 474, 470, 467, 463, 460, 457, 453, 450, 447, 443, 440, 437, 434, 431,
];

/// The period of FastTracker note `real` (0 is C-0) at `finetune`
/// (-128..=127) when the song uses Amiga periods.
pub(crate) fn fasttracker_period(real: i32, finetune: i32) -> i32 {
    let note = real.max(0);
    let octave = (note / 12) as u32;
    let base = (note % 12) * 8;
    let index = (base + finetune / 16 + 8).clamp(0, 103);
    let neighbour = if finetune < 0 { (index - 1).max(0) } else { (index + 1).min(103) };
    let fraction = finetune & 15;
    let low = FASTTRACKER_PERIODS[index as usize] as i32 * (16 - fraction);
    let high = FASTTRACKER_PERIODS[neighbour as usize] as i32 * fraction;
    ((low + high) << 1) >> octave.min(20)
}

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

/// Impulse Tracker's oscillator waveforms, sampled at `position`, with an
/// amplitude of 64: a sine, a ramp down, a square that swings one way
/// only, and noise.
pub(crate) fn impulse_waveform(kind: u8, position: u8, random: &mut u32) -> i32 {
    match kind & 3 {
        0 => ((position as f64 * std::f64::consts::TAU / 256.0).sin() * 64.0).round() as i32,
        1 => 64 - (position as i32 + 1) / 2,
        2 => {
            if position < 128 {
                64
            } else {
                0
            }
        }
        _ => {
            *random ^= *random << 13;
            *random ^= *random >> 17;
            *random ^= *random << 5;
            (*random & 0x7F) as i32 - 64
        }
    }
}

/// ModPlug Tracker's oscillator waveforms, from its MOD player: 64 steps
/// to the cycle and an amplitude of 127, the ramp starting from the middle.
pub(crate) fn modplug_waveform(kind: u8, position: u8, random: &mut u32) -> i32 {
    let position = (position & 63) as i32;
    match kind & 3 {
        0 => sine((position * 4) as u8),
        1 => (if position < 32 { 0 } else { 255 }) - position * 4,
        2 => {
            if position < 32 {
                127
            } else {
                -127
            }
        }
        _ => waveform(3, 0, random),
    }
}

/// DigiBooster's vibrato and tremolo wave: 32 steps, two positions to a
/// step.
pub(crate) fn digibooster_waveform(position: u8) -> i32 {
    const SINE: [i8; 32] = [
        33, 52, 69, 84, 96, 107, 116, 122, 125, 127, 125, 122, 116, 107, 96, 84, 69, 52, 33, 13, -8, -31, -54, -79, -104, -128, -104, -79,
        -54, -31, -8, 13,
    ];
    SINE[(position as usize / 2) & 31] as i32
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

/// Scales `value` by a linear slide of `amount` sixty-fourths of a
/// semitone, as Impulse Tracker does: a multiplication by a sixteen-bit
/// factor, rounded to a whole number. Slides under a quarter of a semitone
/// take one fine step; larger ones drop their odd sixty-fourths and go in
/// steps of at most 255 sixteenths. A slide that rounding would swallow
/// still moves the value by one.
fn linear_slide(value: i64, amount: i32) -> i64 {
    // The tracker's table of fine factors is off in two of its downward
    // entries, and its slides with it.
    let fine = |sixty_fourths: i32| match sixty_fourths {
        -11 => 64888,
        -15 => 64645,
        _ => (65536.0 * 2f64.powf(sixty_fourths as f64 / 768.0)).round() as i64,
    };
    let coarse = |sixteenths: i32| (65536.0 * 2f64.powf(sixteenths as f64 / 192.0)).round() as i64;
    let scale = |value: i64, factor: i64| (value * factor + 32768) >> 16;
    let direction = amount.signum();
    let mut size = amount.abs();
    let mut slid = value;
    if size < 16 {
        slid = scale(slid, fine(direction * size));
    } else {
        size /= 4;
        while size > 0 {
            let step = size.min(255);
            slid = scale(slid, coarse(direction * step));
            size -= step;
        }
    }
    if slid == value {
        slid += direction as i64;
    }
    slid
}

/// A period after a linear slide of `amount` sixty-fourths of a semitone
/// (positive raises the pitch), the way ModPlug Tracker worked it out:
/// Impulse Tracker's arithmetic, on a whole Amiga period.
pub(crate) fn modplug_slide(period: i32, amount: i32) -> i32 {
    if period <= 0 || amount == 0 {
        return period;
    }
    linear_slide(period as i64, -amount).clamp(1, i32::MAX as i64) as i32
}

/// A pitch after one of Impulse Tracker's linear slides of `amount`
/// sixty-fourths of a semitone (positive raises the pitch). The pitch is
/// minus a whole number of hertz.
pub(crate) fn hertz_linear_slide(pitch: i32, amount: i32) -> i32 {
    let frequency = -(pitch as i64);
    if frequency <= 0 || amount == 0 {
        return pitch;
    }
    -(linear_slide(frequency, amount).clamp(1, i32::MAX as i64) as i32)
}

/// The clock Impulse Tracker's Amiga slides divide: 8363 Hz at period 1712.
const HERTZ_CLOCK: i64 = 1712 * 8363;

/// A pitch after one of Impulse Tracker's Amiga slides of `amount` period
/// units (positive raises the pitch). The pitch is minus a whole number of
/// hertz, and the slide is worked out as if on the Amiga period that
/// frequency stands for, the remainder dropped each time. A slide up
/// through the top of the range gives the highest pitch there is.
pub(crate) fn hertz_slide(pitch: i32, amount: i32) -> i32 {
    let frequency = -(pitch as i64);
    if frequency <= 0 || amount == 0 {
        return pitch;
    }
    let divisor = HERTZ_CLOCK - frequency * amount as i64;
    if divisor <= 0 {
        return -i32::MAX;
    }
    -((HERTZ_CLOCK * frequency / divisor).clamp(1, i32::MAX as i64) as i32)
}

/// The frequency in hertz at which Impulse Tracker plays key `key` (0 is
/// C-0) of a sample tuned to `c5_speed`: an equal-tempered semitone from a
/// sixteen-bit table, the remainder dropped.
pub(crate) fn hertz_note(key: i32, c5_speed: u32) -> i32 {
    let semitone = (65536.0 * 2f64.powf((key.rem_euclid(12)) as f64 / 12.0)).round() as u64;
    let octave = key.div_euclid(12).clamp(0, 10) as u32;
    ((c5_speed as u64 * (semitone << octave)) >> 21).clamp(1, i32::MAX as u64) as i32
}

/// The tempo a Scream Tracker 2 tempo byte stands for, in ten-thousandths
/// of a beat per minute. The byte's high nibble is the ticks per row; the
/// length of a tick, counted in frames at the tracker's highest mixing
/// rate, depends on both nibbles.
pub(crate) fn st2_tempo(byte: u8) -> u32 {
    const FACTOR: [i64; 16] = [140, 50, 25, 15, 10, 7, 6, 4, 3, 3, 2, 2, 2, 2, 1, 1];
    const MIXING_RATE: i64 = 23863;
    let divisor = 50 - ((FACTOR[(byte >> 4) as usize] * (byte & 0x0F) as i64) >> 4);
    // Below zero the divisor is read unsigned, a huge number: no frames,
    // which the tracker's sixteen-bit arithmetic wraps round to 65536.
    // (No byte makes the divisor zero.)
    let per_tick = if divisor > 0 { MIXING_RATE / divisor } else { 0 };
    let per_tick = if per_tick <= 0 { per_tick + 65536 } else { per_tick };
    let (numerator, denominator) = (MIXING_RATE * 5 * 10_000, per_tick * 2);
    ((numerator + denominator / 2) / denominator) as u32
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
    fn scream_tracker_2_tempo_bytes() {
        // Speed 6 with no adjustment: 477 frames a tick at 23863 Hz.
        assert_eq!(st2_tempo(0x60), 1_250_681);
        assert_eq!((st2_tempo(0x45) as f64 / 1e4).round(), 118.0);
        // The tracker's arithmetic wraps for the slowest bytes, all to
        // ticks of 65536 frames.
        assert_eq!(st2_tempo(0x06), 9_103);
        assert_eq!(st2_tempo(0x0F), 9_103);
        for byte in 0..=255 {
            assert!(st2_tempo(byte) > 0);
        }
    }

    #[test]
    fn fasttracker_periods() {
        // C-4 with no finetune is the 8363 Hz period.
        assert_eq!(fasttracker_period(48, 0), 1712);
        assert_eq!(fasttracker_period(60, 0), 856);
        assert_eq!(fasttracker_period(36, 0), 3424);
        // Finetune moves towards the neighbouring notes.
        assert!(fasttracker_period(48, 64) < 1712 && fasttracker_period(48, 64) > fasttracker_period(49, 0));
        assert!(fasttracker_period(48, -64) > 1712);
    }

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
    fn modplug_slides_multiply_and_never_stall() {
        // A semitone up from period 1712 is the next note's 1616.
        assert_eq!(modplug_slide(1712, 64), 1616);
        assert_eq!(modplug_slide(1616, -64), 1712);
        // An octave in steps of 255 quarter-units.
        assert_eq!(modplug_slide(1712, 768), 856);
        // High up, a slide too fine to show still moves by one.
        assert_eq!(modplug_slide(214, 1), 213);
        assert_eq!(modplug_slide(214, -1), 215);
    }

    #[test]
    fn impulse_tracker_linear_slides_multiply_whole_hertz() {
        // A quarter of a semitone up, five times, from 11158 Hz.
        let mut pitch = -11158;
        for _ in 0..5 {
            pitch = hertz_linear_slide(pitch, 16);
        }
        assert_eq!(pitch, -11993);
        // The tracker's table is a little out fifteen fine steps down.
        assert_eq!(hertz_linear_slide(-100_000, -15), -98_640);
        assert_eq!(hertz_linear_slide(-100_000, -14), -98_744);
        // Too fine to show, it still moves.
        assert_eq!(hertz_linear_slide(-100, 1), -101);
    }

    #[test]
    fn impulse_tracker_slides_whole_hertz_as_if_periods() {
        // C-3 of a sample tuned to 11158 Hz, the remainder dropped.
        assert_eq!(hertz_note(36, 11158), 2789);
        assert_eq!(hertz_note(60, 8363), 8363);
        // Down four period units: period 5133.4 becomes 5137.4.
        assert_eq!(hertz_slide(-2789, -4), -2786);
        assert_eq!(hertz_slide(-2789, 964), -3433);
        // Up past a period of nothing: the top of the range.
        assert_eq!(hertz_slide(-2789, 6000), -i32::MAX);
        assert_eq!(hertz_slide(-1, -60000), -1);
    }

    #[test]
    fn retrigger_volumes() {
        assert_eq!(retrigger_volume(0, 40), 40);
        assert_eq!(retrigger_volume(5, 10), 0);
        assert_eq!(retrigger_volume(7, 40), 20);
        assert_eq!(retrigger_volume(15, 40), 64);
    }
}
