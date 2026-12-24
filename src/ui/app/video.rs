//! Exporting the oscilloscopes as a video (see `crate::video`): the
//! action, the panel with its options, its progress, and finding the `ffmpeg` it needs.

use std::sync::atomic::Ordering;

use gpui::MouseButton;

use super::export::chips;
use super::*;
#[cfg(not(target_family = "wasm"))]
use crate::config::{VideoFormat, VideoPreset};
use crate::config::{Config, VIDEO_KBPS, VideoCodec, VideoQuality, VideoRate, VideoShape};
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

impl Traqueur {
    /// Finds out what there is to export videos with.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn find_encoders(&mut self, cx: &mut Context<Self>) {
        self.find_ffmpeg(cx);
    }

    /// Whether videos can be exported at all: in a browser if it has encoders,
    /// and elsewhere given an `ffmpeg`, which the panel lets one choose.
    pub(super) fn can_export_video(&self) -> bool {
        #[cfg(target_family = "wasm")]
        return !self.encoders.1.is_empty();
        #[cfg(not(target_family = "wasm"))]
        true
    }

    /// Whether videos can be exported with this codec.
    pub(super) fn can_encode_video(&self, codec: VideoCodec) -> bool {
        #[cfg(target_family = "wasm")]
        return self.encoders.1.contains(&codec);
        #[cfg(not(target_family = "wasm"))]
        match &self.ffmpeg {
            Ffmpeg::Found(path, _) if VideoCodec::offered().any(|offered| offered == codec) => {
                !ffmpeg::candidates(codec, true, &ffmpeg::encoders(path), &ffmpeg::hardware(path)).is_empty()
            }
            _ => false,
        }
    }

    /// Whether a graphics chip encodes the codec chosen, and whether there is
    /// an encoder in software for it with presets, and any at all.
    #[cfg(not(target_family = "wasm"))]
    fn encoders_there(&self) -> (bool, Option<bool>) {
        let Ffmpeg::Found(path, _) = &self.ffmpeg else { return (false, None) };
        let codec = self.cfg.config.video.codec;
        let software = ffmpeg::candidates(codec, false, &ffmpeg::encoders(path), &[]);
        (ffmpeg::on_chip(codec, &ffmpeg::hardware(path)), software.first().map(|encoder| ffmpeg::has_presets(encoder)))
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
                            ffmpeg::hardware(&path);
                            Ffmpeg::Found(path, version)
                        }
                        None => Ffmpeg::Missing,
                    }
                })
                .await;
            this.update(cx, |this, cx| {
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

    /// Whether a custom quality is a rate factor, which browsers have not.
    fn by_factor(&self) -> bool {
        self.cfg.config.video.rate == VideoRate::Crf && !cfg!(target_family = "wasm")
    }

    /// Where the slider for a custom quality stands, from 0 to 1.
    fn video_rate(&self) -> f32 {
        let video = &self.cfg.config.video;
        if self.by_factor() {
            let (least, most) = video.codec.crf_range();
            // Better is further to the right, as a higher bit rate is.
            (most - video.crf()) as f32 / (most - least) as f32
        } else {
            // Each step is so many times the last.
            let (least, most) = VIDEO_KBPS;
            (video.kbps.clamp(least, most) as f32 / least as f32).ln() / (most as f32 / least as f32).ln()
        }
    }

    /// Moves that slider.
    pub(super) fn set_video_rate(&mut self, at: f32, cx: &mut Context<Self>) {
        let by_factor = self.by_factor();
        let video = &mut self.cfg.config.video;
        let at = at.clamp(0.0, 1.0);
        if by_factor {
            let (least, most) = video.codec.crf_range();
            video.crf = most - (at * (most - least) as f32).round() as u32;
        } else {
            let (least, most) = VIDEO_KBPS;
            let kbps = least as f32 * (most as f32 / least as f32).powf(at);
            // To two figures.
            let step = 10f32.powf(kbps.log10().floor() - 1.0);
            video.kbps = ((kbps / step).round() * step) as u32;
        }
        // As with the volume, nothing else depends on it.
        self.cfg_dirty = true;
        cx.notify();
    }

    fn render_video_rate(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let video = &self.cfg.config.video;
        let said = match (self.by_factor(), video.kbps) {
            (true, _) => format!("{}", video.crf()),
            (_, kbps @ ..1000) => format!("{kbps} kbit/s"),
            (_, kbps) => format!("{} Mbit/s", kbps as f32 / 1000.0),
        };
        let hint = if self.by_factor() {
            "lower numbers look better and make larger files; to the right is better"
        } else {
            "how much of the file a second of picture takes"
        };
        chips().child(
            div()
                .id("video rate")
                .flex()
                .flex_1()
                .items_center()
                .gap(t.ch)
                .cursor_pointer()
                .tooltip(tip(if self.by_factor() { "rate factor" } else { "bit rate" }, None, Some(hint)))
                .child(self.level_bar(self.video_rate(), 32, |visuals| &mut visuals.rate_bounds, t).flex_1())
                .child(div().w(t.ch * 12.).flex_none().whitespace_nowrap().text_color(t.fg_dim).child(said))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                        this.drag = Some(Drag::VideoRate);
                        this.drag_to(event.position, cx);
                    }),
                ),
        )
    }

    /// Which `ffmpeg` to use, and which that is.
    #[cfg(not(target_family = "wasm"))]
    fn ffmpeg_lines(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<(&'static str, Div)> {
        let configured = &self.cfg.config.video.ffmpeg;
        let automatic = configured.is_empty();
        let (found, color): (String, _) = match &self.ffmpeg {
            Ffmpeg::Looking => ("looking...".into(), t.fg_faint),
            Ffmpeg::Found(path, version) => {
                (format!("{} at {}", version.as_deref().unwrap_or("ffmpeg"), path.display()), t.fg_faint)
            }
            Ffmpeg::Missing if automatic => ("not found: install FFmpeg, or choose its executable".into(), t.red),
            Ffmpeg::Missing => (format!("not usable: {configured}"), t.red),
        };
        let choice = chips()
            .child(
                self.chip("automatic", automatic, t)
                    .id("ffmpeg automatic")
                    .tooltip(tip("ffmpeg", None, Some("use the ffmpeg next to traqueur, else the first on the PATH")))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.set_ffmpeg(String::new(), cx))),
            )
            .child(
                self.chip("choose...", !automatic, t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.choose_ffmpeg(cx))),
            );
        let found = div().flex_1().min_w_0().truncate().whitespace_nowrap().text_color(color).child(found);
        vec![("ffmpeg", choice), ("", found)]
    }

    fn finding_encoders(&self) -> bool {
        #[cfg(target_family = "wasm")]
        return false;
        #[cfg(not(target_family = "wasm"))]
        matches!(self.ffmpeg, Ffmpeg::Looking)
    }

    /// The options of a video, each with its name and its choices.
    fn video_options(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<(&'static str, Div)> {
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

        // (A browser makes only MP4.)
        #[cfg(not(target_family = "wasm"))]
        let formats = {
            let mut formats = chips();
            for format in VideoFormat::ALL {
                let hint = match format {
                    _ if !format.takes(video.codec) => "does not take this codec",
                    VideoFormat::Mp4 => "plays everywhere",
                    VideoFormat::Mov => "quicktime, for apple's programs and for editing",
                    VideoFormat::Mkv => "matroska, for players such as vlc and mpv",
                    VideoFormat::WebM => "for web pages: vp8, vp9 and av1, with opus sound",
                };
                formats = formats.child(choice(
                    format.label(),
                    video.container() == format,
                    Some(hint),
                    format.takes(video.codec),
                    cx,
                    Box::new(move |config| config.video.format = format),
                ));
            }
            formats
        };
        let mut codecs = chips();
        for codec in VideoCodec::offered() {
            let can = self.can_encode_video(codec);
            let hint = match codec {
                _ if !can && cfg!(target_family = "wasm") => "this browser cannot encode it into an mp4",
                _ if !can => "this ffmpeg cannot encode it",
                VideoCodec::H264 => "plays everywhere",
                VideoCodec::Hevc => "h.265: smaller files, for newer players",
                VideoCodec::Vp8 => "the older of the web's own; larger files",
                VideoCodec::Vp9 => "smaller files than h.264, for browsers and most players",
                VideoCodec::Av1 => "the smallest files, for newer players",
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
        let short = video.width.min(video.height);
        let shape = video.shape();
        let mut sizes = chips();
        for (side, label) in [(480, "480p"), (720, "720p"), (1080, "1080p"), (2160, "2160p")] {
            let size = shape.unwrap_or(VideoShape::Wide).size(side);
            let apply = Box::new(move |config: &mut Config| (config.video.width, config.video.height) = size);
            sizes = sizes.child(choice(label, shape.is_some() && short == side, None, true, cx, apply));
        }
        let mut shapes = chips();
        for kind in VideoShape::ALL {
            let hint = match kind {
                VideoShape::Classic => "as old screens were",
                VideoShape::Wide => "as most screens are",
                VideoShape::Tall => "upright, for phones",
            };
            let apply = Box::new(move |config: &mut Config| (config.video.width, config.video.height) = kind.size(short));
            shapes = shapes.child(choice(kind.label(), shape == Some(kind), Some(hint), true, cx, apply));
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
                VideoQuality::Custom if video.codec == VideoCodec::Prores => "prores has no rates to set",
                VideoQuality::Custom => "a bit rate or a rate factor of your own",
            };
            let can = quality != VideoQuality::Custom || video.codec != VideoCodec::Prores;
            let apply = Box::new(move |config: &mut Config| config.video.quality = quality);
            qualities = qualities.child(choice(quality.label(), video.quality() == quality, Some(hint), can, cx, apply));
        }
        let mut options = Vec::new();
        #[cfg(not(target_family = "wasm"))]
        options.extend(self.ffmpeg_lines(t, cx));
        #[cfg(not(target_family = "wasm"))]
        options.push(("format", formats));
        options.push(("codec", codecs));
        #[cfg(not(target_family = "wasm"))]
        {
            let (chip, software) = self.encoders_there();
            let hardware = chip && (video.hardware || software.is_none());
            let mut encoders = chips();
            for (label, active, can, hint) in [
                ("hardware", hardware, chip, "on the graphics chip: quick, and easy on the processor"),
                ("software", !hardware && software.is_some(), software.is_some(), "on the processor: smaller files for the same look, and presets to choose from"),
            ] {
                let hint = match can {
                    true => hint,
                    false if label == "hardware" => "nothing in this computer encodes this codec",
                    false => "this ffmpeg has no encoder of its own for it",
                };
                let apply = Box::new(move |config: &mut Config| config.video.hardware = label == "hardware");
                encoders = encoders.child(choice(label, active, Some(hint), can, cx, apply));
            }
            options.push(("encoder", encoders));
            if !hardware && software == Some(true) {
                let mut presets = chips();
                for preset in VideoPreset::ALL {
                    let hint = "how long the encoder takes over it: slower ones make smaller files, or better ones at the same rate";
                    let apply = Box::new(move |config: &mut Config| config.video.preset = preset);
                    presets = presets.child(choice(preset.label(), video.preset == preset, Some(hint), true, cx, apply));
                }
                options.push(("preset", presets));
            }
        }
        options.extend([("size", sizes), ("aspect", shapes), ("frames", rates), ("quality", qualities)]);
        if video.quality() == VideoQuality::Custom {
            let browser = cfg!(target_family = "wasm");
            let mut kinds = chips();
            for rate in VideoRate::ALL {
                let hint = match rate {
                    VideoRate::Vbr => "a bit rate on the whole, more where there is more to show",
                    _ if browser => "browsers' encoders are not told this",
                    VideoRate::Cbr => "the same bit rate throughout, as for streaming",
                    VideoRate::Crf => "the same quality throughout, at whatever bit rate that takes",
                };
                let active = if browser { rate == VideoRate::Vbr } else { video.rate == rate };
                let apply = Box::new(move |config: &mut Config| config.video.rate = rate);
                kinds = kinds.child(choice(rate.label(), active, Some(hint), !browser || active, cx, apply));
            }
            options.push(("rate", kinds));
            options.push(("", self.render_video_rate(t, cx)));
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
        } else if self.finding_encoders() {
            "looking for encoders...".into()
        } else if VideoCodec::offered().any(|codec| self.can_encode_video(codec)) {
            format!("{} cannot be encoded here", video.codec.label())
        } else {
            "nothing to encode with".into()
        };
        let mut lines: Vec<Div> = self
            .video_options(t, cx)
            .into_iter()
            .map(|(label, choices)| self.panel_line(label, t).child(choices))
            .collect();
        lines.push(self.panel_buttons(summary, ready, mod_key!("-shift-e"), Self::begin_video, t, cx));
        Some(self.options_panel("export video", lines, t, cx))
    }

    /// Notes that a video export has begun, unless one is under way.
    fn video_began(&mut self, cx: &mut Context<Self>) -> Option<Arc<Progress>> {
        if self.video_export.is_some() {
            return None;
        }
        let progress = Arc::new(Progress::default());
        self.video_export = Some(progress.clone());
        self.wake_until = self.wake_until.max(Instant::now() + Duration::from_secs(3600 * 4));
        cx.notify();
        Some(progress)
    }

    /// Says how a video export went: `result` is what to add of it.
    fn video_ended(&mut self, name: &str, result: Result<String, String>, cx: &mut Context<Self>) {
        self.video_export = None;
        self.rest_unless_exporting();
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
        let Some(progress) = self.video_began(cx) else { return };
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
            let Ok(Some(progress)) = this.update(cx, |this, cx| this.video_began(cx)) else { return };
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
