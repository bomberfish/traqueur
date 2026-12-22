//! The order ProTracker plays rows in.
//!
//! It moves on to the next row as soon as it has read one. A row delay then
//! repeats the old row's effects from the new place, and at the end of the
//! delay the row is counted as done once more: a row broken to beside a delay
//! is passed over, and a loop beside one counts on every repeat.

use super::Player;
use crate::module::{Format, Module};
use crate::quirks::{Quirk, Quirks};

const ROWS: usize = 64;

/// Whether the song goes from row to row as ProTracker does.
pub(super) fn orders(module: &Module, quirks: Quirks) -> bool {
    module.format == Format::Mod
        && matches!(module.type_name.as_str(), "mod" | "mo3")
        && module.tracker.starts_with("ProTracker")
        && quirks.has(Quirk::DelayBreakSkipsRow)
        && quirks.has(Quirk::LoopAfterDelaySkipsRow)
}

#[derive(Clone, Debug, Default)]
pub(super) struct Flow {
    /// The order, -1 just before the first.
    order: i32,
    row: usize,
    /// The row a break or a loop goes to, whichever came last.
    target: usize,
    looping: bool,
    leaving: bool,
    /// The order is past the last one, and so stands for the first.
    wrapped: bool,
}

impl Flow {
    pub fn enter(order: usize, row: usize) -> Flow {
        Flow { order: order as i32, row, ..Flow::default() }
    }

    pub fn jump(&mut self, order: u8) {
        // (Only seven bits of the order it adds up to are kept.)
        (self.order, self.target, self.leaving) = ((order & 0x7F) as i32 - 1, 0, true);
    }

    pub fn row_break(&mut self, row: u8) {
        (self.target, self.leaving) = (if (row as usize) < ROWS { row as usize } else { 0 }, true);
    }

    /// `E6x`, given its channel's own loop.
    pub fn pattern_loop(&mut self, count: u8, start: &mut usize, left: &mut u32) {
        if count == 0 {
            *start = self.row;
            return;
        }
        *left = if *left == 0 { count as u32 } else { *left - 1 };
        if *left > 0 {
            (self.target, self.looping) = (*start, true);
        }
    }

    /// The row, or a repeat of it, has been read: moves on. With more
    /// repeats to come the row is not counted yet.
    fn advance(&mut self, repeats_left: bool, orders: usize) {
        if !repeats_left {
            self.row += 1;
        }
        if std::mem::take(&mut self.looping) {
            self.row = std::mem::take(&mut self.target);
        }
        // (A jump beside a loop has lost its row by now.)
        if self.row >= ROWS || self.leaving {
            self.row = std::mem::take(&mut self.target);
            // Past the end it is at the first order at once, and may go on
            // from there; left past the end here, which is how the song
            // tells it has ended.
            self.order = if self.wrapped { 1 } else { self.order + 1 };
            self.wrapped = self.order as usize >= orders;
            self.leaving = false;
        }
    }
}

impl Player {
    pub(super) fn protracker_next(&mut self, module: &Module) {
        let flow = &mut self.protracker_flow;
        flow.advance(self.pass + 1 < self.pattern_delay, module.orders.len());
        self.broke = flow.order != self.order as i32;
        (self.next_order, self.next_row) = (flow.order.max(0) as usize, flow.row);
    }
}
