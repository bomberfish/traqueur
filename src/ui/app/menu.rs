//! Right-click menus: built here, shown natively (see `native_menu`) or
//! drawn by GPUI, then run through [`Traqueur::run_menu`].

use gpui::{AnyElement, Keystroke, MouseDownEvent, Pixels, Point, anchored, deferred};

use super::list::SortKey;
use super::*;
use crate::config::{Config, ContextMenus};
use crate::ui::icons::{Icon, icon};
use crate::ui::native_menu;

/// What a menu line does. Those about "the selection" act on it as it is
/// when chosen, so they stay right if the list has changed meanwhile.
#[derive(Clone, Debug)]
pub(super) enum MenuCmd {
    Play(PathBuf),
    PlayNext,
    MoveTo { end: bool },
    Remove,
    KeepOnly,
    Undo,
    Clear,
    SelectAll,
    Sort(SortKey),
    Reverse,
    Shuffle,
    RemoveDuplicates,
    RemoveMissing,
    ShowInPlaylist,
    ToggleFolder(String),
    /// Collapse every folder, or expand them.
    CollapseAll(bool),
    /// Remove a folder's level, keeping what is in it.
    Ungroup(String),
    #[cfg(not(target_family = "wasm"))]
    GroupByFolder,
    AddFiles,
    #[cfg(not(target_family = "wasm"))]
    AddFolder,
    #[cfg(not(target_family = "wasm"))]
    Reveal(PathBuf),
    /// Copy text; the second field names it in the status bar.
    Copy(String, &'static str),
    /// Flip or set something in the settings.
    Configure(fn(&mut Config)),
    Mute { channel: usize, solo: bool },
    UnmuteAll,
    Audition(usize),
    PlayFrom { order: i32, row: i32 },
    #[cfg(not(target_family = "wasm"))]
    ExportAudio,
    #[cfg(not(target_family = "wasm"))]
    ExportVideo,
    /// Open an entry of the recent list, or take it (or all) off it.
    OpenRecent(PathBuf),
    ForgetRecent(Option<PathBuf>),
}

/// A menu line; `cmd: None` is a separator.
#[derive(Clone)]
pub(super) struct MenuItem {
    label: SharedString,
    /// The keys that do the same, as written in a key binding.
    key: Option<&'static str>,
    checked: bool,
    cmd: Option<MenuCmd>,
}

impl MenuItem {
    pub(super) fn new(label: impl Into<SharedString>, cmd: MenuCmd) -> MenuItem {
        MenuItem { label: label.into(), key: None, checked: false, cmd: Some(cmd) }
    }

    fn key(mut self, key: &'static str) -> MenuItem {
        self.key = Some(key);
        self
    }

    pub(super) fn checked(mut self, checked: bool) -> MenuItem {
        self.checked = checked;
        self
    }

    pub(super) fn separator() -> MenuItem {
        MenuItem { label: SharedString::default(), key: None, checked: false, cmd: None }
    }
}

/// A GPUI-drawn menu that is open.
pub(super) struct OpenMenu {
    position: Point<Pixels>,
    items: Vec<MenuItem>,
}

/// What the system's file manager is called.
#[cfg(not(target_family = "wasm"))]
const REVEAL: &str = if cfg!(target_os = "macos") {
    "Reveal in Finder"
} else if cfg!(target_os = "windows") {
    "Show in Explorer"
} else {
    "Show in File Manager"
};

impl Traqueur {
    /// Whether right-clicks show the platform's own menus.
    fn native_menus(&self) -> bool {
        native_menu::AVAILABLE && self.cfg.config.ui.context_menus == ContextMenus::Platform
    }

    /// Shows `items` at `position`: natively when enabled, otherwise drawn.
    pub(super) fn open_menu(
        &mut self,
        items: Vec<MenuItem>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if items.is_empty() {
            return;
        }
        if self.native_menus()
            && let Some(anchor) = native_menu::Anchor::new(window, position)
        {
            self.context_menu = None;
            cx.notify();
            let this = cx.weak_entity();
            // The platform menu loop holds up drawing for as long as it
            // runs, so let a frame show what was just selected first. (A
            // callback for the next frame runs before that frame is drawn,
            // hence two.) The loop also pumps events, so run it from a task,
            // while nothing of ours is borrowed.
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, cx| {
                    window
                        .spawn(cx, async move |cx| {
                            let entries: Vec<native_menu::Entry> = items
                                .iter()
                                .map(|item| native_menu::Entry {
                                    label: item.label.to_string(),
                                    key: item.key.and_then(|key| Keystroke::parse(key).ok()),
                                    checked: item.checked,
                                    separator: item.cmd.is_none(),
                                })
                                .collect();
                            let picked = native_menu::popup(anchor, &entries);
                            let cmd = picked.and_then(|index| items.get(index)).and_then(|item| item.cmd.clone());
                            if let Some(cmd) = cmd {
                                let _ = this.update_in(cx, |this, window, cx| this.run_menu(cmd, window, cx));
                            }
                        })
                        .detach();
                });
            });
            return;
        }
        self.context_menu = Some(OpenMenu { position, items });
        cx.notify();
    }

    /// Closes a drawn menu; true if there was one.
    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.context_menu.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    fn run_menu(&mut self, cmd: MenuCmd, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        match cmd {
            MenuCmd::Play(path) => {
                if let Some(index) = self.position_of(&path) {
                    self.play_index(index, true, cx);
                }
            }
            MenuCmd::PlayNext => self.play_selected_next(cx),
            MenuCmd::MoveTo { end } => self.move_selected_to_end(end, cx),
            MenuCmd::Remove => self.remove_selected(cx),
            MenuCmd::KeepOnly => self.keep_selected(cx),
            MenuCmd::Undo => self.undo_remove(cx),
            MenuCmd::Clear => self.clear_playlist(cx),
            MenuCmd::SelectAll => self.selection.all(self.playlist.len()),
            MenuCmd::Sort(key) => self.sort_playlist(key, cx),
            MenuCmd::Reverse => self.reverse_playlist(cx),
            MenuCmd::Shuffle => self.shuffle_playlist(cx),
            MenuCmd::RemoveDuplicates => self.remove_duplicates(cx),
            MenuCmd::RemoveMissing => self.remove_missing(cx),
            MenuCmd::ShowInPlaylist => self.show_in_playlist(window, cx),
            MenuCmd::ToggleFolder(folder) => self.toggle_folder(&folder, cx),
            MenuCmd::CollapseAll(shut) => self.set_all_collapsed(shut, cx),
            MenuCmd::Ungroup(folder) => self.ungroup(&folder, cx),
            #[cfg(not(target_family = "wasm"))]
            MenuCmd::GroupByFolder => self.group_by_folder(cx),
            MenuCmd::AddFiles => self.open_dialog(false, cx),
            #[cfg(not(target_family = "wasm"))]
            MenuCmd::AddFolder => self.open_dialog(true, cx),
            #[cfg(not(target_family = "wasm"))]
            MenuCmd::Reveal(path) => cx.reveal_path(&path),
            MenuCmd::Copy(text, what) => self.copy(text, what, cx),
            MenuCmd::Configure(apply) => {
                apply(&mut self.cfg.config);
                self.config_changed(cx);
            }
            MenuCmd::Mute { channel, solo } => self.toggle_mute(channel, solo, cx),
            MenuCmd::UnmuteAll => self.on_unmute_all(&UnmuteAll, window, cx),
            MenuCmd::Audition(instrument) => self.audition(instrument, cx),
            MenuCmd::PlayFrom { order, row } => {
                self.seek_order(order, row, cx);
                if !self.is_playing() {
                    self.toggle_play(cx);
                }
            }
            #[cfg(not(target_family = "wasm"))]
            MenuCmd::ExportAudio => self.export_audio(cx),
            #[cfg(not(target_family = "wasm"))]
            MenuCmd::ExportVideo => self.export_video(cx),
            MenuCmd::OpenRecent(path) => self.add_paths(vec![path], true, cx),
            MenuCmd::ForgetRecent(path) => {
                self.recent.retain(|recent| path.as_ref().is_some_and(|path| recent != path));
                self.save_session();
            }
        }
        cx.notify();
    }

    /// For the selected playlist entries (select the clicked one first).
    pub(super) fn entry_menu(&self) -> Vec<MenuItem> {
        let Some(clicked) = self.chosen_entry() else { return Vec::new() };
        let chosen: Vec<&Entry> = self.selection.indices().iter().filter_map(|&at| self.playlist.get(at)).collect();
        let many = chosen.len() > 1;
        let lines = |line: fn(&Entry) -> String| chosen.iter().map(|entry| line(entry)).collect::<Vec<_>>().join("\n");
        let clicked_path = self.playlist[clicked].path.clone();
        let mut items = vec![
            MenuItem::new("Play", MenuCmd::Play(clicked_path.clone())).key("enter"),
            MenuItem::new("Play Next", MenuCmd::PlayNext).key(mod_key!("-enter")),
            MenuItem::separator(),
            MenuItem::new("Move to Top", MenuCmd::MoveTo { end: false }),
            MenuItem::new("Move to Bottom", MenuCmd::MoveTo { end: true }),
            MenuItem::separator(),
        ];
        #[cfg(not(target_family = "wasm"))]
        items.push(MenuItem::new(REVEAL, MenuCmd::Reveal(clicked_path)));
        items.extend([
            MenuItem::new(
                if many { "Copy Paths" } else { "Copy Path" },
                MenuCmd::Copy(lines(|entry| entry.path.to_string_lossy().into_owned()), "path"),
            ),
            MenuItem::new(
                if many { "Copy Titles" } else { "Copy Title" },
                MenuCmd::Copy(lines(|entry| entry.title().to_string()), "title"),
            ),
            MenuItem::separator(),
            if many {
                MenuItem::new(format!("Remove {} Modules", chosen.len()), MenuCmd::Remove).key("backspace")
            } else {
                MenuItem::new("Remove", MenuCmd::Remove).key("backspace")
            },
        ]);
        if chosen.len() < self.playlist.len() {
            items.push(MenuItem::new("Remove Others", MenuCmd::KeepOnly));
        }
        if !self.undo.is_empty() {
            items.push(MenuItem::new("Undo Remove", MenuCmd::Undo).key(mod_key!("-z")));
        }
        items
    }

    /// For a folder of the playlist, its songs being the selection.
    pub(super) fn folder_menu(&self, folder: &str) -> Vec<MenuItem> {
        let Some(first) = self.chosen_entry().and_then(|at| self.playlist.get(at)) else { return Vec::new() };
        let toggle = if self.collapsed.contains(folder) { "Expand" } else { "Collapse" };
        let mut items = vec![
            MenuItem::new("Play", MenuCmd::Play(first.path.clone())).key("enter"),
            MenuItem::new("Play Next", MenuCmd::PlayNext).key(mod_key!("-enter")),
            MenuItem::separator(),
            MenuItem::new(toggle, MenuCmd::ToggleFolder(folder.into())),
            MenuItem::new("Collapse All", MenuCmd::CollapseAll(true)),
            MenuItem::new("Expand All", MenuCmd::CollapseAll(false)),
            MenuItem::separator(),
            MenuItem::new("Move to Top Level", MenuCmd::Ungroup(folder.into())),
        ];
        #[cfg(not(target_family = "wasm"))]
        if let Some(directory) = self.directory_of(folder) {
            items.push(MenuItem::new(REVEAL, MenuCmd::Reveal(directory)));
        }
        items.extend([
            MenuItem::separator(),
            MenuItem::new("Remove from Playlist", MenuCmd::Remove).key("backspace"),
        ]);
        if !self.undo.is_empty() {
            items.push(MenuItem::new("Undo Remove", MenuCmd::Undo).key(mod_key!("-z")));
        }
        items
    }

    /// For the playlist pane away from any entry.
    pub(super) fn playlist_menu(&self) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("Add Modules...", MenuCmd::AddFiles).key(mod_key!("-o"))];
        #[cfg(not(target_family = "wasm"))]
        items.push(MenuItem::new("Add Folder...", MenuCmd::AddFolder).key(mod_key!("-shift-o")));
        if !self.playlist.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Select All", MenuCmd::SelectAll).key(mod_key!("-a")));
            items.push(MenuItem::separator());
            items.extend(SortKey::ALL.map(|key| MenuItem::new(key.label(), MenuCmd::Sort(key))));
            items.push(MenuItem::new("Reverse Order", MenuCmd::Reverse));
            items.push(MenuItem::new("Shuffle Order", MenuCmd::Shuffle));
            items.push(MenuItem::separator());
            if self.rows.iter().any(|row| matches!(row, Row::Folder { .. })) {
                items.push(MenuItem::new("Collapse All", MenuCmd::CollapseAll(true)));
                items.push(MenuItem::new("Expand All", MenuCmd::CollapseAll(false)));
            }
            #[cfg(not(target_family = "wasm"))]
            items.push(MenuItem::new("Group by Folder", MenuCmd::GroupByFolder));
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Remove Duplicates", MenuCmd::RemoveDuplicates));
            if cfg!(not(target_family = "wasm")) {
                items.push(MenuItem::new("Remove Missing Files", MenuCmd::RemoveMissing));
            }
            items.push(MenuItem::new("Clear Playlist", MenuCmd::Clear).key(mod_key!("-backspace")));
        }
        if !self.undo.is_empty() {
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Undo Remove", MenuCmd::Undo).key(mod_key!("-z")));
        }
        items
    }

    /// For the song playing: its title in the top bar.
    pub(super) fn song_menu(&self) -> Vec<MenuItem> {
        let Some(track) = &self.track else { return Vec::new() };
        let mut items = vec![
            MenuItem::new("Copy Title", MenuCmd::Copy(track.display_title().to_string(), "title")),
            MenuItem::new("Copy Path", MenuCmd::Copy(track.path.to_string_lossy().into_owned(), "path")),
        ];
        #[cfg(not(target_family = "wasm"))]
        items.push(MenuItem::new(REVEAL, MenuCmd::Reveal(track.path.clone())).key(mod_key!("-shift-r")));
        if self.current.is_some() {
            items.push(MenuItem::new("Show in Playlist", MenuCmd::ShowInPlaylist));
        }
        #[cfg(not(target_family = "wasm"))]
        {
            items.push(MenuItem::separator());
            items.push(MenuItem::new("Export Audio...", MenuCmd::ExportAudio).key(mod_key!("-e")));
            if self.ffmpeg.found() {
                items.push(MenuItem::new("Export Video...", MenuCmd::ExportVideo).key(mod_key!("-shift-e")));
            }
        }
        items
    }

    /// Muting and soloing one channel.
    pub(super) fn channel_items(&self, channel: usize) -> Vec<MenuItem> {
        let muted = self.mutes.get(channel).copied().unwrap_or(false);
        let solo = self.mutes.iter().enumerate().all(|(index, mute)| *mute == (index != channel));
        let number = channel + 1;
        let mut items = vec![
            MenuItem::new(
                format!("{} Channel {number}", if muted { "Unmute" } else { "Mute" }),
                MenuCmd::Mute { channel, solo: false },
            ),
            MenuItem::new(format!("Solo Channel {number}"), MenuCmd::Mute { channel, solo: true }).checked(solo),
        ];
        if self.mutes.iter().any(|mute| *mute) {
            items.push(MenuItem::new("Unmute All", MenuCmd::UnmuteAll).key("u"));
        }
        items
    }

    /// For the oscilloscopes, over `channel`'s where it is over one.
    pub(super) fn scope_menu(&self, channel: Option<usize>) -> Vec<MenuItem> {
        let mut items = channel.map_or_else(Vec::new, |channel| {
            let mut items = self.channel_items(channel);
            items.push(MenuItem::separator());
            items
        });
        items.push(self.channel_colours_item());
        items.push(
            MenuItem::new("Hide Oscilloscopes", MenuCmd::Configure(|config| config.ui.scopes = false)).key("v"),
        );
        items
    }

    fn channel_colours_item(&self) -> MenuItem {
        MenuItem::new(
            "Channel Colours",
            MenuCmd::Configure(|config| config.ui.channel_colours = !config.ui.channel_colours),
        )
        .checked(self.cfg.config.ui.channel_colours)
    }

    /// For the pattern view: how it shows what it shows.
    pub(super) fn pattern_menu(&self) -> Vec<MenuItem> {
        let ui = &self.cfg.config.ui;
        /// The config's name for a choice, the menu's, and how to make it.
        type Choice = (&'static str, &'static str, fn(&mut Config));
        let columns: [Choice; 5] = [
            ("auto", "Columns to Fit", |config| config.ui.columns = "auto".into()),
            ("full", "All Columns", |config| config.ui.columns = "full".into()),
            ("medium", "Note, Instrument, Effect", |config| config.ui.columns = "medium".into()),
            ("compact", "Note and Instrument", |config| config.ui.columns = "compact".into()),
            ("note", "Note Only", |config| config.ui.columns = "note".into()),
        ];
        let mut items: Vec<MenuItem> = columns
            .into_iter()
            .map(|(name, label, set)| MenuItem::new(label, MenuCmd::Configure(set)).checked(ui.columns == name))
            .collect();
        items.extend([
            MenuItem::separator(),
            MenuItem::new(
                "Hexadecimal Row Numbers",
                MenuCmd::Configure(|config| config.ui.hex_rows = !config.ui.hex_rows),
            )
            .checked(ui.hex_rows),
            MenuItem::new(
                "Glide Between Rows",
                MenuCmd::Configure(|config| config.ui.smooth_scroll = !config.ui.smooth_scroll),
            )
            .checked(ui.smooth_scroll),
            self.channel_colours_item(),
        ]);
        items
    }

    /// For the master bus visuals.
    pub(super) fn master_menu(&self) -> Vec<MenuItem> {
        vec![
            MenuItem::new(
                "Meter Colours",
                MenuCmd::Configure(|config| config.ui.meter_colours = !config.ui.meter_colours),
            )
            .checked(self.cfg.config.ui.meter_colours),
            MenuItem::new("Hide Master Visuals", MenuCmd::Configure(|config| config.ui.master = false)),
        ]
    }

    /// For a module of the welcome screen's recent list.
    pub(super) fn recent_menu(&self, path: &std::path::Path) -> Vec<MenuItem> {
        let mut items = vec![MenuItem::new("Open", MenuCmd::OpenRecent(path.into()))];
        #[cfg(not(target_family = "wasm"))]
        items.push(MenuItem::new(REVEAL, MenuCmd::Reveal(path.into())));
        items.extend([
            MenuItem::new("Copy Path", MenuCmd::Copy(path.to_string_lossy().into_owned(), "path")),
            MenuItem::separator(),
            MenuItem::new("Remove from Recent", MenuCmd::ForgetRecent(Some(path.into()))),
            MenuItem::new("Clear Recent", MenuCmd::ForgetRecent(None)),
        ]);
        items
    }

    /// A right-button handler that opens the menu `items` makes then.
    pub(super) fn menu_on_right_click(
        cx: &mut Context<Self>,
        items: impl Fn(&Self) -> Vec<MenuItem> + 'static,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
            let items = items(this);
            this.open_menu(items, event.position, window, cx);
        })
    }

    /// The GPUI-drawn menu, when one is open: a click-away backdrop and the menu.
    pub(super) fn render_context_menu(&self, t: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let hover = t.bg_hover;
        let width = menu
            .items
            .iter()
            .map(|item| item.label.chars().count() + item.key.map_or(0, |key| key.len() + 3))
            .max()
            .unwrap_or(0);
        let ticks = menu.items.iter().any(|item| item.checked);
        let mut list = div()
            .id("context-menu")
            .occlude()
            .flex()
            .flex_col()
            .min_w(t.ch * (width.max(14) as f32 + if ticks { 6. } else { 3. }))
            .py(t.pad * 0.5)
            .bg(t.bg_alt)
            .border_1()
            .border_color(t.border)
            .rounded(t.radius)
            .shadow_lg();
        for (index, item) in menu.items.iter().enumerate() {
            list = list.child(match item.cmd.clone() {
                None => div().h(px(1.)).my(t.pad * 0.5).bg(t.border).into_any_element(),
                Some(cmd) => div()
                    .id(("menu-item", index))
                    .flex()
                    .items_center()
                    .gap(t.ch)
                    .h(t.row)
                    .px(t.ch)
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .when(ticks, |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_none()
                                .w(t.ch * 2.)
                                .items_center()
                                .when(item.checked, |d| d.child(icon(Icon::Check, t.accent, t.font_size * 0.75))),
                        )
                    })
                    .child(div().flex_1().text_color(t.fg).child(item.label.clone()))
                    .children(item.key.map(|key| div().pl(t.ch).text_color(t.fg_faint).child(key)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| this.run_menu(cmd.clone(), window, cx)),
                    )
                    .into_any_element(),
            });
        }
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.close_menu(cx);
        };
        let backdrop = div()
            .id("context-menu-backdrop")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| close(this, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| close(this, cx)))
            .on_scroll(cx.listener(move |this, _, _, cx| close(this, cx)));
        Some(
            deferred(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .child(backdrop)
                    .child(anchored().position(menu.position).snap_to_window_with_margin(t.pad).child(list)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}
