//! Development tool for automix, without the interface.
//!
//! `automix read FILE...` prints each module's tempo, key and ending.
//! `automix mix OUTGOING INCOMING OUT.wav [BARS [FROM]]` renders the
//! transition from one into the other (from 20 s before it to 15 s after)
//! the way the engine plays it, to a 32-bit float WAV, and prints what
//! happened when. With FROM, it starts that many seconds into the outgoing
//! song instead, as if the listener had moved there.

use std::path::Path;
use std::sync::Arc;

use piste::{Player, Song};
use traqueur::audio::RenderSettings;
use traqueur::automix::{Decks, Plan, analyse};

const RATE: u32 = 48_000;
const BLOCK: usize = 256;

fn load(path: &str) -> Arc<Song> {
    let data = std::fs::read(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    Song::load(&data).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("read") => read(&args[1..]),
        Some("mix") if args.len() >= 4 => mix(&args[1], &args[2], &args[3], args.get(4).and_then(|bars| bars.parse().ok()).unwrap_or(8), args.get(5).and_then(|from| from.parse().ok())),
        _ => eprintln!("usage: automix read FILE... | automix mix OUTGOING INCOMING OUT.wav [BARS [FROM]]"),
    }
}

fn read(paths: &[String]) {
    for path in paths {
        let song = load(path);
        let started = std::time::Instant::now();
        let analysis = analyse(&song, RATE);
        let key = |key: Option<traqueur::automix::Key>| {
            key.map_or("-".to_string(), |key| format!("{} {:.0}%", key.name(), key.confidence * 100.0))
        };
        println!(
            "{:<36} {:>6.1} {:>6.1} bpm  {:>2}/{:<2} rows  key {:<18} start {:<18} end {:<18} {:>4.1} to {:>6.1}/{:>6.1} s  {:>4.0} ms",
            Path::new(path).file_name().unwrap().to_string_lossy(),
            analysis.bpm_start,
            analysis.bpm_end,
            analysis.rows_per_beat,
            analysis.rows_per_bar,
            key(analysis.key),
            key(analysis.key_start),
            key(analysis.key_end),
            analysis.begin,
            analysis.end,
            analysis.duration,
            started.elapsed().as_secs_f64() * 1000.0,
        );
    }
}

fn mix(outgoing: &str, incoming: &str, out: &str, bars: u32, from: Option<f64>) {
    let (song_out, song_in) = (load(outgoing), load(incoming));
    let (analysis_out, analysis_in) = (analyse(&song_out, RATE), analyse(&song_in, RATE));
    println!("outgoing: {}", analysis_out.summary());
    println!("incoming: {}", analysis_in.summary());
    let plan = Plan::new(&analysis_out, &analysis_in, bars).expect("no transition possible");
    println!("{plan:#?}");

    let settings = RenderSettings::default();
    let mut player = Player::new(song_out, RATE);
    settings.apply(&mut player);
    let lead = from.unwrap_or(plan.start - 20.0).max(0.0);
    player.seek_seconds(lead);
    let mut next = Player::new(song_in, RATE);
    settings.apply(&mut next);

    let mut decks: Decks<Player> = Decks::default();
    decks.set_current(Some(player));
    decks.queue(next, plan);

    let spec = hound::WavSpec { channels: 2, sample_rate: RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut writer = hound::WavWriter::create(out, spec).expect("cannot write the WAV");
    let (mut left, mut right) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
    let mut frame = 0u64;
    let mut done = None;
    let seconds = |frame: u64| frame as f64 / RATE as f64;
    let mut last_report = 0u64;
    loop {
        let rendered = decks.render(frame, RATE, &mut left, &mut right, None);
        for index in 0..rendered.frames {
            writer.write_sample(left[index]).unwrap();
            writer.write_sample(right[index]).unwrap();
        }
        frame += rendered.frames as u64;
        if rendered.started {
            println!("{:8.3} s  transition starts (outgoing at {:.2} s)", seconds(frame), lead + seconds(frame));
        }
        if rendered.handed_over {
            println!("{:8.3} s  handover", seconds(frame));
        }
        if rendered.done {
            println!("{:8.3} s  done", seconds(frame));
            done = Some(frame);
        }
        if decks.is_mixing() && frame - last_report >= RATE as u64 {
            last_report = frame;
            let player = decks.current().unwrap();
            println!(
                "{:8.3} s  on show: order {:>3} row {:>3}, tempo factor {:.3}, {:.1} bpm",
                seconds(frame),
                player.order(),
                player.row(),
                decks.tempo_factor(),
                player.tempo() as f64 * decks.tempo_factor()
            );
        }
        if rendered.frames < BLOCK || done.is_some_and(|done| frame > done + 15 * RATE as u64) || seconds(frame) > 600.0 {
            break;
        }
    }
    writer.finalize().unwrap();
    println!("wrote {:.1} s to {out}", seconds(frame));
}
