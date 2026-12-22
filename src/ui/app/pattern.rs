//! The pattern view and the order strip above it.
//!
//! Both are painted directly: every character sits on a fixed grid and has
//! its own colour, and the rows glide at sub-pixel offsets, so going through
//! text layout would cost far more than placing glyphs by hand.

use gpui::{
    Bounds, DispatchPhase, Div, HitboxBehavior, MouseButton, MouseDownEvent, Pixels, ScrollEvent,
    canvas, fill, point, size,
};

use super::chrome::snap;
use super::menu::{MenuCmd, MenuItem};
use super::*;
use piste::text::CELL_WIDTH;
use crate::track::PatternData;

impl Columns {
    /// Which characters of a formatted cell (`"C-5 01v64 A0F"`) to show.
    fn indices(self) -> &'static [usize] {
        match self {
            Columns::Full => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
            Columns::Medium => &[0, 1, 2, 3, 4, 5, 9, 10, 11, 12],
            Columns::Compact => &[0, 1, 2, 3, 4, 5],
            Columns::Note => &[0, 1, 2],
        }
    }

    fn from_config(name: &str) -> Option<Columns> {
        match name {
            "full" => Some(Columns::Full),
            "medium" => Some(Columns::Medium),
            "compact" => Some(Columns::Compact),
            "note" => Some(Columns::Note),
            _ => None,
        }
    }
}

/// Geometry of the painted pattern, shared with the mouse handlers.
#[derive(Clone, Copy)]
struct Layout {
    body_left: Pixels,
    body_top: Pixels,
    cell_width: Pixels,
    scroll: Pixels,
    max_scroll: Pixels,
    row_height: Pixels,
    /// Top of the row that holds the playing row when it is centred.
    centre_top: Pixels,
    fraction: f32,
}

/// A row on screen resolved to where it lives in the song.
struct Located {
    order: i32,
    row: usize,
    data: Arc<PatternData>,
    /// True for rows of the pattern that is playing.
    current: bool,
}

/// Finds the pattern row `offset` rows away from the playing position,
/// walking into neighbouring orders as needed.
fn locate(track: &TrackInfo, order: i32, row: i32, offset: i32) -> Option<Located> {
    let mut order = order;
    let mut target = row + offset;
    let mut data = track.pattern(track.order_pattern(order)?)?;
    let home = order;
    // A handful of steps covers even very short patterns.
    for _ in 0..16 {
        if target < 0 {
            order -= 1;
            data = track.pattern(track.order_pattern(order)?)?;
            target += data.rows as i32;
        } else if target >= data.rows as i32 {
            target -= data.rows as i32;
            order += 1;
            data = track.pattern(track.order_pattern(order)?)?;
        } else {
            return Some(Located { order, row: target as usize, data, current: order == home });
        }
    }
    None
}

impl Traqueur {
    pub(super) fn render_pattern(
        &self,
        track: &Arc<TrackInfo>,
        playhead: u64,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(mono) = self.mono.clone() else { return div().flex_1() };
        let track = track.clone();
        let t = t.clone();
        let entity = cx.entity();
        let visuals = self.visuals.clone();
        let mutes = self.mutes.clone();
        let (order, row) = (self.snap.order, self.snap.row);
        let fraction = self.row_fraction(playhead);
        let hex = self.cfg.config.ui.hex_rows;
        let coloured = self.cfg.config.ui.channel_colours;
        let preference = Columns::from_config(&self.cfg.config.ui.columns);

        let pattern = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds: Bounds<Pixels>, hitbox, window, _| {
                let scale = window.scale_factor();
                let ch = t.ch;
                let font_size = t.font_size;
                let row_height = snap((font_size * 1.3).round(), scale);
                let header_height = t.row;
                let baseline = mono.baseline(font_size, row_height, window);
                let header_baseline = mono.baseline(font_size, header_height, window);
                let channels = track.channels.max(1);

                // Row numbers get a gutter three digits wide.
                let gutter = ch * 4.5;
                let available = (bounds.size.width - gutter).max(px(1.));
                let natural = |columns: Columns| ch * (columns.indices().len() as f32 + 1.5);
                let columns = preference.unwrap_or_else(|| {
                    [Columns::Full, Columns::Medium, Columns::Compact, Columns::Note]
                        .into_iter()
                        .find(|columns| natural(*columns) * channels as f32 <= available)
                        // Nothing fits: stay readable and scroll sideways.
                        .unwrap_or(Columns::Compact)
                });
                let indices = columns.indices();
                let text_width = ch * indices.len() as f32;
                // Spare width is shared out so the columns span the view,
                // short of spreading a couple of channels absurdly thin.
                let cell_width = snap(
                    (available / channels as f32).clamp(natural(columns), text_width + ch * 18.0),
                    scale,
                );
                let total_width = cell_width * channels as f32;
                let max_scroll = (total_width - available).max(px(0.));
                let scroll = {
                    let mut visuals = visuals.borrow_mut();
                    visuals.pattern_scroll = visuals.pattern_scroll.clamp(0.0, max_scroll / px(1.));
                    snap(px(visuals.pattern_scroll), scale)
                };

                let body_left = bounds.left() + gutter;
                let body_top = bounds.top() + header_height;
                let body_height = (bounds.size.height - header_height).max(px(0.));
                let centre_top = snap(body_top + (body_height - row_height) / 2.0, scale);
                let layout = Layout {
                    body_left,
                    body_top,
                    cell_width,
                    scroll,
                    max_scroll,
                    row_height,
                    centre_top,
                    fraction,
                };

                let body = Bounds::new(point(bounds.left(), body_top), size(bounds.size.width, body_height));
                let first_channel = ((scroll / cell_width).floor() as usize).min(channels - 1);
                let last_channel = (((scroll + available) / cell_width).ceil() as usize).min(channels);

                // The playing row sits in a fixed band; rows glide through it,
                // each one landing squarely in the band as it triggers.
                let glide = row_height * fraction;
                let above = ((centre_top - body_top) / row_height).ceil() as i32 + 1;
                let below = ((body.bottom() - centre_top) / row_height).ceil() as i32 + 1;

                let faded = |color: Hsla, alpha: f32| Hsla { a: color.a * alpha, ..color };
                let dot = faded(t.fg_faint, 0.55);

                window.with_content_mask(Some(gpui::ContentMask { bounds: body }), |window| {
                    // Row bands first, then the playing-row band over them.
                    let mut located = Vec::with_capacity((above + below + 1) as usize);
                    for offset in -above..=below {
                        let top = centre_top + row_height * offset as f32 - glide;
                        let Some(found) = locate(&track, order, row, offset) else { continue };
                        let beat = if found.data.rows_per_beat > 0 { found.data.rows_per_beat } else { 4 };
                        let measure =
                            if found.data.rows_per_measure > 0 { found.data.rows_per_measure } else { 16 };
                        let strength = if found.row % measure == 0 {
                            1.0
                        } else if found.row % beat == 0 {
                            0.5
                        } else {
                            0.0
                        };
                        if strength > 0.0 {
                            let alpha = strength * if found.current { 1.0 } else { 0.5 };
                            window.paint_quad(fill(
                                Bounds::new(point(bounds.left(), top), size(bounds.size.width, row_height)),
                                faded(t.bg_hover, alpha),
                            ));
                        }
                        located.push((top, found, offset == 0));
                    }

                    window.paint_quad(fill(
                        Bounds::new(point(bounds.left(), centre_top), size(bounds.size.width, row_height)),
                        t.bg_sel,
                    ));

                    for (top, found, playing) in &located {
                        let dim = if found.current { 1.0 } else { 0.38 };
                        let beat = if found.data.rows_per_beat > 0 { found.data.rows_per_beat } else { 4 };
                        let number =
                            if hex { format!("{:02X}", found.row) } else { format!("{:>3}", found.row) };
                        let number_color = if *playing {
                            t.fg
                        } else if found.row % beat == 0 {
                            t.fg_dim
                        } else {
                            t.fg_faint
                        };
                        let number_left = bounds.left() + gutter - ch * (number.len() as f32 + 1.0);
                        mono.paint(
                            window,
                            &number,
                            point(number_left, *top + baseline),
                            font_size,
                            ch,
                            faded(number_color, dim),
                        );
                    }

                    // Cells are clipped separately so that scrolling sideways
                    // never runs them under the row numbers.
                    let cells = Bounds::new(point(body_left, body_top), size(available, body_height));
                    window.with_content_mask(Some(gpui::ContentMask { bounds: cells }), |window| {
                        for (top, found, _) in &located {
                            let y = *top + baseline;
                            let dim = if found.current { 1.0 } else { 0.38 };
                            for channel in first_channel..last_channel.min(found.data.channels) {
                                let cell = found.data.cell(found.row, channel);
                                let muted = mutes.get(channel).copied().unwrap_or(false);
                                let alpha = dim * if muted { 0.3 } else { 1.0 };
                                // Flush with the channel number in the header.
                                let left = body_left + cell_width * channel as f32 - scroll + ch * 0.75;
                                for (slot, index) in indices.iter().enumerate() {
                                    debug_assert!(*index < CELL_WIDTH);
                                    let character = cell.text[*index];
                                    if character == b' ' {
                                        continue;
                                    }
                                    let color = match cell.class[*index] {
                                        b'n' => t.fg,
                                        b'm' => t.red,
                                        b'i' => t.aqua,
                                        b'u' | b'v' => t.green,
                                        b'e' => t.yellow,
                                        b'f' => t.orange,
                                        _ => dot,
                                    };
                                    mono.paint_char(
                                        window,
                                        character as char,
                                        point(left + ch * slot as f32, y),
                                        font_size,
                                        faded(color, alpha),
                                    );
                                }
                            }
                        }
                    });
                });

                // Channel separators, over the rows and under the header.
                for channel in first_channel..=last_channel {
                    let x = snap(body_left + cell_width * channel as f32 - scroll, scale);
                    if x < body_left - px(1.) || x > bounds.right() {
                        continue;
                    }
                    window.paint_quad(fill(
                        Bounds::new(point(x, body_top), size(px(1.), body_height)),
                        faded(t.border, 0.8),
                    ));
                }

                // Header: channel number, name, activity.
                window.paint_quad(fill(
                    Bounds::new(bounds.origin, size(bounds.size.width, header_height)),
                    t.bg_alt,
                ));
                let header_mask = Bounds::new(
                    point(body_left, bounds.top()),
                    size(bounds.size.width - gutter, header_height),
                );
                let levels = visuals.borrow().vu.clone();
                window.with_content_mask(Some(gpui::ContentMask { bounds: header_mask }), |window| {
                    for channel in first_channel..last_channel {
                        let left = snap(body_left + cell_width * channel as f32 - scroll, scale);
                        let muted = mutes.get(channel).copied().unwrap_or(false);
                        let color = t.channel(channel, coloured);
                        let label_color = if muted { t.fg_faint } else { t.fg_dim };
                        let mut x = left + ch * 0.75;
                        x = mono.paint(
                            window,
                            &format!("{:02}", channel + 1),
                            point(x, bounds.top() + header_baseline),
                            font_size,
                            ch,
                            if muted { t.fg_faint } else if coloured { color } else { t.fg },
                        );
                        // As much of the name (or the mute mark) as fits.
                        let room = (((left + cell_width - x) / ch).floor() as usize).saturating_sub(2);
                        let name = if muted { "mute" } else { "" };
                        if room >= 2 && !name.is_empty() {
                            let shown: String = name.chars().take(room).collect();
                            mono.paint(
                                window,
                                &shown,
                                point(x + ch, bounds.top() + header_baseline),
                                font_size,
                                ch,
                                label_color,
                            );
                        }
                        let level = levels.get(channel).copied().unwrap_or(0.0);
                        if level > 0.001 && !muted {
                            // A square-root curve shows quiet channels too.
                            let width = snap((cell_width - px(1.)) * level.sqrt().min(1.0), scale);
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(left + px(1.), bounds.top() + header_height - px(2.)),
                                    size(width, px(2.)),
                                ),
                                color,
                            ));
                        }
                        window.paint_quad(fill(
                            Bounds::new(point(left, bounds.top()), size(px(1.), header_height)),
                            t.border,
                        ));
                    }
                });
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.left(), bounds.top() + header_height - px(1.)),
                        size(bounds.size.width, px(1.)),
                    ),
                    faded(t.border, 0.9),
                ));

                // A thumb along the bottom when the channels overflow.
                if max_scroll > px(0.) {
                    let track_width = bounds.size.width - gutter;
                    let thumb = track_width * (available / total_width);
                    let offset = (track_width - thumb) * (scroll / max_scroll);
                    window.paint_quad(fill(
                        Bounds::new(
                            point(body_left + offset, bounds.bottom() - px(2.)),
                            size(thumb, px(2.)),
                        ),
                        t.fg_faint,
                    ));
                }

                // Mouse: mute and solo from the header, jump from the rows,
                // sideways scrolling when the channels overflow.
                window.on_mouse_event({
                    let entity = entity.clone();
                    let hitbox = hitbox.clone();
                    let track = track.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                            return;
                        }
                        let position = event.position;
                        let channel =
                            ((position.x - layout.body_left + layout.scroll) / layout.cell_width).floor();
                        let channel = (position.x >= layout.body_left
                            && channel >= 0.0
                            && (channel as usize) < channels)
                            .then_some(channel as usize);
                        // The row under the pointer, as a place in the song.
                        let pointed = || {
                            let glide = layout.row_height * layout.fraction;
                            let offset = ((position.y - layout.centre_top + glide) / layout.row_height)
                                .floor() as i32;
                            locate(&track, order, row, offset)
                        };
                        if position.y < layout.body_top {
                            match (channel, event.button) {
                                (Some(channel), MouseButton::Right) => entity.update(cx, |this, cx| {
                                    let items = this.channel_items(channel);
                                    this.open_menu(items, position, window, cx);
                                }),
                                (Some(channel), MouseButton::Left) => {
                                    let solo = event.modifiers.alt || event.modifiers.platform;
                                    entity.update(cx, |this, cx| this.toggle_mute(channel, solo, cx));
                                }
                                _ => {}
                            }
                        } else if event.button == MouseButton::Right {
                            let at = pointed().map(|found| (found.order, found.row as i32));
                            entity.update(cx, |this, cx| {
                                let mut items = Vec::new();
                                if let Some((order, row)) = at {
                                    items.push(MenuItem::new("Play from Here", MenuCmd::PlayFrom { order, row }));
                                    items.push(MenuItem::separator());
                                }
                                if let Some(channel) = channel {
                                    items.extend(this.channel_items(channel));
                                    items.push(MenuItem::separator());
                                }
                                items.extend(this.pattern_menu());
                                this.open_menu(items, position, window, cx);
                            });
                        } else if channel.is_some()
                            && event.button == MouseButton::Left
                            && event.click_count == 2
                            && let Some(found) = pointed()
                        {
                            entity.update(cx, |this, cx| this.seek_order(found.order, found.row as i32, cx));
                        }
                    }
                });
                window.on_mouse_event({
                    let entity = entity.clone();
                    let visuals = visuals.clone();
                    move |event: &ScrollEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                            return;
                        }
                        if layout.max_scroll <= px(0.) {
                            return;
                        }
                        let delta = event.delta.pixel_delta(layout.row_height);
                        // Sideways gestures scroll; so does shift with a wheel.
                        let sideways = if event.modifiers.shift && delta.x == px(0.) { delta.y } else { delta.x };
                        if sideways != px(0.) {
                            visuals.borrow_mut().pattern_scroll -= sideways / px(1.);
                            entity.update(cx, |this, cx| this.wake(cx));
                        }
                    }
                });
            },
        )
        .size_full();

        div().flex_1().min_h_0().w_full().child(pattern)
    }

    /// The order list: the song's sequence of patterns, the playing one lit.
    pub(super) fn render_orders(&self, track: &Arc<TrackInfo>, t: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(mono) = self.mono.clone() else { return div() };
        let track = track.clone();
        let t = t.clone();
        let entity = cx.entity();
        let visuals = self.visuals.clone();
        let current = self.snap.order;
        let hex = self.cfg.config.ui.hex_rows;

        let strip = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds: Bounds<Pixels>, hitbox, window, _| {
                let scale = window.scale_factor();
                let ch = t.ch;
                let font_size = t.font_size;
                let baseline = bounds.top() + mono.baseline(font_size, bounds.size.height, window);
                let label_width = ch * 5.0;
                let cell = snap(ch * 3.0, scale);
                let left = bounds.left() + label_width;
                let width = (bounds.size.width - label_width).max(px(1.));
                let count = track.orders.len();
                let visible = width / cell;

                // Ease towards keeping the playing order in the middle.
                let target = (current as f32 + 0.5 - visible / 2.0).clamp(0.0, (count as f32 - visible).max(0.0));
                let scroll = {
                    let mut visuals = visuals.borrow_mut();
                    let rate = (visuals.dt * 12.0).min(1.0);
                    if (visuals.order_scroll - target).abs() > visible * 2.0 {
                        visuals.order_scroll = target;
                    }
                    visuals.order_scroll += (target - visuals.order_scroll) * rate;
                    if (visuals.order_scroll - target).abs() < 0.01 {
                        visuals.order_scroll = target;
                    }
                    visuals.order_scroll
                };

                mono.paint(window, "ord", point(bounds.left() + ch, baseline), font_size, ch, t.fg_faint);
                let mask = Bounds::new(point(left, bounds.top()), size(width, bounds.size.height));
                window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
                    let first = scroll.floor().max(0.0) as usize;
                    let last = ((scroll + visible).ceil() as usize + 1).min(count);
                    for order in first..last {
                        let x = snap(left + cell * (order as f32 - scroll), scale);
                        let pattern = track.orders[order];
                        let playable = pattern >= 0 && (pattern as usize) < track.pattern_rows.len();
                        let text = if !playable {
                            "--".to_string()
                        } else if hex {
                            format!("{pattern:02X}")
                        } else {
                            format!("{pattern:02}")
                        };
                        let active = order as i32 == current;
                        if active {
                            window.paint_quad(fill(
                                Bounds::new(
                                    point(x, bounds.top() + px(2.)),
                                    size(cell - px(1.), bounds.size.height - px(5.)),
                                ),
                                t.accent,
                            ));
                        }
                        let color = if active {
                            t.bg
                        } else if !playable {
                            t.fg_faint
                        } else if (order as i32) < current {
                            t.fg_faint
                        } else {
                            t.fg_dim
                        };
                        // Centre two characters in a three-character cell.
                        mono.paint(window, &text, point(x + ch * 0.5 - px(0.5), baseline), font_size, ch, color);
                    }
                });

                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble
                        || event.button != MouseButton::Left
                        || !hitbox.is_hovered(window)
                        || event.position.x < left
                    {
                        return;
                    }
                    let order = ((event.position.x - left) / cell + scroll).floor() as i32;
                    if order >= 0 && (order as usize) < count {
                        entity.update(cx, |this, cx| this.seek_order(order, 0, cx));
                    }
                });
            },
        )
        .size_full();

        div()
            .flex_none()
            .w_full()
            .h(t.row + px(1.))
            .bg(t.bg_alt)
            .border_b_1()
            .border_color(t.border)
            .cursor_pointer()
            .child(strip)
    }
}
