//! Encoding a video with an `ffmpeg` found at run time: the frames are piped
//! to it as raw Y'CbCr, and it encodes them with the best encoder it has
//! (see [`ffmpeg`]) and muxes them with the soundtrack.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_sidecar::command::FfmpegCommand;
use ffmpeg_sidecar::event::{FfmpegEvent, LogLevel};
use piste::export::{Depth, Encoding, Metadata, Unfinished, Wav};

use super::yuv::{Chroma, to_yuv};
use super::{AUDIO_SHARE, Job, Painter, RATE, Reel, ffmpeg, new_player};
use crate::config::{VideoCodec, VideoFormat};
use crate::oscilloscope::Shape;

/// Threads painting frames, at most.
const PAINTERS: usize = 8;

/// What an export made.
#[derive(Debug)]
pub struct Report {
    pub seconds: f64,
    pub frames: u64,
    pub encoder: String,
    pub elapsed: Duration,
}

/// Deletes a file when dropped.
struct Doomed(PathBuf);

impl Drop for Doomed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Renders the soundtrack to a 24-bit WAV at `path`, through piste's
/// exporter. Returns its length in frames.
fn soundtrack(job: &Job, path: &Path, progress: &AtomicU32, cancel: &AtomicBool) -> Result<u64, String> {
    let mut player = new_player(job);
    let encoding = Encoding::Wav(Wav { depth: Depth::TwentyFour });
    let mut report = |done: f32| progress.store((done.clamp(0.0, 1.0) * AUDIO_SHARE as f32) as u32, Ordering::Relaxed);
    match piste::export::export(&mut player, path, &encoding, &Metadata::default(), &mut report, cancel) {
        Ok(seconds) => Ok((seconds * RATE as f64).round() as u64),
        Err(piste::export::Error::Cancelled) => Err("cancelled".into()),
        Err(error) => Err(format!("could not render the soundtrack: {error}")),
    }
}

/// Why encoding with one encoder stopped.
enum Failure {
    /// Before the encoder got going, as when a GPU encoder is listed but
    /// there is no GPU: the next encoder may do.
    Early(String),
    Fatal(String),
}

/// Exports `job` to `path`. `progress` receives the completed share in
/// thousandths; setting `cancel` stops the export and removes the file.
pub fn export(job: &Job, path: &Path, progress: &AtomicU32, cancel: &AtomicBool) -> Result<Report, String> {
    let started = Instant::now();
    let options = &job.options;
    if options.width < 16 || options.height < 16 || options.width % 2 != 0 || options.height % 2 != 0 {
        return Err(format!("unsupported video size {}x{}", options.width, options.height));
    }
    if !(1..=240).contains(&options.fps) {
        return Err(format!("unsupported frame rate {}", options.fps));
    }
    let listed = ffmpeg::encoders(&job.ffmpeg);
    if listed.is_empty() {
        return Err(format!("could not run {}", job.ffmpeg.display()));
    }
    let working = if options.hardware { ffmpeg::hardware(&job.ffmpeg) } else { Vec::new() };
    let encoders = ffmpeg::candidates(options.codec, options.hardware, &listed, &working);
    if encoders.is_empty() {
        return Err(format!("this ffmpeg has no {} encoder", options.codec.label()));
    }

    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let wav = Doomed(std::env::temp_dir().join(format!("traqueur-{}-{nonce}.wav", std::process::id())));
    let audio_frames = soundtrack(job, &wav.0, progress, cancel)?;
    let frames = (audio_frames * options.fps as u64).div_ceil(RATE as u64).max(1);

    let mut failures = Vec::new();
    for encoder in &encoders {
        let output = Unfinished::new(path).map_err(|error| error.to_string())?;
        match encode(job, encoder, &listed, &wav.0, output.path(), frames, progress, cancel) {
            Ok(()) => {
                output.keep().map_err(|error| error.to_string())?;
                return Ok(Report {
                    seconds: audio_frames as f64 / RATE as f64,
                    frames,
                    encoder: encoder.clone(),
                    elapsed: started.elapsed(),
                });
            }
            Err(Failure::Early(error)) => {
                log::warn!("video export: {encoder} failed, trying the next encoder: {error}");
                failures.push(format!("{encoder}: {error}"));
            }
            Err(Failure::Fatal(error)) => return Err(error),
        }
    }
    Err(format!("no encoder worked ({})", failures.join("; ")))
}

/// Encodes the video with `encoder`, piping frames into `ffmpeg`.
#[allow(clippy::too_many_arguments)]
fn encode(
    job: &Job,
    encoder: &str,
    listed: &[ffmpeg::Listed],
    wav: &Path,
    path: &Path,
    frames: u64,
    progress: &AtomicU32,
    cancel: &AtomicBool,
) -> Result<(), Failure> {
    let options = &job.options;
    let (width, height, fps) = (options.width, options.height, options.fps);
    let chroma = if options.codec == VideoCodec::Prores { Chroma::Full } else { Chroma::Quarter };
    let mut command = FfmpegCommand::new_with_path(&job.ffmpeg);
    command.hide_banner().arg("-nostats").arg("-y").args(ffmpeg::input_args(encoder));
    command
        .args(["-f", "rawvideo", "-pix_fmt", chroma.pix_fmt(), "-s", &format!("{width}x{height}")])
        .args(["-r", &fps.to_string(), "-color_range", "tv", "-colorspace", "bt709"])
        .args(["-color_primaries", "bt709", "-color_trc", "bt709"])
        .args(["-i", "-"])
        .arg("-i")
        .arg(wav)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-vf", &ffmpeg::filter(encoder)])
        .args(ffmpeg::encoder_args(encoder, options))
        .args(["-c:a", ffmpeg::audio_encoder(options.container(), listed), "-b:a", "256k"])
        .args(["-map_metadata", "-1"]);
    let tags = &job.metadata;
    for (key, value) in [
        ("title", &tags.title),
        ("artist", &tags.artist),
        ("album", &tags.album),
        ("comment", &tags.comment),
        ("date", &tags.date),
        ("genre", &tags.genre),
    ] {
        if !value.trim().is_empty() {
            command.args(["-metadata", &format!("{key}={}", value.trim())]);
        }
    }
    let muxer = match options.container() {
        VideoFormat::Mp4 => "mp4",
        VideoFormat::Mov => "mov",
        VideoFormat::Mkv => "matroska",
        VideoFormat::WebM => "webm",
    };
    if matches!(options.container(), VideoFormat::Mp4 | VideoFormat::Mov) {
        command.args(["-movflags", "+faststart"]);
    }
    command.args(["-f", muxer]).arg(path);

    let mut reel = Reel::new(job);
    // Frames are worked out in order here and painted in parallel: leave
    // a core or two for ffmpeg. The first painter is made now, to find out
    // whether there is anything to paint with before ffmpeg is started.
    let cores = std::thread::available_parallelism().map_or(4, |cores| cores.get());
    let painters = cores.saturating_sub(2).clamp(1, PAINTERS);
    let format = reel.format();
    drop(Painter::new(format.clone()).map_err(Failure::Fatal)?);

    let mut child = command.spawn().map_err(|error| Failure::Fatal(format!("could not run ffmpeg: {error}")))?;
    let mut stdin = child.take_stdin().ok_or_else(|| Failure::Fatal("ffmpeg gave no input pipe".into()))?;
    // Keep what ffmpeg says, for when it fails.
    let said = Arc::new(Mutex::new(Vec::<String>::new()));
    let listener = child.iter().ok().map(|events| {
        let said = said.clone();
        std::thread::spawn(move || {
            for event in events {
                let line = match event {
                    FfmpegEvent::Log(LogLevel::Error | LogLevel::Fatal, line) | FfmpegEvent::Error(line) => line,
                    _ => continue,
                };
                if let Ok(mut said) = said.lock() {
                    said.push(line);
                    let excess = said.len().saturating_sub(12);
                    said.drain(..excess);
                }
            }
        })
    });
    let stderr = |child: &mut ffmpeg_sidecar::child::FfmpegChild| {
        let _ = child.wait();
        if let Some(listener) = &listener {
            // The listener ends once ffmpeg has closed its output.
            while !listener.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let said = said.lock().map(|said| said.join("\n")).unwrap_or_default();
        if said.is_empty() { "ffmpeg stopped".to_string() } else { said }
    };

    let queue = painters * 2;
    let (scenes, scene_queue) = sync_channel::<(u64, Vec<Shape>)>(queue);
    let scene_queue = Arc::new(Mutex::new(scene_queue));
    let (painted, painted_queue) = sync_channel::<(u64, Vec<u8>)>(queue);
    // Frames written, to paint into again.
    let spare = Mutex::new(Vec::<Vec<u8>>::new());
    let spare = &spare;
    // Why a painter gave up, should one.
    let broken = Mutex::new(None::<String>);
    let broken = &broken;
    let piped = std::thread::scope(|scope| {
        for _ in 0..painters {
            let (scene_queue, painted, format) = (scene_queue.clone(), painted.clone(), format.clone());
            scope.spawn(move || {
                let width = format.width as usize;
                let failed = |error: String| {
                    if let Ok(mut broken) = broken.lock() {
                        broken.get_or_insert(error);
                    }
                };
                let mut painter = match Painter::new(format) {
                    Ok(painter) => painter,
                    Err(error) => return failed(error),
                };
                while broken.lock().is_ok_and(|broken| broken.is_none()) {
                    let next = scene_queue.lock().map(|queue| queue.recv());
                    let Ok(Ok((index, scene))) = next else { break };
                    let mut bytes = spare.lock().ok().and_then(|mut spare| spare.pop()).unwrap_or_default();
                    match painter.paint(&scene) {
                        Ok(rgba) => to_yuv(&rgba, width, chroma, &mut bytes),
                        Err(error) => return failed(error),
                    }
                    if painted.send((index, bytes)).is_err() {
                        break;
                    }
                }
            });
        }
        // Once the painters are gone, sending them more fails.
        drop(scene_queue);
        drop(painted);
        let writer = scope.spawn(move || {
            // Frames come back from the painters in any order.
            let mut waiting = BTreeMap::new();
            let mut next = 0u64;
            for (index, bytes) in painted_queue {
                waiting.insert(index, bytes);
                while let Some(bytes) = waiting.remove(&next) {
                    stdin.write_all(&bytes).map_err(|error| (next, error))?;
                    if let Ok(mut spare) = spare.lock() {
                        spare.push(bytes);
                    }
                    next += 1;
                    progress.store(AUDIO_SHARE + (next * (1000 - AUDIO_SHARE) as u64 / frames) as u32, Ordering::Relaxed);
                }
            }
            Ok(next)
        });

        for index in 0..frames {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let scene = reel.shapes(index);
            if scenes.send((index, scene)).is_err() {
                break;
            }
        }
        drop(scenes);
        writer.join().unwrap_or_else(|_| Err((0, std::io::Error::other("the writer failed"))))
    });

    if cancel.load(Ordering::Relaxed) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Fatal("cancelled".into()));
    }
    if let Some(error) = broken.lock().ok().and_then(|mut broken| broken.take()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Fatal(error));
    }
    // A second's worth of frames in, the encoder is working.
    let early = |frames: u64| frames < fps as u64;
    match piped {
        Err((index, error)) => {
            let said = stderr(&mut child);
            let message = format!("{said} ({error})");
            Err(if early(index) { Failure::Early(message) } else { Failure::Fatal(message) })
        }
        Ok(_) => {
            if child.wait().is_ok_and(|status| status.success()) {
                return Ok(());
            }
            let said = stderr(&mut child);
            Err(if early(frames) { Failure::Early(said) } else { Failure::Fatal(said) })
        }
    }
}
