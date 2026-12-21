//! Exporting the oscilloscopes as a video (see `crate::video`): the
//! action, its progress, and finding the `ffmpeg` it needs.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::*;
use crate::video::{self, Job, ffmpeg};

/// A video export under way.
pub(crate) struct VideoExport {
    /// Thousandths done.
    pub progress: Arc<AtomicU32>,
    pub cancel: Arc<AtomicBool>,
}

impl VideoExport {
    pub fn percent(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 10.0
    }
}

/// The `ffmpeg` an export would use.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Ffmpeg {
    #[default]
    Looking,
    /// Its path, and its version if it said.
    Found(PathBuf, Option<String>),
    Missing,
}

impl Ffmpeg {
    pub fn found(&self) -> bool {
        matches!(self, Ffmpeg::Found(..))
    }
}

impl Traqueur {
    /// Looks for `ffmpeg` (as configured, else next to traqueur, else on
    /// the `PATH`) and asks its version, off the interface's thread.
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
    pub(super) fn set_ffmpeg(&mut self, path: String, cx: &mut Context<Self>) {
        self.cfg.config.video.ffmpeg = path;
        self.config_changed(cx);
        self.find_ffmpeg(cx);
    }

    /// The chip next to "export wav", when there is an `ffmpeg`.
    pub(super) fn video_chip(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.ffmpeg.found() {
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
        let ffmpeg = match &self.ffmpeg {
            Ffmpeg::Found(path, _) => path.clone(),
            Ffmpeg::Looking => return,
            Ffmpeg::Missing => {
                self.error("no ffmpeg found: install FFmpeg, or choose its executable in the settings");
                self.wake(cx);
                return;
            }
        };
        let stem = track
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "export".into());
        let directory = track.path.parent().map(PathBuf::from).unwrap_or_default();
        let config = &self.cfg.config;
        let receiver = cx.prompt_for_new_path(&directory, Some(&format!("{stem}.{}", config.video.codec.extension())));
        let settings = config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let job = Job::new(&track, config, settings, self.mutes.clone(), ffmpeg);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else { return };
            let export = VideoExport { progress: Arc::default(), cancel: Arc::default() };
            let (progress, cancel) = (export.progress.clone(), export.cancel.clone());
            this.update(cx, |this, cx| {
                this.video_export = Some(export);
                this.wake_until = Instant::now() + Duration::from_secs(3600 * 4);
                cx.notify();
            })
            .ok();
            let target = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { video::export(&job, &target, &progress, &cancel) })
                .await;
            this.update(cx, |this, cx| {
                this.video_export = None;
                this.wake_until = Instant::now();
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                match result {
                    Ok(report) => this.info(format!(
                        "exported {name} ({}, {}, {:.1}x real time)",
                        format_time(report.seconds),
                        report.encoder,
                        report.seconds / report.elapsed.as_secs_f64().max(1e-3)
                    )),
                    Err(error) if error == "cancelled" => this.info("video export cancelled"),
                    // ffmpeg can say a lot; its last line is the gist.
                    Err(error) => {
                        log::error!("video export failed: {error}");
                        let gist = error.lines().rfind(|line| !line.trim().is_empty()).unwrap_or(&error).to_string();
                        this.error(format!("video export failed: {gist}"))
                    }
                }
                this.wake(cx);
            })
            .ok();
        })
        .detach();
    }
}
