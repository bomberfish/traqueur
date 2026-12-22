//! Oscilloscopes: one per channel above the pattern, and the master bus
//! visuals (spectrum, level meters, stereo scope, vectorscope) in the
//! details pane.

use gpui::{
    Bounds, DispatchPhase, HitboxBehavior, MouseButton, MouseDownEvent, PathBuilder, Pixels,
    canvas, fill, point, size,
};

use super::chrome::snap;
use super::*;
use crate::dsp::{self, FFT_SIZE};
use crate::oscilloscope::{
    ChannelView, GLOW_ALPHA, GLOW_WIDTH, Style, TRACE_WIDTH, cell_edges, channel_window, faded, grid, label_color,
    master_window, trace_points,
};

/// Strokes `samples` as a waveform across `bounds`, scaled by `gain` (see
/// [`trace_points`]), with a glow under it if asked.
fn paint_trace(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    samples: &[f32],
    phase: f32,
    gain: f32,
    color: Hsla,
    glow: bool,
) {
    let mut points = Vec::new();
    trace_points(
        [bounds.left() / px(1.), bounds.top() / px(1.)],
        [bounds.size.width / px(1.), bounds.size.height / px(1.)],
        samples,
        phase,
        gain,
        &mut points,
    );
    if points.is_empty() {
        return;
    }
    let stroke = |window: &mut Window, width: f32, color: Hsla| {
        let mut builder = PathBuilder::stroke(px(width));
        builder.move_to(point(px(points[0][0]), px(points[0][1])));
        for [x, y] in &points[1..] {
            builder.line_to(point(px(*x), px(*y)));
        }
        if let Ok(path) = builder.build() {
            window.paint_path(path, color);
        }
    };
    if glow {
        // A soft halo under the line, as a lit tube has.
        stroke(window, GLOW_WIDTH, faded(color, GLOW_ALPHA));
    }
    stroke(window, TRACE_WIDTH, color);
}

impl Traqueur {
    /// The per-channel oscilloscope grid. For a module in which no channel
    /// plays a note it shows the master bus instead.
    pub(super) fn render_scopes(
        &self,
        track: &Arc<TrackInfo>,
        playhead: u64,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let Some(mono) = self.mono.clone() else { return div().into_any_element() };
        let track = track.clone();
        let t = t.clone();
        let entity = cx.entity();
        let shared = self.shared.clone();
        let visuals = self.visuals.clone();
        let mutes = self.mutes.clone();
        let coloured = self.cfg.config.ui.channel_colours;
        let playing = self.is_playing();
        let generation = track.generation;
        let tapped = track.used.iter().any(|used| *used);

        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds: Bounds<Pixels>, hitbox, window, _| {
                let scale = window.scale_factor();
                let rate = shared.rate();
                let glow = !t.is_light();
                let small = (t.font_size * 0.85).round();
                let label_baseline = mono.baseline(small, small * 1.5, window);
                let ch = mono.advance(small, window);

                let mut visuals = visuals.borrow_mut();
                let visuals = &mut *visuals;
                let dt = visuals.dt;
                let store = shared.scopes.lock();
                // Scopes of the previous song may linger for a moment.
                let fresh = store.generation == generation;

                if !tapped || !fresh {
                    // One wide scope of the mix.
                    let window_len = master_window(rate);
                    let total = window_len * 2;
                    let end = (playhead + (total / 2) as u64).min(store.end);
                    visuals.samples.resize(total, 0.0);
                    visuals.samples_right.resize(total, 0.0);
                    store.read_master(0, end, &mut visuals.samples);
                    store.read_master(1, end, &mut visuals.samples_right);
                    for (left, right) in visuals.samples.iter_mut().zip(&visuals.samples_right) {
                        *left = (*left + *right) * 0.5;
                    }
                    let (offset, phase) =
                        dsp::trigger(&visuals.samples, window_len, &mut visuals.scratch, &mut visuals.master_memory);
                    let view = &visuals.samples[offset..offset + window_len];
                    let middle = snap(bounds.top() + bounds.size.height / 2.0, scale);
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.left(), middle), size(bounds.size.width, px(1.))),
                        faded(t.border, 0.7),
                    ));
                    paint_trace(window, bounds, view, phase, 0.9, t.accent, glow);
                    window.on_mouse_event({
                        let entity = entity.clone();
                        move |event: &MouseDownEvent, phase, window, cx| {
                            if phase == DispatchPhase::Bubble
                                && event.button == MouseButton::Right
                                && hitbox.is_hovered(window)
                            {
                                entity.update(cx, |this, cx| {
                                    let items = this.scope_menu(None);
                                    this.open_menu(items, event.position, window, cx);
                                });
                            }
                        }
                    });
                    return;
                }

                let channels: Vec<usize> = (0..track.channels).filter(|channel| track.used[*channel]).collect();
                let count = channels.len();
                let (columns, rows) = grid(count, bounds.size.width / px(1.), bounds.size.height / px(1.));
                let cell_width = bounds.size.width / columns as f32;
                let cell_height = bounds.size.height / rows as f32;
                let cell_bounds = |index: usize| {
                    let [left, top, right, bottom] = cell_edges(
                        index,
                        columns,
                        rows,
                        [bounds.left() / px(1.), bounds.top() / px(1.)],
                        [bounds.size.width / px(1.), bounds.size.height / px(1.)],
                        |value| snap(px(value), scale) / px(1.),
                    );
                    Bounds::new(point(px(left), px(top)), size(px(right - left), px(bottom - top)))
                };

                let window_len = channel_window(rate);
                let total = window_len * 2;
                // Centre the window on what is being heard; the engine has
                // already rendered a little past the playhead.
                let end = (playhead + (total / 2) as u64).min(store.end);
                if visuals.scope_peak.len() != track.channels {
                    visuals.scope_peak.resize(track.channels, 0.0);
                }
                if visuals.scope_memory.len() != track.channels {
                    visuals.scope_memory.resize(track.channels, Vec::new());
                }

                for (index, channel) in channels.iter().copied().enumerate() {
                    let cell = cell_bounds(index);
                    let muted = mutes.get(channel).copied().unwrap_or(false);

                    // Grid lines along the right and bottom edges.
                    window.paint_quad(fill(
                        Bounds::new(point(cell.right() - px(1.), cell.top()), size(px(1.), cell.size.height)),
                        t.border,
                    ));
                    window.paint_quad(fill(
                        Bounds::new(point(cell.left(), cell.bottom() - px(1.)), size(cell.size.width, px(1.))),
                        t.border,
                    ));

                    visuals.samples.resize(total, 0.0);
                    store.read_channel(channel, end, &mut visuals.samples);
                    let view = ChannelView::analyse(
                        &visuals.samples,
                        window_len,
                        &mut visuals.scratch,
                        &mut visuals.scope_memory[channel],
                        &mut visuals.scope_peak[channel],
                        playing,
                        dt,
                    );
                    let samples = &visuals.samples[view.offset..view.offset + window_len];

                    let level = visuals.vu.get(channel).copied().unwrap_or(0.0);
                    let inner = Bounds::new(
                        point(cell.left() + px(1.), cell.top() + px(1.)),
                        size(cell.size.width - px(3.), cell.size.height - px(3.)),
                    );
                    match Style::channel(&t, channel, coloured, muted, view.silent(), level) {
                        Style::Hairline(color) => {
                            // Silence: a hairline, cheaper than a path.
                            let middle = snap(inner.top() + inner.size.height / 2.0, scale);
                            window.paint_quad(fill(
                                Bounds::new(point(inner.left(), middle), size(inner.size.width, px(1.))),
                                color,
                            ));
                        }
                        Style::Trace { color, glow } => {
                            paint_trace(window, inner, samples, view.phase, view.gain, color, glow)
                        }
                    }

                    let label = format!("{:02}", channel + 1);
                    let label_color = label_color(&t, muted, level);
                    let x = mono.paint(
                        window,
                        &label,
                        point(cell.left() + ch * 0.6, cell.top() + label_baseline),
                        small,
                        ch,
                        label_color,
                    );
                    if muted {
                        mono.paint(
                            window,
                            "mute",
                            point(x + ch, cell.top() + label_baseline),
                            small,
                            ch,
                            t.fg_faint,
                        );
                    }
                }
                drop(store);

                window.on_mouse_event({
                    let entity = entity.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                            return;
                        }
                        let column = ((event.position.x - bounds.left()) / cell_width).floor() as usize;
                        let row = ((event.position.y - bounds.top()) / cell_height).floor() as usize;
                        let channel = channels.get(row * columns + column.min(columns - 1)).copied();
                        if event.button == MouseButton::Right {
                            entity.update(cx, |this, cx| {
                                let items = this.scope_menu(channel);
                                this.open_menu(items, event.position, window, cx);
                            });
                        } else if let (Some(channel), MouseButton::Left) = (channel, event.button) {
                            let solo = event.modifiers.alt || event.modifiers.platform;
                            entity.update(cx, |this, cx| this.toggle_mute(channel, solo, cx));
                        }
                    }
                });
            },
        )
        .size_full()
        .into_any_element()
    }

    /// Master bus visuals: spectrum, peak meters, stereo scope, vectorscope.
    pub(super) fn render_master(&self, playhead: u64, t: &Theme) -> impl IntoElement + use<> {
        let t = t.clone();
        let shared = self.shared.clone();
        let visuals = self.visuals.clone();
        let playing = self.is_playing();
        let coloured = self.cfg.config.ui.meter_colours;
        let height = t.row * 9.5;

        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                let scale = window.scale_factor();
                let rate = shared.rate();
                let glow = !t.is_light();
                let mut visuals = visuals.borrow_mut();
                let visuals = &mut *visuals;
                let dt = visuals.dt;

                let pad = t.pad;
                let inner = Bounds::new(
                    point(bounds.left() + pad, bounds.top() + pad),
                    size(bounds.size.width - pad * 2.0, bounds.size.height - pad * 2.0),
                );
                let meter_height = px(9.);
                let lower_height = snap((inner.size.height - meter_height) * 0.46, scale);
                let spectrum_height = inner.size.height - meter_height - lower_height - pad * 2.0;

                // Fetch the newest samples once for everything below.
                let mut left = std::mem::take(&mut visuals.samples);
                let mut right = std::mem::take(&mut visuals.samples_right);
                left.resize(FFT_SIZE, 0.0);
                right.resize(FFT_SIZE, 0.0);
                {
                    let store = shared.scopes.lock();
                    let end = playhead.min(store.end);
                    store.read_master(0, end, &mut left);
                    store.read_master(1, end, &mut right);
                }

                // --- spectrum ---
                let spectrum = Bounds::new(inner.origin, size(inner.size.width, spectrum_height));
                let pitch = px(4.);
                let bands = ((spectrum.size.width / pitch).floor() as usize).clamp(8, 160);
                if playing {
                    let mono: Vec<f32> = left.iter().zip(&right).map(|(l, r)| (l + r) * 0.5).collect();
                    visuals.spectrum.update(&mono, rate, bands, dt);
                } else {
                    visuals.spectrum.decay(dt);
                }
                let bar = pitch - px(1.);
                for band in 0..visuals.spectrum.bands.len().min(bands) {
                    let x = snap(spectrum.left() + pitch * band as f32, scale);
                    let level = visuals.spectrum.bands[band];
                    let peak = visuals.spectrum.peaks[band];
                    let bar_height = snap(spectrum.size.height * level, scale);
                    if bar_height > px(0.) && !coloured {
                        window.paint_quad(fill(
                            Bounds::new(point(x, spectrum.bottom() - bar_height), size(bar, bar_height)),
                            t.accent,
                        ));
                    } else if bar_height > px(0.) {
                        // Like a row of lamps: green, yellow near the top,
                        // red at it.
                        let mut from = px(0.);
                        for (until, color) in [(0.6, t.green), (0.85, t.yellow), (1.0, t.red)] {
                            let to = snap(spectrum.size.height * until, scale).min(bar_height);
                            if to > from {
                                window.paint_quad(fill(
                                    Bounds::new(point(x, spectrum.bottom() - to), size(bar, to - from)),
                                    color,
                                ));
                            }
                            from = to.max(from);
                        }
                    }
                    let cap = snap(spectrum.size.height * peak, scale).max(px(1.));
                    window.paint_quad(fill(
                        Bounds::new(point(x, spectrum.bottom() - cap), size(bar, px(1.))),
                        if peak > 0.004 { t.fg_dim } else { t.border },
                    ));
                }

                // --- peak meters ---
                let recent = (rate as usize / 50).min(FFT_SIZE);
                let meters_top = spectrum.bottom() + pad;
                for (side, samples) in [&left, &right].into_iter().enumerate() {
                    let peak = samples[FFT_SIZE - recent..].iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
                    let peak = if playing { peak } else { 0.0 };
                    let level = &mut visuals.master[side];
                    *level = if peak > *level { peak } else { (*level - dt * 1.4).max(peak) };
                    let hold = &mut visuals.master_hold[side];
                    *hold = if *level >= *hold { *level } else { (*hold - dt * 0.3).max(*level) };

                    // -48 dB .. 0 dB across the width.
                    let position = |value: f32| {
                        let decibels = 20.0 * value.max(1e-6).log10();
                        ((decibels + 48.0) / 48.0).clamp(0.0, 1.0)
                    };
                    let top = meters_top + px(5.) * side as f32;
                    window.paint_quad(fill(
                        Bounds::new(point(inner.left(), top), size(inner.size.width, px(4.))),
                        faded(t.border, 0.6),
                    ));
                    let width = snap(inner.size.width * position(*level), scale);
                    // Green to -12 dB, yellow to -3 dB, red above.
                    let zones = [(0.75, t.green), (0.9375, t.yellow), (1.0, t.red)];
                    if coloured {
                        let mut from = px(0.);
                        for (until, color) in zones {
                            let to = snap(inner.size.width * until, scale).min(width);
                            if to > from {
                                window.paint_quad(fill(
                                    Bounds::new(point(inner.left() + from, top), size(to - from, px(4.))),
                                    color,
                                ));
                            }
                            from = to.max(from);
                        }
                    } else {
                        let color = if *level >= 1.0 { t.red } else { t.accent };
                        window.paint_quad(fill(Bounds::new(point(inner.left(), top), size(width, px(4.))), color));
                    }
                    if *hold > 0.004 {
                        let at = position(*hold);
                        let x = snap(inner.left() + (inner.size.width - px(2.)) * at, scale);
                        let color = if coloured {
                            zones.iter().find(|(until, _)| at <= *until).map_or(t.red, |(_, color)| *color)
                        } else if *hold >= 1.0 {
                            t.red
                        } else {
                            t.fg_dim
                        };
                        window.paint_quad(fill(Bounds::new(point(x, top), size(px(2.), px(4.))), color));
                    }
                }

                // --- stereo scope and vectorscope ---
                let lower_top = meters_top + meter_height + pad;
                let vector_size = lower_height;
                let scope = Bounds::new(
                    point(inner.left(), lower_top),
                    size(inner.size.width - vector_size - pad, lower_height),
                );
                let vector = Bounds::new(
                    point(inner.right() - vector_size, lower_top),
                    size(vector_size, vector_size),
                );

                let window_len = master_window(rate).min(FFT_SIZE / 2);
                let tail = &left[FFT_SIZE - window_len * 2..];
                let tail_right = &right[FFT_SIZE - window_len * 2..];
                visuals.scratch.clear();
                let mono: Vec<f32> = tail.iter().zip(tail_right).map(|(l, r)| (l + r) * 0.5).collect();
                let (offset, phase) = dsp::trigger(&mono, window_len, &mut visuals.scratch, &mut visuals.master_memory);
                let peak = tail
                    .iter()
                    .chain(tail_right)
                    .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
                if peak > visuals.master_peak {
                    visuals.master_peak = peak;
                } else if playing {
                    visuals.master_peak += (peak - visuals.master_peak) * (dt * 0.6).min(1.0);
                }
                let gain = 0.9 / visuals.master_peak.max(0.05);

                let half = Bounds::new(scope.origin, size(scope.size.width, scope.size.height / 2.0));
                let lower_half = Bounds::new(
                    point(scope.left(), scope.top() + scope.size.height / 2.0),
                    half.size,
                );
                for (bounds, samples) in [(half, tail), (lower_half, tail_right)] {
                    let middle = snap(bounds.top() + bounds.size.height / 2.0, scale);
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.left(), middle), size(bounds.size.width, px(1.))),
                        faded(t.border, 0.7),
                    ));
                    if playing && peak > 1e-4 {
                        paint_trace(window, bounds, &samples[offset..offset + window_len], phase, gain, t.accent, glow);
                    }
                }

                // Vectorscope: mid on the vertical axis, side on the horizontal.
                let centre = point(
                    snap(vector.left() + vector.size.width / 2.0, scale),
                    snap(vector.top() + vector.size.height / 2.0, scale),
                );
                window.paint_quad(fill(
                    Bounds::new(point(vector.left(), centre.y), size(vector.size.width, px(1.))),
                    faded(t.border, 0.7),
                ));
                window.paint_quad(fill(
                    Bounds::new(point(centre.x, vector.top()), size(px(1.), vector.size.height)),
                    faded(t.border, 0.7),
                ));
                if playing && peak > 1e-4 {
                    let radius = vector.size.width / 2.0 - px(1.);
                    let dot = px(1.0f32.max(1.0 / scale));
                    let recent = (rate as usize / 40).min(FFT_SIZE);
                    let vector_peak = left[FFT_SIZE - recent..]
                        .iter()
                        .zip(&right[FFT_SIZE - recent..])
                        .fold(0.0f32, |peak, (l, r)| peak.max((l + r).abs()).max((l - r).abs()));
                    if vector_peak > visuals.vector_peak {
                        visuals.vector_peak = vector_peak;
                    } else {
                        visuals.vector_peak += (vector_peak - visuals.vector_peak) * (dt * 0.6).min(1.0);
                    }
                    let vector_gain = 0.95 / visuals.vector_peak.max(0.05);
                    let color = faded(t.accent, 0.6);
                    for index in (FFT_SIZE - recent..FFT_SIZE).step_by(2) {
                        let (l, r) = (left[index], right[index]);
                        let side = ((r - l) * vector_gain).clamp(-1.0, 1.0);
                        let mid = ((l + r) * vector_gain).clamp(-1.0, 1.0);
                        let x = snap(centre.x + radius * side, scale);
                        let y = snap(centre.y - radius * mid, scale);
                        window.paint_quad(fill(Bounds::new(point(x, y), size(dot, dot)), color));
                    }
                }

                visuals.samples = left;
                visuals.samples_right = right;
            },
        )
        .w_full()
        .h(height)
        .flex_none()
    }
}
