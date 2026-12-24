//! The playlist pane.

use std::ops::Range;

use gpui::{AnyElement, Bounds, ClickEvent, Div, MouseButton, MouseDownEvent, Pixels, Point, Stateful, uniform_list};

use super::*;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::{mod_key, tip};

/// Entries being dragged to another place in the list. It is also what is
/// drawn under the pointer meanwhile.
#[derive(Clone)]
struct DragEntries {
    what: Dragged,
    label: SharedString,
}

/// The row taken hold of.
#[derive(Clone)]
enum Dragged {
    Entry(PathBuf),
    Folder(String),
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
                    .when(Self::folder_trouble().is_some(), |chip| chip.opacity(0.4))
                    .tooltip(tip("add a folder", Some(mod_key!("-shift-o")), Self::folder_trouble()))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.open_dialog(true, cx))),
            );

        // While dragging, a blank row after a folder at the end: somewhere to
        // drop what should follow it.
        let tail = self.drop_at.is_some()
            && cx.has_active_drag()
            && self.playlist.last().is_some_and(|entry| !entry.folder.is_empty());
        let lines = self.rows.len() + usize::from(tail);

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
                lines,
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    let t = Theme::get(cx).clone();
                    range.map(|row| this.render_row(row, &t, cx)).collect::<Vec<_>>()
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
                let end = inside.then(|| order::landing(&this.rows, this.playlist.len(), this.rows.len(), 0.));
                if this.drop_at != end {
                    this.drop_at = end;
                    cx.notify();
                }
                if inside {
                    this.scroll_while_dragging(at.y, event.bounds, cx);
                }
            }))
            .on_drop(cx.listener(|this, drag: &DragEntries, _, cx| {
                let Some(to) = this.drop_at.take() else { return };
                match &drag.what {
                    // A row dragged from outside the selection goes alone.
                    Dragged::Entry(path) => {
                        if let Some(index) = this.position_of(path) {
                            if !this.selection.contains(index) {
                                this.selection.only(index);
                            }
                            this.move_selected_to(&to, cx);
                        }
                    }
                    Dragged::Folder(folder) => this.move_folder(folder, &to, cx),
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
            .on_action(cx.listener(|this, _: &CollapseFolder, _, cx| this.collapse_at_cursor(cx)))
            .on_action(cx.listener(|this, _: &ExpandFolder, _, cx| this.expand_at_cursor(cx)))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                // A menu or panel over the window is what escape closes first.
                let panel = this.show_help || this.show_settings || this.video_panel || this.export_panel.is_some();
                if panel || this.context_menu.is_some() {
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

    /// The row under a point of the window, if there is one.
    fn row_at(&self, position: Point<Pixels>, cx: &App) -> Option<usize> {
        let list = self.playlist_scroll.0.borrow();
        let bounds = list.base_handle.bounds();
        if self.rows.is_empty() || !bounds.contains(&position) {
            return None;
        }
        let down = position.y - bounds.top() - list.base_handle.offset().y;
        Some((down / Theme::get(cx).row) as usize).filter(|&row| row < self.rows.len())
    }

    /// Whether a point is in the list's space but past its last row.
    fn below_entries(&self, position: Point<Pixels>, cx: &App) -> bool {
        let bounds = self.playlist_scroll.0.borrow().base_handle.bounds();
        (self.rows.is_empty() || bounds.contains(&position)) && self.row_at(position, cx).is_none()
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

    fn render_row(&self, row: usize, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        match self.rows.get(row) {
            Some(Row::Entry { index, depth }) => self.render_entry(row, *index, *depth, t, cx).into_any_element(),
            Some(Row::Folder { path, name, depth, songs, collapsed }) => {
                let folder = FolderRow { path, name, depth: *depth, songs: songs.clone(), collapsed: *collapsed };
                self.render_folder(row, folder, t, cx).into_any_element()
            }
            // The blank row at the end, while dragging.
            None => self.line(row, t, div().id(("row", row)).w_full().h(t.row), cx).into_any_element(),
        }
    }

    /// What every row does for dragging: show the line where a drop would
    /// land, and work that place out as the pointer passes over.
    fn line(&self, row: usize, t: &Theme, element: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let at = self.drop_at.as_ref().filter(|_| cx.has_active_drag());
        // Indented as what is dropped there will be.
        let mark = |depth: usize| {
            let left = t.pad + indent(depth, t);
            div().absolute().left(left).right_0().h(px(2.)).bg(t.accent)
        };
        let above = at.filter(|at| at.line == row).map(|at| mark(at.depth).top_0());
        let below = at.filter(|at| at.line == row + 1 && at.line == self.rows.len()).map(|at| mark(at.depth).bottom_0());
        let hover = t.bg_hover;
        element
            .relative()
            .when(at.is_some_and(|at| at.into == Some(row)), |d| d.bg(hover))
            .children(above)
            .children(below)
            .on_drag_move::<DragEntries>(cx.listener(move |this, event: &DragMoveEvent<DragEntries>, _, cx| {
                let at = event.event.position;
                if this.drop_at.is_none() || !event.bounds.contains(&at) {
                    return;
                }
                let down = (at.y - event.bounds.top()) / event.bounds.size.height;
                let landing = order::landing(&this.rows, this.playlist.len(), row, down);
                // A folder cannot go inside itself.
                let own = match &event.drag(cx).what {
                    Dragged::Folder(folder) => order::within(&landing.folder, folder),
                    Dragged::Entry(_) => false,
                };
                let landing = (!own).then_some(landing);
                if this.drop_at != landing {
                    this.drop_at = landing;
                    cx.notify();
                }
            }))
    }

    /// The `×` that shows on the row under the pointer.
    fn remove_button(
        &self,
        row: usize,
        songs: Range<usize>,
        group: SharedString,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id(("remove", row))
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
                    this.remove_entries(&songs.clone().collect(), cx);
                }),
            )
    }

    /// The column at the start of a row: a number, a mark or a triangle.
    fn gutter(t: &Theme) -> Div {
        div().flex().flex_none().w(t.ch * 3.).justify_end().items_center().text_color(t.fg_faint)
    }

    /// The mark of the current song, playing or not.
    fn current_mark(&self, t: &Theme) -> impl IntoElement + use<> {
        let (mark, colour) = if self.is_playing() { (Icon::Play, t.accent) } else { (Icon::Pause, t.fg_dim) };
        icon(mark, colour, t.font_size * 0.75)
    }

    fn render_folder(
        &self,
        row: usize,
        folder: FolderRow,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let FolderRow { path, name, depth, songs, collapsed } = folder;
        let count = songs.len();
        let inside = self.playlist.get(songs.clone()).unwrap_or_default();
        let total: f64 = inside.iter().filter_map(|entry| entry.probe.as_ref()).map(|probe| probe.duration).sum();
        let all_selected = self.selection.indices().range(songs.clone()).count() == count;
        // Closed, it stands for the song playing and the cursor within it.
        let holds = |index: Option<usize>| collapsed && index.is_some_and(|index| songs.contains(&index));
        let cursor = self.selection.cursor().filter(|&cursor| self.selection.contains(cursor));
        let selected = all_selected || holds(cursor);
        let current = holds(self.current);
        let hover = t.bg_hover;
        let group: SharedString = format!("row-{row}").into();
        let name: SharedString = name.to_string().into();
        let drag = DragEntries { what: Dragged::Folder(path.to_string()), label: name.clone() };
        let (path_down, path_menu, path_click) = (path.to_string(), path.to_string(), path.to_string());
        let path_triangle = path.to_string();
        let (songs_down, songs_menu) = (songs.clone(), songs.clone());

        let triangle = Self::gutter(t)
            .id(("triangle", row))
            .h(t.row)
            .child(icon(if collapsed { Icon::Collapsed } else { Icon::Expanded }, t.fg_dim, t.font_size * 0.75))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    // With alt, every folder goes the way this one would.
                    if event.modifiers.alt {
                        this.set_all_collapsed(!collapsed, cx);
                    } else {
                        this.toggle_folder(&path_triangle, cx);
                    }
                }),
            );

        let element = div()
            .id(("row", row))
            .group(group.clone())
            .flex()
            .items_center()
            .w_full()
            .h(t.row)
            .pl(t.pad + indent(depth, t))
            .pr(t.pad)
            .gap(t.ch)
            .cursor_pointer()
            .when(selected, |d| d.bg(t.bg_sel))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(triangle)
            .child(div().flex_1().min_w_0().truncate().text_color(if current { t.accent } else { t.fg }).child(name))
            .when(current, |d| d.child(self.current_mark(t)))
            .child(div().flex_none().text_color(t.fg_faint).child(format!("{count}  {}", format_time(total))))
            .child(self.remove_button(row, songs, group, t, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let held = event.modifiers;
                    this.selection.range(songs_down.clone(), held.shift || held.secondary(cx));
                    this.pointed = Some((path_down.clone(), songs_down.start));
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.selection.range(songs_menu.clone(), false);
                    this.pointed = Some((path_menu.clone(), songs_menu.start));
                    let items = this.folder_menu(&path_menu);
                    this.open_menu(items, event.position, window, cx);
                    cx.notify();
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                let held = event.modifiers();
                if event.click_count() == 2 && !held.shift && !held.secondary(cx) {
                    this.toggle_folder(&path_click, cx);
                }
            }))
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()));
        self.line(row, t, element, cx)
    }

    fn render_entry(
        &self,
        row: usize,
        index: usize,
        depth: usize,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        // The rows are made whenever the list changes, so this is there.
        let entry = &self.playlist[index];
        let current = self.current == Some(index);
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
        let group: SharedString = format!("row-{row}").into();
        // What dragging this row would take with it.
        let drag = DragEntries {
            what: Dragged::Entry(entry.path.clone()),
            label: if selected && self.selection.len() > 1 {
                format!("{} modules", self.selection.len()).into()
            } else {
                title.clone()
            },
        };

        let element = div()
            .id(("row", row))
            .group(group.clone())
            .flex()
            .items_center()
            .w_full()
            .h(t.row)
            .pl(t.pad + indent(depth, t))
            .pr(t.pad)
            .gap(t.ch)
            .cursor_pointer()
            .when(selected, |d| d.bg(t.bg_sel))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(Self::gutter(t).map(|d| {
                if current {
                    d.child(self.current_mark(t))
                } else {
                    d.child(format!("{}", index + 1))
                }
            }))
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
            .child(self.remove_button(row, index..index + 1, group, t, cx))
            // Selecting happens as the button goes down, so that a drag takes
            // what is pressed. A press on a row already selected leaves the
            // others be until it turns out to be a click.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let held = event.modifiers;
                    this.pointed = None;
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
                    this.pointed = None;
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
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()));
        self.line(row, t, element, cx)
    }
}

/// A folder's row, as [`Row::Folder`] has it.
struct FolderRow<'a> {
    path: &'a str,
    name: &'a str,
    depth: usize,
    songs: Range<usize>,
    collapsed: bool,
}

/// How far in a row at `depth` starts.
fn indent(depth: usize, t: &Theme) -> Pixels {
    t.ch * 2. * depth as f32
}
