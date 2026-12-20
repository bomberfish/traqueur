//! The details pane: module information, samples, instruments, the song
//! message, and the master bus visuals along the bottom.

use gpui::{Div, MouseButton};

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
    pub(super) fn render_detail(&self, playhead: u64, t: &Theme, cx: &mut Context<Self>) -> Div {
        let track = self.track.clone();
        let tab = self.tab;

        let mut tabs = div().flex().flex_none().items_center().h(t.row).gap(px(2.));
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
            (Some(track), DetailTab::Message) => self.render_message(track, t).into_any_element(),
        };

        let mut pane = div()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .bg(t.bg)
            .child(tabs)
            .child(div().flex_none().h(px(1.)).bg(t.border))
            .child(div().flex().flex_col().flex_1().min_h_0().child(content));
        if self.cfg.config.ui.master {
            pane = pane
                .child(div().flex_none().h(px(1.)).bg(t.border))
                .child(self.render_master(playhead, t));
        }
        pane
    }

    fn render_info(&self, track: &Arc<TrackInfo>, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let row = |label: &'static str, value: String, t: &Theme| {
            div()
                .flex()
                .gap(t.ch)
                .min_h(t.row)
                .child(div().flex_none().w(t.ch * 9.).text_color(t.fg_faint).child(label))
                .child(div().flex_1().min_w_0().text_color(t.fg).child(value))
        };
        let section = |title: &'static str, t: &Theme| {
            div()
                .flex()
                .items_center()
                .gap(t.ch)
                .pt(t.pad * 2.)
                .h(t.row + t.pad * 2.)
                .text_color(t.fg_faint)
                .child(title)
                .child(div().flex_1().h(px(1.)).bg(t.border))
        };

        let mut info = div().id("info").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().p(t.pad);
        info = info.child(row("title", track.display_title().to_string(), t));
        if !track.artist.is_empty() {
            info = info.child(row("artist", track.artist.clone(), t));
        }
        info = info.child(row("format", track.format_long.clone(), t));
        if !track.tracker.is_empty() {
            info = info.child(row("tracker", track.tracker.clone(), t));
        }
        if !track.container.is_empty() {
            info = info.child(row("container", track.container.clone(), t));
        }
        if !track.date.is_empty() {
            info = info.child(row("date", track.date.clone(), t));
        }
        info = info
            .child(row("file", track.file_name.clone(), t))
            .child(row("size", size_text(track.file_size), t))
            .child(row("length", format_time(self.duration()), t))
            .child(row("channels", format!("{}", track.channels), t))
            .child(row("orders", format!("{}", track.orders.len()), t))
            .child(row("patterns", format!("{}", track.pattern_rows.len()), t))
            .child(row("samples", format!("{}", track.samples.len()), t))
            .child(row("instr", format!("{}", track.instruments.len()), t));

        if track.subsongs.len() > 1 {
            let mut chips = div().flex().flex_wrap().gap(px(2.));
            chips = chips.child(self.chip("all", self.subsong < 0, t).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.select_subsong(-1, cx)),
            ));
            for (index, name) in track.subsongs.iter().enumerate() {
                let label = if name.is_empty() { format!("{}", index + 1) } else { format!("{} {name}", index + 1) };
                chips = chips.child(self.chip(label, self.subsong == index as i32, t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.select_subsong(index as i32, cx)),
                ));
            }
            info = info.child(section("subsongs", t)).child(chips);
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
                .items_center()
                .h(t.row)
                .gap(t.ch)
                .child(div().flex_none().w(t.ch * 9.).text_color(t.fg_faint).child(label))
                .child(self.chip("-", false, t).on_mouse_down(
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
                .child(self.chip("+", false, t).on_mouse_down(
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

        let path = track.path.clone();
        info = info.child(section("file", t)).child(
            div()
                .flex()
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
                ))
                .child(
                    self.chip("export wav", self.exporting.is_some(), t)
                        .id("export")
                        .tooltip(tip(
                            "export to wav",
                            Some(mod_key!("-e")),
                            Some("render the whole song to a 16-bit 48 kHz file with the current settings"),
                        ))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.export_wav(cx))),
                ),
        );

        if !track.warnings.is_empty() {
            info = info
                .child(section("warnings", t))
                .child(div().text_color(t.orange).child(track.warnings.clone()));
        }
        if let Some(note) = &track.scope_note {
            info = info.child(section("scopes", t)).child(div().text_color(t.fg_dim).child(note.clone()));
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

    fn render_message(&self, track: &Arc<TrackInfo>, t: &Theme) -> impl IntoElement + use<> {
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
        let mut text = div().id("message").flex().flex_col().flex_1().min_h_0().overflow_scroll().p(t.pad);
        for line in track.message.lines() {
            // An empty div collapses, so blank lines carry a space.
            let line = if line.is_empty() { " ".to_string() } else { line.to_string() };
            text = text.child(div().flex_none().h(t.row).whitespace_nowrap().text_color(t.fg_dim).child(line));
        }
        text.into_any_element()
    }
}
