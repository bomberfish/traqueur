//! The playlist's folders: collapsing them, moving them about and grouping
//! songs into them. What a folder is, and how the rows come of it, is in
//! [`crate::playlist`].

use super::*;

impl Traqueur {
    /// The row an entry is on, or that of the collapsed folder it is in.
    pub(super) fn row_of(&self, index: usize) -> Option<usize> {
        self.rows.iter().position(|row| match row {
            Row::Entry { index: at, .. } => *at == index,
            Row::Folder { songs, collapsed, .. } => *collapsed && songs.contains(&index),
        })
    }

    pub(super) fn scroll_to_entry(&self, index: usize, strategy: ScrollStrategy) {
        if let Some(row) = self.row_of(index) {
            self.playlist_scroll.scroll_to_item(row, strategy);
        }
    }

    /// The collapsed folders that are still in the list, to be remembered.
    pub(super) fn collapsed_in_use(&self) -> Vec<String> {
        if self.collapsed.is_empty() {
            return Vec::new();
        }
        let there: HashSet<&str> =
            self.playlist.iter().flat_map(|entry| order::lineage(&entry.folder)).collect();
        self.collapsed.iter().filter(|folder| there.contains(folder.as_str())).cloned().collect()
    }

    fn collapse_changed(&mut self, cx: &mut Context<Self>) {
        self.list_changed();
        self.save_session();
        cx.notify();
    }

    pub(super) fn set_collapsed(&mut self, folder: &str, shut: bool, cx: &mut Context<Self>) {
        let changed = if shut { self.collapsed.insert(folder.into()) } else { self.collapsed.remove(folder) };
        if changed {
            self.collapse_changed(cx);
        }
    }

    pub(super) fn toggle_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        self.set_collapsed(folder, !self.collapsed.contains(folder), cx);
    }

    pub(super) fn set_all_collapsed(&mut self, shut: bool, cx: &mut Context<Self>) {
        self.collapsed.clear();
        if shut {
            let folders = self.playlist.iter().flat_map(|entry| order::lineage(&entry.folder));
            self.collapsed = folders.map(str::to_string).collect();
        }
        self.collapse_changed(cx);
    }

    /// Opens whatever hides an entry.
    pub(super) fn expand_to(&mut self, index: usize) {
        let Some(entry) = self.playlist.get(index) else { return };
        let mut changed = false;
        for folder in order::lineage(&entry.folder) {
            changed |= self.collapsed.remove(folder);
        }
        if changed {
            self.list_changed();
            self.save_session();
        }
    }

    /// The folder the arrow keys act on, and the entry the cursor is on: the
    /// folder last clicked, else the one the cursor's song is in.
    fn cursor_folder(&self) -> Option<(String, usize)> {
        let cursor = self.selection.cursor()?;
        let folder = &self.playlist.get(cursor)?.folder;
        match &self.pointed {
            Some((pointed, at)) if *at == cursor && order::within(folder, pointed) => {
                Some((pointed.clone(), cursor))
            }
            _ => Some((folder.to_string(), cursor)),
        }
    }

    /// The left arrow: closes the folder the cursor is in or, if that is
    /// closed, the one around it. With none, the key goes on to seek.
    pub(super) fn collapse_at_cursor(&mut self, cx: &mut Context<Self>) {
        let target = self.cursor_folder().and_then(|(folder, cursor)| {
            let shut = order::lineage(&folder).find(|outer| self.collapsed.contains(*outer));
            let target = shut.map_or(folder.as_str(), order::parent);
            (!target.is_empty()).then(|| (target.to_string(), cursor))
        });
        let Some((folder, cursor)) = target else {
            cx.propagate();
            return;
        };
        self.set_collapsed(&folder, true, cx);
        self.scroll_to_entry(cursor, ScrollStrategy::Nearest);
        self.pointed = Some((folder, cursor));
    }

    /// The right arrow: opens the folder the cursor is hidden in.
    pub(super) fn expand_at_cursor(&mut self, cx: &mut Context<Self>) {
        let target = self.cursor_folder().and_then(|(folder, cursor)| {
            let shut = order::lineage(&folder).find(|outer| self.collapsed.contains(*outer))?;
            Some((shut.to_string(), cursor))
        });
        let Some((folder, cursor)) = target else {
            cx.propagate();
            return;
        };
        self.set_collapsed(&folder, false, cx);
        self.pointed = Some((folder, cursor));
    }

    /// Gives collapsed folders that have been renamed their new names.
    fn rename_collapsed(&mut self, renames: &[(String, String)]) {
        let renamed = |folder: &String| {
            let new = renames.iter().find_map(|(old, new)| order::renamed(folder, old, new));
            new.unwrap_or_else(|| folder.clone())
        };
        self.collapsed = self.collapsed.iter().map(renamed).collect();
    }

    /// Moves a folder, with everything in it, to where it was dragged.
    pub(super) fn move_folder(&mut self, folder: &str, to: &Landing, cx: &mut Context<Self>) {
        let folders = self.folders();
        let Some(new) = order::moved_folder(&folders, folder, &to.folder) else { return };
        let moving: BTreeSet<usize> =
            (0..folders.len()).filter(|&index| order::within(&folders[index], folder)).collect();
        for &index in &moving {
            if let Some(path) = order::renamed(&folders[index], folder, &new) {
                self.playlist[index].folder = path.into();
            }
        }
        self.rename_collapsed(&[(folder.to_string(), new)]);
        self.rearrange(order::move_to(self.playlist.len(), &moving, to.gap), cx);
        self.settle(cx);
        self.playlist_edited(cx);
    }

    /// Removes one level of the tree, leaving what was in it.
    pub(super) fn ungroup(&mut self, folder: &str, cx: &mut Context<Self>) {
        let (folders, renames) = order::ungrouped(&self.folders(), folder);
        for (entry, new) in self.playlist.iter_mut().zip(folders) {
            entry.folder = new.into();
        }
        self.collapsed.remove(folder);
        self.rename_collapsed(&renames);
        self.settle(cx);
        self.playlist_edited(cx);
    }

    /// Puts every song in a folder named after the directory its file is in.
    pub(super) fn group_by_folder(&mut self, cx: &mut Context<Self>) {
        let folders = order::by_directory(self.playlist.iter().map(|entry| entry.path.as_path()));
        for (entry, new) in self.playlist.iter_mut().zip(folders) {
            entry.folder = new.into();
        }
        self.collapsed.clear();
        self.settle(cx);
        self.playlist_edited(cx);
    }

    /// The directory on disk a folder stands for: as far up from its first
    /// song as the folders between them go by the same names.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn directory_of(&self, folder: &str) -> Option<PathBuf> {
        let entry = self.playlist.iter().find(|entry| order::within(&entry.folder, folder))?;
        let mut directory: &std::path::Path = entry.path.parent()?;
        let inner = entry.folder.strip_prefix(folder)?.split('/').filter(|name| !name.is_empty());
        for name in inner.rev() {
            if directory.file_name().is_some_and(|own| own == name) {
                directory = directory.parent()?;
            }
        }
        // A folder made by hand has no directory of its own: show the song.
        let named = directory.file_name().is_some_and(|own| {
            order::folder_name(folder).starts_with(own.to_string_lossy().as_ref())
        });
        Some(if named { directory.to_path_buf() } else { entry.path.clone() })
    }
}
