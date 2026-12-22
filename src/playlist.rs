//! The playlist's list logic, apart from the interface: which entries are
//! selected, and how edits rearrange them.
//!
//! Every edit is described as an [`Order`]: for each place in the new list,
//! the old index of the entry that goes there. Removing, moving and sorting
//! all come to that, so whatever else refers to entries by index (the song
//! playing, the selection, the shuffle history) is brought up to date in one
//! way, with [`new_places`].

use std::collections::BTreeSet;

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

    pub fn all(&mut self, len: usize) {
        self.selected = (0..len).collect();
        self.anchor = self.anchor.or((len > 0).then_some(0));
        self.cursor = self.cursor.or(self.anchor);
    }

    /// An arrow key: moves the cursor by `by`, taking the selection with it
    /// or, with `extend`, stretching it from the anchor. With nothing
    /// selected it first selects the cursor's entry, or `fallback`'s.
    pub fn step(&mut self, by: isize, extend: bool, len: usize, fallback: Option<usize>) {
        let Some(last) = len.checked_sub(1) else { return };
        if self.selected.is_empty() {
            let start = self.cursor.or(fallback).unwrap_or(if by < 0 { last } else { 0 });
            self.only(start.min(last));
            return;
        }
        let from = self.cursor.or_else(|| self.selected.first().copied()).unwrap_or(0);
        let to = from.saturating_add_signed(by).min(last);
        if extend { self.extend(to, false) } else { self.only(to) }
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
        selection.step(1, false, 5, Some(3));
        assert_eq!(selected(&selection), [3]);
        selection.step(1, true, 5, None);
        selection.step(1, true, 5, None);
        assert_eq!(selected(&selection), [3, 4]);
        selection.step(-1, true, 5, None);
        selection.step(-1, true, 5, None);
        assert_eq!(selected(&selection), [2, 3]);
        selection.step(-100, false, 5, None);
        assert_eq!(selected(&selection), [0]);
        selection.clear();
        selection.step(-1, false, 5, None);
        assert_eq!(selected(&selection), [4]);
        selection.step(1, false, 0, None);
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
}
