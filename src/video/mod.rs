//! Exporting the channel oscilloscopes as a video, with the song as its
//! soundtrack.
//!
//! The song is rendered twice. The first pass writes the soundtrack to a
//! temporary WAV; the second renders it again with each channel's own
//! signal, keeps that in a [`ScopeStore`] as the engine does for the
//! window, and draws a frame of scopes for every moment of video (see
//! [`frame`]). The frames are piped as raw Y'CbCr into an `ffmpeg` found
//! at run time, which encodes them with the best encoder it has (see
//! [`ffmpeg`]) and muxes them with the soundtrack.

pub mod ffmpeg;
pub mod frame;

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ffmpeg_sidecar::command::FfmpegCommand;
use ffmpeg_sidecar::event::{FfmpegEvent, LogLevel};
use piste::{Player, Song};

use crate::audio::{RenderSettings, ScopeStore};
use crate::config::{Config, VideoCodec, VideoConfig};
use crate::theme::{Theme, resolve_palette};
use crate::track::TrackInfo;
pub use frame::{Frames, Look, Painter, Scene};

const RATE: u32 = 48_000;
/// Frames the player renders at a time, as the engine does.
const BLOCK: usize = 256;
/// Songs that never end (or claim not to) are cut off here.
const MAX_SECONDS: f64 = 3600.0;
/// Share of the progress given to the soundtrack pass, in thousandths.
const AUDIO_SHARE: u32 = 60;

/// What to export and how.
pub struct Job {
    pub song: Arc<Song>,
    pub settings: RenderSettings,
    /// Channels muted in the window: silent in the soundtrack and shown
    /// muted in the picture.
    pub mutes: Vec<bool>,
    /// Channels that play any notes; only those get a scope.
    pub used: Vec<bool>,
    pub look: Look,
    /// The interface's text size, for the channel labels.
    pub font_size: f32,
    pub options: VideoConfig,
    pub ffmpeg: PathBuf,
    /// For the container's metadata.
    pub title: String,
    pub comment: String,
}

impl Job {
    /// A job for `track` as the window shows it under `config`, with
    /// `ffmpeg`.
    pub fn new(
        track: &TrackInfo,
        config: &Config,
        settings: RenderSettings,
        mutes: Vec<bool>,
        ffmpeg: PathBuf,
    ) -> Job {
        let (palette, _) = resolve_palette(config);
        // A video is sRGB whatever the window is drawn in.
        let theme = Theme::build_for(config, palette, config.ui.font.clone().into(), false);
        let title = if track.title.trim().is_empty() {
            track.path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            track.title.trim().to_string()
        };
        Job {
            song: track.song.clone(),
            settings,
            mutes,
            used: track.used.clone(),
            look: Look { theme, coloured: config.ui.channel_colours },
            font_size: config.ui.font_size,
            options: config.video.clone(),
            ffmpeg,
            title,
            comment: track.message.clone(),
        }
    }
}

/// What an export made.
#[derive(Debug)]
pub struct Report {
    pub seconds: f64,
    pub frames: u64,
    pub encoder: String,
    pub elapsed: Duration,
}

/// Deletes a file when dropped, unless kept.
struct Doomed(PathBuf, bool);

impl Drop for Doomed {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

fn new_player(job: &Job) -> Player {
    let mut player = Player::new(job.song.clone(), RATE);
    job.settings.apply(&mut player);
    player.set_repeat(false);
    for (channel, muted) in job.mutes.iter().enumerate() {
        player.set_muted(channel, *muted);
    }
    player
}

/// Renders the soundtrack to a 32-bit float stereo WAV at `path`. Returns
/// the frames written.
fn soundtrack(job: &Job, path: &Path, progress: &AtomicU32, cancel: &AtomicBool) -> Result<u64, String> {
    let mut player = new_player(job);
    let duration = (job.song.duration() / job.settings.tempo.max(0.05)).clamp(0.1, MAX_SECONDS);
    let error = |error: std::io::Error| format!("could not write the soundtrack: {error}");
    let mut samples = Vec::new();
    let (mut left, mut right) = (vec![0f32; 4096], vec![0f32; 4096]);
    let mut frames_total = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".into());
        }
        let frames = player.render(&mut left, &mut right, None);
        for (left, right) in left[..frames].iter().zip(&right[..frames]) {
            samples.extend_from_slice(&left.to_le_bytes());
            samples.extend_from_slice(&right.to_le_bytes());
        }
        frames_total += frames as u64;
        let seconds = frames_total as f64 / RATE as f64;
        progress.store(((seconds / duration).min(1.0) * AUDIO_SHARE as f64) as u32, Ordering::Relaxed);
        if frames < left.len() || seconds >= MAX_SECONDS {
            break;
        }
    }
    let data = samples.len().min(u32::MAX as usize - 50) as u32;
    let mut header = Vec::with_capacity(58);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(50 + data).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&18u32.to_le_bytes());
    header.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
    header.extend_from_slice(&2u16.to_le_bytes()); // channels
    header.extend_from_slice(&RATE.to_le_bytes());
    header.extend_from_slice(&(RATE * 8).to_le_bytes()); // bytes per second
    header.extend_from_slice(&8u16.to_le_bytes()); // block align
    header.extend_from_slice(&32u16.to_le_bytes()); // bits per sample
    header.extend_from_slice(&0u16.to_le_bytes()); // no extension
    header.extend_from_slice(b"fact");
    header.extend_from_slice(&4u32.to_le_bytes());
    header.extend_from_slice(&(frames_total.min(u32::MAX as u64) as u32).to_le_bytes());
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data.to_le_bytes());
    let mut file = BufWriter::new(std::fs::File::create(path).map_err(error)?);
    file.write_all(&header).map_err(error)?;
    file.write_all(&samples[..data as usize]).map_err(error)?;
    file.flush().map_err(error)?;
    Ok(frames_total)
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
    let encoders = ffmpeg::candidates(options.codec, &listed);
    if encoders.is_empty() {
        return Err(format!("this ffmpeg has no {} encoder", options.codec.label()));
    }

    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let wav = Doomed(std::env::temp_dir().join(format!("traqueur-{}-{nonce}.wav", std::process::id())), false);
    let audio_frames = soundtrack(job, &wav.0, progress, cancel)?;
    let frames = (audio_frames * options.fps as u64).div_ceil(RATE as u64).max(1);

    let mut failures = Vec::new();
    for encoder in &encoders {
        let mut output = Doomed(path.to_path_buf(), false);
        match encode(job, encoder, &listed, &wav.0, path, frames, progress, cancel) {
            Ok(()) => {
                output.1 = true;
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
    let chroma = if options.codec == VideoCodec::Prores { frame::Chroma::Full } else { frame::Chroma::Quarter };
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
        .args(["-c:a", ffmpeg::audio_encoder(listed), "-b:a", "256k"])
        .args(["-metadata", &format!("title={}", job.title)]);
    if !job.comment.trim().is_empty() {
        command.args(["-metadata", &format!("comment={}", job.comment.trim())]);
    }
    let container = if options.codec == VideoCodec::Prores { "mov" } else { "mp4" };
    command.args(["-movflags", "+faststart", "-f", container]).arg(path);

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

    let mut planner = Frames::new(width, height, job.look.clone(), job.font_size, RATE, &job.used, &job.mutes);
    // Frames are worked out in order here and painted in parallel: leave
    // a core or two for ffmpeg.
    let cores = std::thread::available_parallelism().map_or(4, |cores| cores.get());
    let painters: Option<Vec<_>> = (0..cores.saturating_sub(2).clamp(1, 8)).map(|_| planner.painter()).collect();
    let Some(painters) = painters else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Fatal("could not allocate a frame".into()));
    };
    let channels = job.used.len();
    let mut player = new_player(job);
    let mut store = ScopeStore::new();
    store.reset(1, channels);
    let (mut left, mut right) = (vec![0f32; BLOCK], vec![0f32; BLOCK]);
    let mut taps = vec![0f32; channels * BLOCK];
    // The engine's VU per block, stamped with the block's first frame.
    let mut levels: VecDeque<(u64, Vec<f32>)> = VecDeque::new();
    let mut written = 0u64;
    let mut ended = false;
    // A frame is drawn from the window centred on it, so render that far.
    let lookahead = crate::oscilloscope::channel_window(RATE).max(crate::oscilloscope::master_window(RATE)) as u64;
    let dt = 1.0 / fps as f32;

    let queue = painters.len() * 2;
    let (scenes, scene_queue) = sync_channel::<(u64, Scene)>(queue);
    let scene_queue = Arc::new(Mutex::new(scene_queue));
    let (painted, painted_queue) = sync_channel::<(u64, Vec<u8>)>(queue);
    let piped = std::thread::scope(|scope| {
        for mut painter in painters {
            let (scene_queue, painted) = (scene_queue.clone(), painted.clone());
            scope.spawn(move || {
                loop {
                    let next = scene_queue.lock().map(|queue| queue.recv());
                    let Ok(Ok((index, scene))) = next else { break };
                    let mut bytes = Vec::new();
                    frame::to_yuv(painter.paint(&scene), chroma, &mut bytes);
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
            let playhead = index * RATE as u64 / fps as u64;
            while !ended && written < playhead + lookahead {
                let rendered = player.render(&mut left, &mut right, Some(&mut taps));
                if rendered > 0 {
                    store.write(written, &left[..rendered], &right[..rendered], &taps, BLOCK);
                    let vu = (0..channels)
                        .map(|channel| {
                            let [left, right] = player.channel_level(channel);
                            left.max(right)
                        })
                        .collect();
                    levels.push_back((written, vu));
                    written += rendered as u64;
                }
                ended = rendered < BLOCK;
            }
            while levels.len() > 1 && levels[1].0 <= playhead {
                levels.pop_front();
            }
            let vu = levels.front().filter(|(frame, _)| *frame <= playhead && playhead < written).map(|(_, vu)| vu);
            let scene = planner.plan(&store, playhead, vu.map_or(&[][..], Vec::as_slice), dt);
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
