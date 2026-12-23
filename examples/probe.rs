//! Development probe: how fast piste renders a module, with and without
//! the per-channel taps.
use std::time::Instant;

use piste::{Player, Song};

fn main() {
    let path = std::env::args().nth(1).expect("path");
    let data = std::fs::read(&path).unwrap();
    let song = Song::load(&data).expect("load");
    let channels = song.module.channels;
    let rate = 48_000;
    let block = 256;
    let seconds = song.duration().min(120.0);

    let run = |planes: usize| {
        let mut player = Player::new(song.clone(), rate);
        player.set_repeat(true);
        if std::env::var_os("NO_AMIGA").is_some() {
            player.set_amiga(piste::Amiga::Off);
        }
        let (mut left, mut right) = (vec![0f32; block], vec![0f32; block]);
        let mut taps = vec![0f32; channels * planes * block];
        let started = Instant::now();
        let mut peak = 0f32;
        for _ in 0..(rate as f64 * seconds / block as f64) as usize {
            player.render(&mut left, &mut right, (planes > 0).then_some(&mut taps[..]));
            peak = left.iter().fold(peak, |peak, sample| peak.max(sample.abs()));
        }
        (started.elapsed(), peak)
    };
    let (plain, peak) = run(0);
    let (tapped, _) = run(1);
    let (stereo, _) = run(2);
    println!(
        "{channels} ch, {seconds:.0}s of audio: {plain:?} plain ({:.0}x real time), {tapped:?} with taps, {stereo:?} in stereo; peak {peak:.3}",
        seconds / plain.as_secs_f64()
    );
}
