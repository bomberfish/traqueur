//! Exporting the oscilloscopes as a video (see `crate::video`): the
//! action, the panel with its options, its progress, and finding the `ffmpeg` it needs.

use std::sync::atomic::Ordering;

use gpui::MouseButton;

use super::export::chips;
use super::*;
use crate::config::{Config, VideoCodec, VideoFormat, VideoQuality};
use crate::export::Progress;
#[cfg(not(target_family = "wasm"))]
use crate::video::ffmpeg;
use crate::ui::tip::tip;
use crate::video::{self, Job};

/// The `ffmpeg` an export would use.
#[cfg(not(target_family = "wasm"))]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Ffmpeg {
    #[default]
    Looking,
    /// Its path, and its version if it said.
    Found(PathBuf, Option<String>),
    Missing,
}

#[cfg(not(target_family = "wasm"))]
impl Ffmpeg {
    pub fn found(&self) -> bool {
        matches!(self, Ffmpeg::Found(..))
    }
}

impl Traqueur {
    /// Finds out what there is to export videos with.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn find_encoders(&mut self, cx: &mut Context<Self>) {
        self.find_ffmpeg(cx);
    }

    /// Whether there is anything to export videos with.
    pub(super) fn can_export_video(&self) -> bool {
        #[cfg(target_family = "wasm")]
        return !self.encoders.1.is_empty();
        #[cfg(not(target_family = "wasm"))]
        self.ffmpeg.found()
    }

    /// Whether videos can be exported with this codec. An `ffmpeg` is taken
    /// to have them all.
    pub(super) fn can_encode_video(&self, codec: VideoCodec) -> bool {
        #[cfg(target_family = "wasm")]
        return self.encoders.1.contains(&codec);
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = codec;
            true
        }
    }

    /// Looks for `ffmpeg` (as configured, else next to traqueur, else on
    /// the `PATH`) and asks its version, off the interface's thread.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn find_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let configured = self.cfg.config.video.ffmpeg.clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    match ffmpeg::locate(&configured) {
                        Some(path) => {
                            let version = ffmpeg::version(&path);
                            // Kept for the options, which depend on it.
                            ffmpeg::encoders(&path);
                            Ffmpeg::Found(path, version)
                        }
                        None => Ffmpeg::Missing,
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if found.found() != this.ffmpeg.found() {
                    crate::ui::menus::set(cx, found.found());
                }
                this.ffmpeg = found;
                this.look += 1;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Lets the user pick the `ffmpeg` executable to use.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn choose_ffmpeg(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use ffmpeg".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| this.set_ffmpeg(path.to_string_lossy().into_owned(), cx)).ok();
        })
        .detach();
    }

    /// Uses the `ffmpeg` at `path`, or looks for one if it is empty.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn set_ffmpeg(&mut self, path: String, cx: &mut Context<Self>) {
        self.cfg.config.video.ffmpeg = path;
        self.config_changed(cx);
        self.find_ffmpeg(cx);
    }

    /// The chip next to "export wav", when there is something to do it.
    pub(super) fn video_chip(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.can_export_video() {
            return None;
        }
        let busy = self.video_export.is_some();
        Some(
            self.chip(if busy { "cancel video" } else { "export video" }, busy, t)
                .id("export video")
                .tooltip(crate::ui::tip::tip(
                    "export video",
                    Some(mod_key!("-shift-e")),
                    Some("render the oscilloscopes to a video file with the song as its soundtrack; again to cancel"),
                ))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.export_video(cx))),
        )
    }

    pub(super) fn on_export_video(&mut self, _: &ExportVideo, _: &mut Window, cx: &mut Context<Self>) {
        self.export_video(cx);
    }

    /// Opens the panel with a video's options, or with that open goes ahead.
    /// While an export runs, this stops it instead.
    pub(super) fn export_video(&mut self, cx: &mut Context<Self>) {
        if let Some(export) = &self.video_export {
            export.cancel.store(true, Ordering::Relaxed);
            self.info("cancelling the video export");
            self.wake(cx);
            return;
        }
        if self.track.is_none() {
            return;
        }
        if self.video_panel {
            return self.begin_video(cx);
        }
        #[cfg(not(target_family = "wasm"))]
        match self.ffmpeg {
            Ffmpeg::Found(..) => {}
            Ffmpeg::Looking => return,
            Ffmpeg::Missing => {
                self.error("no ffmpeg found: install FFmpeg, or choose its executable in the settings");
                self.wake(cx);
                return;
            }
        }
        self.export_panel = None;
        self.video_panel = true;
        self.show_settings = false;
        self.show_help = false;
        cx.notify();
    }

    /// Exports with the options chosen: asks where to, then encodes there in
    /// the background, or in a browser to a download.
    fn begin_video(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        if !self.can_export_video() || !self.can_encode_video(self.cfg.config.video.codec) {
            return;
        }
        self.video_panel = false;
        cx.notify();
        #[cfg(target_family = "wasm")]
        self.start_video_export(track, cx);
        #[cfg(not(target_family = "wasm"))]
        {
            let Ffmpeg::Found(ffmpeg, _) = &self.ffmpeg else { return };
            let ffmpeg = ffmpeg.clone();
            self.start_video_export(track, ffmpeg, cx);
        }
    }

    /// Whether the encoder can be told to hurry.
    fn can_hurry(&self) -> bool {
        #[cfg(target_family = "wasm")]
        return false;
        #[cfg(not(target_family = "wasm"))]
        match &self.ffmpeg {
            Ffmpeg::Found(path, _) => ffmpeg::fast_helps(&self.cfg.config.video, &ffmpeg::encoders(path)),
            _ => false,
        }
    }

    /// The options of a video, each with its name and its choices.
    pub(super) fn video_options(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<(&'static str, Div)> {
        let video = &self.cfg.config.video;
        // A chip that sets something, unless it is not to be had.
        let choice = |label: &'static str,
                      active: bool,
                      hint: Option<&'static str>,
                      can: bool,
                      cx: &mut Context<Self>,
                      apply: Box<dyn Fn(&mut Config)>| {
            self.chip(label, active, t)
                .id(SharedString::from(format!("video {label}")))
                .when(!can, |chip| chip.opacity(0.4))
                .when_some(hint, |chip, hint| chip.tooltip(tip(label, None, Some(hint))))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        if can {
                            apply(&mut this.cfg.config);
                            this.config_changed(cx);
                        }
                    }),
                )
        };

        let mut formats = chips();
        for format in VideoFormat::ALL {
            let browser = cfg!(target_family = "wasm") && format != VideoFormat::Mp4;
            let hint = match format {
                _ if browser => "a browser makes only mp4",
                _ if !format.takes(video.codec) => "prores does not go in mp4",
                VideoFormat::Mp4 => "plays everywhere",
                VideoFormat::Mov => "quicktime, for apple's programs and for editing",
                VideoFormat::Mkv => "matroska, for players such as vlc and mpv",
            };
            formats = formats.child(choice(
                format.label(),
                video.container() == format,
                Some(hint),
                !browser && format.takes(video.codec),
                cx,
                Box::new(move |config| config.video.format = format),
            ));
        }
        let mut codecs = chips();
        for codec in VideoCodec::ALL {
            let can = self.can_encode_video(codec);
            let hint = match codec {
                _ if !can => "this browser cannot encode it",
                VideoCodec::H264 => "plays everywhere",
                VideoCodec::Hevc => "h.265: smaller files, for newer players",
                VideoCodec::Prores => "prores 422: large files, for editing",
            };
            codecs = codecs.child(choice(
                codec.label(),
                video.codec == codec,
                Some(hint),
                can,
                cx,
                Box::new(move |config| config.video.codec = codec),
            ));
        }
        let mut sizes = chips();
        for (width, height, label) in [(1280, 720, "720p"), (1920, 1080, "1080p"), (3840, 2160, "2160p")] {
            sizes = sizes.child(choice(
                label,
                (video.width, video.height) == (width, height),
                None,
                true,
                cx,
                Box::new(move |config| (config.video.width, config.video.height) = (width, height)),
            ));
        }
        let mut rates = chips();
        for (fps, label, hint) in
            [(30, "30 fps", "half the frames, in half the time"), (60, "60 fps", "as smooth as the scopes on most screens")]
        {
            let apply = Box::new(move |config: &mut Config| config.video.fps = fps);
            rates = rates.child(choice(label, video.fps == fps, Some(hint), true, cx, apply));
        }
        let mut qualities = chips();
        for quality in VideoQuality::ALL {
            let hint = match quality {
                VideoQuality::Low => "the smallest file",
                VideoQuality::Standard => "clean lines at a fair size",
                VideoQuality::High => "about twice the size of standard",
            };
            let apply = Box::new(move |config: &mut Config| config.video.quality = quality);
            qualities = qualities.child(choice(quality.label(), video.quality == quality, Some(hint), true, cx, apply));
        }
        let mut options =
            vec![("format", formats), ("codec", codecs), ("size", sizes), ("rate", rates), ("quality", qualities)];
        if self.can_hurry() {
            let mut speeds = chips();
            for (fast, label, hint) in [
                (false, "normal", "the best encoder there is, a graphics chip's where it can be"),
                (true, "fast", "done sooner, for a larger file and more work for the processor"),
            ] {
                let apply = Box::new(move |config: &mut Config| config.video.fast = fast);
                speeds = speeds.child(choice(label, video.fast == fast, Some(hint), true, cx, apply));
            }
            options.push(("speed", speeds));
        }
        options
    }

    pub(super) fn render_video_panel(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.video_panel || self.track.is_none() {
            return None;
        }
        let video = &self.cfg.config.video;
        let ready = self.can_export_video() && self.can_encode_video(video.codec);
        let summary = if ready {
            format!("{}x{} at {} fps, .{}", video.width, video.height, video.fps, video.container().extension())
        } else {
            format!("{} cannot be encoded here", video.codec.label())
        };
        let mut lines: Vec<Div> = self
            .video_options(t, cx)
            .into_iter()
            .map(|(label, choices)| self.panel_line(label, t).child(choices))
            .collect();
        lines.push(self.panel_buttons(summary, ready, mod_key!("-shift-e"), Self::begin_video, t, cx));
        Some(self.options_panel("export video", lines, t, cx))
    }

    fn video_began(&mut self, cx: &mut Context<Self>) -> Arc<Progress> {
        let progress = Arc::new(Progress::default());
        self.video_export = Some(progress.clone());
        self.wake_until = Instant::now() + Duration::from_secs(3600 * 4);
        cx.notify();
        progress
    }

    /// Says how a video export went: `result` is what to add of it.
    fn video_ended(&mut self, name: &str, result: Result<String, String>, cx: &mut Context<Self>) {
        self.video_export = None;
        self.wake_until = Instant::now();
        match result {
            Ok(how) => self.info(format!("exported {name} ({how})")),
            Err(error) if error == "cancelled" => self.info("video export cancelled"),
            // ffmpeg can say a lot; its last line is the gist.
            Err(error) => {
                log::error!("video export failed: {error}");
                let gist = error.lines().rfind(|line| !line.trim().is_empty()).unwrap_or(&error).to_string();
                self.error(format!("video export failed: {gist}"))
            }
        }
        self.wake(cx);
    }

    #[cfg(target_family = "wasm")]
    fn start_video_export(&mut self, track: Arc<TrackInfo>, cx: &mut Context<Self>) {
        let config = &self.cfg.config;
        let settings = config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let job = Job::new(&track, config, settings, self.mutes.clone());
        let name = format!("{}.{}", super::export::stem_of(&track), config.video.container().extension());
        let progress = self.video_began(cx);
        cx.spawn(async move |this, cx| {
            let started = Instant::now();
            let result = video::web::export(job, name.clone(), progress).await.map(|seconds| {
                let speed = seconds / started.elapsed().as_secs_f64().max(1e-3);
                format!("{}, {speed:.1}x real time", format_time(seconds))
            });
            this.update(cx, |this, cx| this.video_ended(&name, result, cx)).ok();
        })
        .detach();
    }

    #[cfg(not(target_family = "wasm"))]
    fn start_video_export(&mut self, track: Arc<TrackInfo>, ffmpeg: PathBuf, cx: &mut Context<Self>) {
        let stem = super::export::stem_of(&track);
        let directory = track.path.parent().map(PathBuf::from).unwrap_or_default();
        let config = &self.cfg.config;
        let receiver = cx.prompt_for_new_path(&directory, Some(&format!("{stem}.{}", config.video.container().extension())));
        let settings = config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let mut job = Job::new(&track, config, settings, self.mutes.clone(), ffmpeg);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else { return };
            // The name given may ask for another kind of file.
            let named = path.extension().and_then(|extension| VideoFormat::of_extension(&extension.to_string_lossy()));
            if let Some(format) = named.filter(|format| format.takes(job.options.codec)) {
                job.options.format = format;
            }
            let Ok(progress) = this.update(cx, |this, cx| this.video_began(cx)) else { return };
            let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let result = cx
                .background_executor()
                .spawn(async move { video::export(&job, &path, &progress.done, &progress.cancel) })
                .await
                .map(|report| {
                    format!(
                        "{}, {}, {:.1}x real time",
                        format_time(report.seconds),
                        report.encoder,
                        report.seconds / report.elapsed.as_secs_f64().max(1e-3)
                    )
                });
            this.update(cx, |this, cx| this.video_ended(&name, result, cx)).ok();
        })
        .detach();
    }
}
