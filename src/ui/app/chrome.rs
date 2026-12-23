//! The window's fixed furniture: top bar (which doubles as the title bar),
//! the waveform seek bar, the status bar and the key reference.

use gpui::{
    Bounds, CursorStyle, Decorations, Div, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    ResizeEdge, ScrollEvent, WindowControlArea, canvas, fill, point, relative, size,
};

use super::*;
use crate::config::Repeat;
use crate::ui::icons::{Icon, icon};
use crate::ui::tip::{MOD, mod_key, tip};

/// Height of the waveform seek bar.
pub(crate) fn seek_height(t: &Theme) -> Pixels {
    (t.row * 1.5).round()
}

/// Height of the top bar: room for a row of text, however large.
pub(crate) fn bar_height(t: &Theme) -> Pixels {
    px(TITLEBAR_HEIGHT).max(t.row + px(1.))
}

/// Snaps a length to whole device pixels so hairlines stay crisp.
pub(crate) fn snap(value: Pixels, scale: f32) -> Pixels {
    px(((value / px(1.)) * scale).round() / scale)
}

impl Traqueur {
    // ---- top bar -------------------------------------------------------------

    pub(super) fn render_top_bar(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let playing = self.is_playing();
        let repeat = self.cfg.config.playback.repeat;
        let shuffle = self.cfg.config.playback.shuffle;
        let ui = &self.cfg.config.ui;

        let transport = |id: &'static str,
                         kind: Icon,
                         title: &'static str,
                         keys: &'static str,
                         t: &Theme| {
            self.icon_chip(kind, None, false, t).id(id).tooltip(tip(title, Some(keys), None))
        };

        let (title, artist): (SharedString, SharedString) = match (&self.track, self.loading) {
            (Some(track), _) => (track.display_title().to_string().into(), "".into()),
            (None, true) => ("loading".into(), "".into()),
            (None, false) => ("traqueur".into(), "".into()),
        };
        let format: Option<SharedString> = self
            .track
            .as_ref()
            .map(|track| format!("{} {}ch", track.format.to_lowercase(), track.channels).into());

        let duration = format_time(self.duration());
        // As wide as the length from the start, so that nothing to its right
        // moves when the minutes gain a digit.
        let position = format!("{:>width$}", format_time(self.position()), width = duration.len());
        let volume = self.cfg.config.audio.volume;

        let mut bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(t.pad)
            .px(t.pad)
            .h(bar_height(t))
            .bg(t.bg_alt)
            .border_b_1()
            .border_color(t.border)
            // Doubles as the window title bar. Buttons in it occlude it, so
            // pressing them never drags or zooms the window.
            .window_control_area(WindowControlArea::Drag)
            // Windows drags by the area above; macOS and Linux have to be asked.
            .when(cfg!(any(target_os = "macos", target_os = "linux")), |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, _| {
                        if window.is_fullscreen() && !cfg!(target_os = "macos") {
                            // There is nowhere to move it, and zooming would
                            // show only on leaving fullscreen.
                            this.bar_drag = false;
                        } else if event.click_count == 2 {
                            this.bar_drag = false;
                            // GPUI's does nothing outside macOS.
                            if cfg!(target_os = "macos") {
                                window.titlebar_double_click();
                            } else {
                                window.zoom_window();
                            }
                        } else {
                            this.bar_drag = true;
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
                    if this.bar_drag && event.pressed_button == Some(MouseButton::Left) {
                        this.bar_drag = false;
                        window.start_window_move();
                    }
                }))
            })
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |d| {
                d.pl(px(TRAFFIC_LIGHTS_WIDTH))
            });

        bar = bar
            .child(
                transport("prev", Icon::Prev, "previous", "p", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.step_track(false, cx)),
                ),
            )
            .child(
                transport(
                    "play",
                    if playing { Icon::Pause } else { Icon::Play },
                    if playing { "pause" } else { "play" },
                    "space",
                    t,
                )
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_play(cx))),
            )
            .child(
                transport("stop", Icon::Stop, "stop", ".", t)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.stop(cx))),
            )
            .child(
                transport("next", Icon::Next, "next", "n", t).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.step_track(true, cx)),
                ),
            )
            .child(self.sep(t))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(3.))
                    .child(div().text_color(t.fg).child(position))
                    .child(div().text_color(t.fg_faint).child("/"))
                    .child(div().text_color(t.fg_dim).child(duration)),
            )
            .child(self.sep(t))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .gap(t.ch)
                    .items_center()
                    .on_mouse_down(MouseButton::Right, Self::menu_on_right_click(cx, Self::song_menu))
                    .child(
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .truncate()
                            .text_color(if self.track.is_some() { t.fg } else { t.fg_dim })
                            .child(title),
                    )
                    .when(!artist.is_empty(), |d| {
                        d.child(div().flex_shrink(1.).min_w_0().truncate().text_color(t.fg_dim).child(artist))
                    })
                    // The first to go where there is no room for both.
                    .children(format.map(|format| {
                        div().flex_shrink(100.).min_w_0().truncate().text_color(t.fg_faint).child(format)
                    })),
            );

        // Right-hand side.
        bar = bar
            .child(
                self.icon_chip(
                    Icon::Repeat,
                    (repeat != Repeat::Off).then(|| repeat.label().into()),
                    repeat != Repeat::Off,
                    t,
                )
                .id("repeat")
                .tooltip(tip(
                    format!("repeat: {}", repeat.label()),
                    Some("r"),
                    Some("off, all (loop the playlist) or one (loop this song seamlessly)"),
                ))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.on_cycle_repeat(&CycleRepeat, window, cx)),
                ),
            )
            .child(
                self.icon_chip(Icon::Shuffle, None, shuffle, t)
                    .id("shuffle")
                    .tooltip(tip("shuffle", Some("s"), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_shuffle(&ToggleShuffle, window, cx)),
                    ),
            )
            .child(
                self.icon_chip(Icon::Mix, None, self.cfg.config.playback.automix, t)
                    .id("automix")
                    .tooltip(tip(
                        "automix",
                        Some("m"),
                        Some("mix each song into the next, in tempo and key (not while shuffling or repeating one song)"),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_automix(&ToggleAutomix, window, cx)),
                    ),
            )
            .child(self.sep(t))
            .child(self.render_volume(volume, t, cx))
            .child(self.sep(t))
            .child(
                self.icon_chip(Icon::PanelLeft, None, ui.sidebar, t)
                    .id("toggle-sidebar")
                    .tooltip(tip("playlist", Some(mod_key!("-b")), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_sidebar(&ToggleSidebar, window, cx)),
                    ),
            )
            .child(
                self.icon_chip(Icon::Wave, None, ui.scopes, t)
                    .id("toggle-scopes")
                    .tooltip(tip("oscilloscopes", Some("v"), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_scopes(&ToggleScopes, window, cx)),
                    ),
            )
            .child(
                self.icon_chip(Icon::PanelRight, None, ui.detail, t)
                    .id("toggle-detail")
                    .tooltip(tip("details", Some(mod_key!("-i")), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_detail(&ToggleDetail, window, cx)),
                    ),
            )
            .child(self.sep(t))
            .child(
                self.icon_chip(Icon::Help, None, self.show_help, t)
                    .id("help")
                    .tooltip(tip("keys", Some("?"), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_help(&ToggleHelp, window, cx)),
                    ),
            )
            .child(
                self.icon_chip(Icon::Gear, None, self.show_settings, t)
                    .id("settings")
                    .tooltip(tip("settings", Some(mod_key!("-,")), None))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.on_toggle_settings(&ToggleSettings, window, cx)),
                    ),
            );
        // Where the top bar replaces the native title bar and the platform
        // draws no buttons of its own, provide them.
        let own_controls = cfg!(target_os = "windows")
            || (cfg!(not(target_os = "macos"))
                && matches!(window.window_decorations(), gpui::Decorations::Client { .. }));
        if own_controls && !window.is_fullscreen() {
            bar = bar
                .child(self.sep(t))
                .child(
                    self.icon_chip(Icon::Minus, None, false, t)
                        .id("window-minimise")
                        .window_control_area(WindowControlArea::Min)
                        .on_click(cx.listener(|_, _, window, _| window.minimize_window())),
                )
                .child(
                    self.icon_chip(Icon::Square, None, false, t)
                        .id("window-maximise")
                        .window_control_area(WindowControlArea::Max)
                        .on_click(cx.listener(|_, _, window, _| window.zoom_window())),
                )
                .child(
                    self.icon_chip(Icon::Close, None, false, t)
                        .id("window-close")
                        .window_control_area(WindowControlArea::Close)
                        .on_click(cx.listener(|this, _, window, cx| this.on_quit(&Quit, window, cx))),
                );
        }
        bar
    }

    /// A bar in segments, lit as far as `level` (0 to 1), which leaves where
    /// it is in `place` for dragging.
    pub(super) fn level_bar(
        &self,
        level: f32,
        segments: usize,
        place: fn(&mut Visuals) -> &mut Bounds<Pixels>,
        t: &Theme,
    ) -> gpui::Canvas<()> {
        let visuals = self.visuals.clone();
        let (lit, unlit) = (t.fg, t.border);
        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                *place(&mut visuals.borrow_mut()) = bounds;
                let scale = window.scale_factor();
                let pitch = snap(bounds.size.width / segments as f32, scale);
                let width = (pitch - px(1.)).max(px(1.));
                let height = snap(bounds.size.height * 0.5, scale);
                let top = snap(bounds.top() + (bounds.size.height - height) / 2.0, scale);
                let lit_segments = (level * segments as f32).round() as usize;
                for segment in 0..segments {
                    let origin = point(snap(bounds.left(), scale) + pitch * segment as f32, top);
                    let color = if segment < lit_segments { lit } else { unlit };
                    window.paint_quad(fill(Bounds::new(origin, size(width, height)), color));
                }
            },
        )
        .h(t.row)
    }

    /// Speaker icon, a segmented level bar that drags and scrolls, and the
    /// level in percent.
    fn render_volume(&self, volume: f32, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.level_bar(volume, 16, |visuals| &mut visuals.volume_bounds, t).w(t.ch * 10.);

        div()
            .id("volume")
            .flex()
            .flex_none()
            .items_center()
            .gap(t.pad)
            .h(t.row)
            .px(t.pad)
            .cursor_pointer()
            .occlude()
            .tooltip(tip("volume", Some("up / down"), None))
            .child(icon(Icon::Volume, t.fg_dim, t.font_size))
            .child(bar)
            .child(
                div()
                    .w(t.ch * 3.)
                    .flex()
                    .justify_end()
                    .text_color(t.fg_dim)
                    .child(format!("{:.0}", volume * 100.0)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.drag = Some(Drag::Volume);
                    this.drag_to(event.position, cx);
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(16.));
                let step = (delta.y / px(1.)) + (delta.x / px(1.));
                if step.abs() > 0.01 {
                    this.set_volume(this.cfg.config.audio.volume + step.signum() * 0.02, cx);
                }
            }))
    }

    // ---- seek bar --------------------------------------------------------------

    /// A bar-graph outline of the whole song; click or drag to seek.
    pub(super) fn render_seek_bar(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let overview = self.overview.clone();
        let duration = self.duration();
        let fraction = if duration > 0.0 { (self.position() / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let loaded = self.track.is_some();
        let visuals = self.visuals.clone();
        let (played, pending, line, faint) = (t.fg, t.fg_faint, t.accent, t.border);
        // The time under the pointer, which is where a click would go.
        let pointed = self.seek_hover.filter(|_| loaded).zip(self.mono.clone());
        let theme = pointed.is_some().then(|| t.clone());

        let bars = canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                visuals.borrow_mut().seek_bounds = bounds;
                let scale = window.scale_factor();
                let width = bounds.size.width;
                let middle = snap(bounds.top() + bounds.size.height / 2.0, scale);
                let half = bounds.size.height / 2.0 - px(3.);
                let pitch = px(3.);
                let columns = ((width / pitch).floor() as usize).max(1);
                let head = snap(bounds.left() + width * fraction, scale);

                match overview.as_deref() {
                    Some(overview) if !overview.is_empty() => {
                        for column in 0..columns {
                            let from = column * overview.len() / columns;
                            let to = ((column + 1) * overview.len() / columns).clamp(from + 1, overview.len());
                            let (mut low, mut high) = (0.0f32, 0.0f32);
                            for [bucket_low, bucket_high] in &overview[from..to] {
                                low = low.min(*bucket_low);
                                high = high.max(*bucket_high);
                            }
                            // A square-root curve lifts quiet passages into view.
                            let up = snap(half * high.max(0.0).sqrt(), scale).max(px(0.5));
                            let down = snap(half * (-low).max(0.0).sqrt(), scale).max(px(0.5));
                            let x = snap(bounds.left() + pitch * column as f32, scale);
                            let color = if x < head { played } else { pending };
                            window.paint_quad(fill(
                                Bounds::new(point(x, middle - up), size(px(2.), up + down)),
                                color,
                            ));
                        }
                    }
                    _ => {
                        window.paint_quad(fill(
                            Bounds::new(point(bounds.left(), middle), size(width, px(1.))),
                            faint,
                        ));
                        if loaded {
                            window.paint_quad(fill(
                                Bounds::new(point(bounds.left(), middle), size(head - bounds.left(), px(1.))),
                                played,
                            ));
                        }
                    }
                }
                if loaded {
                    window.paint_quad(fill(
                        Bounds::new(point(head, bounds.top()), size(px(1.), bounds.size.height)),
                        line,
                    ));
                }
                if let (Some((at, mono)), Some(t)) = (&pointed, &theme) {
                    let x = snap(bounds.left() + width * *at, scale);
                    window.paint_quad(fill(
                        Bounds::new(point(x, bounds.top()), size(px(1.), bounds.size.height)),
                        t.fg_dim,
                    ));
                    let text = format_time(*at as f64 * duration);
                    let label = size(t.ch * (text.len() as f32 + 1.0), t.row);
                    // To the right of the pointer, or its left near the end.
                    let left = if x + px(1.) + label.width > bounds.right() { x - label.width } else { x + px(1.) };
                    let origin = point(left, snap(bounds.top() + (bounds.size.height - t.row) / 2.0, scale));
                    window.paint_quad(fill(Bounds::new(origin, label), t.bg_alt));
                    let baseline = origin.y + mono.baseline(t.font_size, t.row, window);
                    mono.paint(window, &text, point(left + t.ch * 0.5, baseline), t.font_size, t.ch, t.fg);
                }
            },
        )
        .size_full();

        div()
            .id("seek")
            .flex_none()
            .w_full()
            .h(seek_height(t))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.border)
            .when(loaded, |d| d.cursor_pointer())
            .child(bars)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                let bounds = this.visuals.borrow().seek_bounds;
                if this.track.is_some() && bounds.size.width > px(0.) {
                    this.seek_hover = Some(((event.position.x - bounds.left()) / bounds.size.width).clamp(0.0, 1.0));
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, inside: &bool, _, cx| {
                if !inside && this.seek_hover.take().is_some() {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if this.track.is_some() {
                        this.drag = Some(Drag::Seek);
                        this.drag_to(event.position, cx);
                    }
                }),
            )
    }

    /// Moves whichever slider is being dragged to the mouse position.
    pub(super) fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let fraction = |bounds: Bounds<Pixels>| {
            if bounds.size.width <= px(0.) {
                return 0.0;
            }
            ((position.x - bounds.left()) / bounds.size.width).clamp(0.0, 1.0)
        };
        match self.drag {
            Some(Drag::Seek) => {
                let bounds = self.visuals.borrow().seek_bounds;
                let seconds = fraction(bounds) as f64 * self.duration();
                // Scrub: the engine follows the cursor as it moves.
                if self.seek_preview != Some(seconds) {
                    self.seek_preview = Some(seconds);
                    self.scrub_to(seconds, cx);
                }
            }
            Some(Drag::Volume) => {
                let bounds = self.visuals.borrow().volume_bounds;
                self.set_volume(fraction(bounds), cx);
            }
            Some(Drag::VideoRate) => {
                let bounds = self.visuals.borrow().rate_bounds;
                self.set_video_rate(fraction(bounds), cx);
            }
            None => {}
        }
    }

    pub(super) fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            if let Some(seconds) = self.seek_preview.take() {
                self.end_scrub(seconds, cx);
            }
            self.wake(cx);
        }
    }

    // ---- window edges ----------------------------------------------------------

    /// Strips along the window's edges that resize it, on Linux where the
    /// desktop draws no frame to do it with (GNOME on Wayland).
    ///
    /// They are left out while something is dragged, which could not be
    /// dropped on them.
    pub(super) fn render_window_edges(&self, window: &Window, cx: &App) -> Vec<Div> {
        const EDGE: Pixels = px(4.);
        const CORNER: Pixels = px(8.);

        let Decorations::Client { tiling } = window.window_decorations() else { return Vec::new() };
        if !cfg!(target_os = "linux") || window.is_maximized() || window.is_fullscreen() || cx.has_active_drag() {
            return Vec::new();
        }
        let strip = |edge: ResizeEdge, cursor: CursorStyle| {
            div()
                .absolute()
                .cursor(cursor)
                // What is underneath can still be scrolled.
                .block_mouse_except_scroll()
                .on_mouse_down(MouseButton::Left, move |_, window, _| window.start_window_resize(edge))
        };
        let (top, bottom, left, right) = (!tiling.top, !tiling.bottom, !tiling.left, !tiling.right);
        let (rising, falling) = (CursorStyle::ResizeUpRightDownLeft, CursorStyle::ResizeUpLeftDownRight);
        // The corners last, over the ends of the sides.
        [
            (top, strip(ResizeEdge::Top, CursorStyle::ResizeUpDown).top_0().left_0().w_full().h(EDGE)),
            (bottom, strip(ResizeEdge::Bottom, CursorStyle::ResizeUpDown).bottom_0().left_0().w_full().h(EDGE)),
            (left, strip(ResizeEdge::Left, CursorStyle::ResizeLeftRight).top_0().left_0().h_full().w(EDGE)),
            (right, strip(ResizeEdge::Right, CursorStyle::ResizeLeftRight).top_0().right_0().h_full().w(EDGE)),
            (top && left, strip(ResizeEdge::TopLeft, falling).top_0().left_0().size(CORNER)),
            (top && right, strip(ResizeEdge::TopRight, rising).top_0().right_0().size(CORNER)),
            (bottom && left, strip(ResizeEdge::BottomLeft, rising).bottom_0().left_0().size(CORNER)),
            (bottom && right, strip(ResizeEdge::BottomRight, falling).bottom_0().right_0().size(CORNER)),
        ]
        .into_iter()
        .filter_map(|(free, strip)| free.then_some(strip))
        .collect()
    }

    // ---- status bar ------------------------------------------------------------

    pub(super) fn render_status_bar(&self, t: &Theme) -> Div {
        let audio = self.exporting.as_ref().map(|(format, progress)| (*format, progress));
        let video = self.video_export.as_ref().map(|progress| ("video", progress));
        let exports: Vec<Div> = [audio, video]
            .into_iter()
            .flatten()
            .map(|(what, progress)| {
                let done = progress.done.load(std::sync::atomic::Ordering::Relaxed) as f32 / 1000.0;
                progress_fill(format!("exporting {what} {:.0}%", done * 100.0).into(), done, t)
            })
            .collect();
        // An export can take minutes: what happens meanwhile is shown for a
        // moment before its progress comes back.
        let notice = self.notice.as_ref().filter(|notice| exports.is_empty() || notice.fresh());
        let (text, color): (SharedString, Hsla) = match notice {
            Some(notice) => {
                (notice.text.clone(), if notice.level == NoticeLevel::Error { t.red } else { t.fg_dim })
            }
            None if !exports.is_empty() => (SharedString::default(), t.yellow),
            None => (self.device.clone(), t.fg_faint),
        };
        // The whole of it, where the bar has no room.
        let full = notice.map(|notice| {
            tip(if notice.level == NoticeLevel::Error { "error" } else { "notice" }, None, Some(&notice.text))
        });

        let exports = if notice.is_none() { exports } else { Vec::new() };

        let mut right = div().flex().flex_none().items_center().gap(t.ch * 1.5);
        if let Some(track) = &self.track {
            let snap = &self.snap;
            let rows = track.rows_in_pattern(snap.pattern);
            let number = |value: i32| {
                if self.cfg.config.ui.hex_rows { format!("{value:02X}") } else { format!("{value:02}") }
            };
            right = right
                .child(self.stat(format!("{:02}/{:02}", snap.order, track.orders.len()), "ord", t.fg_dim, t))
                // Numbered as in the order list, which is hexadecimal too.
                .child(self.stat(number(snap.pattern), "pat", t.fg_dim, t))
                .child(self.stat(
                    format!("{}/{}", number(snap.row), number(rows as i32)),
                    "row",
                    t.fg_dim,
                    t,
                ))
                .child(self.stat(format!("{}", snap.speed), "spd", t.fg_dim, t))
                .child(self.stat(format!("{:>3.0}", snap.bpm), "bpm", t.fg_dim, t))
                .child(self.stat(
                    format!("{:>2}/{}", snap.playing_channels, track.channels),
                    "ch",
                    t.fg_dim,
                    t,
                ));
            if self.tempo != 1.0 {
                right = right.child(self.stat(format!("{:.0}%", self.tempo * 100.0), "tempo", t.yellow, t));
            }
            if self.pitch_semitones != 0 {
                right = right.child(self.stat(format!("{:+}", self.pitch_semitones), "pitch", t.yellow, t));
            }
        }
        let load = self.shared.load() * 100.0;
        right = right.child(self.stat(format!("{load:>4.1}%"), "cpu", t.fg_faint, t));
        let underruns = self.shared.underruns.load(std::sync::atomic::Ordering::Relaxed);
        if underruns > 0 {
            right = right.child(self.stat(format!("{underruns}"), "xruns", t.orange, t));
        }
        if self.cfg.config.ui.fps_meter {
            right = right.child(self.stat(format!("{}", self.frames.fps), "fps", t.fg_faint, t));
        }

        div()
            .flex()
            .flex_none()
            .items_center()
            .h(t.row)
            .px(t.pad)
            .gap(t.pad * 2.)
            .bg(t.bg_alt)
            .border_t_1()
            .border_color(t.border)
            .child(
                div()
                    .id("status")
                    .flex_1()
                    .min_w_0()
                    .text_color(color)
                    .map(|d| {
                        if exports.is_empty() {
                            d.truncate().child(text)
                        } else {
                            d.h_full().flex().gap(t.ch).overflow_hidden().children(exports)
                        }
                    })
                    .when_some(full, |d, full| d.tooltip(full)),
            )
            .child(right)
    }

    // ---- key reference -----------------------------------------------------------

    pub(super) fn render_help(&self, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let m = MOD;
        let playback: Vec<(String, &str)> = vec![
            ("space".into(), "play / pause"),
            (".".into(), "stop"),
            ("n  p".into(), "next / previous module"),
            ("left  right".into(), "seek 5 seconds"),
            ("shift-left  shift-right".into(), "previous / next pattern"),
            ("up  down".into(), "volume"),
            ("r".into(), "repeat: off, all, one"),
            ("s".into(), "shuffle"),
            ("m".into(), "automix"),
            ("[  ]".into(), "tempo"),
            ("-  =".into(), "pitch, in semitones"),
            ("backspace".into(), "reset tempo and pitch"),
            ("1 .. 0".into(), "mute channel 1 .. 10"),
            ("u".into(), "unmute all"),
        ];
        let playlist_keys: Vec<(String, &str)> = vec![
            (format!("{m}-click"), "select or deselect one"),
            ("shift-click".into(), "select a range"),
            ("up  down".into(), "move; with shift, extend"),
            (format!("{m}-a  esc"), "select all, none"),
            ("enter".into(), "play"),
            (format!("{m}-enter"), "play next"),
            ("backspace  delete".into(), "remove"),
            (format!("{m}-z"), "undo remove"),
            ("alt-up  alt-down".into(), "reorder (or drag)"),
            ("left  right".into(), "close, open a folder"),
        ];
        let window_keys: Vec<(String, &str)> = vec![
            (format!("{m}-o"), "add modules"),
            (format!("{m}-shift-o"), "add a folder"),
            (format!("{m}-backspace"), "clear the playlist"),
            (format!("{m}-e"), "export audio, samples or midi"),
            (format!("{m}-shift-e"), "export the scopes as a video"),
            #[cfg(not(target_family = "wasm"))]
            (format!("{m}-shift-r"), "reveal the module on disk"),
            (format!("{m}-b"), "playlist"),
            ("v".into(), "oscilloscopes"),
            (format!("{m}-i"), "details"),
            (format!("{m}-t  {m}-shift-t"), "next / previous theme"),
            (format!("{m}-=  {m}--"), "text size"),
            (format!("{m}-,"), "settings"),
            ("?".into(), "this reference"),
            ("esc".into(), "close"),
        ];
        let mouse: Vec<(String, &str)> = vec![
            ("drop files".into(), "open modules or folders"),
            ("click a channel".into(), "mute it"),
            ("alt-click a channel".into(), "solo it"),
            ("right-click a channel".into(), "solo it"),
            ("right-click elsewhere".into(), "a menu for what is there"),
            ("double-click the pattern".into(), "play from there"),
            ("click an order".into(), "jump to that pattern"),
            ("click a sample".into(), "audition it"),
            ("drag a divider".into(), "resize a pane"),
        ];

        let column = |title: &'static str, rows: Vec<(String, &'static str)>, t: &Theme| {
            let mut column = div().flex().flex_col().child(
                div()
                    .flex()
                    .items_center()
                    .gap(t.ch)
                    .pb(t.pad)
                    .text_color(t.fg_faint)
                    .child(title)
                    .child(div().flex_1().h(px(1.)).bg(t.border)),
            );
            for (keys, action) in rows {
                column = column.child(
                    div()
                        .flex()
                        .gap(t.ch * 2.)
                        .h(t.row)
                        .whitespace_nowrap()
                        .child(div().w(t.ch * 24.).flex_none().text_color(t.yellow).child(keys))
                        .child(div().text_color(t.fg_dim).child(action)),
                );
            }
            column
        };

        let mut scrim = t.bg;
        scrim.a = 0.7;
        div()
            .id("help-scrim")
            .absolute()
            .top(bar_height(t))
            .left_0()
            .right_0()
            .bottom_0()
            .flex()
            .items_center()
            .justify_center()
            .p(t.pad)
            .bg(scrim)
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.show_help = false;
                    cx.notify();
                }),
            )
            .child(
                // The frame scrolls where the window is too short for it all.
                div()
                    .id("help-panel")
                    .max_w_full()
                    .max_h_full()
                    .overflow_y_scroll()
                    .bg(t.bg_alt)
                    .border_1()
                    .border_color(t.border)
                    .rounded(t.radius)
                    .child(
                        // One column where there is no room for two.
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x(t.ch * 4.)
                            .gap_y(t.pad * 3.)
                            .p(t.pad * 3.)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(1.)
                                    .gap(t.pad * 3.)
                                    .child(column("playback", playback, t))
                                    .child(column("in the playlist", playlist_keys, t)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(1.)
                                    .gap(t.pad * 3.)
                                    .child(column("window", window_keys, t))
                                    .child(column("mouse", mouse, t)),
                            ),
                    ),
            )
    }
}

/// A message that fills up from the left as `done` goes from 0 to 1, its
/// text inverted where the fill is.
fn progress_fill(text: SharedString, done: f32, t: &Theme) -> Div {
    let line = |colour: Hsla| {
        div().h_full().flex().flex_none().items_center().px(t.ch).whitespace_nowrap().text_color(colour).child(text.clone())
    };
    div().relative().flex_none().h_full().bg(t.bg_hover).child(line(t.yellow)).child(
        // The same line again, seen only as far as the fill goes.
        div()
            .absolute()
            .top_0()
            .left_0()
            .h_full()
            .w(relative(done.clamp(0.0, 1.0)))
            .overflow_hidden()
            .flex()
            .bg(t.yellow)
            .child(line(t.bg_alt)),
    )
}
