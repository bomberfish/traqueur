//! Hover tooltips: a title, an optional key hint and an optional
//! explanation. Used to explain terse labels without spending screen space.
//!
//! GPUI lays tooltips out at their minimum content size, which squeezes text
//! to its longest word (or lets it overflow the box). So each tooltip gets an
//! explicit width computed from its text, capped so long explanations wrap.

use gpui::{AnyView, App, Context, Pixels, SharedString, Window, div, prelude::*, px};

use crate::theme::Theme;

/// Widest a tooltip gets, in character cells; longer text wraps.
const MAX_COLS: f32 = 52.0;

pub struct Tip {
    title: SharedString,
    keys: Option<SharedString>,
    body: Option<SharedString>,
}

impl Tip {
    /// Content width in character cells: the wider of the title row and the
    /// body (up to the cap).
    fn cols(&self) -> f32 {
        let count = |text: &str| text.chars().count() as f32;
        let head = count(&self.title) + self.keys.as_deref().map_or(0.0, |keys| count(keys) + 2.0);
        let body = self.body.as_deref().map_or(0.0, count);
        head.max(body.min(MAX_COLS))
    }

    fn width(&self, t: &Theme) -> Pixels {
        // Content, horizontal padding, border, and a cell of slack for
        // rounding in glyph advances.
        t.ch * (self.cols() + 1.0) + t.pad * 3.0 + px(2.)
    }
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::get(cx);
        div()
            .flex()
            .flex_col()
            .w(self.width(t))
            .px(t.pad * 1.5)
            .py(t.pad)
            .gap(px(1.))
            .bg(t.bg_alt)
            .border_1()
            .border_color(t.border)
            .rounded(t.radius)
            .font_family(t.font.clone())
            .text_size(t.font_size)
            .line_height(t.row)
            .child(
                div()
                    .flex()
                    .gap(t.ch * 2.)
                    .justify_between()
                    .whitespace_nowrap()
                    .child(div().text_color(t.fg).child(self.title.clone()))
                    .children(self.keys.clone().map(|keys| div().flex_none().text_color(t.yellow).child(keys))),
            )
            .children(self.body.clone().map(|body| div().w_full().text_color(t.fg_dim).child(body)))
    }
}

/// A tooltip builder for `.tooltip(...)`.
pub fn tip(
    title: impl Into<SharedString>,
    keys: Option<&'static str>,
    body: Option<&str>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let title = title.into();
    let keys: Option<SharedString> = keys.map(Into::into);
    let body: Option<SharedString> = body.map(|body| SharedString::from(body.to_owned()));
    move |_, cx| {
        let tip = Tip { title: title.clone(), keys: keys.clone(), body: body.clone() };
        cx.new(|_| tip).into()
    }
}

/// The platform's primary modifier, as written in key hints.
pub const MOD: &str = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };

/// A key hint with the platform's primary modifier in front: `mod_key!("-o")`.
#[cfg(target_os = "macos")]
macro_rules! mod_key {
    ($key:literal) => {
        concat!("cmd", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! mod_key {
    ($key:literal) => {
        concat!("ctrl", $key)
    };
}
pub(crate) use mod_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_follows_the_text() {
        let short = Tip { title: "stop".into(), keys: Some(".".into()), body: None };
        assert_eq!(short.cols(), 4.0 + 1.0 + 2.0);
        let long = Tip {
            title: "amiga".into(),
            keys: None,
            body: Some("emulate the sound chip of the Amiga for MOD files, including its output filter".into()),
        };
        assert_eq!(long.cols(), MAX_COLS, "long bodies wrap at the cap");
    }
}
