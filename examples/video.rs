//! Development tool: exports a module's oscilloscopes as a video without
//! the app, with the default look and the `[video]` options of the config.
//!
//! `cargo run --release --example video -- <module> <out.mp4> [h264|hevc|prores] [WxH] [fps]`
//! (`FAST=1` for the quick settings)

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use traqueur::config::{Config, VideoCodec, VideoFormat};
use traqueur::video::{self, Job};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(module), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: video <module> <out> [h264|hevc|prores] [WxH] [fps]");
        std::process::exit(2);
    };
    let mut config = Config::default();
    if let Some(codec) = args.next() {
        config.video.codec = match codec.as_str() {
            "hevc" => VideoCodec::Hevc,
            "prores" => VideoCodec::Prores,
            _ => VideoCodec::H264,
        };
    }
    if let Some((width, height)) = args.next().as_deref().and_then(|size| size.split_once('x')) {
        config.video.width = width.parse().expect("width");
        config.video.height = height.parse().expect("height");
    }
    if let Some(fps) = args.next() {
        config.video.fps = fps.parse().expect("fps");
    }
    config.video.fast = std::env::var_os("FAST").is_some();
    if let Some(format) = std::path::Path::new(&out).extension().and_then(|extension| VideoFormat::of_extension(&extension.to_string_lossy())) {
        config.video.format = format;
    }
    config.ui.channel_colours = std::env::var_os("COLOURS").is_some();
    if let Ok(theme) = std::env::var("THEME") {
        config.ui.theme = theme;
    }
    let ffmpeg = video::ffmpeg::locate(&config.video.ffmpeg).expect("no ffmpeg found");
    println!("{}: {}", ffmpeg.display(), video::ffmpeg::version(&ffmpeg).unwrap_or_default());
    let loaded = traqueur::track::load(module.as_ref(), 1).expect("load");
    let settings = config.render_settings(1.0, 1.0);
    let job = Job::new(&loaded.info, &config, settings, Vec::new(), ffmpeg);
    println!("{:?}, with a comment of {} lines", job.metadata.title, job.metadata.comment.lines().count());

    let progress = AtomicU32::new(0);
    let cancel = AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let worker = scope.spawn(|| video::export(&job, out.as_ref(), &progress, &cancel));
        while !worker.is_finished() {
            eprint!("\r{:.1}%", progress.load(Ordering::Relaxed) as f32 / 10.0);
            std::thread::sleep(Duration::from_millis(250));
        }
        worker.join().unwrap()
    });
    match result {
        Ok(report) => println!(
            "\r{} frames, {:.1} s of song, with {} in {:.1} s: {:.0} frames/s, {:.1}x real time",
            report.frames,
            report.seconds,
            report.encoder,
            report.elapsed.as_secs_f64(),
            report.frames as f64 / report.elapsed.as_secs_f64(),
            report.seconds / report.elapsed.as_secs_f64(),
        ),
        Err(error) => {
            eprintln!("\rfailed: {error}");
            std::process::exit(1);
        }
    }
}
