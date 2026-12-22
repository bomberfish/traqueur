//! The playlist pane.

use gpui::{Bounds, ClickEvent, Div, MouseButton, MouseDownEvent, Pixels, Point, uniform_list};

use super::*;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::{mod_key, tip};

/// Entries being dragged to another place in the list. It is also what is
/// drawn under the pointer meanwhile.
#[derive(Clone)]
struct DragEntries {
    /// The row taken hold of.
    path: PathBuf,
    label: SharedString,
}

impl Render for DragEntries {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div()
            .px(t.pad)
            .h(t.row)
            .bg(t.bg_alt)
            .border_1()
            .border_color(t.accent)
            .rounded(t.radius)
            .font_family(t.font.clone())
            .text_size(t.font_size)
            .line_height(t.row)
            .text_color(t.fg)
            .whitespace_nowrap()
            .child(self.label.clone())
    }
}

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
                .size_full()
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
            .size_full()
            .into_any_element()
        };

        let body = div()
            .id("playlist-body")
            .flex_1()
            .min_h_0()
            .w_full()
            // Before the rows' own handlers hear of the pointer: whether it
            // is over the list at all.
            .on_drag_move::<DragEntries>(cx.listener(|this, event: &DragMoveEvent<DragEntries>, _, cx| {
                let at = event.event.position;
                let inside = event.bounds.contains(&at);
                let gap = inside.then_some(this.playlist.len());
                if this.drop_gap != gap {
                    this.drop_gap = gap;
                    cx.notify();
                }
                if inside {
                    this.scroll_while_dragging(at.y, event.bounds, cx);
                }
            }))
            .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                let Some(gap) = this.drop_gap.take() else { return };
                // A row dragged from outside the selection goes alone.
                if let Some(index) = this.position_of(&drag.path) {
                    if !this.selection.contains(index) {
                        this.selection.only(index);
                    }
                    this.move_selected_to(gap, cx);
                }
            }))
            .child(body);

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .key_context(PLAYLIST_CONTEXT)
            .track_focus(&self.playlist_focus)
            .on_action(cx.listener(|this, _: &SelectPrev, _, cx| this.step_selection(-1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step_selection(1, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrev, _, cx| this.step_selection(-1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendNext, _, cx| this.step_selection(1, true, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.step_selection(isize::MIN, false, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.step_selection(isize::MAX, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| this.step_selection(isize::MIN, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendLast, _, cx| this.step_selection(isize::MAX, true, cx)))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                // A menu or panel over the window is what escape closes first.
                if this.selection.is_empty() || this.context_menu.is_some() || this.show_help || this.show_settings {
                    cx.propagate();
                    return;
                }
                this.selection.clear();
                window.focus(&this.focus, cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &PlaySelected, _, cx| match this.chosen_entry() {
                Some(index) => this.play_index(index, true, cx),
                None => cx.propagate(),
            }))
            // With nothing selected, backspace resets tempo and pitch as it
            // does elsewhere.
            .on_action(cx.listener(|this, _: &RemoveSelected, _, cx| {
                if this.selection.is_empty() {
                    cx.propagate();
                } else {
                    this.remove_selected(cx);
                }
            }))
            // Away from the entries: the left button deselects, the right
            // opens the list's own menu.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    let modified = event.modifiers.shift || event.modifiers.secondary(cx);
                    if this.below_entries(event.position, cx) && !modified {
                        this.selection.clear();
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.row_at(event.position, cx).is_none() {
                        let items = this.playlist_menu();
                        this.open_menu(items, event.position, window, cx);
                    }
                }),
            )
            .child(header)
            .child(body)
    }

    /// The entry under a point of the window, if there is one.
    fn row_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        let list = self.playlist_scroll.0.borrow();
        let bounds = list.base_handle.bounds();
        if self.playlist.is_empty() || !bounds.contains(&position) {
            return None;
        }
        let down = position.y - bounds.top() - list.base_handle.offset().y;
        Some((down / Theme::get(cx).row) as usize).filter(|&index| index < self.playlist.len())
    }

    /// Whether a point is in the list's space but past its last entry.
    fn below_entries(&self, position: Point<Pixels>, cx: &App) -> bool {
        let bounds = self.playlist_scroll.0.borrow().base_handle.bounds();
        (self.playlist.is_empty() || bounds.contains(&position)) && self.row_at(position, cx).is_none()
    }

    /// Creeps the list along while an entry is dragged near its top or
    /// bottom.
    fn scroll_while_dragging(&mut self, y: Pixels, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let row = Theme::get(cx).row;
        let by = if y < bounds.top() + row {
            row * 0.5
        } else if y > bounds.bottom() - row {
            row * -0.5
        } else {
            return;
        };
        let handle = self.playlist_scroll.0.borrow().base_handle.clone();
        let mut offset = handle.offset();
        offset.y = (offset.y + by).min(px(0.)).max(-handle.max_offset().y);
        handle.set_offset(offset);
        cx.notify();
    }

    fn render_entry(&self, index: usize, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let entry = &self.playlist[index];
        let current = self.current == Some(index);
        let playing = current && self.is_playing();
        let selected = self.selection.contains(index);
        let title: SharedString = entry.title().to_string().into();
        let duration = entry.probe.as_ref().map(|probe| format_time(probe.duration)).unwrap_or_default();
        let text = if entry.failed {
            t.fg_faint
        } else if current {
            t.accent
        } else if selected {
            t.fg
        } else {
            t.fg_dim
        };
        let hover = t.bg_hover;
        let group: SharedString = format!("entry-{index}").into();
        // What dragging this row would take with it.
        let drag = DragEntries {
            path: entry.path.clone(),
            label: if selected && self.selection.len() > 1 {
                format!("{} modules", self.selection.len()).into()
            } else {
                title.clone()
            },
        };
        // A line where a dragged entry would land.
        let gap = self.drop_gap.filter(|_| cx.has_active_drag());
        let mark = || div().absolute().left_0().w_full().h(px(2.)).bg(t.accent);

        div()
            .id(index)
            .group(group.clone())
            .relative()
            .flex()
            .items_center()
            .w_full()
            .h(t.row)
            .px(t.pad)
            .gap(t.ch)
            .cursor_pointer()
            .when(selected, |d| d.bg(t.bg_sel))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .when(gap == Some(index), |d| d.child(mark().top_0()))
            .when(gap == Some(index + 1) && index + 1 == self.playlist.len(), |d| d.child(mark().bottom_0()))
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
                    .child(icon(Icon::Close, t.fg_faint, t.font_size * 0.75))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.remove_entries(&[index].into(), cx);
                        }),
                    ),
            )
            // Selecting happens as the button goes down, so that a drag takes
            // what is pressed. A press on a row already selected leaves the
            // others be until it turns out to be a click.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let held = event.modifiers;
                    if held.shift {
                        this.selection.extend(index, held.secondary(cx));
                    } else if held.secondary(cx) {
                        this.selection.toggle(index);
                    } else if !this.selection.contains(index) {
                        this.selection.only(index);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selection.point_at(index);
                    let items = this.entry_menu();
                    this.open_menu(items, event.position, window, cx);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let held = event.modifiers();
                if held.shift || held.secondary(cx) {
                    return;
                }
                if event.click_count() == 2 {
                    this.play_index(index, true, cx);
                } else {
                    this.selection.only(index);
                    cx.notify();
                }
            }))
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .on_drag_move::<DragEntries>(cx.listener(move |this, event: &DragMoveEvent<DragEntries>, _, cx| {
                let at = event.event.position;
                if this.drop_gap.is_none() || !event.bounds.contains(&at) {
                    return;
                }
                let gap = index + usize::from(at.y > event.bounds.center().y);
                if this.drop_gap != Some(gap) {
                    this.drop_gap = Some(gap);
                    cx.notify();
                }
            }))
    }
}
