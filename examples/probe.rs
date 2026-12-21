//! Development probe: checks that libopenmpt's per-channel taps add up to
//! the mix, and what they cost.
use std::time::{Duration, Instant};
use traqueur::mpt::Module;

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let data = std::fs::read(&path).unwrap();
    let rate = 48_000;
    let block = 256;
    let seconds = 40;

    let render = |tapped: bool| {
        let mut module = Module::load(&data, &[]).unwrap();
        // Compare against the centre of the stereo field.
        module.set_stereo_separation(0);
        let channels = module.num_channels() as usize;
        let taps = if tapped { module.tap_enable(block) } else { 0 };
        let (mut left, mut right) = (vec![0f32; block], vec![0f32; block]);
        let mut tap = vec![0f32; block];
        let mut sum = vec![0f32; block];
        let (mut elapsed, mut worst, mut peak) = (Duration::ZERO, 0f32, 0f32);
        for index in 0..(rate as usize * seconds / block) {
            if index == 2000 {
                module.set_position_seconds(70.0);
            }
            let started = Instant::now();
            module.tap_clear();
            let frames = module.read_stereo(rate, &mut left, &mut right);
            sum.fill(0.0);
            for channel in 0..taps {
                let got = module.tap_read(channel, &mut tap);
                for (total, sample) in sum.iter_mut().zip(&tap[..got]) {
                    *total += sample;
                }
            }
            elapsed += started.elapsed();
            if frames == 0 {
                break;
            }
            for frame in 0..frames {
                let mono = (left[frame] + right[frame]) * 0.5;
                peak = peak.max(mono.abs());
                worst = worst.max((mono - sum[frame]).abs());
            }
        }
        (channels, taps, elapsed, worst, peak)
    };

    let (channels, _, plain, _, peak) = render(false);
    let (_, taps, tapped, worst, _) = render(true);
    println!(
        "{channels} ch, {taps} tapped: render {plain:?} plain, {tapped:?} tapped for {seconds}s; peak {peak:.3}, taps vs mix differ by at most {worst:.4}"
    );
}
