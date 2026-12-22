//! The Gravis Ultrasound as Scream Tracker 3 drove it: pitches in the
//! card's own small steps, and levels from its logarithmic volumes.

use crate::mixer::FRAC_BITS;
use crate::module::Ultrasound;
use crate::tables::PERIOD_CLOCK;

/// The rate Scream Tracker works its pitches out against, however many
/// voices the card runs.
const COUNTED_RATE: u64 = 38587;

/// The card's volume for each of Scream Tracker's: four bits of exponent
/// and, as the ramps that set them end on whole steps, four of mantissa.
const VOLUMES: [u8; 64] = [
    16, 143, 159, 168, 175, 180, 184, 188, 191, 194, 196, 198, 200, 202, 204, 206,
    207, 209, 210, 211, 212, 213, 214, 215, 216, 217, 218, 219, 220, 221, 222, 223,
    223, 224, 225, 225, 226, 226, 227, 227, 228, 228, 229, 229, 230, 230, 231, 231,
    232, 232, 233, 233, 234, 234, 235, 235, 236, 236, 237, 237, 238, 238, 239, 239,
];

/// What each step of balance takes off the volume of the side it moves
/// away from, in 256ths of a doubling.
pub(super) const PAN_OFFSETS: [i32; 16] = [0, 13, 26, 41, 57, 75, 94, 116, 141, 169, 203, 244, 297, 372, 500, 4095];

/// How long a word to the card or from it takes, in seconds: about what the
/// bus it was in gives it.
pub(super) const WORD: f64 = 1e-6;
/// How many words Scream Tracker's driver takes to set a note up, without its
/// volume; to see to one that goes on; to let one go; to send a volume on its
/// way; and to start a voice that is set up. (Many are only there to wait.)
pub(super) const SET_UP: u32 = 44;
pub(super) const KEEP_UP: u32 = 7;
pub(super) const LET_GO: u32 = 1;
pub(super) const RAMP: u32 = 28;
pub(super) const START: u32 = 11;

/// How far a voice moves through its sample per frame at `rate`, in the
/// mixer's fixed point. The card steps in 512ths of a sample.
pub(super) fn increment(card: Ultrasound, period: u32, starting: bool, rate: u32) -> u64 {
    let hertz = PERIOD_CLOCK as u64 / period.max(1) as u64;
    let speed = (hertz << 16) / COUNTED_RATE;
    // (A note's first tick is set as if for 16 voices, whatever there are.)
    let register = match card.voices {
        24 if !starting => speed * 2 / 85,
        32 if !starting => speed >> 5,
        _ => speed >> 6,
    } as u16;
    let step = (register >> 1) as u64;
    ((step * 14 * 44_100) << (FRAC_BITS - 9)) / (card.voices as u64 * rate as u64)
}

/// The left and right gains of a volume of 0 to 64, 1 being the loudest,
/// with a balance of 0 (left) to 15 (right).
pub(super) fn gains(volume: u32, balance: u8) -> (f32, f32) {
    let volume = (VOLUMES[volume.min(63) as usize] as i32) << 4;
    let gain = |volume: i32| (256 + (volume & 0xFF)) as f32 * (2.0f32).powi((volume >> 8) - 15) / 248.0;
    let side = |offset: i32| gain((volume - offset).max(0));
    let balance = balance.min(15) as usize;
    (side(PAN_OFFSETS[balance]), side(PAN_OFFSETS[15 - balance]))
}

/// A volume quieter than any, where the card leaves a voice it lets go.
pub(super) const CLOSED: u8 = 0;

/// How the card gets from one volume to another at `rate`: what each frame
/// multiplies the gain by, and over how many frames. Its ramps go through
/// the logarithmic volumes, 256 to a doubling, at 15 a frame of its own.
pub(super) fn slide(card: Ultrasound, from: u8, to: u8, rate: u32) -> (f32, u32) {
    let step = |volume: u8| (VOLUMES[volume.min(63) as usize] as i32) << 4;
    let distance = step(to) - step(from);
    let speed = 15.0 * 14.0 * 44_100.0 / (card.voices as f32 * rate as f32);
    ((speed * distance.signum() as f32 / 256.0).exp2(), (distance.abs() as f32 / speed).ceil() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_follow_the_cards_registers() {
        // C-4: 14317056 / 1712 = 8362 Hz, 14201 sixty-five-thousandths of
        // 38587 Hz, 221 for the register, whose lowest bit is not used.
        let card = Ultrasound { voices: 16, stereo: true };
        assert_eq!(increment(card, 1712, false, 48_000), ((110u64 * 14 * 44_100) << (FRAC_BITS - 9)) / (16 * 48_000));
        // With 32 voices it runs at half the rate in steps twice as long,
        // but for a note's first tick.
        let full = Ultrasound { voices: 32, ..card };
        let pitch = |starting| increment(full, 1712, starting, 48_000) as f64 / increment(card, 1712, false, 48_000) as f64;
        assert!((pitch(false) - 1.0).abs() < 0.01);
        assert!((pitch(true) - 0.5).abs() < 0.01);
    }

    #[test]
    fn volumes_are_nearly_straight_and_balance_mirrors() {
        assert_eq!(gains(64, 0).0, 1.0);
        assert!((gains(32, 0).0 - 0.5).abs() < 0.03);
        assert!(gains(0, 0).0 < 1e-3);
        let (left, right) = gains(48, 3);
        assert_eq!(gains(48, 12), (right, left));
        assert!(left > right);
    }

    #[test]
    fn slides_land_on_the_volume_they_aim_for() {
        let card = Ultrasound { voices: 16, stereo: true };
        for (from, to) in [(1, 64), (64, 20), (30, 31)] {
            let (ratio, frames) = slide(card, from, to, 48_000);
            let landed = gains(from as u32, 0).0 * ratio.powi(frames as i32);
            assert!((landed / gains(to as u32, 0).0 - 1.0).abs() < 0.1, "{from} to {to}: {landed}");
        }
        assert_eq!(slide(card, 40, 40, 48_000).1, 0);
    }
}
