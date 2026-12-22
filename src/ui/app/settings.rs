//! The settings popover under the gear.

use gpui::MouseButton;

use super::*;
use crate::config::{AUTOMIX_BARS, Config, ContextMenus, ExportFormat};
use crate::audio::{Amiga, Interpolation};
use crate::ui::tip::tip;

impl Traqueur {
    pub(super) fn render_settings(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let config = &self.cfg.config;

        // A chip that flips one boolean in the config.
        let toggle = |label: &'static str,
                      active: bool,
                      hint: Option<&'static str>,
                      t: &Theme,
                      cx: &mut Context<Self>,
                      apply: fn(&mut Config)| {
            let chip = self.chip(label, active, t).id(label).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    apply(&mut this.cfg.config);
                    this.config_changed(cx);
                }),
            );
            match hint {
                Some(hint) => chip.tooltip(tip(label, None, Some(hint))),
                None => chip,
            }
        };

        let stepper = |label: &'static str,
                       value: String,
                       t: &Theme,
                       cx: &mut Context<Self>,
                       apply: fn(&mut Config, f32)| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .child(self.step_chip("-", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        apply(&mut this.cfg.config, -1.0);
                        this.config_changed(cx);
                    }),
                ))
                .child(div().w(t.ch * 6.).flex().justify_center().text_color(t.fg).child(value))
                .child(self.step_chip("+", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        apply(&mut this.cfg.config, 1.0);
                        this.config_changed(cx);
                    }),
                ))
                .child(div().pl(t.ch).text_color(t.fg_faint).child(label))
        };

        let line = |label: &'static str, t: &Theme| {
            // The label stays beside the first row of chips that wrap.
            div()
                .flex()
                .items_start()
                .min_h(t.row)
                .gap(t.ch)
                .child(div().w(t.ch * 14.).flex_none().whitespace_nowrap().text_color(t.fg_dim).child(label))
        };
        let chips = || div().flex().flex_wrap().flex_1().gap(px(2.));
        let section = |title: &'static str, t: &Theme| {
            div()
                .flex()
                .items_center()
                .gap(t.ch)
                .pt(t.pad)
                .text_color(t.fg_faint)
                .child(title)
                .child(div().flex_1().h(px(1.)).bg(t.border))
        };

        let mut themes = chips();
        for name in theme_names(config) {
            let active = name == config.ui.theme;
            let chosen = name.clone();
            themes = themes.child(self.chip(name, active, t).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.cfg.config.ui.theme = chosen.clone();
                    this.config_changed(cx);
                }),
            ));
        }

        let mut columns = chips();
        for name in ["auto", "full", "medium", "compact", "note"] {
            columns = columns.child(self.chip(name, config.ui.columns == name, t).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.cfg.config.ui.columns = name.to_string();
                    this.config_changed(cx);
                }),
            ));
        }

        // Where there are menus of the system's own to choose.
        let menus = crate::ui::native_menu::AVAILABLE.then(|| {
            let mut menus = chips();
            for (label, which) in [("platform", ContextMenus::Platform), ("gpui", ContextMenus::Gpui)] {
                menus = menus.child(self.chip(label, config.ui.context_menus == which, t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.cfg.config.ui.context_menus = which;
                        this.config_changed(cx);
                    }),
                ));
            }
            line("menus", t).child(menus)
        });

        let mut interpolation = chips();
        for mode in Interpolation::ALL {
            interpolation = interpolation.child(
                self.chip(mode.label(), config.audio.interpolation == mode, t)
                    .id(mode.label())
                    .tooltip(tip(
                        "interpolation",
                        None,
                        Some(match mode {
                            Interpolation::Authentic => "authentic: as each song's own tracker played it on its own hardware: none for ProTracker (through the Amiga emulation) and Scream Tracker on a SoundBlaster, straight lines for Scream Tracker on a Gravis Ultrasound, FastTracker 2 and Impulse Tracker, and mixed at the rate the tracker or its card did where that is known (the default)",
                            Interpolation::Nearest => "none: each sample value held until the next, as old trackers on the PC did; crunchy, with aliasing",
                            Interpolation::Linear => "linear: a straight line between sample values; smoother, a little dull at the top",
                            Interpolation::Cubic => "cubic: a curve through four sample values; smooth and cheap",
                            Interpolation::Sinc => "sinc: an 8-tap windowed sinc filter; the cleanest, with the least aliasing",
                        }),
                    ))
                    .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.cfg.config.audio.interpolation = mode;
                        this.config_changed(cx);
                    }),
                ),
            );
        }

        let mut amiga = chips();
        for model in Amiga::ALL {
            amiga = amiga.child(
                self.chip(model.label(), config.audio.amiga == model, t)
                    .id(model.label())
                    .tooltip(tip(
                        "amiga",
                        None,
                        Some("play MOD files through the Amiga's sound chip, which held each sample instead of smoothing between them: a500 adds that machine's fixed low-pass, a1200 is brighter, off uses the interpolation above"),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.cfg.config.audio.amiga = model;
                            this.config_changed(cx);
                        }),
                    ),
            );
        }

        // Video export, where there can be an ffmpeg to do it.
        #[cfg(not(target_family = "wasm"))]
        let video = {
            use super::video::Ffmpeg;
            use crate::config::{VideoCodec, VideoQuality};
            let video = &config.video;

            let automatic = video.ffmpeg.is_empty();
            let (found, found_color): (String, _) = match &self.ffmpeg {
                Ffmpeg::Looking => ("looking...".into(), t.fg_faint),
                Ffmpeg::Found(path, version) => (
                    format!("{} at {}", version.as_deref().unwrap_or("ffmpeg"), path.display()),
                    t.fg_dim,
                ),
                Ffmpeg::Missing if automatic => ("not found: install FFmpeg, or choose its executable".into(), t.red),
                Ffmpeg::Missing => (format!("not usable: {}", video.ffmpeg), t.red),
            };
            let ffmpeg = chips()
                .child(
                    self.chip("automatic", automatic, t)
                        .id("ffmpeg automatic")
                        .tooltip(tip("ffmpeg", None, Some("use the ffmpeg next to traqueur, else the first on the PATH")))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| this.set_ffmpeg(String::new(), cx)),
                        ),
                )
                .child(
                    self.chip("choose...", !automatic, t)
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.choose_ffmpeg(cx))),
                );

            let mut sizes = chips();
            for (width, height, label) in [(1280, 720, "720p"), (1920, 1080, "1080p"), (3840, 2160, "2160p")] {
                let active = video.width == width && video.height == height;
                sizes = sizes.child(self.chip(label, active, t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        (this.cfg.config.video.width, this.cfg.config.video.height) = (width, height);
                        this.config_changed(cx);
                    }),
                ));
            }
            for fps in [30, 60] {
                sizes = sizes.child(self.chip(format!("{fps} fps"), video.fps == fps, t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.cfg.config.video.fps = fps;
                        this.config_changed(cx);
                    }),
                ));
            }

            let mut codecs = chips();
            for codec in VideoCodec::ALL {
                codecs = codecs.child(
                    self.chip(codec.label(), video.codec == codec, t)
                        .id(codec.label())
                        .tooltip(tip(
                            "codec",
                            None,
                            Some(match codec {
                                VideoCodec::H264 => "h.264 in mp4: plays everywhere",
                                VideoCodec::Hevc => "hevc (h.265) in mp4: smaller files, for newer players",
                                VideoCodec::Prores => "prores 422 in mov: large files, for editing",
                            }),
                        ))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.cfg.config.video.codec = codec;
                                this.config_changed(cx);
                            }),
                        ),
                );
            }
            for quality in VideoQuality::ALL {
                codecs = codecs.child(self.chip(quality.label(), video.quality == quality, t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.cfg.config.video.quality = quality;
                        this.config_changed(cx);
                    }),
                ));
            }

            vec![
                section("video", t),
                line("ffmpeg", t).child(ffmpeg),
                line("", t).child(
                    div().flex_1().min_w_0().truncate().whitespace_nowrap().text_color(found_color).child(found),
                ),
                line("size", t).child(sizes),
                line("codec", t).child(codecs),
            ]
        };
        #[cfg(target_family = "wasm")]
        let video: Vec<Div> = Vec::new();
        let mut formats = chips();
        for format in ExportFormat::ALL {
            formats = formats.child(
                self.chip(format.label(), config.export.format == format, t)
                    .id(format.label())
                    .tooltip(tip(
                        "export format",
                        None,
                        Some("the format the export dialog suggests; a name ending .wav .flac .mp3 .m4a .ogg or .opus picks that format instead"),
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

        // The quality choices for the format chosen above: a few chips,
        // each setting the config to one value.
        let export = &config.export;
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
                    quality = quality.child(stepper("level", level, t, cx, |config, delta| {
                        config.export.flac_level = (config.export.flac_level as i32 + delta as i32).clamp(0, 8) as u8;
                    }));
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

        let panel = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(t.pad * 2.)
            .child(section("look", t))
            .child(line("theme", t).child(themes))
            .child(
                line("text", t)
                    .child(stepper("size", format!("{:.0}", config.ui.font_size), t, cx, |config, delta| {
                        config.ui.font_size = (config.ui.font_size + delta).clamp(8.0, 24.0);
                    }))
                    .child(stepper(
                        "rows",
                        format!("{:.2}", config.ui.line_height),
                        t,
                        cx,
                        |config, delta| {
                            config.ui.line_height = (config.ui.line_height + delta * 0.05).clamp(1.0, 2.5);
                        },
                    )),
            )
            .child(
                line("window", t).child(
                    chips()
                        .child(toggle(
                            "square corners",
                            config.ui.square_corners,
                            Some("square off the window's corners (macOS)"),
                            t,
                            cx,
                            |config| config.ui.square_corners = !config.ui.square_corners,
                        ))
                        .child(toggle(
                            "fps meter",
                            config.ui.fps_meter,
                            Some("show the frames drawn each second in the status bar"),
                            t,
                            cx,
                            |config| config.ui.fps_meter = !config.ui.fps_meter,
                        )),
                ),
            )
            .child(
                line("panes", t).child(
                    chips()
                        .child(toggle("playlist", config.ui.sidebar, None, t, cx, |config| {
                            config.ui.sidebar = !config.ui.sidebar
                        }))
                        .child(toggle("scopes", config.ui.scopes, None, t, cx, |config| {
                            config.ui.scopes = !config.ui.scopes
                        }))
                        .child(toggle("details", config.ui.detail, None, t, cx, |config| {
                            config.ui.detail = !config.ui.detail
                        }))
                        .child(toggle(
                            "master",
                            config.ui.master,
                            Some("spectrum, level meters, stereo scope and vectorscope in the details pane"),
                            t,
                            cx,
                            |config| config.ui.master = !config.ui.master,
                        )),
                ),
            )
            .child(
                line("colours", t).child(
                    chips()
                        .child(toggle(
                            "channel colours",
                            config.ui.channel_colours,
                            Some("give each channel its own colour in the scopes and headers"),
                            t,
                            cx,
                            |config| config.ui.channel_colours = !config.ui.channel_colours,
                        ))
                        .child(toggle(
                            "meter colours",
                            config.ui.meter_colours,
                            Some("colour the spectrum and level meters by loudness: green, then yellow, then red"),
                            t,
                            cx,
                            |config| config.ui.meter_colours = !config.ui.meter_colours,
                        )),
                ),
            )
            .children(menus)
            .child(section("pattern", t))
            .child(line("columns", t).child(columns))
            .child(
                line("rows", t).child(
                    chips()
                        .child(toggle(
                            "glide",
                            config.ui.smooth_scroll,
                            Some("scroll smoothly between rows instead of stepping"),
                            t,
                            cx,
                            |config| config.ui.smooth_scroll = !config.ui.smooth_scroll,
                        ))
                        .child(toggle(
                            "hex numbers",
                            config.ui.hex_rows,
                            Some("number rows and patterns in hexadecimal, as some trackers do"),
                            t,
                            cx,
                            |config| config.ui.hex_rows = !config.ui.hex_rows,
                        )),
                ),
            )
            .child(section("sound", t))
            .child(line("interpolation", t).child(interpolation))
            .child(line("amiga", t).child(amiga))
            .child(line("stereo", t).child(stepper(
                "separation",
                format!("{}%", config.audio.separation),
                t,
                cx,
                |config, delta| {
                    config.audio.separation = (config.audio.separation as i32 + delta as i32 * 10).clamp(0, 200) as u32;
                },
            )))
            .child(
                line("playback", t).child(
                    chips()
                        .child(toggle(
                            "ramping",
                            config.audio.ramping,
                            Some("smooth volume changes over a millisecond or so, which removes clicks"),
                            t,
                            cx,
                            |config| config.audio.ramping = !config.audio.ramping,
                        ))
                        .child(toggle(
                            "tracker quirks",
                            config.audio.quirks,
                            Some("imitate the oddities of the tracker each format came from. Off plays every format by the same idealised rules"),
                            t,
                            cx,
                            |config| config.audio.quirks = !config.audio.quirks,
                        )),
                ),
            )
            .child(
                line("automix", t)
                    .child(toggle(
                        "mix songs",
                        config.playback.automix,
                        Some("as a song ends, mix it into the next in the playlist on a bar line, matching their tempo and, where they clash, their key (not while shuffling)"),
                        t,
                        cx,
                        |config| config.playback.automix = !config.playback.automix,
                    ))
                    .child(stepper(
                        "bars",
                        config.playback.automix_bars.to_string(),
                        t,
                        cx,
                        |config, delta| {
                            let bars = &mut config.playback.automix_bars;
                            let (shortest, longest) = (*AUTOMIX_BARS.start(), *AUTOMIX_BARS.end());
                            // In steps of two bars, as phrases go.
                            *bars = ((*bars as i32 + delta as i32 * 2).clamp(shortest as i32, longest as i32)) as u32;
                        },
                    )),
            );
        // The browser build cannot export.
        let panel = if cfg!(target_family = "wasm") {
            panel
        } else {
            panel
                .child(section("export", t))
                .child(line("format", t).child(formats))
                .child(line("quality", t).child(quality))
        };
        let panel = panel.children(video);
        // A browser page's files do not outlive it, and it has no
        // config.toml to open.
        let panel = if cfg!(target_family = "wasm") {
            panel
        } else {
            panel
                .child(section("session", t))
                .child(
                    line("on launch", t).child(
                        chips()
                            .child(toggle(
                                "restore playlist",
                                config.playback.restore_session,
                                Some("bring back the last session's playlist, without playing it"),
                                t,
                                cx,
                                |config| config.playback.restore_session = !config.playback.restore_session,
                            ))
                            .child(self.chip("open config.toml", false, t).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| this.on_open_config(&OpenConfig, window, cx)),
                            )),
                    ),
                )
        };
        // It hangs from the gear, and scrolls where the window is too short
        // for it all.
        let top = super::chrome::bar_height(t) + px(2.);
        let room = window.viewport_size();
        div()
            .id("settings-panel")
            .absolute()
            .top(top)
            .right(t.pad)
            .w((t.ch * 64.).min(room.width - t.pad * 2.))
            .max_h((room.height - top - t.pad).max(px(0.)))
            .overflow_y_scroll()
            .bg(t.bg_alt)
            .border_1()
            .border_color(t.border)
            .rounded(t.radius)
            .occlude()
            .child(panel)
    }
}
