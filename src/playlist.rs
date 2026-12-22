//! The playlist's list logic, apart from the interface: which entries are
//! selected, and how edits rearrange them.
//!
//! Every edit is described as an [`Order`]: for each place in the new list,
//! the old index of the entry that goes there. Removing, moving and sorting
//! all come to that, so whatever else refers to entries by index (the song
//! playing, the selection, the shuffle history) is brought up to date in one
//! way, with [`new_places`].
//!
//! The list is also a tree of folders, but only in the reading of it: each
//! entry names the folder it is in (`chiptunes/xm`, empty at the top), and
//! the entries of a folder, those of its subfolders included, sit together in
//! the flat list. So the order to play in is still just the list's, and
//! [`rows`] makes the tree out of it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

/// For each new place, the old index of the entry that goes there. Entries
/// left out are removed.
pub type Order = Vec<usize>;

/// Where each of `len` old entries ended up, `None` for those removed.
pub fn new_places(order: &[usize], len: usize) -> Vec<Option<usize>> {
    let mut places = vec![None; len];
    for (new, &old) in order.iter().enumerate() {
        places[old] = Some(new);
    }
    places
}

/// The list without the entries in `remove`.
pub fn without(len: usize, remove: &BTreeSet<usize>) -> Order {
    (0..len).filter(|index| !remove.contains(index)).collect()
}

/// Gathers the entries in `moving`, in their present order, into the gap
/// before old index `gap` (`len` for the end).
pub fn move_to(len: usize, moving: &BTreeSet<usize>, gap: usize) -> Order {
    let gap = gap.min(len);
    let stays = |index: &usize| !moving.contains(index);
    let mut order: Order = (0..gap).filter(stays).collect();
    order.extend(moving.iter().copied().filter(|&index| index < len));
    order.extend((gap..len).filter(stays));
    order
}

/// Moves each entry in `moving` one place up or down. Those already against
/// that end of the list, or against others that are, stay put.
pub fn move_by_one(len: usize, moving: &BTreeSet<usize>, down: bool) -> Order {
    let mut order: Order = (0..len).collect();
    let step = |order: &mut Order, at: usize, to: usize| {
        if moving.contains(&order[at]) && !moving.contains(&order[to]) {
            order.swap(at, to);
        }
    };
    if down {
        for at in (0..len.saturating_sub(1)).rev() {
            step(&mut order, at, at + 1);
        }
    } else {
        for at in 1..len {
            step(&mut order, at, at - 1);
        }
    }
    order
}

/// Puts removed entries back. They are taken to have been appended to the
/// `len` entries there now, and `were_at` gives where each used to be, in
/// ascending order.
pub fn restore(len: usize, were_at: &[usize]) -> Order {
    let mut order: Order = (0..len).collect();
    for (k, &at) in were_at.iter().enumerate() {
        order.insert(at.min(order.len()), len + k);
    }
    order
}

/// A line of the playlist as it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Folder {
        path: String,
        name: String,
        depth: usize,
        /// The entries in it, those of its subfolders included.
        songs: Range<usize>,
        collapsed: bool,
    },
    Entry {
        index: usize,
        depth: usize,
    },
}

impl Row {
    pub fn depth(&self) -> usize {
        match self {
            Row::Folder { depth, .. } | Row::Entry { depth, .. } => *depth,
        }
    }
}

/// Whether `folder` is `outer` or somewhere inside it.
pub fn within(folder: &str, outer: &str) -> bool {
    outer.is_empty()
        || folder.strip_prefix(outer).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The folder and all those around it, the outermost first.
pub fn lineage(folder: &str) -> impl Iterator<Item = &str> {
    let outer = folder.match_indices('/').map(|(at, _)| &folder[..at]);
    outer.chain((!folder.is_empty()).then_some(folder))
}

pub fn parent(folder: &str) -> &str {
    folder.rsplit_once('/').map_or("", |(parent, _)| parent)
}

pub fn folder_name(folder: &str) -> &str {
    folder.rsplit_once('/').map_or(folder, |(_, name)| name)
}

pub fn join(outer: &str, inner: &str) -> String {
    match (outer.is_empty(), inner.is_empty()) {
        (true, _) => inner.to_string(),
        (_, true) => outer.to_string(),
        _ => format!("{outer}/{inner}"),
    }
}

/// A folder path from outside, made fit to use: no empty names.
pub fn clean(folder: &str) -> String {
    folder.split('/').filter(|name| !name.is_empty()).collect::<Vec<_>>().join("/")
}

/// The lines to show, given each entry's folder. Nothing inside a collapsed
/// folder gets a line.
pub fn rows<S: AsRef<str>>(folders: &[S], collapsed: &BTreeSet<String>) -> Vec<Row> {
    struct Open<'a> {
        path: &'a str,
        row: Option<usize>,
        /// Whether what is inside goes unshown.
        hides: bool,
    }
    fn close(rows: &mut [Row], open: Open, end: usize) {
        if let Some(Row::Folder { songs, .. }) = open.row.and_then(|row| rows.get_mut(row)) {
            songs.end = end;
        }
    }
    let mut rows = Vec::new();
    let mut open: Vec<Open> = Vec::new();
    for (index, folder) in folders.iter().enumerate() {
        let folder = folder.as_ref();
        while open.last().is_some_and(|top| !within(folder, top.path)) {
            if let Some(top) = open.pop() {
                close(&mut rows, top, index);
            }
        }
        for path in lineage(folder).skip(open.len()) {
            let hidden = open.last().is_some_and(|top| top.hides);
            let shut = collapsed.contains(path);
            let row = (!hidden).then_some(rows.len());
            if !hidden {
                rows.push(Row::Folder {
                    path: path.to_string(),
                    name: folder_name(path).to_string(),
                    depth: open.len(),
                    songs: index..index,
                    collapsed: shut,
                });
            }
            open.push(Open { path, row, hides: hidden || shut });
        }
        if !open.last().is_some_and(|top| top.hides) {
            rows.push(Row::Entry { index, depth: open.len() });
        }
    }
    while let Some(top) = open.pop() {
        close(&mut rows, top, folders.len());
    }
    rows
}

/// Brings the entries of each folder together. A folder stands where its
/// first entry is, and otherwise nothing changes places.
pub fn tidy<S: AsRef<str>>(folders: &[S]) -> Order {
    let mut first: HashMap<&str, usize> = HashMap::new();
    // Where each entry belongs: by where its outermost folder starts, then
    // the next one in, and so on down to the entry itself.
    let keys: Vec<Vec<usize>> = folders
        .iter()
        .enumerate()
        .map(|(index, folder)| {
            let outer = lineage(folder.as_ref()).map(|path| *first.entry(path).or_insert(index));
            outer.chain([index]).collect()
        })
        .collect();
    let mut order: Order = (0..folders.len()).collect();
    order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
    order
}

/// Rearranges the songs of each folder among the places they already have,
/// so that no folder moves. `arrange` is given one folder's entries (not its
/// subfolders') and returns them in their new order.
pub fn within_folders<S: AsRef<str>>(folders: &[S], mut arrange: impl FnMut(&[usize]) -> Vec<usize>) -> Order {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut known: HashMap<&str, usize> = HashMap::new();
    for (index, folder) in folders.iter().enumerate() {
        let group = *known.entry(folder.as_ref()).or_insert(groups.len());
        if group == groups.len() {
            groups.push(Vec::new());
        }
        groups[group].push(index);
    }
    let mut order: Order = (0..folders.len()).collect();
    for group in groups {
        for (&place, entry) in group.iter().zip(arrange(&group)) {
            order[place] = entry;
        }
    }
    order
}

/// Where something dragged would be put down.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Landing {
    /// Before this entry (the number of entries for the end).
    pub gap: usize,
    pub folder: String,
    pub depth: usize,
    /// The row the line showing the place is drawn above.
    pub line: usize,
    /// The folder's own row, when it is being dropped onto.
    pub into: Option<usize>,
}

/// Where a drop on `row` lands, `down` being how far down the row the pointer
/// is, from 0 to 1. A song's row puts things before or after it, in its
/// folder. A folder's row puts them in it, at its end, except near its top
/// edge, which is before the folder. Past the last row is the end of the top
/// level.
pub fn landing(rows: &[Row], entries: usize, row: usize, down: f32) -> Landing {
    match rows.get(row) {
        None => Landing { gap: entries, folder: String::new(), depth: 0, line: rows.len(), into: None },
        Some(Row::Entry { index, depth }) => {
            // The folder is that of the nearest row further out.
            let folder = rows[..row].iter().rev().find_map(|above| match above {
                Row::Folder { path, depth: outer, .. } if outer < depth => Some(path.clone()),
                _ => None,
            });
            let lower = usize::from(down > 0.5);
            Landing {
                gap: index + lower,
                folder: folder.unwrap_or_default(),
                depth: *depth,
                line: row + lower,
                into: None,
            }
        }
        Some(Row::Folder { path, depth, songs, .. }) => {
            if down < 0.25 {
                let folder = parent(path).to_string();
                Landing { gap: songs.start, folder, depth: *depth, line: row, into: None }
            } else {
                let after = rows[row + 1..].iter().position(|below| below.depth() <= *depth);
                Landing {
                    gap: songs.end,
                    folder: path.clone(),
                    depth: depth + 1,
                    line: after.map_or(rows.len(), |after| row + 1 + after),
                    into: Some(row),
                }
            }
        }
    }
}

/// `name`, or `name (2)` and so on until one is not `taken`.
fn unused(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut candidate = name.to_string();
    let mut number = 1;
    while taken(&candidate) {
        number += 1;
        candidate = format!("{name} ({number})");
    }
    candidate
}

/// Every folder there is, but for `except` and what is inside it.
fn others<'a, S: AsRef<str>>(folders: &'a [S], except: &str) -> HashSet<&'a str> {
    folders
        .iter()
        .map(AsRef::as_ref)
        .filter(|folder| !within(folder, except))
        .flat_map(lineage)
        .collect()
}

/// The path `folder` takes on being moved into `to`, with a number if some
/// other folder there has its name. `None` for a move into itself.
pub fn moved_folder<S: AsRef<str>>(folders: &[S], folder: &str, to: &str) -> Option<String> {
    if within(to, folder) {
        return None;
    }
    let taken = others(folders, folder);
    let name = unused(folder_name(folder), |name| taken.contains(join(to, name).as_str()));
    Some(join(to, &name))
}

/// The entry folders after removing the level `folder`: its songs and
/// subfolders move out into the folder around it. Also returns the new path
/// of each of those subfolders, after the old one.
pub fn ungrouped<S: AsRef<str>>(folders: &[S], folder: &str) -> (Vec<String>, Vec<(String, String)>) {
    let outer = parent(folder);
    let inner = |path: &str| {
        let rest = path.strip_prefix(folder)?.strip_prefix('/')?;
        Some(rest.split('/').next().unwrap_or(rest).to_string())
    };
    let mut children: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for path in folders {
        if let Some(child) = inner(path.as_ref()).filter(|child| seen.insert(child.clone())) {
            children.push(child);
        }
    }
    let mut taken: HashSet<String> = others(folders, folder).into_iter().map(str::to_string).collect();
    let renames: Vec<(String, String)> = children
        .iter()
        .map(|child| {
            let name = unused(child, |name| taken.contains(&join(outer, name)));
            let new = join(outer, &name);
            taken.insert(new.clone());
            (join(folder, child), new)
        })
        .collect();
    let folders = folders
        .iter()
        .map(|path| {
            let path = path.as_ref();
            if path == folder {
                return outer.to_string();
            }
            let renamed = renames.iter().find_map(|(old, new)| renamed(path, old, new));
            renamed.unwrap_or_else(|| path.to_string())
        })
        .collect();
    (folders, renames)
}

/// `path` with the folder `old` it is in renamed `new`; `None` if it is not
/// in `old`.
pub fn renamed(path: &str, old: &str, new: &str) -> Option<String> {
    within(path, old).then(|| format!("{new}{}", &path[old.len()..]))
}

/// The names of the directories leading from `root` to the one `file` is in,
/// as a folder path. `None` if the file is not under `root`.
fn below(root: &Path, file: &Path) -> Option<String> {
    let rest = file.parent()?.strip_prefix(root).ok()?;
    let names: Vec<_> = rest.iter().map(|name| name.to_string_lossy()).collect();
    Some(names.join("/"))
}

/// The folder for the songs of the directory `root`, which is being added,
/// given where the entries already there come from and which folder each is
/// in. The same directory added before keeps its folder; another of the same
/// name gets a number.
pub fn folder_for<'a>(
    entries: impl Iterator<Item = (&'a Path, &'a str)>,
    root: &Path,
) -> String {
    let Some(name) = root.file_name().map(|name| name.to_string_lossy().into_owned()) else {
        return String::new();
    };
    let numbered = |folder: &str| {
        let number = folder.strip_prefix(&name).and_then(|rest| rest.strip_prefix(" (")?.strip_suffix(')'));
        folder == name || number.is_some_and(|number| number.parse::<u32>().is_ok())
    };
    let mut taken = HashSet::new();
    for (path, folder) in entries {
        taken.extend(lineage(folder).next());
        let Some(inner) = below(root, path) else { continue };
        let outer = if inner.is_empty() {
            Some(folder)
        } else {
            folder.strip_suffix(&inner).and_then(|outer| outer.strip_suffix('/'))
        };
        if let Some(outer) = outer.filter(|outer| numbered(folder_name(outer))) {
            return outer.to_string();
        }
    }
    unused(&name, |name| taken.contains(name))
}

/// The folder of a song found at `file` under the directory `root`, whose
/// own folder is `top`.
pub fn folder_under(top: &str, root: &Path, file: &Path) -> String {
    join(top, &below(root, file).unwrap_or_default())
}

/// A folder for each file, named after the directory it is in. Directories
/// that share a name are told apart by number.
pub fn by_directory<'a>(files: impl Iterator<Item = &'a Path>) -> Vec<String> {
    let mut folders: HashMap<&Path, String> = HashMap::new();
    let mut taken = HashSet::new();
    files
        .map(|file| {
            let Some(directory) = file.parent() else { return String::new() };
            folders
                .entry(directory)
                .or_insert_with(|| {
                    let Some(name) = directory.file_name() else { return String::new() };
                    let folder = unused(&name.to_string_lossy(), |name| taken.contains(name));
                    taken.insert(folder.clone());
                    folder
                })
                .clone()
        })
        .collect()
}

/// The selected entries, the one a shift-click extends from, and the one the
/// arrow keys move.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Selection {
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    cursor: Option<usize>,
}

impl Selection {
    pub fn contains(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    pub fn indices(&self) -> &BTreeSet<usize> {
        &self.selected
    }

    pub fn len(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn cursor(&self) -> Option<usize> {
        self.cursor
    }

    pub fn clear(&mut self) {
        *self = Selection::default();
    }

    /// A plain click.
    pub fn only(&mut self, index: usize) {
        self.selected = BTreeSet::from([index]);
        self.anchor = Some(index);
        self.cursor = Some(index);
    }

    /// A right-click: an entry outside the selection is selected alone; one
    /// inside it leaves the selection be and takes the cursor.
    pub fn point_at(&mut self, index: usize) {
        if self.selected.contains(&index) {
            self.cursor = Some(index);
        } else {
            self.only(index);
        }
    }

    /// A command-click (control-click off the Mac).
    pub fn toggle(&mut self, index: usize) {
        if !self.selected.remove(&index) {
            self.selected.insert(index);
        }
        self.anchor = Some(index);
        self.cursor = Some(index);
    }

    /// A shift-click: everything from the anchor to `index`, in place of the
    /// selection or, with `add`, as well as it. The anchor stays, so the next
    /// shift-click redraws the range from the same end.
    pub fn extend(&mut self, index: usize, add: bool) {
        let anchor = *self.anchor.get_or_insert(index);
        if !add {
            self.selected.clear();
        }
        self.selected.extend(anchor.min(index)..=anchor.max(index));
        self.cursor = Some(index);
    }

    /// A click on a folder: its songs in place of the selection or, with
    /// `add`, as well as it.
    pub fn range(&mut self, songs: Range<usize>, add: bool) {
        if !add {
            self.selected.clear();
        }
        self.anchor = Some(songs.start);
        self.cursor = Some(songs.start);
        self.selected.extend(songs);
    }

    pub fn all(&mut self, len: usize) {
        self.selected = (0..len).collect();
        self.anchor = self.anchor.or((len > 0).then_some(0));
        self.cursor = self.cursor.or(self.anchor);
    }

    /// An arrow key: moves the cursor `by` places among the entries `shown`
    /// (ascending; those in collapsed folders are left out), taking the
    /// selection with it or, with `extend`, stretching it from the anchor.
    /// With nothing selected it first selects the cursor's entry, or
    /// `fallback`'s.
    pub fn step(&mut self, by: isize, extend: bool, shown: &[usize], fallback: Option<usize>) {
        let Some(last) = shown.len().checked_sub(1) else { return };
        if self.selected.is_empty() {
            let start = self.cursor.or(fallback).map(|start| shown.partition_point(|&index| index < start));
            let start = start.unwrap_or(if by < 0 { last } else { 0 });
            self.only(shown[start.min(last)]);
            return;
        }
        let from = self.cursor.or_else(|| self.selected.first().copied()).unwrap_or(0);
        let at = match shown.binary_search(&from) {
            Ok(at) => at,
            // The cursor is out of sight, between two entries: the first step
            // down is onto the one after it.
            Err(after) if by > 0 => after.wrapping_sub(1),
            Err(after) => after,
        };
        let to = match at.checked_add_signed(by) {
            Some(to) => to.min(last),
            None if by > 0 => (at.wrapping_add(by as usize)).min(last),
            None => 0,
        };
        if extend { self.extend(shown[to], false) } else { self.only(shown[to]) }
    }

    /// Follows the entries through an edit (see [`new_places`]).
    pub fn follow(&mut self, places: &[Option<usize>]) {
        let place = |index: usize| places.get(index).copied().flatten();
        self.selected = self.selected.iter().filter_map(|&index| place(index)).collect();
        self.anchor = self.anchor.and_then(place);
        self.cursor = self.cursor.and_then(place);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(indices: &[usize]) -> BTreeSet<usize> {
        indices.iter().copied().collect()
    }

    fn selected(selection: &Selection) -> Vec<usize> {
        selection.indices().iter().copied().collect()
    }

    #[test]
    fn clicks_select_toggle_and_extend() {
        let mut selection = Selection::default();
        selection.only(2);
        selection.toggle(5);
        assert_eq!(selected(&selection), [2, 5]);
        selection.toggle(5);
        assert_eq!(selected(&selection), [2]);
        // The anchor is where the last command-click was, selected or not.
        selection.extend(7, false);
        assert_eq!(selected(&selection), [5, 6, 7]);
        selection.extend(3, false);
        assert_eq!(selected(&selection), [3, 4, 5]);
        selection.toggle(9);
        selection.extend(8, true);
        assert_eq!(selected(&selection), [3, 4, 5, 8, 9]);
        selection.only(1);
        assert_eq!(selected(&selection), [1]);
    }

    #[test]
    fn right_clicks_keep_a_selection_they_land_in() {
        let mut selection = Selection::default();
        selection.only(1);
        selection.extend(3, false);
        selection.point_at(2);
        assert_eq!((selected(&selection), selection.cursor()), (vec![1, 2, 3], Some(2)));
        selection.point_at(5);
        assert_eq!(selected(&selection), [5]);
    }

    #[test]
    fn a_first_shift_click_selects_one() {
        let mut selection = Selection::default();
        selection.extend(4, false);
        assert_eq!(selected(&selection), [4]);
    }

    #[test]
    fn arrows_move_and_extend() {
        let mut selection = Selection::default();
        let five = [0, 1, 2, 3, 4];
        selection.step(1, false, &five, Some(3));
        assert_eq!(selected(&selection), [3]);
        selection.step(1, true, &five, None);
        selection.step(1, true, &five, None);
        assert_eq!(selected(&selection), [3, 4]);
        selection.step(-1, true, &five, None);
        selection.step(-1, true, &five, None);
        assert_eq!(selected(&selection), [2, 3]);
        selection.step(-100, false, &five, None);
        assert_eq!(selected(&selection), [0]);
        selection.clear();
        selection.step(-1, false, &five, None);
        assert_eq!(selected(&selection), [4]);
        selection.step(1, false, &[], None);
    }

    #[test]
    fn scattered_entries_move_up_and_down() {
        let moving = set(&[1, 3, 4]);
        assert_eq!(move_by_one(6, &moving, false), [1, 0, 3, 4, 2, 5]);
        assert_eq!(move_by_one(6, &moving, true), [0, 2, 1, 5, 3, 4]);
        // Against an end they stay, and those behind them close up.
        assert_eq!(move_by_one(4, &set(&[0, 2]), false), [0, 2, 1, 3]);
        assert_eq!(move_by_one(4, &set(&[1, 3]), true), [0, 2, 1, 3]);
        assert_eq!(move_by_one(3, &set(&[0, 1, 2]), true), [0, 1, 2]);
        assert_eq!(move_by_one(0, &set(&[]), true), Order::new());
    }

    #[test]
    fn dragging_gathers_the_selection_at_the_gap() {
        let moving = set(&[1, 4]);
        assert_eq!(move_to(6, &moving, 0), [1, 4, 0, 2, 3, 5]);
        assert_eq!(move_to(6, &moving, 3), [0, 2, 1, 4, 3, 5]);
        // A gap inside or beside the dragged entries is where they gather.
        assert_eq!(move_to(6, &moving, 4), [0, 2, 3, 1, 4, 5]);
        assert_eq!(move_to(6, &moving, 5), [0, 2, 3, 1, 4, 5]);
        assert_eq!(move_to(6, &moving, 99), [0, 2, 3, 5, 1, 4]);
        assert_eq!(move_to(3, &set(&[1]), 1), [0, 1, 2]);
        assert_eq!(move_to(3, &set(&[1]), 2), [0, 1, 2]);
    }

    #[test]
    fn removing_around_the_current_entry() {
        let order = without(6, &set(&[0, 2, 5]));
        assert_eq!(order, [1, 3, 4]);
        let places = new_places(&order, 6);
        assert_eq!(places[3], Some(1), "after two removals before it");
        assert_eq!(places[2], None, "itself removed");
        let mut selection = Selection::default();
        selection.only(2);
        selection.extend(4, false);
        selection.follow(&places);
        assert_eq!(selected(&selection), [1, 2]);
        assert_eq!(selection.cursor(), Some(2));
    }

    #[test]
    fn restoring_puts_entries_back_where_they_were() {
        let list = ['a', 'b', 'c', 'd', 'e'];
        let removed = [0, 2, 3];
        let mut now: Vec<char> = without(5, &set(&removed)).iter().map(|&i| list[i]).collect();
        let kept = now.len();
        now.extend(removed.iter().map(|&i| list[i]));
        let back: Vec<char> = restore(kept, &removed).iter().map(|&i| now[i]).collect();
        assert_eq!(back, list);
        // With the list shorter than it was, they go at the end.
        assert_eq!(restore(1, &[3, 4]), [0, 1, 2]);
    }

    #[test]
    fn sorting_keeps_the_current_entry_and_the_selection() {
        let titles = ["cherry", "apple", "banana"];
        let mut order: Order = (0..titles.len()).collect();
        order.sort_by_key(|&index| titles[index]);
        let places = new_places(&order, titles.len());
        let current = 0;
        assert_eq!(places[current].map(|at| titles[order[at]]), Some("cherry"));
        let mut selection = Selection::default();
        selection.only(0);
        selection.toggle(1);
        selection.follow(&places);
        let mut names: Vec<&str> = selection.indices().iter().map(|&at| titles[order[at]]).collect();
        names.sort_unstable();
        assert_eq!(names, ["apple", "cherry"]);
    }

    /// The folders of a list written as one string, `-` for the top level.
    fn folders(list: &str) -> Vec<String> {
        list.split_whitespace().map(|folder| if folder == "-" { String::new() } else { folder.into() }).collect()
    }

    fn shut(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|path| path.to_string()).collect()
    }

    /// Rows in short: `name/` a folder (`+` if collapsed) with its range, a
    /// number an entry, each indented a dot per level.
    fn sketch(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let dots = ".".repeat(row.depth());
                match row {
                    Row::Folder { name, songs, collapsed, .. } => {
                        format!("{dots}{name}/{} {songs:?}", if *collapsed { "+" } else { "" })
                    }
                    Row::Entry { index, .. } => format!("{dots}{index}"),
                }
            })
            .collect()
    }

    #[test]
    fn rows_make_a_tree_of_the_list() {
        let list = folders("- a a/x a/x a b/y/z -");
        assert_eq!(
            sketch(&rows(&list, &shut(&[]))),
            ["0", "a/ 1..5", ".1", ".x/ 2..4", "..2", "..3", ".4", "b/ 5..6", ".y/ 5..6", "..z/ 5..6", "...5", "6"]
        );
        assert_eq!(
            sketch(&rows(&list, &shut(&["a/x", "b"]))),
            ["0", "a/ 1..5", ".1", ".x/+ 2..4", ".4", "b/+ 5..6", "6"]
        );
        // A folder inside a collapsed one is not shown, collapsed or not.
        assert_eq!(sketch(&rows(&list, &shut(&["a", "a/x", "b/y"]))), ["0", "a/+ 1..5", "b/ 5..6", ".y/+ 5..6", "6"]);
        // Names that only begin alike are different folders.
        assert_eq!(sketch(&rows(&folders("a ab a/b"), &shut(&["a"])))[..2], ["a/+ 0..1", "ab/ 1..2"]);
        assert!(rows::<String>(&[], &shut(&[])).is_empty());
    }

    #[test]
    fn tidying_brings_folders_together() {
        assert_eq!(tidy(&folders("a - b a - b")), [0, 3, 1, 2, 5, 4]);
        assert_eq!(tidy(&folders("a/x b a a/y a/x a")), [0, 4, 2, 3, 5, 1]);
        let neat = folders("- a a/x a b -");
        assert_eq!(tidy(&neat), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn rearranging_within_folders_leaves_the_folders_be() {
        let list = folders("- a a/x a - a");
        let backwards = |group: &[usize]| group.iter().rev().copied().collect();
        assert_eq!(within_folders(&list, backwards), [4, 5, 2, 3, 0, 1]);
        // One place down: at the folder's last song it stays put.
        let down = |moving: &BTreeSet<usize>| {
            within_folders(&list, |group| {
                let chosen = (0..group.len()).filter(|&at| moving.contains(&group[at])).collect();
                move_by_one(group.len(), &chosen, true).iter().map(|&at| group[at]).collect()
            })
        };
        assert_eq!(down(&set(&[1])), [0, 3, 2, 1, 4, 5]);
        assert_eq!(down(&set(&[2, 5])), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn drops_land_in_a_folder_as_well_as_a_place() {
        let list = folders("- a a/x a -");
        let shown = rows(&list, &shut(&[]));
        // 0, a/, .1, .x/, ..2, .3, 4
        let lands = |row, down| {
            let landing = landing(&shown, list.len(), row, down);
            (landing.gap, landing.folder, landing.depth, landing.line)
        };
        let at = |gap, folder: &str, depth, line| (gap, folder.to_string(), depth, line);
        assert_eq!(lands(0, 0.2), at(0, "", 0, 0));
        assert_eq!(lands(2, 0.8), at(2, "a", 1, 3));
        assert_eq!(lands(4, 0.8), at(3, "a/x", 2, 5));
        assert_eq!(lands(5, 0.2), at(3, "a", 1, 5), "after the subfolder, in the outer one");
        // A folder's row: into it at its end, or before it by its top edge.
        assert_eq!(lands(1, 0.6), at(4, "a", 1, 6));
        assert_eq!(lands(1, 0.1), at(1, "", 0, 1));
        assert_eq!(lands(3, 0.9), at(3, "a/x", 2, 5));
        assert_eq!(lands(9, 0.0), at(5, "", 0, 7));
    }

    #[test]
    fn folders_move_and_ungroup_without_merging() {
        let list = folders("a/x a/x/y x b");
        assert_eq!(moved_folder(&list, "a/x", "b"), Some("b/x".into()));
        assert_eq!(moved_folder(&list, "a/x", ""), Some("x (2)".into()));
        assert_eq!(moved_folder(&list, "a/x", "a"), Some("a/x".into()), "where it already is");
        assert_eq!(moved_folder(&list, "a/x", "a/x/y"), None);
        assert_eq!(renamed("a/x/y", "a/x", "b/x"), Some("b/x/y".into()));
        assert_eq!(renamed("a/xy", "a/x", "b/x"), None);

        let (after, renames) = ungrouped(&folders("a a/x a/x/y x -"), "a");
        assert_eq!(after, folders("- x~ x~/y x -").iter().map(|f| f.replace("x~", "x (2)")).collect::<Vec<_>>());
        assert_eq!(renames, [("a/x".to_string(), "x (2)".to_string())]);
        assert_eq!(ungrouped(&folders("a/a/a"), "a").0, ["a/a"]);
    }

    #[test]
    fn added_directories_keep_their_folder_or_get_a_new_name() {
        let here: Vec<(&Path, &str)> = vec![
            (Path::new("/one/xm/a.xm"), "xm"),
            (Path::new("/two/xm/deep/b.xm"), "chip/xm (2)/deep"),
            (Path::new("/loose.mod"), ""),
        ];
        let folder = |root: &str| folder_for(here.iter().copied(), Path::new(root));
        assert_eq!(folder("/one/xm"), "xm");
        assert_eq!(folder("/two/xm"), "chip/xm (2)", "followed to where it was moved");
        assert_eq!(folder("/three/xm"), "xm (2)", "no top-level folder of that name");
        assert_eq!(folder("/one/mod"), "mod");
        assert_eq!(folder_under("xm", Path::new("/one/xm"), Path::new("/one/xm/p/q/c.xm")), "xm/p/q");
    }

    #[test]
    fn grouping_by_directory_tells_namesakes_apart() {
        let files = ["/one/xm/a", "/two/xm/b", "/one/xm/c", "/d"];
        assert_eq!(by_directory(files.iter().map(Path::new)), ["xm", "xm (2)", "xm", ""]);
    }

    #[test]
    fn arrows_step_over_what_is_collapsed() {
        let shown = [0, 4, 5];
        let mut selection = Selection::default();
        selection.only(0);
        selection.step(1, false, &shown, None);
        assert_eq!(selected(&selection), [4]);
        // From inside a collapsed folder, to the entry either side of it.
        selection.only(2);
        selection.step(1, false, &shown, None);
        assert_eq!(selected(&selection), [4]);
        selection.only(2);
        selection.step(-1, false, &shown, None);
        assert_eq!(selected(&selection), [0]);
        selection.only(2);
        selection.step(isize::MAX, false, &shown, None);
        assert_eq!(selected(&selection), [5]);
        selection.step(isize::MIN, true, &shown, None);
        assert_eq!(selected(&selection), [0, 1, 2, 3, 4, 5]);
    }
}
