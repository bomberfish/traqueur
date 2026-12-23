//! Exporting the channel oscilloscopes as a video, with the song as its
//! soundtrack.
//!
//! The song is rendered twice. The first pass makes the soundtrack; the
//! second renders it again with each channel's own signal, keeps that in a
//! [`ScopeStore`] as the engine does for the window, and draws a frame of
//! scopes for every moment of video (see [`Reel`] and [`frame`]). The
//! encoding is `ffmpeg`'s (`native`), or in a browser the browser's (`web`).

pub mod annexb;
#[cfg(not(target_family = "wasm"))]
pub mod ffmpeg;
pub mod frame;
#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(target_family = "wasm")]
pub(crate) mod web;
#[cfg(not(target_family = "wasm"))]
pub mod yuv;

use std::collections::VecDeque;
#[cfg(not(target_family = "wasm"))]
use std::path::PathBuf;
use std::sync::Arc;

use piste::export::Metadata;
use piste::{Player, Song};

use crate::audio::{RenderSettings, ScopeStore};
use crate::config::{Config, VIDEO_KBPS, VideoConfig, VideoQuality};
use crate::oscilloscope::{Pen, Shape};
use crate::theme::{Theme, resolve_palette};
use crate::track::TrackInfo;
pub use frame::{Format, Frames, Look, Painter};
#[cfg(not(target_family = "wasm"))]
pub use native::{Report, export};

const RATE: u32 = piste::export::RATE;
/// Frames the player renders at a time, as the engine does.
const BLOCK: usize = 256;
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
    #[cfg(not(target_family = "wasm"))]
    pub ffmpeg: PathBuf,
    /// For the container: the module's title (or else the file's name)
    /// and message.
    pub metadata: Metadata,
}

impl Job {
    /// A job for `track` as the window shows it under `config`, with
    /// `ffmpeg`.
    pub fn new(
        track: &TrackInfo,
        config: &Config,
        settings: RenderSettings,
        mutes: Vec<bool>,
        #[cfg(not(target_family = "wasm"))] ffmpeg: PathBuf,
    ) -> Job {
        let (palette, _) = resolve_palette(config);
        // A video is sRGB whatever the window is drawn in.
        let theme = Theme::build_for(config, palette, config.ui.font.clone().into(), false);
        let mut metadata = Metadata::from_song(&track.song);
        if metadata.title.is_empty() {
            metadata.title =
                track.path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        }
        Job {
            song: track.song.clone(),
            settings,
            mutes,
            used: track.used.clone(),
            look: Look { theme, coloured: config.ui.channel_colours, stereo: config.ui.stereo_scopes, pen: Pen::new(&config.ui) },
            font_size: config.ui.font_size,
            options: config.video.clone(),
            #[cfg(not(target_family = "wasm"))]
            ffmpeg,
            metadata,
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

/// Bit rate in kbit/s for `options`: a custom one, or bits per pixel per
/// frame by quality.
pub fn bit_rate(options: &VideoConfig) -> u64 {
    let bits_per_pixel = match options.quality() {
        VideoQuality::Low => 0.04,
        VideoQuality::Standard => 0.08,
        VideoQuality::High => 0.16,
        VideoQuality::Custom => return options.kbps.clamp(VIDEO_KBPS.0, VIDEO_KBPS.1) as u64,
    };
    (options.width as f64 * options.height as f64 * options.fps as f64 * bits_per_pixel / 1000.0) as u64
}

/// More kbit/s than `options` should ever need, for an encoder that is held
/// to a quality but wants a bit rate too.
#[cfg(not(target_family = "wasm"))]
fn roomy_rate(options: &VideoConfig) -> u64 {
    let quality = VideoQuality::High;
    bit_rate(&VideoConfig { quality, ..options.clone() }) * 4
}

/// The pictures of a job, worked out one after another.
struct Reel {
    planner: Frames,
    player: Player,
    store: ScopeStore,
    left: Vec<f32>,
    right: Vec<f32>,
    taps: Vec<f32>,
    channels: usize,
    /// The engine's VU per block, stamped with the block's first frame.
    levels: VecDeque<(u64, Vec<f32>)>,
    written: u64,
    ended: bool,
    fps: u32,
}

impl Reel {
    fn new(job: &Job) -> Reel {
        let options = &job.options;
        let channels = job.used.len();
        let mut store = ScopeStore::new();
        let stereo = job.look.stereo && job.song.has_stereo_samples();
        store.reset(1, channels, stereo);
        Reel {
            planner: Frames::new(
                options.width,
                options.height,
                job.look.clone(),
                job.font_size,
                RATE,
                &job.used,
                &job.mutes,
            ),
            player: new_player(job),
            store,
            left: vec![0.0; BLOCK],
            right: vec![0.0; BLOCK],
            taps: vec![0.0; channels * if stereo { 2 } else { 1 } * BLOCK],
            channels,
            levels: VecDeque::new(),
            written: 0,
            ended: false,
            fps: options.fps,
        }
    }

    fn format(&self) -> Format {
        self.planner.format.clone()
    }

    /// The picture for video frame `index`. They have to be asked for in
    /// order.
    fn shapes(&mut self, index: u64) -> Vec<Shape> {
        // A frame is drawn from the window centred on it, so render that far.
        let lookahead = crate::oscilloscope::channel_window(RATE).max(crate::oscilloscope::master_window(RATE)) as u64;
        let playhead = index * RATE as u64 / self.fps as u64;
        while !self.ended && self.written < playhead + lookahead {
            let rendered = self.player.render(&mut self.left, &mut self.right, Some(&mut self.taps));
            if rendered > 0 {
                self.store.write(self.written, &self.left[..rendered], &self.right[..rendered], &self.taps, BLOCK);
                let vu = (0..self.channels)
                    .map(|channel| {
                        let [left, right] = self.player.channel_level(channel);
                        left.max(right)
                    })
                    .collect();
                self.levels.push_back((self.written, vu));
                self.written += rendered as u64;
            }
            self.ended = rendered < BLOCK;
        }
        while self.levels.len() > 1 && self.levels[1].0 <= playhead {
            self.levels.pop_front();
        }
        let heard = playhead < self.written;
        let vu = self.levels.front().filter(|(frame, _)| *frame <= playhead && heard).map(|(_, vu)| vu);
        self.planner.plan(&self.store, playhead, vu.map_or(&[][..], Vec::as_slice), 1.0 / self.fps as f32)
    }
}
