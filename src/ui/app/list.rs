//! Editing the playlist: selecting, removing, moving and sorting. The list
//! logic itself is in [`crate::playlist`]; here it meets the player, which
//! has to keep hold of the song playing and whatever is queued behind it.

use std::collections::{BTreeSet, HashSet};

use super::*;
use crate::playlist as order;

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
        let places = order::new_places(&new, self.playlist.len());
        let mut old: Vec<Option<Entry>> = std::mem::take(&mut self.playlist).into_iter().map(Some).collect();
        self.playlist = new.iter().filter_map(|&index| old[index].take()).collect();
        let entries: Vec<(usize, Entry)> =
            old.into_iter().enumerate().filter_map(|(index, entry)| Some((index, entry?))).collect();

        self.history = self.history.iter().filter_map(|&index| places[index]).collect();
        self.selection.follow(&places);
        let mut lost = None;
        if let Some(current) = self.current {
            self.current = places[current];
            if self.current.is_none() {
                lost = Some(current);
                self.unload(cx);
            }
        }
        self.playlist_edited(cx);
        Removal { entries, current: lost }
    }

    fn playlist_edited(&mut self, cx: &mut Context<Self>) {
        self.list_revision += 1;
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
        if self.track.is_some() {
            self.unload(cx);
        }
    }

    /// Puts the last removal back where it was.
    pub(super) fn undo_remove(&mut self, cx: &mut Context<Self>) {
        let Some(removal) = self.undo.pop() else { return };
        // Some may have been added again since.
        let mut back: Vec<(usize, Entry)> = Vec::new();
        for (at, entry) in removal.entries {
            if self.position_of(&entry.path).is_none() {
                back.push((at, entry));
            }
        }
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
        self.apply_order(new, cx);
        // What came back is selected, to show where it went.
        self.selection.clear();
        for &index in places.iter().skip(kept).flatten() {
            self.selection.toggle(index);
        }
        self.info(format!("restored {}", plural(were_at.len(), "module")));
    }

    /// Moves the selection into the gap before `gap`, as dragging does.
    pub(super) fn move_selected_to(&mut self, gap: usize, cx: &mut Context<Self>) {
        if !self.selection.is_empty() {
            self.apply_order(order::move_to(self.playlist.len(), self.selection.indices(), gap), cx);
        }
    }

    pub(super) fn move_selected_by_one(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.selection.is_empty() {
            return;
        }
        self.apply_order(order::move_by_one(self.playlist.len(), self.selection.indices(), down), cx);
        if let Some(cursor) = self.selection.cursor() {
            self.playlist_scroll.scroll_to_item(cursor, ScrollStrategy::Nearest);
        }
    }

    /// Brings the selection up behind the current song, so it plays next.
    /// While shuffling, where order says nothing, it is also noted down.
    pub(super) fn play_selected_next(&mut self, cx: &mut Context<Self>) {
        let mut moving = self.selection.indices().clone();
        if let Some(current) = self.current {
            moving.remove(&current);
        }
        if moving.is_empty() {
            return;
        }
        if self.cfg.config.playback.shuffle {
            self.up_next = moving.iter().map(|&index| self.playlist[index].path.clone()).collect();
        }
        let gap = self.current.map_or(0, |current| current + 1);
        let count = moving.len();
        self.apply_order(order::move_to(self.playlist.len(), &moving, gap), cx);
        self.info(format!("playing {} next", plural(count, "module")));
    }

    pub(super) fn sort_playlist(&mut self, key: SortKey, cx: &mut Context<Self>) {
        let mut new: order::Order = (0..self.playlist.len()).collect();
        new.sort_by(|&a, &b| compare(key, &self.playlist[a], &self.playlist[b]));
        self.apply_order(new, cx);
    }

    pub(super) fn reverse_playlist(&mut self, cx: &mut Context<Self>) {
        let new = (0..self.playlist.len()).rev().collect();
        self.apply_order(new, cx);
    }

    /// Shuffles the list itself, unlike shuffle play, which leaves it be.
    pub(super) fn shuffle_playlist(&mut self, cx: &mut Context<Self>) {
        let mut new: order::Order = (0..self.playlist.len()).collect();
        for last in (1..new.len()).rev() {
            let pick = (self.next_random() % (last as u64 + 1)) as usize;
            new.swap(last, pick);
        }
        self.apply_order(new, cx);
    }

    /// Removes entries whose file is byte for byte another's.
    pub(super) fn remove_duplicates(&mut self, cx: &mut Context<Self>) {
        let mut paths: Vec<PathBuf> = self.playlist.iter().map(|entry| entry.path.clone()).collect();
        // The first of each set is kept: let that be the current song.
        if let Some(current) = self.current.filter(|&current| current < paths.len()) {
            paths[..=current].rotate_right(1);
        }
        self.remove_found(cx, "duplicate", move || track::duplicates(&paths));
    }

    pub(super) fn remove_missing(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.playlist.iter().map(|entry| entry.path.clone()).collect();
        self.remove_found(cx, "missing file", move || {
            paths.into_iter().filter(|path| track::is_missing(path)).collect()
        });
    }

    /// Looks for entries to remove off the interface's thread.
    fn remove_found(
        &mut self,
        cx: &mut Context<Self>,
        what: &'static str,
        find: impl FnOnce() -> Vec<PathBuf> + Send + 'static,
    ) {
        cx.spawn(async move |this, cx| {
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
        self.selection.only(current);
        self.playlist_scroll.scroll_to_item(current, ScrollStrategy::Center);
        window.focus(&self.playlist_focus, cx);
        cx.notify();
    }

    /// An arrow or Home/End in the playlist.
    pub(super) fn step_selection(&mut self, by: isize, extend: bool, cx: &mut Context<Self>) {
        if self.playlist.is_empty() {
            cx.propagate();
            return;
        }
        self.selection.step(by, extend, self.playlist.len(), self.current);
        if let Some(cursor) = self.selection.cursor() {
            self.playlist_scroll.scroll_to_item(cursor, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// The entry Enter plays.
    pub(super) fn chosen_entry(&self) -> Option<usize> {
        let cursor = self.selection.cursor().filter(|&cursor| self.selection.contains(cursor));
        cursor.or_else(|| self.selection.indices().first().copied())
    }
}
