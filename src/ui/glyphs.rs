//! Fast monospace text for the custom-painted views.
//!
//! The pattern view draws thousands of characters per frame, each with its
//! own colour, at fractional scroll offsets. Shaping lines for that is
//! wasteful: every character sits on a fixed grid, so this keeps a table of
//! glyph ids and paints glyphs directly.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::{Font, FontId, GlyphId, Hsla, Pixels, Point, SharedString, TextRun, Window, font, point, px};

pub struct Mono {
    font: Font,
    font_id: FontId,
    glyphs: RefCell<HashMap<char, Option<GlyphId>>>,
}

impl Mono {
    pub fn new(family: SharedString, window: &Window) -> Mono {
        let font = font(family);
        let font_id = window.text_system().resolve_font(&font);
        Mono { font, font_id, glyphs: RefCell::new(HashMap::new()) }
    }

    pub fn font_id(&self) -> FontId {
        self.font_id
    }

    /// Advance of one character cell at `size`.
    pub fn advance(&self, size: Pixels, window: &Window) -> Pixels {
        window
            .text_system()
            .advance(self.font_id, size, '0')
            .map(|advance| advance.width)
            .unwrap_or(size * 0.6)
    }

    /// Distance from the top of a `row`-high line to the baseline.
    pub fn baseline(&self, size: Pixels, row: Pixels, window: &Window) -> Pixels {
        let text_system = window.text_system();
        let ascent = text_system.ascent(self.font_id, size);
        let descent = text_system.descent(self.font_id, size).abs();
        (row - ascent - descent) / 2.0 + ascent
    }

    fn glyph(&self, character: char, window: &Window) -> Option<GlyphId> {
        if let Some(glyph) = self.glyphs.borrow().get(&character) {
            return *glyph;
        }
        // Shape the character on its own so contextual alternates never
        // replace it with a ligature.
        let mut buffer = [0u8; 4];
        let text: &str = character.encode_utf8(&mut buffer);
        let run = TextRun {
            len: text.len(),
            font: self.font.clone(),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let layout = window.text_system().layout_line(text, px(16.), &[run], None);
        let glyph = layout
            .runs
            .first()
            // A different font means the character is missing and a
            // fallback stepped in; its metrics would not fit the grid.
            .filter(|run| run.font_id == self.font_id)
            .and_then(|run| run.glyphs.first())
            .map(|glyph| glyph.id);
        self.glyphs.borrow_mut().insert(character, glyph);
        glyph
    }

    /// Paints one character with its baseline-left corner at `origin`.
    #[inline]
    pub fn paint_char(
        &self,
        window: &mut Window,
        character: char,
        origin: Point<Pixels>,
        size: Pixels,
        color: Hsla,
    ) {
        if character == ' ' {
            return;
        }
        if let Some(glyph) = self.glyph(character, window) {
            let _ = window.paint_glyph(origin, self.font_id, glyph, size, color);
        }
    }

    /// Paints `text` on the character grid starting at `origin`
    /// (baseline-left). Returns the x position after the last character.
    pub fn paint(
        &self,
        window: &mut Window,
        text: &str,
        origin: Point<Pixels>,
        size: Pixels,
        advance: Pixels,
        color: Hsla,
    ) -> Pixels {
        let mut x = origin.x;
        for character in text.chars() {
            self.paint_char(window, character, point(x, origin.y), size, color);
            x += advance;
        }
        x
    }
}
