//! The welcome screen shown while no module is loaded: logo, the ways in.

use gpui::{Bounds, Div, MouseButton, Pixels, canvas, fill, point, size};

use super::*;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::mod_key;

/// 8x8 Bayer matrix for ordered dithering.
const BAYER: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// The beam's trace: two beating sines, tapering towards the edge of
/// the screen, as a height in [-1, 1] at `x`.
fn trace_height(x: f32, time: f32) -> f32 {
    let envelope = (1.0 - x * x).max(0.0).powf(0.8);
    envelope
        * (0.42 * (x * 5.2 + time * 1.7).sin() + 0.22 * (x * 11.0 - time * 2.6).sin())
        * (0.75 + 0.25 * (time * 0.6).sin())
}

/// Brightness of the beam alone at normalised `(x, y)`.
fn beam(x: f32, y: f32, time: f32) -> f32 {
    if x * x + y * y > 1.0 {
        return 0.0;
    }
    let distance = (y - trace_height(x, time)).abs();
    (-(distance / 0.07).powi(2)).exp()
}

/// Brightness of a round oscilloscope tube at normalised `(x, y)` in
/// [-1, 1] (y down): a beam tracing two beating sines, a soft phosphor
/// bloom around it, and the rim of the glass.
pub(super) fn tube(x: f32, y: f32, time: f32) -> f32 {
    let r = (x * x + y * y).sqrt();
    if r > 1.0 {
        return 0.0;
    }
    let distance = (y - trace_height(x, time)).abs();
    let beam = (-(distance / 0.07).powi(2)).exp();
    let bloom = (-(distance / 0.32).powi(2)).exp() * 0.42;
    let rim = (-((r - 0.96) / 0.035).powi(2)).exp() * 0.75;
    let glass = (1.0 - r * r) * 0.10;
    (beam + bloom + rim + glass).clamp(0.0, 1.0)
}

/// How a lit cell of the logo is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lit {
    Dim,
    Dense,
    /// A colour fringe of the trace, in the given channel's colour: the
    /// beam's images in each colour land apart, as through a cheap lens.
    Fringe(u8),
}

/// The trace's coloured images, nearest the trace first: how much each is
/// scaled from the centre and shifted in time, and the channel colour it
/// is drawn in (0 to 6: blue, aqua, green, yellow, orange, red, purple).
const FRINGES: [(f32, f32, u8); 7] = [
    (-0.03, -0.05, 4),
    (0.03, 0.05, 1),
    (-0.06, -0.10, 5),
    (0.06, 0.10, 0),
    (-0.09, -0.15, 3),
    (0.09, 0.15, 6),
    (0.0, 0.2, 2),
];

/// Which cells of an `n`x`n` grid are lit and how: ordered dithering of
/// [`tube`], with colour fringes around the trace when `fringe` is set.
/// Only the trace fringes, never the glass or its rim, and only where the
/// plain trace is not at its densest.
pub(super) fn logo_cells(n: usize, time: f32, fringe: bool) -> Vec<(usize, usize, Lit)> {
    let mut out = Vec::new();
    for cell_y in 0..n {
        for cell_x in 0..n {
            let x = (cell_x as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let y = (cell_y as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let threshold = (BAYER[cell_y % 8][cell_x % 8] as f32 + 0.5) / 64.0;
            let brightness = tube(x, y, time);
            let plain = (brightness > threshold).then_some(if brightness > 0.7 { Lit::Dense } else { Lit::Dim });
            if fringe && plain != Some(Lit::Dense) {
                // The nearest coloured image to land here, where it stands
                // out from the plain trace.
                let here = beam(x, y, time);
                let coloured = FRINGES.iter().find(|&&(scale, shift, _)| {
                    let shifted = beam(x * (1.0 + scale), y * (1.0 + scale), time + shift);
                    shifted > threshold.max(0.2) && shifted > here + 0.1
                });
                if let Some(&(_, _, hue)) = coloured {
                    out.push((cell_x, cell_y, Lit::Fringe(hue)));
                    continue;
                }
            }
            if let Some(lit) = plain {
                out.push((cell_x, cell_y, lit));
            }
        }
    }
    out
}

impl Traqueur {
    /// The modules opened lately, a click away; nothing when there are
    /// none.
    fn recent_section(&self, t: &Theme, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        if self.recent.is_empty() {
            return Vec::new();
        }
        let mut rows: Vec<gpui::AnyElement> = Vec::new();
        rows.push(
            div()
                .flex()
                .items_center()
                .gap(t.ch)
                .pt(t.pad * 3.)
                .pb(t.pad)
                .text_color(t.fg_faint)
                .child("recent")
                .child(div().flex_1().h(px(1.)).bg(t.border))
                .into_any_element(),
        );
        for (index, path) in self.recent.iter().enumerate() {
            let folder_itself = path.is_dir();
            let mut name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            if folder_itself {
                name.push('/');
            }
            let folder = path
                .parent()
                .and_then(|parent| parent.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let hover = t.bg_hover;
            let target = path.clone();
            rows.push(
                div()
                    .id(("welcome-recent", index))
                    .flex()
                    .items_center()
                    .gap(t.ch)
                    .h(t.row * 1.2)
                    .px(t.pad)
                    .rounded(t.radius)
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .child(div().flex_none().w(t.ch * 2.).flex().items_center().child(icon(if folder_itself { Icon::Folder } else { Icon::Note }, t.fg_dim, t.font_size)))
                    .child(div().flex_1().min_w_0().overflow_hidden().text_color(t.fg).child(name))
                    .child(div().flex_none().text_color(t.fg_faint).child(folder))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.add_paths(vec![target.clone()], true, cx)),
                    )
                    .on_mouse_down(MouseButton::Right, {
                        let path = path.clone();
                        Self::menu_on_right_click(cx, move |this| this.recent_menu(&path))
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    pub(super) fn render_welcome(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        const N: usize = 56;
        // With channel colours on, the tube's colours come apart at the
        // edges.
        let cells = logo_cells(N, self.started.elapsed().as_secs_f32(), self.cfg.config.ui.channel_colours);
        let (dim, bright) = (t.fg_faint, t.accent);
        let hues: Vec<Hsla> = (0..7).map(|hue| t.channel(hue, true)).collect();
        let cell = px(2.);
        let logo = canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                for &(x, y, lit) in &cells {
                    let origin = point(bounds.left() + cell * x as f32, bounds.top() + cell * y as f32);
                    let colour = match lit {
                        Lit::Dim => dim,
                        Lit::Dense => bright,
                        Lit::Fringe(hue) => hues[hue as usize % hues.len()],
                    };
                    window.paint_quad(fill(Bounds::new(origin, size(cell, cell)), colour));
                }
            },
        )
        .size(cell * N as f32)
        .flex_none();

        let item = |id: &'static str, glyph: Icon, label: String, keys: &'static str, t: &Theme| {
            let hover = t.bg_hover;
            div()
                .id(id)
                .flex()
                .items_center()
                .gap(t.ch)
                .h(t.row * 1.2)
                .px(t.pad)
                .rounded(t.radius)
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(div().flex_none().w(t.ch * 2.).flex().items_center().child(icon(glyph, t.fg_dim, t.font_size)))
                .child(div().flex_1().text_color(t.fg).child(label))
                .child(div().flex_none().text_color(t.fg_faint).child(keys))
        };
        let section = |title: &'static str, t: &Theme| {
            div()
                .flex()
                .items_center()
                .gap(t.ch)
                .pt(t.pad * 3.)
                .pb(t.pad)
                .text_color(t.fg_faint)
                .child(title)
                .child(div().flex_1().h(px(1.)).bg(t.border))
        };

        let status = if self.loading {
            "loading".to_string()
        } else if self.playlist.is_empty() {
            "mod  s3m  xm  it  and forty more".to_string()
        } else {
            format!("{} in the playlist", self.playlist.len())
        };

        let mut menu = div().flex().flex_col().w(t.ch * 52.);
        menu = menu
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(t.ch * 3.)
                    .child(logo)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().text_size(t.font_size * 1.6).line_height(t.row * 1.6).text_color(t.fg).child("traqueur"))
                            .child(div().text_color(t.fg_dim).child("tracker module player"))
                            .child(div().text_color(t.fg_faint).child(status)),
                    ),
            )
            .child(section("get started", t));
        if !self.playlist.is_empty() {
            menu = menu.child(
                item("welcome-play", Icon::Play, "play the playlist".into(), "space", t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            );
        }
        menu = menu
            .child(
                item("welcome-open", Icon::File, "open modules...".into(), mod_key!("-o"), t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.open_dialog(false, cx))),
            )
            .child(
                item("welcome-folder", Icon::Folder, "open a folder...".into(), mod_key!("-shift-o"), t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.open_dialog(true, cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(t.ch)
                    .h(t.row * 1.2)
                    .px(t.pad)
                    .child(div().flex_none().w(t.ch * 2.).flex().items_center().child(icon(Icon::Down, t.fg_faint, t.font_size)))
                    .child(div().text_color(t.fg_dim).child("or drop modules and folders anywhere")),
            )
            .children(self.recent_section(t, cx))
            .child(section("configure", t))
            .child(
                item("welcome-keys", Icon::Help, "keys".into(), "?", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.on_toggle_help(&ToggleHelp, window, cx)),
                ),
            )
            .child(
                item("welcome-settings", Icon::Gear, "settings".into(), mod_key!("-,"), t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.on_toggle_settings(&ToggleSettings, window, cx)),
                ),
            )
            .child(
                item(
                    "welcome-theme",
                    Icon::Theme,
                    format!("theme: {}", self.cfg.config.ui.theme),
                    mod_key!("-t"),
                    t,
                )
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.step_theme(1, cx))),
            );

        div().flex().flex_1().min_h_0().items_center().justify_center().child(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_logo_is_a_disc_with_a_trace() {
        let cells = logo_cells(56, 1.0, false);
        assert!(cells.len() > 300, "{}", cells.len());
        // Nothing lights outside the glass.
        for (x, y, _) in &cells {
            let (x, y) = ((*x as f32 + 0.5) / 28.0 - 1.0, (*y as f32 + 0.5) / 28.0 - 1.0);
            assert!(x * x + y * y <= 1.0);
        }
        assert!(cells.iter().any(|(_, _, lit)| *lit == Lit::Dense));
        assert!(!cells.iter().any(|(_, _, lit)| matches!(lit, Lit::Fringe(_))));
    }

    #[test]
    fn only_the_trace_fringes_in_channel_colours() {
        let plain = logo_cells(56, 1.0, false);
        let fringed = logo_cells(56, 1.0, true);
        // The trace's densest cells stay as they are.
        assert!(plain.iter().filter(|(_, _, lit)| *lit == Lit::Dense).all(|cell| fringed.contains(cell)));
        // Fringes come in several colours, and all lie near the trace,
        // well inside the rim.
        let hues: std::collections::HashSet<u8> =
            fringed.iter().filter_map(|(_, _, lit)| if let Lit::Fringe(hue) = lit { Some(*hue) } else { None }).collect();
        assert!(hues.len() >= 4, "{hues:?}");
        for (x, y, lit) in &fringed {
            if matches!(lit, Lit::Fringe(_)) {
                let (x, y) = ((*x as f32 + 0.5) / 28.0 - 1.0, (*y as f32 + 0.5) / 28.0 - 1.0);
                assert!(x * x + y * y < 0.9, "({x}, {y})");
                assert!((y - trace_height(x, 1.0)).abs() < 0.3, "({x}, {y})");
            }
        }
    }
}
