//! The welcome screen shown while no module is loaded: logo, the ways in.

use gpui::{Bounds, MouseButton, Pixels, canvas, fill, point, size};

use super::*;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::{mod_key, tip};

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
    /// The traces in the channel colours that land here, a bit for each of
    /// [`TRACES`]: drawn as the mix of those colours.
    Mix(u8),
}

/// How many copies of the trace there are with channel colours on, one for
/// each channel colour.
const TRACES: usize = 7;

/// Brightness at the distance `distance` from the middle of a coloured
/// trace: flat across the middle, so that where all of them cross every
/// cell is lit, with an edge soft enough to dither.
fn coloured_beam(distance: f32) -> f32 {
    1.5 * (-(distance / 0.095).powi(2)).exp()
}

/// Which of the coloured traces light each cell of an `n`x`n` grid, down
/// each column in turn; `out` is given the cell and a bit for each trace.
///
/// The copies circle slowly around the plain trace, spread evenly: one way
/// is a little ahead or behind in time, the other a little taller or
/// shorter. So they come apart on the slopes and at the crests alike. All
/// of them count as crossing on the plain trace itself, which keeps the
/// middle one unbroken line even where a steep crest pulls them wide.
fn mixed_cells(n: usize, time: f32, out: &mut impl FnMut(usize, usize, u8)) {
    for cell_x in 0..n {
        let x = (cell_x as f32 + 0.5) / n as f32 * 2.0 - 1.0;
        let heights: [f32; TRACES] = std::array::from_fn(|trace| {
            let turn = trace as f32 / TRACES as f32 * std::f32::consts::TAU + time * 0.7;
            trace_height(x, time + 0.21 * turn.cos()) * (1.0 + 0.3 * turn.sin())
        });
        let middle = trace_height(x, time);
        for cell_y in 0..n {
            let y = (cell_y as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            // The colours are the traces' alone: the glass and its rim
            // stay as they are.
            if x * x + y * y > 0.88 {
                continue;
            }
            let threshold = (BAYER[cell_y % 8][cell_x % 8] as f32 + 0.5) / 64.0;
            let mut lit = if (y - middle).abs() < 0.05 { (1 << TRACES) - 1 } else { 0 };
            for (trace, height) in heights.iter().enumerate() {
                if coloured_beam((y - height).abs()) > threshold {
                    lit |= 1 << trace;
                }
            }
            if lit != 0 {
                out(cell_x, cell_y, lit);
            }
        }
    }
}

/// The colour of every combination of overlapping traces, by their bits.
///
/// On a dark background they add up as coloured lights do, all of them
/// together to white. Light on a light background would vanish, so there
/// they are inks instead: each absorbs its share, and all of them together
/// come out near black. Either way one trace alone has exactly its own
/// colour, and the middle is the strongest thing there.
fn mixes(colours: [Hsla; TRACES], light: bool) -> [Hsla; 1 << TRACES] {
    let linear = colours.map(|colour| {
        let colour = gpui::Rgba::from(colour);
        [colour.r, colour.g, colour.b].map(|value| value.max(0.0).powf(2.2))
    });
    std::array::from_fn(|lit| {
        let count = lit.count_ones() as f32;
        // A few overlapping keep to the mean of their colours, or pale
        // lights would be white (and inks black) after two; it takes all of
        // them for the full sum.
        let full = if light { 3.2 } else { TRACES as f32 };
        let strength = 1.0 + (full - 1.0) * ((count - 1.0).max(0.0) / (TRACES - 1) as f32).powf(1.5);
        let traces = (0..TRACES).filter(|trace| lit & (1 << trace) != 0);
        let mut sum = [0.0f32; 3];
        for trace in traces {
            for (sum, value) in sum.iter_mut().zip(linear[trace]) {
                *sum += if light { -value.max(0.002).ln() } else { value };
            }
        }
        let [r, g, b] = sum.map(|sum| {
            let value = sum / count.max(1.0) * strength;
            let value = if light { (-value).exp() } else { value };
            value.min(1.0).powf(1.0 / 2.2)
        });
        gpui::Rgba { r, g, b, a: 1.0 }.into()
    })
}

/// Which cells of an `n`x`n` grid are lit and how: ordered dithering of
/// [`tube`]. With `mixed`, copies of the trace in the channel colours take
/// the place of the plain one.
pub(super) fn logo_cells(n: usize, time: f32, mixed: bool) -> Vec<(usize, usize, Lit)> {
    let mut out = Vec::new();
    for cell_y in 0..n {
        for cell_x in 0..n {
            let x = (cell_x as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let y = (cell_y as f32 + 0.5) / n as f32 * 2.0 - 1.0;
            let threshold = (BAYER[cell_y % 8][cell_x % 8] as f32 + 0.5) / 64.0;
            let brightness = tube(x, y, time);
            if brightness > threshold {
                let dense = brightness > 0.7 && !(mixed && x * x + y * y <= 0.88);
                out.push((cell_x, cell_y, if dense { Lit::Dense } else { Lit::Dim }));
            }
        }
    }
    if mixed {
        // Opaque, over whatever the glass shows there.
        mixed_cells(n, time, &mut |x, y, lit| out.push((x, y, Lit::Mix(lit))));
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
            let folder_itself = crate::track::is_dir(path);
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
                    .child(div().flex_1().min_w_0().truncate().text_color(t.fg).child(name.clone()))
                    .child(div().flex_none().max_w(gpui::relative(0.4)).truncate().text_color(t.fg_faint).child(folder))
                    .tooltip(tip(name, None, Some(&path.to_string_lossy())))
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

    pub(super) fn render_welcome(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        const N: usize = 56;
        // With channel colours on, a trace in each of them, mixed where
        // they overlap.
        let coloured = self.cfg.config.ui.channel_colours;
        let cells = logo_cells(N, self.started.elapsed().as_secs_f32(), coloured);
        let (dim, bright) = (t.fg_faint, t.accent);
        let mixes = coloured.then(|| mixes(std::array::from_fn(|hue| t.channel(hue, true)), t.is_light()));
        let cell = px(2.);
        let logo = canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                for &(x, y, lit) in &cells {
                    let origin = point(bounds.left() + cell * x as f32, bounds.top() + cell * y as f32);
                    let colour = match lit {
                        Lit::Dim => dim,
                        Lit::Dense => bright,
                        Lit::Mix(lit) => mixes.map_or(bright, |mixes| mixes[lit as usize]),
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
                .child(div().flex_1().min_w_0().truncate().text_color(t.fg).child(label))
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

        let mut menu = div().flex().flex_col().w(t.ch * 54.).max_w_full();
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
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .gap(t.ch * 1.5)
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(t.font_size * 1.6)
                                            .line_height(t.row * 1.6)
                                            .text_color(t.fg)
                                            .child("traqueur"),
                                    )
                                    // Lowered from the middle to stand on the same line as
                                    // the larger name.
                                    .child(
                                        div()
                                            .relative()
                                            .top(t.font_size * 0.2)
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_color(t.fg_faint)
                                            .child(version()),
                                    ),
                            )
                            .child(div().text_color(t.fg_dim).truncate().child("tracker module player"))
                            .child(div().text_color(t.fg_faint).truncate().child(status)),
                    ),
            );
        #[cfg(target_family = "wasm")]
        if !crate::web::is_chromium() {
            menu = menu.child(
                div()
                    .flex()
                    .gap(t.ch)
                    .pt(t.pad * 3.)
                    .px(t.pad)
                    .text_color(t.yellow)
                    .child(
                        div()
                            .flex_none()
                            .w(t.ch * 2.)
                            .h(t.row)
                            .flex()
                            .items_center()
                            .child(icon(Icon::Warn, t.yellow, t.font_size)),
                    )
                    .child(div().flex_1().min_w_0().child(
                        "traqueur may run poorly in this browser, and cannot open folders directly. \
                         Chrome, Edge or another Chromium browser is recommended.",
                    )),
            );
        }
        menu = menu.child(section("get started", t));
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
                    .when_some(Self::folder_trouble(), |item, why| {
                        item.opacity(0.4).tooltip(tip("open a folder", None, Some(why)))
                    })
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
                    .child(div().min_w_0().truncate().text_color(t.fg_dim).child("or drop modules and folders anywhere")),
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
            )
            .child(section("about", t))
            .child(
                item("welcome-source", Icon::Away, "view the source".into(), "github", t)
                    .on_click(|_, _, cx| cx.open_url(env!("CARGO_PKG_REPOSITORY"))),
            );
        #[cfg(target_family = "wasm")]
        {
            menu = menu.child(
                item("welcome-download", Icon::Down, "download for desktop".into(), "coming soon", t)
                    .opacity(0.4)
                    .on_click(|_, _, cx| cx.open_url(concat!(env!("CARGO_PKG_REPOSITORY"), "/releases"))),
            );
        }

        // Centred where it fits, scrolling where it does not.
        div().id("welcome").flex_1().min_h_0().w_full().overflow_y_scroll().child(
            div().flex().flex_col().min_h_full().items_center().justify_center().p(t.pad * 2.).child(menu),
        )
    }
}

/// The version, and the commit it was built from where that is known.
fn version() -> SharedString {
    match option_env!("TRAQUEUR_COMMIT") {
        Some(commit) => format!("v{}  {commit}", env!("CARGO_PKG_VERSION")).into(),
        None => concat!("v", env!("CARGO_PKG_VERSION")).into(),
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
        assert!(!cells.iter().any(|(_, _, lit)| matches!(lit, Lit::Mix(_))));
    }

    #[test]
    fn the_coloured_traces_overlap_in_the_middle_and_come_apart_around_it() {
        for time in [0.0, 1.0, 2.7, 9.3, 40.0] {
            let cells = logo_cells(56, time, true);
            let mixed: Vec<_> = cells
                .iter()
                .filter_map(|&(x, y, lit)| if let Lit::Mix(lit) = lit { Some((x, y, lit)) } else { None })
                .collect();
            // All seven together somewhere, and each away from the others.
            assert!(mixed.iter().filter(|(_, _, lit)| lit.count_ones() == 7).count() > 20, "at {time}");
            let few = mixed.iter().filter(|(_, _, lit)| lit.count_ones() <= 3);
            assert_eq!(few.fold(0, |seen, (_, _, lit)| seen | lit), 0x7f, "at {time}");
            // Never on the rim of the glass.
            for (x, y, _) in mixed {
                let (x, y) = ((x as f32 + 0.5) / 28.0 - 1.0, (y as f32 + 0.5) / 28.0 - 1.0);
                assert!(x * x + y * y < 0.9, "({x}, {y})");
            }
        }
    }

    #[test]
    fn mixes_end_in_one_strong_colour_in_every_theme() {
        for name in crate::theme::theme_names(&Default::default()) {
            let mut config = crate::config::Config::default();
            config.ui.theme = name.clone();
            let (palette, _) = crate::theme::resolve_palette(&config);
            let t = Theme::build_for(&config, palette, "".into(), false);
            let mixes = mixes(std::array::from_fn(|hue| t.channel(hue, true)), t.is_light());
            for trace in 0..TRACES {
                let (alone, own) = (gpui::Rgba::from(mixes[1 << trace]), gpui::Rgba::from(t.channel(trace, true)));
                assert!((alone.r - own.r).abs() < 0.07 && (alone.g - own.g).abs() < 0.07, "{name}: {alone:?} {own:?}");
            }
            let middle = mixes[0x7f].l;
            assert!(if t.is_light() { middle < 0.2 } else { middle > 0.9 }, "{name}: {middle}");
        }
    }
}
