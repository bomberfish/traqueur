//! Oscilloscopes: one per channel above the pattern, and the master bus
//! visuals (spectrum, level meters, stereo scope, vectorscope) in the
//! details pane.

use gpui::{
    Bounds, DispatchPhase, HitboxBehavior, MouseButton, MouseDownEvent, Path, Pixels,
    canvas, fill, point, size,
};

use super::chrome::snap;
use super::*;
use crate::dsp::{self, FFT_SIZE};
use crate::oscilloscope::{
    Canvas, LabelGrid, Pen, View, faded, grid, master_window, paint, trace_path, trace_points,
};

/// Draws scopes in the window.
struct WindowCanvas<'a> {
    window: &'a mut Window,
    mono: &'a Mono,
    /// Size and advance of the labels' text.
    small: Pixels,
    advance: Pixels,
}

impl Canvas for WindowCanvas<'_> {
    fn quad(&mut self, [left, top, width, height]: [f32; 4], color: Hsla) {
        self.window.paint_quad(fill(Bounds::new(point(px(left), px(top)), size(px(width), px(height))), color));
    }

    fn path(&mut self, path: Path, color: Hsla) {
        self.window.paint_path(path, color);
    }

    fn text(&mut self, text: &str, [x, y]: [f32; 2], color: Hsla) {
        self.mono.paint(self.window, text, point(px(x), px(y)), self.small, self.advance, color);
    }
}

/// Bare numbers for `bounds`, in logical pixels: its origin and its size.
fn numbers(bounds: Bounds<Pixels>) -> ([f32; 2], [f32; 2]) {
    let one = px(1.);
    ([bounds.left() / one, bounds.top() / one], [bounds.size.width / one, bounds.size.height / one])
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
        let stereo = self.cfg.config.ui.stereo_scopes;
        let pen = Pen::new(&self.cfg.config.ui);
        let playing = self.is_playing();
        let generation = track.generation;
        let channels: Vec<usize> = (0..track.channels).filter(|channel| track.used[*channel]).collect();

        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds: Bounds<Pixels>, hitbox, window, _| {
                let scale = window.scale_factor();
                let rate = shared.rate();
                let small = (t.font_size * 0.85).round();
                let ch = mono.advance(small, window);
                let label = LabelGrid {
                    baseline: mono.baseline(small, small * 1.5, window) / px(1.),
                    advance: ch / px(1.),
                };

                let (origin, area) = numbers(bounds);
                let (shapes, fresh) = {
                    let visuals = &mut *visuals.borrow_mut();
                    let store = shared.scopes.lock();
                    // Scopes of the previous song may linger for a moment.
                    let fresh = store.generation == generation;
                    let view = View {
                        theme: &t,
                        coloured,
                        stereo,
                        pen,
                        origin,
                        size: area,
                        scale,
                        label,
                        channels: if fresh { &channels } else { &[] },
                        mutes: &mutes,
                        levels: &visuals.vu,
                        rate,
                        playhead,
                        playing,
                        dt: visuals.dt,
                    };
                    (visuals.scopes.plan(&store, &view), fresh)
                };
                paint(&shapes, &mut WindowCanvas { window, mono: &mono, small, advance: ch });
                if !fresh || channels.is_empty() {
                    return;
                }

                let (columns, rows) = grid(channels.len(), area[0], area[1]);
                let cell_width = bounds.size.width / columns as f32;
                let cell_height = bounds.size.height / rows as f32;
                window.on_mouse_event({
                    let entity = entity.clone();
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                            return;
                        }
                        let column = ((event.position.x - bounds.left()) / cell_width).floor() as usize;
                        let row = ((event.position.y - bounds.top()) / cell_height).floor() as usize;
                        let channel = channels.get(row * columns + column.min(columns - 1)).copied();
                        let solo = match event.button {
                            MouseButton::Left => event.modifiers.alt || event.modifiers.platform,
                            MouseButton::Right => true,
                            _ => return,
                        };
                        if let Some(channel) = channel {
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
        let pen = Pen::new(&self.cfg.config.ui);
        let height = t.row * 9.5;

        canvas(
            |_, _, _| (),
            move |bounds: Bounds<Pixels>, _, window, _| {
                let scale = window.scale_factor();
                let rate = shared.rate();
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
                let [tail, tail_right] = [&left, &right].map(|side| {
                    let mut tail = side[FFT_SIZE - window_len * 2..].to_vec();
                    pen.smooth(&mut tail, rate, &mut visuals.scratch);
                    tail
                });
                let mono: Vec<f32> = tail.iter().zip(&tail_right).map(|(l, r)| (l + r) * 0.5).collect();
                let (offset, phase) = dsp::trigger(&mono, window_len, &mut visuals.scratch, &mut visuals.master_memory);
                let peak = tail
                    .iter()
                    .chain(&tail_right)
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
                for (bounds, samples) in [(half, &tail), (lower_half, &tail_right)] {
                    let middle = snap(bounds.top() + bounds.size.height / 2.0, scale);
                    window.paint_quad(fill(
                        Bounds::new(point(bounds.left(), middle), size(bounds.size.width, px(1.))),
                        faded(t.border, 0.7),
                    ));
                    if playing && peak > 1e-4 {
                        let (origin, area) = numbers(bounds);
                        let mut points = Vec::new();
                        trace_points(origin, area, &samples[offset..offset + window_len], phase, gain, pen.width, &mut points);
                        if let Some(path) = trace_path(&points, pen.width) {
                            window.paint_path(path, t.accent);
                        }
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
