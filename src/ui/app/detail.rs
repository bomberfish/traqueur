//! The details pane: module information, samples, instruments, the song
//! message, and the master bus visuals along the bottom.

use gpui::{Div, MouseButton};

use super::menu::{MenuCmd, MenuItem};
use super::*;
use crate::ui::tip::{mod_key, tip};

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.0} kB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

impl Traqueur {
    pub(super) fn render_detail(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let track = self.track.clone();
        let tab = self.tab;

        // A second line rather than a tab out of reach, in large text or a
        // narrow pane.
        let mut tabs = div().flex().flex_none().flex_wrap().items_center().min_h(t.row).gap(px(2.));
        let counts = track.as_ref().map(|track| (track.samples.len(), track.instruments.len()));
        for (which, label) in [
            (DetailTab::Info, "info".to_string()),
            (DetailTab::Samples, counts.map_or("samples".into(), |(samples, _)| format!("samples {samples}"))),
            (DetailTab::Instruments, counts.map_or("instr".into(), |(_, instruments)| format!("instr {instruments}"))),
            (DetailTab::Message, "text".to_string()),
        ] {
            tabs = tabs.child(self.chip(label, tab == which, t).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    this.tab = which;
                    cx.notify();
                }),
            ));
        }

        let content = match (&track, tab) {
            (None, _) => div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(t.fg_faint)
                .child("no module")
                .into_any_element(),
            (Some(track), DetailTab::Info) => self.render_info(track, t, cx).into_any_element(),
            (Some(track), DetailTab::Samples) => {
                self.render_names(&track.samples, track.instruments.is_empty(), "samples", t, cx).into_any_element()
            }
            (Some(track), DetailTab::Instruments) => {
                self.render_names(&track.instruments, true, "instruments", t, cx).into_any_element()
            }
            (Some(track), DetailTab::Message) => self.render_message(track, t, cx).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .child(tabs)
            .child(div().flex_none().h(px(1.)).bg(t.border))
            .child(div().flex().flex_col().flex_1().min_h_0().child(content))
    }

    fn render_info(&self, track: &Arc<TrackInfo>, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let section = |title: &'static str, t: &Theme| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(t.ch)
                .pt(t.pad * 2.)
                .h(t.row + t.pad * 2.)
                .text_color(t.fg_faint)
                .child(title)
                .child(div().flex_1().h(px(1.)).bg(t.border))
        };

        let mut facts: Vec<(&'static str, String)> =
            vec![("title", track.display_title().to_string()), ("format", track.format_long.clone())];
        // Whose habits the file is played by, and whom the file itself names
        // when that is someone else.
        let tracker = match &track.song.module.signature {
            Some(signature) if track.tracker.is_empty() => format!("signed as {signature}"),
            Some(signature) => format!("{} (signed as {signature})", track.tracker),
            None => track.tracker.clone(),
        };
        if !tracker.is_empty() {
            facts.push(("tracker", tracker));
        }
        // Which of those habits are being imitated.
        let quirks = track.song.module.quirks;
        if !quirks.is_empty() {
            let shown = if self.cfg.config.audio.quirks {
                quirks.iter().map(|quirk| quirk.name()).collect::<Vec<_>>().join(", ")
            } else {
                "off".to_string()
            };
            facts.push(("quirks", shown));
        }
        facts.extend([
            ("file", track.file_name.clone()),
            ("size", size_text(track.file_size)),
            ("length", format_time(self.duration())),
            ("channels", format!("{}", track.channels)),
            ("orders", format!("{}", track.orders.len())),
            ("patterns", format!("{}", track.pattern_rows.len())),
            ("samples", format!("{}", track.samples.len())),
            ("instr", format!("{}", track.instruments.len())),
        ]);
        let all: SharedString =
            facts.iter().map(|(label, value)| format!("{label}: {value}")).collect::<Vec<_>>().join("\n").into();

        // Nothing in here may shrink: lines squeezed to fit a short window
        // print over each other instead of scrolling.
        let mut info = div().id("info").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().p(t.pad);
        for (label, value) in facts {
            let (copied, all) = (value.clone(), all.clone());
            info = info.child(
                div()
                    .flex()
                    .flex_none()
                    .gap(t.ch)
                    .min_h(t.row)
                    .child(div().flex_none().w(t.ch * 9.).text_color(t.fg_faint).child(label))
                    .child(div().flex_1().min_w_0().text_color(t.fg).child(value))
                    .on_mouse_down(
                        MouseButton::Right,
                        Self::menu_on_right_click(cx, move |_| {
                            vec![
                                MenuItem::new(format!("Copy {label}"), MenuCmd::Copy(copied.clone(), label)),
                                MenuItem::new("Copy All Info", MenuCmd::Copy(all.to_string(), "info")),
                            ]
                        }),
                    ),
            );
        }

        // Tempo and pitch are per-session, not saved.
        let stepper = |label: &'static str,
                       value: String,
                       changed: bool,
                       t: &Theme,
                       cx: &mut Context<Self>,
                       apply: fn(&mut Traqueur, i32, &mut Context<Traqueur>)| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(t.row)
                .gap(t.ch)
                .child(div().flex_none().w(t.ch * 9.).text_color(t.fg_faint).child(label))
                .child(self.step_chip("-", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| apply(this, -1, cx)),
                ))
                .child(
                    div()
                        .w(t.ch * 7.)
                        .flex()
                        .justify_center()
                        .text_color(if changed { t.yellow } else { t.fg })
                        .child(value),
                )
                .child(self.step_chip("+", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| apply(this, 1, cx)),
                ))
        };
        info = info
            .child(section("playback", t))
            .child(stepper(
                "tempo",
                format!("{:.0}%", self.tempo * 100.0),
                self.tempo != 1.0,
                t,
                cx,
                |this, delta, cx| this.set_tempo(this.tempo + delta as f64 * 0.05, cx),
            ))
            .child(stepper(
                "pitch",
                format!("{:+} st", self.pitch_semitones),
                self.pitch_semitones != 0,
                t,
                cx,
                |this, delta, cx| this.set_pitch(this.pitch_semitones + delta, cx),
            ));

        let muted = self.mutes.iter().filter(|mute| **mute).count();
        if muted > 0 {
            info = info.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(t.row)
                    .gap(t.ch)
                    .child(div().flex_none().w(t.ch * 9.).text_color(t.fg_faint).child("muted"))
                    .child(div().text_color(t.yellow).child(format!("{muted}")))
                    .child(self.chip("unmute all", false, t).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_unmute_all(&UnmuteAll, window, cx)),
                    )),
            );
        }

        // A browser has no file to reveal, and no path worth copying.
        #[cfg(not(target_family = "wasm"))]
        {
            let path = track.path.clone();
            info = info.child(section("file", t)).child(
                div()
                    .flex()
                    .flex_none()
                    .flex_wrap()
                    .gap(px(2.))
                    .child(
                        self.chip("reveal", false, t)
                            .id("reveal")
                            .tooltip(tip("reveal on disk", Some(mod_key!("-shift-r")), None))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| this.on_reveal_file(&RevealFile, window, cx)),
                            ),
                    )
                    .child(self.chip("copy path", false, t).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.copy(path.to_string_lossy().into_owned(), "path", cx)
                        }),
                    )),
            );
        }

        info = info.child(section("export", t)).child(
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .gap(px(2.))
                .child({
                    let exporting = self.exporting.is_some();
                    self.chip(if exporting { "stop export" } else { "export" }, exporting, t)
                        .id("export")
                        .tooltip(tip(
                            "export audio, samples or midi",
                            Some(mod_key!("-e")),
                            Some("render the song to a file with the current settings, whole or only some of its channels, or each channel to a file of its own; or save its samples, or its notes as midi. again to stop"),
                        ))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.export_audio(cx)))
                })
                .children(self.video_chip(t, cx)),
        );

        if !track.warnings.is_empty() {
            info = info
                .child(section("warnings", t))
                .child(div().flex_none().text_color(t.orange).child(track.warnings.clone()));
        }
        info
    }

    /// A numbered list of sample or instrument names. Rows light up as the
    /// pattern triggers them; where `playable`, clicking auditions one.
    fn render_names(
        &self,
        names: &[String],
        playable: bool,
        what: &'static str,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if names.is_empty() {
            return div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(t.fg_faint)
                .child(format!("no {what}"))
                .into_any_element();
        }
        let visuals = self.visuals.borrow();
        let hover = t.bg_hover;
        let all: SharedString = names.join("\n").into();
        let mut list = div().id(what).flex().flex_col().flex_1().min_h_0().overflow_y_scroll();
        for (index, name) in names.iter().enumerate() {
            let flash = if playable { visuals.flash.get(index).copied().unwrap_or(0.0) } else { 0.0 };
            let mut tint = t.accent;
            tint.a = flash * 0.22;
            let name_color = if flash > 0.05 { t.fg } else if name.is_empty() { t.fg_faint } else { t.fg_dim };
            let mut row = div()
                .id(index)
                .flex()
                .flex_none()
                .items_center()
                .h(t.row)
                .px(t.pad)
                .gap(t.ch)
                .bg(tint)
                .child(
                    div()
                        .flex_none()
                        .w(t.ch * 3.)
                        .flex()
                        .justify_end()
                        .text_color(if flash > 0.05 { t.accent } else { t.fg_faint })
                        .child(format!("{:02}", index + 1)),
                )
                .child(div().flex_1().min_w_0().truncate().whitespace_nowrap().text_color(name_color).child(name.clone()));
            let (one, all) = (name.clone(), all.clone());
            row = row.on_mouse_down(
                MouseButton::Right,
                Self::menu_on_right_click(cx, move |_| {
                    let mut items = Vec::new();
                    if playable {
                        items.push(MenuItem::new("Play", MenuCmd::Audition(index)));
                        items.push(MenuItem::separator());
                    }
                    items.push(MenuItem::new("Copy Name", MenuCmd::Copy(one.clone(), "name")));
                    items.push(MenuItem::new("Copy All Names", MenuCmd::Copy(all.to_string(), "names")));
                    items
                }),
            );
            if playable {
                row = row
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.audition(index, cx)));
            }
            list = list.child(row);
        }
        list.into_any_element()
    }

    fn render_message(
        &self,
        track: &Arc<TrackInfo>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        if track.message.trim().is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .text_color(t.fg_faint)
                .child("no song message")
                .child("composers often write in the sample names")
                .into_any_element();
        }
        let message: SharedString = track.message.clone().into();
        let mut text = div()
            .id("message")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .p(t.pad)
            .on_mouse_down(
                MouseButton::Right,
                Self::menu_on_right_click(cx, move |_| {
                    vec![MenuItem::new("Copy Message", MenuCmd::Copy(message.to_string(), "message"))]
                }),
            );
        for line in track.message.lines() {
            // An empty div collapses, so blank lines carry a space.
            let line = if line.is_empty() { " ".to_string() } else { line.to_string() };
            text = text.child(div().flex_none().h(t.row).whitespace_nowrap().text_color(t.fg_dim).child(line));
        }
        text.into_any_element()
    }
}
