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
        _ => (impulse_random(random) & 127) as i32 - 64,
    }
}

/// Impulse Tracker's random number generator: two sixteen-bit seeds, kept
/// in `seed` low and high, stirred together. They start at 0x1234 and
/// 0x5678.
pub(crate) fn impulse_random(seed: &mut u32) -> u8 {
    let (mut r1, mut r2) = (*seed as u16, (*seed >> 16) as u16);
    let mut r3 = r2;
    let mut r4 = r2;
    r1 = r1.wrapping_add(r2).rotate_left((r3 & 15) as u32);
    r1 ^= r4;
    r3 = r3.rotate_left(8);
    r2 = r2.wrapping_add(r3);
    r4 = r4.wrapping_add(r2);
    r1 = r1.wrapping_sub(r4.wrapping_add(r2 & 1));
    *seed = (r4 as u32) << 16 | r1 as u32;
    r1 as u8
}

/// Where Impulse Tracker's random numbers start.
pub(crate) const IMPULSE_SEED: u32 = 0x5678_1234;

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
    -(impulse_linear_slide(frequency, amount).clamp(1, i32::MAX as i64) as i32)
}

/// A frequency after one of Impulse Tracker's linear slides of `amount`
/// sixty-fourths of a semitone (positive raises it), as its tables work
/// it out: fine steps up to fifteen, coarse ones a sixteenth of a semitone
/// apart beyond, the remainder dropped. (Impulse Tracker 2.14 and before;
/// 2.15 multiplied in floating point.)
fn impulse_linear_slide(frequency: i64, amount: i32) -> i64 {
    const FINE_UP: [u32; 16] = [
        65_536, 65_595, 65_654, 65_714, 65_773, 65_832, 65_892, 65_951, 66_011, 66_071, 66_130, 66_190,
        66_250, 66_309, 66_369, 66_429,
    ];
    const COARSE_UP: [u32; 257] = [
        65_536, 65_773, 66_011, 66_250, 66_489, 66_730, 66_971, 67_213, 67_456, 67_700, 67_945, 68_191,
        68_438, 68_685, 68_933, 69_183, 69_433, 69_684, 69_936, 70_189, 70_443, 70_693, 70_953, 71_210,
        71_468, 71_726, 71_985, 72_246, 72_507, 72_769, 73_032, 73_297, 73_562, 73_828, 74_095, 73_563,
        74_632, 74_902, 75_172, 75_444, 75_717, 75_991, 76_266, 76_542, 76_819, 77_096, 77_375, 77_655,
        77_936, 78_218, 78_501, 78_785, 79_069, 79_355, 79_642, 79_930, 80_220, 80_510, 80_801, 81_093,
        81_386, 81_681, 81_976, 82_273, 82_570, 82_869, 83_169, 83_469, 83_771, 84_074, 84_378, 84_683,
        84_990, 85_297, 85_606, 85_915, 86_226, 86_538, 86_851, 87_165, 87_480, 87_796, 88_114, 88_433,
        88_752, 89_073, 89_396, 89_719, 90_043, 90_369, 90_696, 91_024, 91_353, 91_684, 92_015, 92_348,
        92_682, 93_017, 93_354, 93_691, 94_030, 94_370, 94_711, 95_054, 95_398, 95_743, 96_089, 96_436,
        96_784, 97_135, 97_487, 97_839, 98_193, 98_548, 98_905, 99_262, 99_621, 99_982, 100_343, 100_706,
        101_070, 101_436, 101_803, 102_171, 102_540, 102_911, 103_283, 103_657, 104_032, 104_408, 104_786, 105_165,
        105_545, 105_927, 106_310, 106_694, 107_080, 107_468, 107_856, 108_246, 108_638, 109_031, 109_425, 109_821,
        110_218, 110_617, 111_017, 111_418, 111_821, 112_226, 112_631, 113_039, 113_453, 113_858, 114_270, 114_683,
        115_098, 115_514, 115_932, 116_351, 116_772, 117_194, 117_618, 118_043, 118_470, 118_899, 119_329, 119_760,
        120_194, 120_628, 121_065, 121_502, 121_942, 122_383, 122_825, 123_270, 123_715, 124_163, 124_612, 125_063,
        125_515, 125_969, 126_425, 126_882, 127_341, 127_801, 128_263, 128_727, 129_193, 129_660, 130_129, 130_600,
        131_072, 131_546, 132_022, 132_499, 132_978, 133_459, 133_942, 134_427, 134_913, 135_399, 135_890, 136_382,
        136_875, 137_370, 137_867, 138_366, 138_866, 139_368, 139_872, 140_378, 140_886, 141_395, 141_907, 142_420,
        142_935, 143_452, 143_971, 144_491, 145_014, 145_539, 146_065, 146_593, 147_123, 147_655, 148_189, 148_725,
        149_263, 149_803, 150_345, 150_889, 151_434, 151_982, 152_532, 153_083, 153_637, 154_193, 154_750, 155_310,
        155_872, 156_435, 157_001, 156_569, 158_139, 158_711, 159_285, 159_861, 160_439, 161_019, 161_602, 162_186,
        162_773, 163_361, 163_952, 164_545, 165_140,
    ];
    const FINE_DOWN: [u32; 16] = [
        65_535, 65_477, 65_418, 65_359, 65_300, 65_241, 65_182, 65_359, 65_065, 65_006, 64_947, 64_888,
        64_830, 64_772, 64_713, 64_645,
    ];
    const COARSE_DOWN: [u32; 257] = [
        65_535, 65_300, 65_065, 64_830, 64_596, 64_364, 64_132, 63_901, 63_670, 63_441, 63_212, 62_984,
        62_757, 62_531, 62_306, 62_081, 61_858, 61_635, 61_413, 61_191, 60_971, 60_751, 60_532, 60_314,
        60_097, 59_880, 59_664, 59_449, 59_235, 59_022, 58_809, 58_597, 58_386, 58_176, 57_966, 57_757,
        57_549, 57_341, 57_135, 56_929, 56_724, 56_519, 56_316, 56_113, 55_911, 55_709, 55_508, 55_308,
        55_109, 54_910, 54_713, 54_515, 54_319, 54_123, 53_928, 53_734, 53_540, 53_347, 53_155, 52_963,
        52_773, 52_582, 52_393, 52_204, 52_016, 51_829, 51_642, 51_456, 51_270, 51_085, 50_901, 50_718,
        50_535, 50_353, 50_172, 49_991, 49_811, 49_631, 49_452, 49_274, 49_097, 48_920, 48_743, 48_568,
        48_393, 48_128, 48_044, 47_871, 47_699, 47_527, 47_356, 47_185, 47_015, 46_846, 46_677, 46_509,
        46_341, 46_174, 46_008, 45_842, 45_677, 45_512, 45_348, 45_185, 45_022, 44_859, 44_698, 44_537,
        44_376, 44_216, 44_057, 43_898, 43_740, 43_582, 43_425, 43_269, 43_113, 42_958, 42_803, 42_649,
        42_495, 42_342, 42_189, 42_037, 41_886, 41_735, 41_584, 41_434, 41_285, 41_136, 40_988, 40_840,
        40_639, 40_566, 40_400, 40_253, 40_110, 39_965, 39_821, 39_678, 39_535, 39_392, 39_250, 39_109,
        38_968, 38_828, 38_688, 38_548, 38_409, 38_271, 38_133, 37_996, 37_859, 37_722, 37_586, 37_451,
        37_316, 37_181, 37_047, 36_914, 36_781, 36_648, 36_516, 36_385, 36_254, 36_123, 35_993, 35_863,
        35_734, 35_605, 35_477, 35_349, 35_221, 35_095, 34_968, 34_842, 34_716, 34_591, 34_467, 34_343,
        34_219, 34_095, 33_973, 33_850, 33_728, 33_607, 33_486, 33_365, 33_245, 33_125, 33_005, 32_887,
        32_768, 32_650, 32_532, 32_415, 32_298, 32_182, 32_066, 31_950, 31_835, 31_720, 31_606, 31_492,
        31_379, 31_266, 31_153, 31_041, 30_929, 30_817, 30_706, 30_596, 30_485, 30_376, 30_226, 30_157,
        30_048, 29_940, 29_832, 29_725, 29_618, 29_511, 29_405, 29_299, 29_193, 29_088, 28_983, 28_879,
        28_774, 28_671, 28_567, 28_464, 28_362, 28_260, 28_158, 28_056, 27_955, 27_855, 27_754, 27_654,
        27_554, 27_455, 27_356, 27_258, 27_159, 27_062, 26_964, 26_867, 26_770, 26_674, 26_577, 26_482,
        26_386, 26_291, 26_196, 26_102, 26_008,
    ];
    let mut frequency = frequency;
    let mut left = amount.unsigned_abs();
    while left > 0 {
        let size = left.min(1024);
        left -= size;
        let factor = match (amount > 0, size) {
            (true, 0..=15) => FINE_UP[size as usize],
            (true, _) => COARSE_UP[(size >> 2) as usize],
            (false, 0..=15) => FINE_DOWN[size as usize],
            (false, _) => COARSE_DOWN[(size >> 2) as usize],
        };
        frequency = (frequency * factor as i64) >> 16;
    }
    frequency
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
/// C-0) of a sample tuned to `c5_speed`, from its table of sixteen-bit
/// multipliers, the remainder dropped.
pub(crate) fn hertz_note(key: i32, c5_speed: u32) -> i32 {
    // Impulse Tracker's own table, C-5 at 65536: each entry rounded on its
    // own, not one octave's shifted up or down.
    const PITCH_TABLE: [u32; 120] = [
        2048, 2170, 2299, 2435, 2580, 2734, 2896, 3069, 3251, 3444, 3649, 3866,
        4096, 4340, 4598, 4871, 5161, 5468, 5793, 6137, 6502, 6889, 7298, 7732,
        8192, 8679, 9195, 9742, 10_321, 10_935, 11_585, 12_274, 13_004, 13_777, 14_596, 15_464,
        16_384, 17_358, 18_390, 19_484, 20_643, 21_870, 23_170, 24_548, 26_008, 27_554, 29_193, 30_929,
        32_768, 34_716, 36_781, 38_968, 41_285, 43_740, 46_341, 49_097, 52_016, 55_109, 58_386, 61_858,
        65_536, 69_433, 73_562, 77_936, 82_570, 87_480, 92_682, 98_193, 104_032, 110_218, 116_772, 123_715,
        131_072, 138_866, 147_123, 155_872, 165_140, 174_960, 185_364, 196_386, 208_064, 220_436, 233_544, 247_431,
        262_144, 277_732, 294_247, 311_744, 330_281, 349_920, 370_728, 392_772, 416_128, 440_872, 467_088, 494_862,
        524_288, 555_464, 588_493, 623_487, 660_561, 699_841, 741_455, 785_544, 832_255, 881_744, 934_175, 989_724,
        1_048_576, 1_110_928, 1_176_987, 1_246_974, 1_321_123, 1_399_681, 1_482_910, 1_571_089, 1_664_511, 1_763_488, 1_868_350, 1_979_448,
    ];
    let multiplier = PITCH_TABLE[key.clamp(0, 119) as usize] as u64;
    ((c5_speed as u64 * multiplier) >> 16).clamp(1, i32::MAX as u64) as i32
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
    fn impulse_tracker_random_numbers_come_in_its_order() {
        let mut seed = IMPULSE_SEED;
        let drawn: Vec<u8> = (0..6).map(|_| impulse_random(&mut seed)).collect();
        assert_eq!(drawn, [202, 198, 107, 207, 204, 19]);
    }

    #[test]
    fn impulse_tracker_linear_slides_multiply_whole_hertz() {
        // A quarter of a semitone up, five times, from 11158 Hz.
        let mut pitch = -11158;
        for _ in 0..5 {
            pitch = hertz_linear_slide(pitch, 16);
        }
        // (11158 * 66489 >> 16, five times: the remainder dropped each time.)
        assert_eq!(pitch, -11990);
        // The tracker's table is a little out fifteen fine steps down.
        assert_eq!(hertz_linear_slide(-100_000, -15), -98_640);
        assert_eq!(hertz_linear_slide(-100_000, -14), -98_744);
        // Too fine to show, it does not move.
        assert_eq!(hertz_linear_slide(-100, 1), -100);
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
