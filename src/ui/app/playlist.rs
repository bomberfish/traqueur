//! The playlist pane.

use gpui::{Div, MouseButton, uniform_list};

use super::*;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::{mod_key, tip};

impl Traqueur {
    pub(super) fn render_sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let count = self.playlist.len();
        let total: f64 = self.playlist.iter().filter_map(|entry| entry.probe.as_ref()).map(|probe| probe.duration).sum();
        let summary = if count == 0 { String::new() } else { format!("{count}  {}", format_time(total)) };

        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .h(t.row)
            .pl(t.pad)
            .gap(t.pad)
            .child(div().text_color(t.fg_faint).child("playlist"))
            .child(div().flex_1().min_w_0().truncate().text_color(t.fg_faint).child(summary))
            .child(
                self.icon_chip(Icon::Plus, None, false, t)
                    .id("add-files")
                    .tooltip(tip("add modules", Some(mod_key!("-o")), None))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.open_dialog(false, cx))),
            )
            .child(
                self.icon_chip(Icon::Folder, None, false, t)
                    .id("add-folder")
                    .tooltip(tip("add a folder", Some(mod_key!("-shift-o")), None))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.open_dialog(true, cx))),
            );

        let body = if count == 0 {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(2.))
                .text_color(t.fg_faint)
                .child("empty")
                .child("drop modules here")
                .into_any_element()
        } else {
            uniform_list(
                "playlist",
                count,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let t = Theme::get(cx).clone();
                    range.map(|index| this.render_entry(index, &t, cx)).collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.playlist_scroll)
            .flex_1()
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .h_full()
            .bg(t.bg)
            .child(header)
            .child(body)
    }

    fn render_entry(&self, index: usize, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.playlist[index];
        let current = self.current == Some(index);
        let playing = current && self.is_playing();
        let title: SharedString = match &entry.probe {
            Some(probe) if !probe.title.trim().is_empty() => probe.title.trim().to_string().into(),
            _ => entry.name.clone(),
        };
        let duration = entry.probe.as_ref().map(|probe| format_time(probe.duration)).unwrap_or_default();
        let text = if entry.failed {
            t.fg_faint
        } else if current {
            t.fg
        } else {
            t.fg_dim
        };
        let hover = t.bg_hover;
        let group: SharedString = format!("entry-{index}").into();

        div()
            .id(index)
            .group(group.clone())
            .flex()
            .items_center()
            .w_full()
            .h(t.row)
            .px(t.pad)
            .gap(t.ch)
            .cursor_pointer()
            .when(current, |d| d.bg(t.bg_sel))
            .when(!current, |d| d.hover(move |s| s.bg(hover)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(t.ch * 3.)
                    .justify_end()
                    .items_center()
                    .text_color(t.fg_faint)
                    .map(|d| {
                        if playing {
                            d.child(icon(Icon::Play, t.accent, t.font_size * 0.75))
                        } else if current {
                            d.child(icon(Icon::Pause, t.fg_dim, t.font_size * 0.75))
                        } else {
                            d.child(format!("{}", index + 1))
                        }
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(text)
                    .when(entry.failed, |d| d.line_through())
                    .child(title),
            )
            .child(div().flex_none().text_color(t.fg_faint).child(duration))
            .child(
                div()
                    .id(("remove", index))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(t.ch * 2.)
                    .h(t.row)
                    .invisible()
                    .group_hover(group, |s| s.visible())
                    .occlude()
                    .child(icon(Icon::Close, t.fg_faint, t.font_size * 0.75))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_index(index, cx);
                        }),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.play_index(index, true, cx)))
    }
}
