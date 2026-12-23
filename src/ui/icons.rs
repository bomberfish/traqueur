//! A small pixel icon set: square 7x7 bitmaps (finer where a shape needs it)
//! with one-cell strokes, drawn as quads snapped to whole device pixels so
//! they stay crisp at text size.

use gpui::{Bounds, Hsla, Pixels, Window, canvas, fill, point, prelude::*, px, size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Dot,
    Play,
    Pause,
    Stop,
    Prev,
    Next,
    Shuffle,
    Repeat,
    /// One record sliding over another.
    Mix,
    Volume,
    Folder,
    Plus,
    Minus,
    List,
    PanelLeft,
    PanelRight,
    Wave,
    Note,
    Export,
    Help,
    Gear,
    Theme,
    File,
    Check,
    Left,
    Right,
    Up,
    Down,
    Close,
    Square,
    Warn,
    /// An arrow out of the app, for links.
    Away,
    /// A folder's disclosure triangle, closed and open.
    Collapsed,
    Expanded,
}

impl Icon {
    pub const ALL: [Icon; 34] = [
        Icon::Dot,
        Icon::Play,
        Icon::Pause,
        Icon::Stop,
        Icon::Prev,
        Icon::Next,
        Icon::Shuffle,
        Icon::Repeat,
        Icon::Mix,
        Icon::Volume,
        Icon::Folder,
        Icon::Plus,
        Icon::Minus,
        Icon::List,
        Icon::PanelLeft,
        Icon::PanelRight,
        Icon::Wave,
        Icon::Note,
        Icon::Export,
        Icon::Help,
        Icon::Gear,
        Icon::Theme,
        Icon::File,
        Icon::Check,
        Icon::Left,
        Icon::Right,
        Icon::Up,
        Icon::Down,
        Icon::Close,
        Icon::Square,
        Icon::Warn,
        Icon::Away,
        Icon::Collapsed,
        Icon::Expanded,
    ];

    /// A grid of cells; `#` is lit. Most icons are 7x7, and only one is wider
    /// than it is high.
    fn rows(self) -> &'static [&'static str] {
        match self {
            Icon::Dot => &[".......", ".......", "..###..", "..###..", "..###..", ".......", "......."],
            Icon::Play => &["#......", "###....", "#####..", "#######", "#####..", "###....", "#......"],
            Icon::Pause => &[".##.##.", ".##.##.", ".##.##.", ".##.##.", ".##.##.", ".##.##.", ".##.##."],
            Icon::Stop => &[".......", ".#####.", ".#####.", ".#####.", ".#####.", ".#####.", "......."],
            Icon::Prev => &["#.....#", "#....##", "#..####", "#.#####", "#..####", "#....##", "#.....#"],
            Icon::Next => &["#.....#", "##....#", "####..#", "#####.#", "####..#", "##....#", "#.....#"],
            Icon::Shuffle => &[".....#.", "##..###", "..##.#.", "..##...", "..##.#.", "##..###", ".....#."],
            Icon::Repeat => &["....#..", "######.", "#...#..", "#.....#", "..#...#", ".######", "..#...."],
            Icon::Mix => &[
                "..............",
                "..####.#####..",
                ".#....#######.",
                "#....#########",
                "#....###...###",
                "#....###...###",
                "#....###...###",
                "#....#########",
                ".#....#######.",
                "..####.#####..",
                "..............",
            ],
            Icon::Volume => &["...#...", "..##.#.", "####..#", "####..#", "####..#", "..##.#.", "...#..."],
            Icon::Folder => &[".......", "###....", "#######", "#.....#", "#.....#", "#######", "......."],
            Icon::Plus => &[".......", "...#...", "...#...", ".#####.", "...#...", "...#...", "......."],
            Icon::Minus => &[".......", ".......", ".......", ".#####.", ".......", ".......", "......."],
            Icon::List => &[".......", "#.#####", ".......", "#.#####", ".......", "#.#####", "......."],
            Icon::PanelLeft => &["#######", "#.#...#", "#.#...#", "#.#...#", "#.#...#", "#.#...#", "#######"],
            Icon::PanelRight => &["#######", "#...#.#", "#...#.#", "#...#.#", "#...#.#", "#...#.#", "#######"],
            Icon::Wave => &[".......", ".##....", "#..#...", "#..#..#", "...#..#", "....##.", "......."],
            Icon::Note => &["...###.", "...#.#.", "...#...", "...#...", ".###...", ".###...", "......."],
            Icon::Export => &["...#...", "...#...", ".#####.", "..###..", "...#...", ".......", "#######"],
            Icon::Help => &[".#####.", ".#...#.", ".....#.", "...###.", "...#...", ".......", "...#..."],
            Icon::Gear => &[
                "....###....",
                ".##.###.##.",
                ".#########.",
                "..#######..",
                "####...####",
                "####...####",
                "####...####",
                "..#######..",
                ".#########.",
                ".##.###.##.",
                "....###....",
            ],
            Icon::Theme => &["#######", "#..####", "#..####", "#..####", "#..####", "#..####", "#######"],
            Icon::File => &["####...", "#..##..", "#...##.", "#.##.#.", "#....#.", "#.##.#.", "######."],
            Icon::Check => &[".......", ".....##", "....##.", "#..##..", "####...", ".##....", "......."],
            Icon::Left => &[".......", "..#....", ".##....", "#######", ".##....", "..#....", "......."],
            Icon::Right => &[".......", "....#..", "....##.", "#######", "....##.", "....#..", "......."],
            Icon::Up => &["...#...", "..###..", ".#####.", "...#...", "...#...", "...#...", "...#..."],
            Icon::Down => &["...#...", "...#...", "...#...", "...#...", ".#####.", "..###..", "...#..."],
            Icon::Close => &[".......", "##...##", ".##.##.", "..###..", ".##.##.", "##...##", "......."],
            Icon::Square => &[".......", ".#####.", ".#...#.", ".#...#.", ".#...#.", ".#####.", "......."],
            Icon::Warn => &["...#...", "..###..", "..#.#..", ".##.##.", ".##.##.", "#######", "###.###"],
            Icon::Away => &["..#####", ".....##", "....#.#", "...#..#", "..#...#", ".#.....", "#......"],
            Icon::Collapsed => &[".......", "..#....", "..##...", "..###..", "..##...", "..#....", "......."],
            Icon::Expanded => &[".......", ".......", ".#####.", "..###..", "...#...", ".......", "......."],
        }
    }

    /// Lit cells merged into horizontal runs: `(row, first column, length)`.
    fn runs(self) -> Vec<(u8, u8, u8)> {
        let mut out = Vec::new();
        for (y, row) in self.rows().iter().enumerate() {
            let bytes = row.as_bytes();
            let mut x = 0;
            while x < bytes.len() {
                if bytes[x] == b'#' {
                    let start = x;
                    while x < bytes.len() && bytes[x] == b'#' {
                        x += 1;
                    }
                    out.push((y as u8, start as u8, (x - start) as u8));
                } else {
                    x += 1;
                }
            }
        }
        out
    }
}

/// An icon in a `size`x`size` box. Cells are whole device pixels, so the
/// drawn glyph may be slightly smaller than the box; it is centred.
pub fn icon(kind: Icon, color: Hsla, size_px: Pixels) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window, _| paint_icon(kind, color, bounds, window),
    )
    .size(size_px)
    .flex_none()
}

/// Paint an icon centred in `bounds`, for elements that draw themselves.
pub fn paint_icon(kind: Icon, color: Hsla, bounds: Bounds<Pixels>, window: &mut Window) {
    let cells = kind.rows().len();
    let scale = window.scale_factor();
    let box_device = (bounds.size.width.min(bounds.size.height) / px(1.)) * scale;
    let cell_device = (box_device / cells as f32).floor().max(1.0);
    let cell = px(cell_device / scale);
    let height = cell * cells as f32;
    // (A wide one sticks out of the box a little on both sides.)
    let width = cell * kind.rows()[0].len() as f32;
    let snap = |value: Pixels| px(((value / px(1.)) * scale).round() / scale);
    let left = snap(bounds.left() + (bounds.size.width - width) / 2.0);
    let top = snap(bounds.top() + (bounds.size.height - height) / 2.0);
    for (row, column, length) in kind.runs() {
        let origin = point(left + cell * column as f32, top + cell * row as f32);
        window.paint_quad(fill(Bounds::new(origin, size(cell * length as f32, cell)), color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitmaps_are_even_and_not_empty() {
        for icon in Icon::ALL {
            let rows = icon.rows();
            for row in rows {
                assert_eq!(row.len(), rows[0].len(), "{icon:?}");
                assert!(row.len() == rows.len() || icon == Icon::Mix, "{icon:?}");
                assert!(row.bytes().all(|b| b == b'#' || b == b'.'), "{icon:?}");
            }
            assert!(!icon.runs().is_empty(), "{icon:?}");
        }
    }
}
