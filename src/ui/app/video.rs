//! Exporting the oscilloscopes as a video (see `crate::video`): the
//! action, its progress, and finding the `ffmpeg` it needs.

use std::sync::atomic::Ordering;

use super::*;
use crate::config::VideoCodec;
use crate::export::Progress;
#[cfg(not(target_family = "wasm"))]
use crate::video::ffmpeg;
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
                    Some("render the oscilloscopes to a video file with the song as its soundtrack, at the size, frame rate and codec in the settings; again to cancel"),
                ))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.export_video(cx))),
        )
    }

    pub(super) fn on_export_video(&mut self, _: &ExportVideo, _: &mut Window, cx: &mut Context<Self>) {
        self.export_video(cx);
    }

    /// Asks where to save, then exports the current song's scopes as a
    /// video. While one is under way, cancels it instead.
    pub(super) fn export_video(&mut self, cx: &mut Context<Self>) {
        if let Some(export) = &self.video_export {
            export.cancel.store(true, Ordering::Relaxed);
            self.info("cancelling the video export");
            self.wake(cx);
            return;
        }
        let Some(track) = self.track.clone() else { return };
        #[cfg(target_family = "wasm")]
        self.start_video_export(track, cx);
        #[cfg(not(target_family = "wasm"))]
        {
            let ffmpeg = match &self.ffmpeg {
                Ffmpeg::Found(path, _) => path.clone(),
                Ffmpeg::Looking => return,
                Ffmpeg::Missing => {
                    self.error("no ffmpeg found: install FFmpeg, or choose its executable in the settings");
                    self.wake(cx);
                    return;
                }
            };
            self.start_video_export(track, ffmpeg, cx);
        }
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
        let name = format!("{}.{}", super::export::stem_of(&track), config.video.codec.extension());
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
        let receiver = cx.prompt_for_new_path(&directory, Some(&format!("{stem}.{}", config.video.codec.extension())));
        let settings = config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let job = Job::new(&track, config, settings, self.mutes.clone(), ffmpeg);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else { return };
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
