//! Editing the playlist: selecting, removing, moving and sorting. The list
//! logic itself is in [`crate::playlist`]; here it meets the player, which
//! has to keep hold of the song playing and whatever is queued behind it.

use std::collections::{BTreeSet, HashSet};

use super::*;
/// How many removals can be undone.
const UNDOS: usize = 20;

/// Entries taken out of the playlist, so they can be put back.
pub(super) struct Removal {
    /// Each with the index it had, in ascending order.
    entries: Vec<(usize, Entry)>,
    /// The index the current song had, if it was among them.
    current: Option<usize>,
}

/// What the playlist can be sorted by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SortKey {
    Title,
    Filename,
    Format,
    Length,
}

impl SortKey {
    pub(super) const ALL: [SortKey; 4] = [SortKey::Title, SortKey::Filename, SortKey::Format, SortKey::Length];

    pub(super) fn label(self) -> &'static str {
        match self {
            SortKey::Title => "Sort by Title",
            SortKey::Filename => "Sort by Filename",
            SortKey::Format => "Sort by Format",
            SortKey::Length => "Sort by Length",
        }
    }
}

fn compare(key: SortKey, a: &Entry, b: &Entry) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // As people count: "song 2" before "song 10", capitals or not.
    let text = |a: &str, b: &str| alphanumeric_sort::compare_str(a.to_lowercase(), b.to_lowercase());
    // Songs not yet read have no format or length: they go last.
    let probed = |by: fn(&Probe, &Probe) -> Ordering| match (&a.probe, &b.probe) {
        (Some(a), Some(b)) => by(a, b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    };
    match key {
        SortKey::Title => text(a.title(), b.title()),
        SortKey::Filename => text(&a.name, &b.name),
        SortKey::Format => probed(|a, b| a.format.cmp(&b.format)).then_with(|| text(a.title(), b.title())),
        SortKey::Length => probed(|a, b| a.duration.total_cmp(&b.duration)),
    }
}

fn plural(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

impl Traqueur {
    pub(super) fn position_of(&self, path: &std::path::Path) -> Option<usize> {
        self.playlist.iter().position(|entry| entry.path == path)
    }

    /// Rearranges the playlist (see [`order::Order`]) and returns what was
    /// left out. The current song stays current wherever it lands, the
    /// selection and history go with their entries, and what automix has
    /// queued is brought up to date.
    fn apply_order(&mut self, new: order::Order, cx: &mut Context<Self>) -> Removal {
        let removal = self.rearrange(new, cx);
        self.playlist_edited(cx);
        removal
    }

    /// [`Self::apply_order`] without what follows an edit, for edits of
    /// several steps.
    pub(super) fn rearrange(&mut self, new: order::Order, cx: &mut Context<Self>) -> Removal {
        let places = order::new_places(&new, self.playlist.len());
        let mut old: Vec<Option<Entry>> = std::mem::take(&mut self.playlist).into_iter().map(Some).collect();
        self.playlist = new.iter().filter_map(|&index| old[index].take()).collect();
        let entries: Vec<(usize, Entry)> =
            old.into_iter().enumerate().filter_map(|(index, entry)| Some((index, entry?))).collect();

        self.history = self.history.iter().filter_map(|&index| places[index]).collect();
        self.selection.follow(&places);
        // The cursor may be somewhere else now.
        self.pointed = None;
        let mut lost = None;
        if let Some(current) = self.current {
            self.current = places[current];
            if self.current.is_none() {
                lost = Some(current);
                self.unload(cx);
            }
        }
        Removal { entries, current: lost }
    }

    /// Brings together the entries of any folder that has come apart, and
    /// makes the rows again: after entries have been added or given other
    /// folders.
    pub(super) fn settle(&mut self, cx: &mut Context<Self>) {
        let new = order::tidy(&self.folders());
        if new.iter().enumerate().any(|(place, &index)| place != index) {
            self.rearrange(new, cx);
        }
        self.list_changed();
    }

    /// The folder of each entry.
    pub(super) fn folders(&self) -> Vec<SharedString> {
        self.playlist.iter().map(|entry| entry.folder.clone()).collect()
    }

    /// Call after changing what is where, or what is collapsed.
    pub(super) fn list_changed(&mut self) {
        self.list_revision += 1;
        let folders: Vec<&str> = self.playlist.iter().map(|entry| entry.folder.as_ref()).collect();
        self.rows = order::rows(&folders, &self.collapsed);
    }

    pub(super) fn playlist_edited(&mut self, cx: &mut Context<Self>) {
        self.list_changed();
        self.save_session();
        self.refresh_automix(cx);
        cx.notify();
    }

    pub(super) fn remove_entries(&mut self, remove: &BTreeSet<usize>, cx: &mut Context<Self>) {
        if remove.iter().all(|&index| index >= self.playlist.len()) {
            return;
        }
        let removal = self.apply_order(order::without(self.playlist.len(), remove), cx);
        let count = removal.entries.len();
        self.undo.push(removal);
        if self.undo.len() > UNDOS {
            self.undo.remove(0);
        }
        self.info(format!("removed {} ({} to undo)", plural(count, "module"), mod_key!("-z")));
    }

    pub(super) fn remove_selected(&mut self, cx: &mut Context<Self>) {
        self.remove_entries(&self.selection.indices().clone(), cx);
    }

    /// Removes everything but the selection.
    pub(super) fn keep_selected(&mut self, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        let others = (0..self.playlist.len()).filter(|&index| !self.selection.contains(index)).collect();
        self.remove_entries(&others, cx);
    }

    pub(super) fn clear_playlist(&mut self, cx: &mut Context<Self>) {
        self.remove_entries(&(0..self.playlist.len()).collect(), cx);
        self.up_next.clear();
        if self.track.is_some() {
            self.unload(cx);
        }
    }

    /// Puts the last removal back where it was.
    pub(super) fn undo_remove(&mut self, cx: &mut Context<Self>) {
        let Some(removal) = self.undo.pop() else { return };
        // Some may have been added again since.
        let mut back: Vec<(usize, Entry)> = Vec::new();
        let have: HashSet<&PathBuf> = self.playlist.iter().map(|entry| &entry.path).collect();
        for (at, entry) in removal.entries {
            if !have.contains(&entry.path) {
                back.push((at, entry));
            }
        }
        // Titles still being read at the time came to nothing.
        let unread = back.iter().filter(|(_, entry)| entry.probe.is_none() && !entry.failed).map(|(_, entry)| entry.path.clone());
        let unread: Vec<PathBuf> = unread.collect();
        let kept = self.playlist.len();
        let were_at: Vec<usize> = back.iter().map(|(at, _)| *at).collect();
        let current = removal.current.and_then(|current| were_at.iter().position(|&at| at == current));
        self.playlist.extend(back.into_iter().map(|(_, entry)| entry));
        let new = order::restore(kept, &were_at);
        let places = order::new_places(&new, self.playlist.len());
        // The song that was playing has been unloaded; it is current again
        // unless something else has started since.
        if self.current.is_none() {
            self.current = current.map(|at| kept + at);
        }
        self.rearrange(new, cx);
        // What came back is selected, to show where it went.
        self.selection.clear();
        for &index in places.iter().skip(kept).flatten() {
            self.selection.toggle(index);
        }
        // The folders may have changed since the removal.
        self.settle(cx);
        self.playlist_edited(cx);
        self.info(format!("restored {}", plural(were_at.len(), "module")));
        self.probe_entries(unread, cx);
    }

    /// Moves the selection to where it was dragged, into the folder there.
    pub(super) fn move_selected_to(&mut self, to: &Landing, cx: &mut Context<Self>) {
        let moving = self.selection.indices().clone();
        if moving.is_empty() {
            return;
        }
        for &index in &moving {
            if let Some(entry) = self.playlist.get_mut(index) {
                entry.folder = to.folder.clone().into();
            }
        }
        self.rearrange(order::move_to(self.playlist.len(), &moving, to.gap), cx);
        self.settle(cx);
        self.playlist_edited(cx);
    }

    /// Rearranges each folder's songs among themselves, as `arrange` says of
    /// the selected ones (given by their places in the folder).
    fn arrange_selected(
        &mut self,
        cx: &mut Context<Self>,
        arrange: impl Fn(usize, &BTreeSet<usize>) -> order::Order,
    ) {
        if self.selection.is_empty() {
            return;
        }
        let new = order::within_folders(&self.folders(), |group| {
            let chosen = (0..group.len()).filter(|&at| self.selection.contains(group[at])).collect();
            arrange(group.len(), &chosen).into_iter().map(|at| group[at]).collect()
        });
        self.apply_order(new, cx);
    }

    /// To the top or the bottom of the folder each selected song is in.
    pub(super) fn move_selected_to_end(&mut self, end: bool, cx: &mut Context<Self>) {
        self.arrange_selected(cx, |len, chosen| order::move_to(len, chosen, if end { len } else { 0 }));
    }

    pub(super) fn move_selected_by_one(&mut self, down: bool, cx: &mut Context<Self>) {
        self.arrange_selected(cx, |len, chosen| order::move_by_one(len, chosen, down));
        if let Some(cursor) = self.selection.cursor() {
            self.scroll_to_entry(cursor, ScrollStrategy::Nearest);
        }
    }

    /// Brings the selection up behind the current song, so it plays next.
    /// Songs from other folders stay in them and are noted down instead, as
    /// all are while shuffling, where order says nothing.
    pub(super) fn play_selected_next(&mut self, cx: &mut Context<Self>) {
        let mut moving = self.selection.indices().clone();
        if let Some(current) = self.current {
            moving.remove(&current);
        }
        if moving.is_empty() {
            return;
        }
        let folder = |index: usize| self.playlist.get(index).map(|entry| &entry.folder);
        let home = self.current.and_then(folder);
        let movable = moving.iter().all(|&index| home.is_some_and(|home| folder(index) == Some(home)));
        // Songs already noted down would still come first: join them.
        let noted = !movable || self.cfg.config.playback.shuffle || self.queued().is_some();
        self.up_next = if noted {
            let chosen: Vec<PathBuf> = moving.iter().map(|&index| self.playlist[index].path.clone()).collect();
            let before = self.up_next.iter().filter(|path| !chosen.contains(path)).cloned();
            chosen.iter().cloned().chain(before).collect()
        } else {
            Vec::new()
        };
        let count = moving.len();
        if movable {
            let gap = self.current.map_or(0, |current| current + 1);
            self.apply_order(order::move_to(self.playlist.len(), &moving, gap), cx);
        } else {
            self.refresh_automix(cx);
        }
        self.info(format!("playing {} next", plural(count, "module")));
    }

    pub(super) fn sort_playlist(&mut self, key: SortKey, cx: &mut Context<Self>) {
        let new = order::within_folders(&self.folders(), |group| {
            let mut group = group.to_vec();
            group.sort_by(|&a, &b| compare(key, &self.playlist[a], &self.playlist[b]));
            group
        });
        self.apply_order(new, cx);
    }

    pub(super) fn reverse_playlist(&mut self, cx: &mut Context<Self>) {
        let new = order::within_folders(&self.folders(), |group| group.iter().rev().copied().collect());
        self.apply_order(new, cx);
    }

    /// Shuffles the list itself, unlike shuffle play, which leaves it be.
    pub(super) fn shuffle_playlist(&mut self, cx: &mut Context<Self>) {
        let new = order::within_folders(&self.folders(), |group| {
            let mut group = group.to_vec();
            for last in (1..group.len()).rev() {
                let pick = (self.next_random() % (last as u64 + 1)) as usize;
                group.swap(last, pick);
            }
            group
        });
        self.apply_order(new, cx);
    }

    /// Removes entries whose file is byte for byte another's.
    pub(super) fn remove_duplicates(&mut self, cx: &mut Context<Self>) {
        let mut paths: Vec<PathBuf> = self.playlist.iter().map(|entry| entry.path.clone()).collect();
        // The first of each set is kept: let that be the current song.
        if let Some(current) = self.current.filter(|&current| current < paths.len()) {
            paths[..=current].rotate_right(1);
        }
        // A browser's files have to be read here, ahead of the looking.
        #[cfg(target_family = "wasm")]
        let wanted = track::same_length(&paths);
        #[cfg(not(target_family = "wasm"))]
        let wanted = Vec::new();
        self.remove_found(cx, "duplicate", wanted, move || track::duplicates(&paths));
    }

    pub(super) fn remove_missing(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.playlist.iter().map(|entry| entry.path.clone()).collect();
        self.remove_found(cx, "missing file", Vec::new(), move || {
            paths.into_iter().filter(|path| track::is_missing(path)).collect()
        });
    }

    /// Looks for entries to remove off the interface's thread.
    fn remove_found(
        &mut self,
        cx: &mut Context<Self>,
        what: &'static str,
        wanted: Vec<PathBuf>,
        find: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            #[cfg(target_family = "wasm")]
            let mut bytes = Vec::new();
            #[cfg(target_family = "wasm")]
            for path in &wanted {
                bytes.push(crate::web::fetch(path).await);
            }
            #[cfg(not(target_family = "wasm"))]
            drop(wanted);
            let found = cx.background_executor().spawn(async move { find() }).await;
            this.update(cx, |this, cx| {
                // The list may have changed meanwhile: go by path. And the
                // song playing stays, whatever has become of its file.
                let found: HashSet<PathBuf> = found.into_iter().collect();
                let playing = this.track.as_ref().and(this.current);
                let remove: BTreeSet<usize> = (0..this.playlist.len())
                    .filter(|&index| Some(index) != playing && found.contains(&this.playlist[index].path))
                    .collect();
                if remove.is_empty() {
                    this.info(format!("no {what}s to remove"));
                } else {
                    this.remove_entries(&remove, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Selects one entry and brings it into view, with the keys following.
    pub(super) fn show_in_playlist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = self.current else { return };
        if !self.cfg.config.ui.sidebar {
            self.cfg.config.ui.sidebar = true;
            self.config_changed(cx);
        }
        self.expand_to(current);
        self.selection.only(current);
        self.scroll_to_entry(current, ScrollStrategy::Center);
        window.focus(&self.playlist_focus, cx);
        cx.notify();
    }

    /// An arrow or Home/End in the playlist.
    pub(super) fn step_selection(&mut self, by: isize, extend: bool, cx: &mut Context<Self>) {
        if self.playlist.is_empty() {
            cx.propagate();
            return;
        }
        let shown: Vec<usize> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Entry { index, .. } => Some(*index),
                Row::Folder { .. } => None,
            })
            .collect();
        self.pointed = None;
        self.selection.step(by, extend, &shown, self.current);
        if let Some(cursor) = self.selection.cursor() {
            self.scroll_to_entry(cursor, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// The entry Enter plays.
    pub(super) fn chosen_entry(&self) -> Option<usize> {
        let cursor = self.selection.cursor().filter(|&cursor| self.selection.contains(cursor));
        cursor.or_else(|| self.selection.indices().first().copied())
    }
}
