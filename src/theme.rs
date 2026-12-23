//! Color schemes and UI metrics.
//!
//! A [`Palette`] is sixteen semantic colors; every pixel of the UI is drawn
//! from one. The default is traqueur's own white on black; the other
//! built-ins follow well-known schemes and the trackers themselves. Users can override individual colors
//! or define whole themes in `config.toml`.

use crate::config::Config;
use gpui::{App, Global, Hsla, Pixels, SharedString, px, rgb};
use std::collections::BTreeMap;

/// Names of the palette slots, in the order they are documented.
#[allow(dead_code)]
pub const COLOR_NAMES: [&str; 16] = [
    "bg", "bg_alt", "bg_hover", "bg_sel", "border", "fg", "fg_dim", "fg_faint", "accent", "red", "green", "yellow",
    "blue", "purple", "aqua", "orange",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    /// Window background.
    pub bg: u32,
    /// Bars, headers, panels.
    pub bg_alt: u32,
    pub bg_hover: u32,
    /// Selected row.
    pub bg_sel: u32,
    pub border: u32,
    pub fg: u32,
    /// Secondary text.
    pub fg_dim: u32,
    /// Placeholders, punctuation.
    pub fg_faint: u32,
    /// Focus and active toggles.
    pub accent: u32,
    pub red: u32,
    pub green: u32,
    pub yellow: u32,
    pub blue: u32,
    pub purple: u32,
    pub aqua: u32,
    pub orange: u32,
}

impl Palette {
    fn slot(&mut self, name: &str) -> Option<&mut u32> {
        Some(match name {
            "bg" => &mut self.bg,
            "bg_alt" => &mut self.bg_alt,
            "bg_hover" => &mut self.bg_hover,
            "bg_sel" => &mut self.bg_sel,
            "border" => &mut self.border,
            "fg" => &mut self.fg,
            "fg_dim" => &mut self.fg_dim,
            "fg_faint" => &mut self.fg_faint,
            "accent" => &mut self.accent,
            "red" => &mut self.red,
            "green" => &mut self.green,
            "yellow" => &mut self.yellow,
            "blue" => &mut self.blue,
            "purple" => &mut self.purple,
            "aqua" => &mut self.aqua,
            "orange" => &mut self.orange,
            _ => return None,
        })
    }

    /// Apply `name = "#rrggbb"` overrides; returns problems found.
    pub fn apply(&mut self, overrides: &BTreeMap<String, String>) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, value) in overrides {
            if name == "base" {
                continue;
            }
            match (self.slot(name), parse_hex(value)) {
                (Some(slot), Some(c)) => *slot = c,
                (None, _) => problems.push(format!("unknown color '{name}'")),
                (_, None) => problems.push(format!("bad color '{value}' for '{name}'")),
            }
        }
        problems
    }
}

/// Parse `#rgb`, `#rrggbb` or the same without `#`.
pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches('#');
    match h.len() {
        6 => u32::from_str_radix(h, 16).ok(),
        3 => {
            let v = u32::from_str_radix(h, 16).ok()?;
            let (r, g, b) = ((v >> 8) & 15, (v >> 4) & 15, v & 15);
            Some((r * 17) << 16 | (g * 17) << 8 | b * 17)
        }
        _ => None,
    }
}

macro_rules! palette {
    ($($f:ident: $v:expr),* $(,)?) => { Palette { $($f: $v),* } };
}

/// Built-in schemes. The first is the default.
pub const BUILTIN: &[(&str, Palette)] = &[
    (
        // traqueur's own: white on black, and colours to match: neon, every
        // one of them at full saturation. These are Display P3 values where
        // the window is drawn in P3 (see `Theme::build`), so on a wide-gamut
        // display they sit outside what sRGB can show.
        "traqueur",
        palette!(bg: 0x000000, bg_alt: 0x080808, bg_hover: 0x1c1c1c, bg_sel: 0x303030, border: 0x2a2a2a,
                 fg: 0xffffff, fg_dim: 0xb0b0b0, fg_faint: 0x646464, accent: 0xffffff,
                 red: 0xff1464, green: 0x3dff1f, yellow: 0xffff00, blue: 0x14b4ff, purple: 0xe033ff,
                 aqua: 0x00fff0, orange: 0xff7a00),
    ),
    (
        // The same the other way up: black on white, its colours as saturated as
        // before and dark enough to read.
        "traqueur-light",
        palette!(bg: 0xffffff, bg_alt: 0xf2f2f2, bg_hover: 0xe2e2e2, bg_sel: 0xcccccc, border: 0xbcbcbc,
                 fg: 0x000000, fg_dim: 0x484848, fg_faint: 0x767676, accent: 0x000000,
                 red: 0xe6004c, green: 0x168a00, yellow: 0x8a7500, blue: 0x0066e0,
                 purple: 0xaa00d4, aqua: 0x008577, orange: 0xc85000),
    ),
    (
        "kanagawa",
        palette!(bg: 0x1f1f28, bg_alt: 0x16161d, bg_hover: 0x2a2a37, bg_sel: 0x2d4f67, border: 0x363646,
                 fg: 0xdcd7ba, fg_dim: 0xc8c093, fg_faint: 0x727169, accent: 0x7e9cd8,
                 red: 0xe46876, green: 0x98bb6c, yellow: 0xe6c384, blue: 0x7e9cd8, purple: 0x957fb8,
                 aqua: 0x7aa89f, orange: 0xffa066),
    ),
    (
        // kanagawa.nvim's Lotus. Its own comment grey is too pale here, so text
        // steps one ink darker throughout.
        "kanagawa-lotus",
        palette!(bg: 0xf2ecbc, bg_alt: 0xe5ddb0, bg_hover: 0xd5cea3, bg_sel: 0xb5cbd2, border: 0xc9cbd1,
                 fg: 0x43436c, fg_dim: 0x545464, fg_faint: 0x716e61, accent: 0x4d699b,
                 red: 0xc84053, green: 0x6f894e, yellow: 0x77713f, blue: 0x4d699b,
                 purple: 0x624c83, aqua: 0x597b75, orange: 0xcc6d00),
    ),
    (
        "gruvbox-dark",
        palette!(bg: 0x1d2021, bg_alt: 0x282828, bg_hover: 0x32302f, bg_sel: 0x45403d, border: 0x3c3836,
                 fg: 0xebdbb2, fg_dim: 0xa89984, fg_faint: 0x7d7065, accent: 0xfabd2f,
                 red: 0xfb4934, green: 0xb8bb26, yellow: 0xfabd2f, blue: 0x83a598, purple: 0xd3869b,
                 aqua: 0x8ec07c, orange: 0xfe8019),
    ),
    (
        "gruvbox-light",
        palette!(bg: 0xfbf1c7, bg_alt: 0xf2e5bc, bg_hover: 0xebdbb2, bg_sel: 0xd5c4a1, border: 0xd5c4a1,
                 fg: 0x3c3836, fg_dim: 0x665c54, fg_faint: 0x8e8071, accent: 0xb57614,
                 red: 0x9d0006, green: 0x79740e, yellow: 0xb57614, blue: 0x076678, purple: 0x8f3f71,
                 aqua: 0x427b58, orange: 0xaf3a03),
    ),
    (
        "catppuccin-mocha",
        palette!(bg: 0x1e1e2e, bg_alt: 0x181825, bg_hover: 0x313244, bg_sel: 0x45475a, border: 0x313244,
                 fg: 0xcdd6f4, fg_dim: 0xa6adc8, fg_faint: 0x6c7086, accent: 0xcba6f7,
                 red: 0xf38ba8, green: 0xa6e3a1, yellow: 0xf9e2af, blue: 0x89b4fa, purple: 0xcba6f7,
                 aqua: 0x94e2d5, orange: 0xfab387),
    ),
    (
        // Latte has no darker shades: its green, yellow and peach are darkened
        // from 40a02b, df8e1d and fe640b.
        "catppuccin-latte",
        palette!(bg: 0xeff1f5, bg_alt: 0xe6e9ef, bg_hover: 0xccd0da, bg_sel: 0xbcc0cc, border: 0xacb0be,
                 fg: 0x4c4f69, fg_dim: 0x6c6f85, fg_faint: 0x7c7f93, accent: 0x8839ef,
                 red: 0xd20f39, green: 0x3f9d2a, yellow: 0xc07a19, blue: 0x1e66f5,
                 purple: 0x8839ef, aqua: 0x179299, orange: 0xef5801),
    ),
    (
        "tokyo-night",
        palette!(bg: 0x1a1b26, bg_alt: 0x16161e, bg_hover: 0x292e42, bg_sel: 0x33467c, border: 0x292e42,
                 fg: 0xc0caf5, fg_dim: 0xa9b1d6, fg_faint: 0x5d668f, accent: 0x7aa2f7,
                 red: 0xf7768e, green: 0x9ece6a, yellow: 0xe0af68, blue: 0x7aa2f7, purple: 0xbb9af7,
                 aqua: 0x7dcfff, orange: 0xff9e64),
    ),
    (
        // fg_dim is Day's fg_dark (6172b0) darkened, to stay above the faint text.
        "tokyo-night-day",
        palette!(bg: 0xe1e2e7, bg_alt: 0xd0d5e3, bg_hover: 0xc4c8da, bg_sel: 0xb7c1e3, border: 0xb4b5b9,
                 fg: 0x3760bf, fg_dim: 0x515f99, fg_faint: 0x68709a, accent: 0x2e7de9,
                 red: 0xf52a65, green: 0x587539, yellow: 0x8c6c3e, blue: 0x2e7de9,
                 purple: 0x7847bd, aqua: 0x007197, orange: 0xb15c00),
    ),
    (
        "nord",
        palette!(bg: 0x2e3440, bg_alt: 0x3b4252, bg_hover: 0x434c5e, bg_sel: 0x4c566a, border: 0x434c5e,
                 fg: 0xd8dee9, fg_dim: 0xb4bccb, fg_faint: 0x828ea6, accent: 0x88c0d0,
                 red: 0xbf616a, green: 0xa3be8c, yellow: 0xebcb8b, blue: 0x81a1c1, purple: 0xb48ead,
                 aqua: 0x8fbcbb, orange: 0xd08770),
    ),
    (
        "dracula",
        palette!(bg: 0x282a36, bg_alt: 0x21222c, bg_hover: 0x343746, bg_sel: 0x44475a, border: 0x44475a,
                 fg: 0xf8f8f2, fg_dim: 0xbfc0d0, fg_faint: 0x6373a4, accent: 0xbd93f9,
                 red: 0xff5555, green: 0x50fa7b, yellow: 0xf1fa8c, blue: 0x8be9fd, purple: 0xbd93f9,
                 aqua: 0x8be9fd, orange: 0xffb86c),
    ),
    (
        "solarized-dark",
        palette!(bg: 0x002b36, bg_alt: 0x073642, bg_hover: 0x0a4352, bg_sel: 0x14505f, border: 0x0d4a59,
                 fg: 0x93a1a1, fg_dim: 0x839496, fg_faint: 0x6b7f84, accent: 0x268bd2,
                 red: 0xdc322f, green: 0x859900, yellow: 0xb58900, blue: 0x268bd2, purple: 0x6c71c4,
                 aqua: 0x2aa198, orange: 0xcb4b16),
    ),
    (
        // Text is one tone darker than Solarized assigns it. Hover, selection and
        // border are ours, as are a slightly darker green, yellow and cyan.
        "solarized-light",
        palette!(bg: 0xfdf6e3, bg_alt: 0xeee8d5, bg_hover: 0xe4ddc8, bg_sel: 0xd9d2bc, border: 0xcdc6b0,
                 fg: 0x073642, fg_dim: 0x586e75, fg_faint: 0x657b83, accent: 0x268bd2,
                 red: 0xdc322f, green: 0x829600, yellow: 0xb38700, blue: 0x268bd2,
                 purple: 0x6c71c4, aqua: 0x299d94, orange: 0xcb4b16),
    ),
    (
        "one-dark",
        palette!(bg: 0x282c34, bg_alt: 0x21252b, bg_hover: 0x2c313a, bg_sel: 0x3e4451, border: 0x3b4048,
                 fg: 0xabb2bf, fg_dim: 0x8b92a0, fg_faint: 0x6f7683, accent: 0x61afef,
                 red: 0xe06c75, green: 0x98c379, yellow: 0xe5c07b, blue: 0x61afef, purple: 0xc678dd,
                 aqua: 0x56b6c2, orange: 0xd19a66),
    ),
    (
        // Atom's One Light. Its mono-3 is darkened for faint text. It has no yellow
        // apart from a second orange, so that one is ours.
        "one-light",
        palette!(bg: 0xfafafa, bg_alt: 0xeaeaeb, bg_hover: 0xe2e2e3, bg_sel: 0xcbd2f9, border: 0xdbdbdc,
                 fg: 0x383a42, fg_dim: 0x696c77, fg_faint: 0x84858d, accent: 0x4078f2,
                 red: 0xe45649, green: 0x50a14f, yellow: 0x9a7b00, blue: 0x4078f2,
                 purple: 0xa626a4, aqua: 0x0184bc, orange: 0xb76b01),
    ),
    (
        // Green is the Neovim port's "leaf". Gold and rose (as orange) are darkened
        // from ea9d34 and d7827e; border and fg_dim are ours.
        "rose-pine-dawn",
        palette!(bg: 0xfaf4ed, bg_alt: 0xf2e9e1, bg_hover: 0xdfdad9, bg_sel: 0xcecacd, border: 0xbcb8c0,
                 fg: 0x464261, fg_dim: 0x5f5b7a, fg_faint: 0x797593, accent: 0x907aa9,
                 red: 0xb4637a, green: 0x6d8f89, yellow: 0xc67b15, blue: 0x286983,
                 purple: 0x907aa9, aqua: 0x56949f, orange: 0xd1716c),
    ),
    // --- after the trackers themselves ---------------------------------
    (
        // FastTracker 2: slate-blue chrome around a black pattern, yellow text.
        "fasttracker",
        palette!(bg: 0x000000, bg_alt: 0x3a4a6a, bg_hover: 0x4a5c80, bg_sel: 0x5a6e98, border: 0x6a7ea8,
                 fg: 0xffffff, fg_dim: 0xb8c4e4, fg_faint: 0x8998bc, accent: 0xf4f49c,
                 red: 0xf07070, green: 0x90e890, yellow: 0xf4f49c, blue: 0x90b0ff, purple: 0xc8a0f0,
                 aqua: 0x90e0e8, orange: 0xf0b868),
    ),
    (
        // Impulse Tracker: VGA green on black, khaki chrome.
        "impulse",
        palette!(bg: 0x000000, bg_alt: 0x3c382c, bg_hover: 0x504a38, bg_sel: 0x6a6248, border: 0x7a7254,
                 fg: 0x54fc54, fg_dim: 0xc4b68e, fg_faint: 0x8c8364, accent: 0xf4e9c1,
                 red: 0xfc5454, green: 0x54fc54, yellow: 0xfcfc54, blue: 0x7c7cfc, purple: 0xfc54fc,
                 aqua: 0x54fcfc, orange: 0xfca854),
    ),
    (
        // ProTracker on the Amiga: blue pattern text, grey bevelled chrome.
        "protracker",
        palette!(bg: 0x000000, bg_alt: 0x4a4a4a, bg_hover: 0x363636, bg_sel: 0x2a3f8c, border: 0x888888,
                 fg: 0x6f8fff, fg_dim: 0xbbbbbb, fg_faint: 0x989898, accent: 0xffffff,
                 red: 0xff5566, green: 0x66dd77, yellow: 0xeedd66, blue: 0x6f8fff, purple: 0xaa88ff,
                 aqua: 0x66ccdd, orange: 0xffaa55),
    ),
    (
        // Scream Tracker 3: deep teal panels, mint text.
        "screamtracker",
        palette!(bg: 0x000000, bg_alt: 0x163c38, bg_hover: 0x22544e, bg_sel: 0x2e6a62, border: 0x3a7a70,
                 fg: 0xe8f6ec, fg_dim: 0x8fd0b4, fg_faint: 0x508b79, accent: 0x6cf0b0,
                 red: 0xf07878, green: 0x6cf0b0, yellow: 0xf0e080, blue: 0x78b8f0, purple: 0xc090f0,
                 aqua: 0x70e0e0, orange: 0xf0a868),
    ),
    (
        // OpenMPT's default pattern colours: navy notes on white.
        "openmpt",
        palette!(bg: 0xffffff, bg_alt: 0xf0f0f0, bg_hover: 0xe2e8f2, bg_sel: 0xc6d4ee, border: 0xc4c4c4,
                 fg: 0x000080, fg_dim: 0x404040, fg_faint: 0x898989, accent: 0x000080,
                 red: 0x800000, green: 0x008000, yellow: 0x808000, blue: 0x000080, purple: 0x800080,
                 aqua: 0x008080, orange: 0xa05000),
    ),
    (
        // MilkyTracker: steel-blue chrome, pastel columns.
        "milkytracker",
        palette!(bg: 0x000000, bg_alt: 0x263646, bg_hover: 0x32485c, bg_sel: 0x406080, border: 0x466a8c,
                 fg: 0xffffff, fg_dim: 0xa8c0d8, fg_faint: 0x698199, accent: 0x80e0ff,
                 red: 0xff8080, green: 0x80ff80, yellow: 0xffe080, blue: 0x80a0ff, purple: 0xff80e0,
                 aqua: 0x80e0ff, orange: 0xffb060),
    ),
    (
        // Renoise: charcoal with an orange accent.
        "renoise",
        palette!(bg: 0x1a1a1a, bg_alt: 0x262626, bg_hover: 0x333333, bg_sel: 0x4a3c2c, border: 0x3a3a3a,
                 fg: 0xe6e6e6, fg_dim: 0xa0a0a0, fg_faint: 0x707070, accent: 0xff8a1e,
                 red: 0xe05858, green: 0x90d060, yellow: 0xf0d050, blue: 0x60a8f0, purple: 0xb080f0,
                 aqua: 0x50d0c0, orange: 0xff8a1e),
    ),
];

pub const DEFAULT_THEME: &str = BUILTIN[0].0;

fn builtin(name: &str) -> Option<Palette> {
    BUILTIN.iter().find(|(n, _)| *n == name).map(|(_, p)| *p)
}

/// Every selectable theme name: built-ins, then user-defined.
pub fn theme_names(cfg: &Config) -> Vec<String> {
    let mut names: Vec<String> = BUILTIN.iter().map(|(n, _)| n.to_string()).collect();
    names.extend(cfg.themes.keys().filter(|k| builtin(k).is_none()).cloned());
    names
}

/// Resolve the configured palette: theme (built-in or user, optionally based
/// on another) with `[colors]` overrides on top.
pub fn resolve_palette(cfg: &Config) -> (Palette, Vec<String>) {
    let mut problems = Vec::new();
    let name = cfg.ui.theme.as_str();
    let mut palette = match (cfg.themes.get(name), builtin(name)) {
        (Some(user), built) => {
            let base = user.get("base").and_then(|b| builtin(b)).or(built).unwrap_or(BUILTIN[0].1);
            let mut p = base;
            problems.extend(p.apply(user).into_iter().map(|e| format!("theme {name}: {e}")));
            p
        }
        (None, Some(p)) => p,
        (None, None) => {
            problems.push(format!("unknown theme '{name}', using {DEFAULT_THEME}"));
            BUILTIN[0].1
        }
    };
    problems.extend(palette.apply(&cfg.colors).into_iter().map(|e| format!("colors: {e}")));
    (palette, problems)
}

/// Whether windows are drawn in Display P3 rather than sRGB: where the
/// platform lets the app say so.
pub const SURFACE_IS_P3: bool = cfg!(target_os = "macos");

/// The Display P3 colour that looks the same as an sRGB one.
fn srgb_to_p3(color: u32) -> gpui::Rgba {
    // Both spaces share sRGB's transfer curve; they differ in primaries.
    let decode = |byte: u32| {
        let value = (byte & 0xFF) as f32 / 255.0;
        if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
    };
    let encode = |value: f32| {
        let value = value.clamp(0.0, 1.0);
        if value <= 0.003_130_8 { value * 12.92 } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 }
    };
    let (r, g, b) = (decode(color >> 16), decode(color >> 8), decode(color));
    gpui::Rgba {
        r: encode(0.822_462 * r + 0.177_538 * g),
        g: encode(0.033_194 * r + 0.966_806 * g),
        b: encode(0.017_083 * r + 0.072_397 * g + 0.910_520 * b),
        a: 1.0,
    }
}

/// The resolved look, installed as a GPUI global.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub bg: Hsla,
    pub bg_alt: Hsla,
    pub bg_hover: Hsla,
    pub bg_sel: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
    pub fg_dim: Hsla,
    pub fg_faint: Hsla,
    pub accent: Hsla,
    pub red: Hsla,
    pub green: Hsla,
    pub yellow: Hsla,
    pub blue: Hsla,
    pub purple: Hsla,
    pub aqua: Hsla,
    pub orange: Hsla,
    pub font: SharedString,
    pub font_size: Pixels,
    /// Height of one text row.
    pub row: Pixels,
    /// Base padding unit.
    pub pad: Pixels,
    pub radius: Pixels,
    /// Advance width of one character cell (monospace assumption).
    pub ch: Pixels,
}

impl Global for Theme {}

impl Theme {
    pub fn build(cfg: &Config, palette: Palette, font: SharedString) -> Theme {
        Theme::build_for(cfg, palette, font, SURFACE_IS_P3)
    }

    /// Like [`Theme::build`], for a surface that is in Display P3 or not:
    /// the window's, or a video's, which is always sRGB.
    pub fn build_for(cfg: &Config, palette: Palette, font: SharedString, p3: bool) -> Theme {
        // Where the window is drawn in Display P3 (macOS), a colour's
        // numbers mean P3. Themes are written in sRGB, so their colours are
        // translated to look as they were meant to; the default theme's are
        // left as they are, which puts them in the wider gamut.
        let native = cfg.ui.wide_gamut && cfg.ui.theme == DEFAULT_THEME;
        let translate = p3 && !native;
        let c = |v: u32| if translate { Hsla::from(srgb_to_p3(v)) } else { Hsla::from(rgb(v)) };
        let size = cfg.ui.font_size.clamp(7.0, 40.0);
        let row = (size * cfg.ui.line_height.clamp(1.0, 2.5)).round();
        Theme {
            bg: c(palette.bg),
            bg_alt: c(palette.bg_alt),
            bg_hover: c(palette.bg_hover),
            bg_sel: c(palette.bg_sel),
            border: c(palette.border),
            fg: c(palette.fg),
            fg_dim: c(palette.fg_dim),
            fg_faint: c(palette.fg_faint),
            accent: c(palette.accent),
            red: c(palette.red),
            green: c(palette.green),
            yellow: c(palette.yellow),
            blue: c(palette.blue),
            purple: c(palette.purple),
            aqua: c(palette.aqua),
            orange: c(palette.orange),
            font,
            font_size: px(size),
            row: px(row),
            pad: px(cfg.ui.padding.clamp(0.0, 16.0)),
            radius: px(cfg.ui.radius.clamp(0.0, 12.0)),
            // Refined after the first text measurement.
            ch: px(size * 0.6),
        }
    }

    pub fn get(cx: &App) -> &Theme {
        cx.global::<Theme>()
    }

    /// The colour for a channel's scope and header: the accent, or one of
    /// the palette's hues in turn when channel colours are on.
    pub fn channel(&self, channel: usize, coloured: bool) -> Hsla {
        if !coloured {
            return self.accent;
        }
        let hues = [self.blue, self.aqua, self.green, self.yellow, self.orange, self.red, self.purple];
        hues[channel % hues.len()]
    }

    /// True when the background is lighter than the text.
    pub fn is_light(&self) -> bool {
        self.bg.l > self.fg.l
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn greys_survive_the_move_to_p3_and_hues_pull_in() {
        for grey in [0x000000u32, 0x808080, 0xffffff] {
            let p3 = srgb_to_p3(grey);
            let level = (grey & 0xFF) as f32 / 255.0;
            assert!((p3.r - level).abs() < 0.002 && (p3.g - level).abs() < 0.002 && (p3.b - level).abs() < 0.002);
        }
        // sRGB's pure red is well inside P3: less than full red, with a
        // little green and blue.
        let red = srgb_to_p3(0xff0000);
        assert!(red.r > 0.9 && red.r < 0.95 && red.g > 0.15 && red.g < 0.25 && red.b > 0.1 && red.b < 0.2, "{red:?}");
    }

    use super::*;

    #[test]
    fn hex_parsing() {
        assert_eq!(parse_hex("#1d2021"), Some(0x1d2021));
        assert_eq!(parse_hex("FABD2F"), Some(0xfabd2f));
        assert_eq!(parse_hex("#fa0"), Some(0xffaa00));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("nothex"), None);
    }

    #[test]
    fn every_builtin_names_every_slot() {
        for (name, p) in BUILTIN {
            let mut p = *p;
            for slot in COLOR_NAMES {
                assert!(p.slot(slot).is_some(), "{name}.{slot}");
            }
            assert_ne!(p.bg, p.fg, "{name}");
        }
    }

    /// WCAG's contrast ratio, 1 to 21.
    fn contrast(a: u32, b: u32) -> f32 {
        let luminance = |color: u32| {
            [(16, 0.2126), (8, 0.7152), (0, 0.0722)].iter().fold(0.0, |sum, (shift, weight)| {
                let value = ((color >> shift) & 0xFF) as f32 / 255.0;
                sum + weight * if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
            })
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_stands_out_in_every_builtin() {
        for (name, p) in BUILTIN {
            // Even the faintest text carries meaning: labels, times, keys.
            for (what, text, under) in [
                ("fg_faint on bg", p.fg_faint, p.bg),
                ("fg_faint on bg_alt", p.fg_faint, p.bg_alt),
                ("fg_dim on bg_alt", p.fg_dim, p.bg_alt),
                ("fg on bg_hover", p.fg, p.bg_hover),
                ("fg on bg_sel", p.fg, p.bg_sel),
            ] {
                let ratio = contrast(text, under);
                assert!(ratio >= 3.0, "{name}: {what} is {ratio:.1}");
            }
        }
    }

    #[test]
    fn hues_stand_out_on_light_backgrounds() {
        // The pattern and the thin oscilloscope traces are drawn in these.
        for (name, p) in BUILTIN.iter().filter(|(_, p)| contrast(p.bg, 0) > contrast(p.fg, 0)) {
            for slot in &COLOR_NAMES[8..] {
                let mut p = *p;
                let ratio = contrast(*p.slot(slot).unwrap(), p.bg);
                assert!(ratio >= 3.0, "{name}: {slot} is {ratio:.2}");
            }
        }
    }

    #[test]
    fn resolution_layers_overrides() {
        let mut cfg = Config::default();
        assert_eq!(resolve_palette(&cfg).0, BUILTIN[0].1);

        cfg.colors.insert("accent".into(), "#ff00ff".into());
        cfg.colors.insert("nope".into(), "#000000".into());
        cfg.colors.insert("fg".into(), "zzz".into());
        let (p, problems) = resolve_palette(&cfg);
        assert_eq!(p.accent, 0xff00ff);
        assert_eq!(p.fg, BUILTIN[0].1.fg);
        assert_eq!(problems.len(), 2);

        cfg.colors.clear();
        cfg.ui.theme = "mine".into();
        cfg.themes.insert(
            "mine".into(),
            [("base".to_string(), "nord".to_string()), ("bg".to_string(), "#000".to_string())].into(),
        );
        let (p, problems) = resolve_palette(&cfg);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(p.bg, 0);
        assert_eq!(p.fg, builtin("nord").unwrap().fg);
        assert!(theme_names(&cfg).contains(&"mine".to_string()));

        cfg.ui.theme = "missing".into();
        let (p, problems) = resolve_palette(&cfg);
        assert_eq!(p, BUILTIN[0].1);
        assert_eq!(problems.len(), 1);
    }
}
