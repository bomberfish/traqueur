//! Exporting audio (see `crate::export`): the panel where the format and
//! the channels are chosen, and the export under way.

use gpui::MouseButton;

use super::*;
use crate::config::{Config, ExportConfig, ExportFormat};
use crate::export::{Choice, Progress};
use crate::ui::tip::tip;

/// What of a song to export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum What {
    #[default]
    Audio,
    Samples,
    Midi,
}

/// The export panel, while it is open.
#[derive(Default)]
pub(crate) struct ExportPanel {
    what: What,
    /// The song (its generation) this was chosen for.
    song: u64,
    choice: Choice,
}

pub(super) fn chips() -> Div {
    div().flex().flex_wrap().flex_1().gap(px(2.))
}

/// What the export would be called, from the song's file name.
pub(super) fn stem_of(track: &TrackInfo) -> String {
    let stem = track::stem(&track.path);
    if stem.is_empty() { "export".into() } else { stem }
}

fn samples_to(count: usize, name: &str) -> String {
    format!("{count} {} to {name}", if count == 1 { "sample" } else { "samples" })
}

impl Traqueur {
    pub(super) fn on_export_audio(&mut self, _: &ExportAudio, _: &mut Window, cx: &mut Context<Self>) {
        self.export_audio(cx);
    }

    /// Opens the export panel, or with that open goes ahead. While an export
    /// runs, this stops it instead.
    pub(crate) fn export_audio(&mut self, cx: &mut Context<Self>) {
        if let Some((_, progress)) = &self.exporting {
            progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        } else if self.export_panel.is_some() {
            self.export_chosen(cx);
        } else if self.track.is_some() {
            self.export_panel = Some(ExportPanel::default());
            self.video_panel = false;
            self.show_settings = false;
            self.show_help = false;
        }
        cx.notify();
    }

    /// The channels chosen for the current song: all it plays on, until
    /// others are.
    fn export_choice(&self) -> Choice {
        let Some(track) = &self.track else { return Choice::default() };
        match &self.export_panel {
            Some(panel) if panel.song == track.generation => panel.choice.clone(),
            Some(panel) => Choice { split: panel.choice.split, ..Choice::whole(&track.used) },
            None => Choice::whole(&track.used),
        }
    }

    fn choose_export(&mut self, change: impl FnOnce(&mut Choice), cx: &mut Context<Self>) {
        let Some(song) = self.track.as_ref().map(|track| track.generation) else { return };
        let mut choice = self.export_choice();
        change(&mut choice);
        if let Some(panel) = &mut self.export_panel {
            (panel.song, panel.choice) = (song, choice);
        }
        cx.notify();
    }

    /// Goes ahead with what the panel has chosen.
    fn export_chosen(&mut self, cx: &mut Context<Self>) {
        match self.export_panel.as_ref().map(|panel| panel.what) {
            Some(What::Audio) => self.start_export(cx),
            Some(What::Samples) => {
                self.close_export_panels(cx);
                self.export_samples(cx);
            }
            Some(What::Midi) => {
                self.close_export_panels(cx);
                self.export_midi(cx);
            }
            None => {}
        }
    }

    /// Whether there is an encoder for this format: all are built in, save
    /// in a browser.
    pub(super) fn can_export(&self, format: ExportFormat) -> bool {
        #[cfg(target_family = "wasm")]
        return self.encoders.0.contains(&ExportConfig::kind(format));
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = format;
            true
        }
    }

    /// The formats to choose from.
    pub(super) fn export_formats(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let config = &self.cfg.config;
        let mut formats = chips();
        for format in ExportFormat::ALL {
            let can = self.can_export(format);
            formats = formats.child(
                self.chip(format.label(), config.export.format == format, t)
                    .id(format.label())
                    .when(!can, |chip| chip.opacity(0.4))
                    .tooltip(tip(
                        format.label(),
                        None,
                        Some(match format {
                            _ if !can => "browsers have no encoder for it, or this one has not",
                            ExportFormat::Wav => "uncompressed, as every program reads it",
                            ExportFormat::Flac => "compressed without loss",
                            ExportFormat::Mp3 => "smaller, and plays everywhere",
                            ExportFormat::Aac => "aac in an .m4a file: better than mp3 at the same size",
                            ExportFormat::Vorbis => "ogg vorbis, in an .ogg file",
                            ExportFormat::Opus => "opus: the best of the small ones, for newer players",
                        }),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.cfg.config.export.format = format;
                            this.config_changed(cx);
                        }),
                    ),
            );
        }
        formats
    }

    /// The quality choices for the format chosen: a few chips, each setting
    /// the config to one value.
    pub(super) fn export_quality(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let export = &self.cfg.config.export;
        let choice = |label: &'static str, active: bool, t: &Theme, cx: &mut Context<Self>, apply: fn(&mut Config)| {
            self.chip(label, active, t).id(label).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    apply(&mut this.cfg.config);
                    this.config_changed(cx);
                }),
            )
        };
        let mut quality = chips();
        match export.format {
            ExportFormat::Wav | ExportFormat::Flac => {
                quality = quality
                    .child(choice("16-bit", export.bits < 24, t, cx, |config| config.export.bits = 16))
                    .child(choice("24-bit", export.bits >= 24, t, cx, |config| config.export.bits = 24));
                if export.format == ExportFormat::Flac {
                    let level = export.flac_level.min(8).to_string();
                    let step = |sign: &'static str, delta: i32, cx: &mut Context<Self>| {
                        self.step_chip(sign, t).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                let level = &mut this.cfg.config.export.flac_level;
                                *level = (*level as i32 + delta).clamp(0, 8) as u8;
                                this.config_changed(cx);
                            }),
                        )
                    };
                    quality = quality.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .child(step("-", -1, cx))
                            .child(div().w(t.ch * 6.).flex().justify_center().text_color(t.fg).child(level))
                            .child(step("+", 1, cx))
                            .child(div().pl(t.ch).text_color(t.fg_faint).child("level")),
                    );
                }
            }
            ExportFormat::Mp3 => {
                let mp3 = export.mp3.trim().to_ascii_lowercase();
                quality = quality
                    .child(choice("v0", mp3 == "v0", t, cx, |config| config.export.mp3 = "v0".into()))
                    .child(choice("v2", mp3 == "v2", t, cx, |config| config.export.mp3 = "v2".into()))
                    .child(choice("v4", mp3 == "v4", t, cx, |config| config.export.mp3 = "v4".into()))
                    .child(choice("192k", mp3 == "192", t, cx, |config| config.export.mp3 = "192".into()))
                    .child(choice("256k", mp3 == "256", t, cx, |config| config.export.mp3 = "256".into()))
                    .child(choice("320k", mp3 == "320", t, cx, |config| config.export.mp3 = "320".into()));
            }
            ExportFormat::Aac => {
                let kbps = export.aac_kbps;
                quality = quality
                    .child(choice("128k", kbps == 128, t, cx, |config| config.export.aac_kbps = 128))
                    .child(choice("192k", kbps == 192, t, cx, |config| config.export.aac_kbps = 192))
                    .child(choice("256k", kbps == 256, t, cx, |config| config.export.aac_kbps = 256))
                    .child(choice("320k", kbps == 320, t, cx, |config| config.export.aac_kbps = 320));
            }
            ExportFormat::Vorbis => {
                let q = export.vorbis_quality;
                quality = quality
                    .child(choice("q4", q == 4.0, t, cx, |config| config.export.vorbis_quality = 4.0))
                    .child(choice("q6", q == 6.0, t, cx, |config| config.export.vorbis_quality = 6.0))
                    .child(choice("q8", q == 8.0, t, cx, |config| config.export.vorbis_quality = 8.0))
                    .child(choice("q10", q == 10.0, t, cx, |config| config.export.vorbis_quality = 10.0));
            }
            ExportFormat::Opus => {
                let kbps = export.opus_kbps;
                quality = quality
                    .child(choice("96k", kbps == 96, t, cx, |config| config.export.opus_kbps = 96))
                    .child(choice("128k", kbps == 128, t, cx, |config| config.export.opus_kbps = 128))
                    .child(choice("160k", kbps == 160, t, cx, |config| config.export.opus_kbps = 160))
                    .child(choice("256k", kbps == 256, t, cx, |config| config.export.opus_kbps = 256));
            }
        }
        quality
    }

    pub(super) fn render_export_panel(&self, t: &Theme, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let what = self.export_panel.as_ref()?.what;
        let track = self.track.as_ref()?;
        let kind = |label: &'static str, hint: &'static str, kind: What, cx: &mut Context<Self>| {
            self.chip(label, what == kind, t).id(label).tooltip(tip(label, None, Some(hint))).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if let Some(panel) = &mut this.export_panel {
                        panel.what = kind;
                    }
                    cx.notify();
                }),
            )
        };
        let kinds = self.panel_line("what", t).child(
            chips()
                .child(kind("audio", "the song as it sounds, whole or some of its channels", What::Audio, cx))
                .child(kind("samples", "every sample the module has, each as a .wav file", What::Samples, cx))
                .child(kind("midi", "the notes, for a sequencer", What::Midi, cx)),
        );
        if what != What::Audio {
            let (about, summary) = if what == What::Samples {
                let place = if cfg!(target_family = "wasm") { "in a .zip archive" } else { "in a new folder" };
                (format!("every sample as a .wav file with its loop and tuning, {place}"), "all samples")
            } else {
                let about = "a .mid file as the song plays: a track for each channel, slides as pitch bends, and a program change for each instrument's number";
                (about.to_string(), "the whole song")
            };
            let about = self.panel_line("", t).child(div().flex_1().min_w_0().text_color(t.fg_faint).child(about));
            let buttons = self.panel_buttons(summary.into(), true, mod_key!("-e"), Self::export_chosen, t, cx);
            return Some(self.options_panel("export", vec![kinds, about, buttons], t, cx));
        }
        let choice = self.export_choice();
        let count = choice.count();
        let silent = !track.used.contains(&true);
        let line = |label: &'static str| self.panel_line(label, t);

        let mut channels = chips();
        for (channel, chosen) in choice.channels.iter().copied().enumerate() {
            let used = track.used.get(channel) == Some(&true);
            channels = channels.child(
                self.chip(format!("{:02}", channel + 1), chosen, t)
                    .id(("export channel", channel))
                    .when(!used, |chip| chip.opacity(0.4).tooltip(tip("no notes on this channel", None, None)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.choose_export(|choice| choice.channels[channel] = !choice.channels[channel], cx)
                        }),
                    ),
            );
        }
        let preset = |label: &'static str, hint: &'static str, wanted: Vec<bool>, cx: &mut Context<Self>| {
            self.chip(label, false, t).id(label).tooltip(tip(label, None, Some(hint))).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    let wanted = wanted.clone();
                    this.choose_export(|choice| choice.channels = wanted, cx)
                }),
            )
        };
        let heard = track.used.iter().zip(&self.mutes).map(|(used, muted)| *used && !muted).collect();
        let presets = chips()
            .child(preset("all", "every channel with notes on it", track.used.clone(), cx))
            .child(preset("none", "start from nothing", vec![false; track.used.len()], cx))
            .child(preset("unmuted", "the channels not muted in the player right now", heard, cx));

        let files = |label: &'static str, hint: &'static str, split: bool, cx: &mut Context<Self>| {
            self.chip(label, choice.split == split, t).id(label).tooltip(tip(label, None, Some(hint))).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.choose_export(|choice| choice.split = split, cx)),
            )
        };
        let apart = if cfg!(target_family = "wasm") {
            "each channel by itself, all of one length and at the level it has in the song, in a .zip archive"
        } else {
            "each channel by itself, all of one length and at the level it has in the song, in a new folder"
        };
        let files = chips()
            .child(files("one file", "the chosen channels mixed together", false, cx))
            .child(files("one per channel", apart, true, cx));

        let ready = count > 0 || (silent && !choice.split);
        let summary = match (ready, choice.split) {
            (false, _) => "no channels chosen".to_string(),
            (_, true) => format!("{count} {}", if count == 1 { "file" } else { "files" }),
            (_, false) if choice.parts(&track.used).iter().all(|part| part.label.is_empty()) => "the whole song".into(),
            _ => format!("{count} of {} channels", track.used.iter().filter(|used| **used).count().max(count)),
        };
        let buttons = self.panel_buttons(summary, ready, mod_key!("-e"), Self::export_chosen, t, cx);
        let lines = vec![
            kinds,
            line("format").child(self.export_formats(t, cx)),
            line("quality").child(self.export_quality(t, cx)),
            line("files").child(files),
            line("channels").child(presets),
            line("").child(channels),
            buttons,
        ];
        Some(self.options_panel("export", lines, t, cx))
    }

    /// Closes the panels where an export's options are chosen.
    pub(super) fn close_export_panels(&mut self, cx: &mut Context<Self>) {
        self.export_panel = None;
        self.video_panel = false;
        cx.notify();
    }

    /// A panel of an export's options over the window, which a click beside
    /// it closes.
    pub(super) fn options_panel(
        &self,
        title: &'static str,
        lines: Vec<Div>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut scrim = t.bg;
        scrim.a = 0.7;
        div()
            .id("export-scrim")
            .absolute()
            .top(super::chrome::bar_height(t))
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .p(t.pad)
            .bg(scrim)
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_export_panels(cx)))
            .child(
                div()
                    .id("export-panel")
                    .w(t.ch * 64.)
                    .max_w_full()
                    .max_h_full()
                    .overflow_y_scroll()
                    .bg(t.bg_alt)
                    .border_1()
                    .border_color(t.border)
                    .rounded(t.radius)
                    .occlude()
                    // A click in the panel is not one beside it.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.pad)
                            .p(t.pad * 2.)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(t.ch)
                                    .text_color(t.fg_faint)
                                    .child(title)
                                    .child(div().flex_1().h(px(1.)).bg(t.border)),
                            )
                            .children(lines),
                    ),
            )
    }

    /// The end of such a panel: what will be made, and the buttons.
    pub(super) fn panel_buttons(
        &self,
        summary: String,
        ready: bool,
        keys: &'static str,
        start: fn(&mut Self, &mut Context<Self>),
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .gap(t.ch)
            .pt(t.pad)
            .child(div().flex_1().min_w_0().truncate().text_color(t.fg_faint).child(summary))
            .child(
                self.chip("cancel", false, t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_export_panels(cx))),
            )
            .child(
                self.chip("export", ready, t)
                    .id("export now")
                    .when(!ready, |chip| chip.opacity(0.4))
                    .tooltip(tip("export", Some(keys), None))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| start(this, cx))),
            )
    }

    /// A line of such a panel, to put its choices in.
    pub(super) fn panel_line(&self, label: &'static str, t: &Theme) -> Div {
        div()
            .flex()
            .items_start()
            .min_h(t.row)
            .gap(t.ch)
            .child(div().w(t.ch * 10.).flex_none().whitespace_nowrap().text_color(t.fg_dim).child(label))
    }

    /// Notes that an export of `what` has begun, unless one is under way.
    fn export_began(&mut self, what: &'static str, cx: &mut Context<Self>) -> Option<Arc<Progress>> {
        if self.exporting.is_some() {
            return None;
        }
        let progress = Arc::new(Progress::default());
        self.exporting = Some((what, progress.clone()));
        self.wake_until = self.wake_until.max(Instant::now() + Duration::from_secs(3600));
        cx.notify();
        Some(progress)
    }

    /// The window need not keep drawing an export's progress any longer,
    /// unless another is under way.
    pub(super) fn rest_unless_exporting(&mut self) {
        if self.exporting.is_none() && self.video_export.is_none() {
            self.wake_until = Instant::now();
        }
    }

    /// Says how an export went.
    fn export_ended(&mut self, result: Result<(String, f64), String>, cx: &mut Context<Self>) {
        let stopped = self.exporting.take().is_some_and(|(_, progress)| progress.cancelled());
        self.rest_unless_exporting();
        match result {
            Ok((name, seconds)) => self.info(format!("exported {name} ({})", format_time(seconds))),
            Err(error) if stopped && error == "cancelled" => self.info("export cancelled"),
            Err(error) => self.error(format!("export failed: {error}")),
        }
        self.wake(cx);
    }

    /// Exports as chosen in the panel: asks where to, then renders there in
    /// the background. The extension of a single file's name picks the
    /// format.
    #[cfg(not(target_family = "wasm"))]
    fn start_export(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        let choice = self.export_choice();
        let parts = choice.parts(&track.used);
        if parts.is_empty() || (choice.count() == 0 && track.used.contains(&true)) {
            return;
        }
        self.export_panel = None;
        cx.notify();
        let stem = stem_of(&track);
        let directory = track.path.parent().map(PathBuf::from).unwrap_or_default();
        let export = self.cfg.config.export.clone();
        let settings = self.cfg.config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let song = track.song.clone();

        if choice.split {
            let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some("Export Here".into()),
            });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = receiver.await else { return };
                let Some(parent) = paths.into_iter().next() else { return };
                let encoding = export.encoding(ExportConfig::kind(export.format));
                let label = encoding.kind().label();
                let Ok(Some(progress)) = this.update(cx, |this, cx| this.export_began(label, cx)) else { return };
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let folder = crate::export::new_folder(&parent, &format!("{stem} channels"))
                            .map_err(|error| error.to_string())?;
                        let name = folder.file_name().map(|name| name.to_string_lossy().into_owned());
                        crate::export::render_all(&song, &parts, &folder, &stem, settings, encoding, &progress)
                            .map(|seconds| (format!("{} files to {}", parts.len(), name.unwrap_or_default()), seconds))
                    })
                    .await;
                this.update(cx, |this, cx| this.export_ended(result, cx)).ok();
            })
            .detach();
            return;
        }

        let part = parts[0].clone();
        let suggested = format!("{}.{}", part.name(&stem), export.format.extension());
        let receiver = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else { return };
            let (path, encoding) = export.encoding_for(&path);
            let label = encoding.kind().label();
            // Another export may have begun while the dialog was open.
            let Ok(Some(progress)) = this.update(cx, |this, cx| this.export_began(label, cx)) else { return };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    crate::export::render(&song, &part, &path, settings, encoding, &progress)
                        .map(|seconds| (name, seconds))
                })
                .await;
            this.update(cx, |this, cx| this.export_ended(result, cx)).ok();
        })
        .detach();
    }

    /// Exports as chosen in the panel, to a download.
    #[cfg(target_family = "wasm")]
    fn start_export(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        let choice = self.export_choice();
        let parts = choice.parts(&track.used);
        if parts.is_empty() || (choice.count() == 0 && track.used.contains(&true)) {
            return;
        }
        let export = &self.cfg.config.export;
        let encoding = export.encoding(ExportConfig::kind(export.format));
        let settings = self.cfg.config.render_settings(self.tempo, 2f64.powf(self.pitch_semitones as f64 / 12.0));
        let Some(progress) = self.export_began(encoding.kind().label(), cx) else { return };
        self.export_panel = None;
        cx.spawn(async move |this, cx| {
            let stem = stem_of(&track);
            let result =
                crate::export::web::render(track.song.clone(), parts, stem, settings, encoding, progress).await;
            this.update(cx, |this, cx| this.export_ended(result, cx)).ok();
        })
        .detach();
    }

    /// Says what became of an export that takes no time to speak of.
    fn saved(&mut self, result: Result<String, String>, cx: &mut Context<Self>) {
        match result {
            Ok(what) => self.info(format!("exported {what}")),
            Err(error) => self.error(format!("export failed: {error}")),
        }
        self.wake(cx);
    }

    /// Asks where to, then writes every sample to a new folder there.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn export_samples(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Export Here".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else { return };
            let Some(parent) = paths.into_iter().next() else { return };
            let result = cx
                .background_executor()
                .spawn(async move {
                    let samples = crate::track::samples(&track.path)?;
                    let folder = crate::export::save_all(&parent, &format!("{} samples", stem_of(&track)), &samples)
                        .map_err(|error| error.to_string())?;
                    let name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                    Ok(samples_to(samples.len(), &name))
                })
                .await;
            this.update(cx, |this, cx| this.saved(result, cx)).ok();
        })
        .detach();
    }

    /// Asks where to, then writes the song there as a MIDI file.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn export_midi(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        let directory = track.path.parent().map(PathBuf::from).unwrap_or_default();
        let receiver = cx.prompt_for_new_path(&directory, Some(&format!("{}.mid", stem_of(&track))));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(mut path))) = receiver.await else { return };
            if path.extension().is_none() {
                path.set_extension("mid");
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    std::fs::write(&path, piste::midi::export(&track.song)).map_err(|error| error.to_string())?;
                    Ok(path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default())
                })
                .await;
            this.update(cx, |this, cx| this.saved(result, cx)).ok();
        })
        .detach();
    }

    /// Downloads every sample, in an archive.
    #[cfg(target_family = "wasm")]
    pub(super) fn export_samples(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.track.clone() else { return };
        cx.spawn(async move |this, cx| {
            let _bytes = crate::web::fetch(&track.path).await;
            let name = format!("{} samples.zip", stem_of(&track));
            let result = crate::track::samples(&track.path).and_then(|samples| {
                crate::export::web::save_all(&name, &samples).map(|()| samples_to(samples.len(), &name))
            });
            this.update(cx, |this, cx| this.saved(result, cx)).ok();
        })
        .detach();
    }

    /// Downloads the song as a MIDI file.
    #[cfg(target_family = "wasm")]
    pub(super) fn export_midi(&mut self, cx: &mut Context<Self>) {
        use crate::export::web::{blob, download};
        let Some(track) = self.track.clone() else { return };
        let name = format!("{}.mid", stem_of(&track));
        let made = blob(&piste::midi::export(&track.song)).and_then(|file| download(&name, &[file]));
        self.saved(made.map(|()| name), cx);
    }

    /// Finds out what the browser can encode.
    #[cfg(target_family = "wasm")]
    pub(super) fn find_encoders(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let encoders = (crate::export::web::kinds().await, crate::video::web::codecs().await);
            this.update(cx, |this, cx| {
                this.encoders = encoders;
                this.look += 1;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
