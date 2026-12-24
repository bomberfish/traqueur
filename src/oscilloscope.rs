//! The channel oscilloscopes: the window of signal they show, its trigger and
//! auto-gain, the grid of cells, the colours and the drawing. The window
//! (`ui::app::scopes`) and the video export both draw them with
//! [`Scopes::plan`] and [`paint`]; each only has its own [`Canvas`], which
//! passes shapes on to GPUI's renderer.

use gpui::{Hsla, LineJoin, Path, PathBuilder, PathStyle, StrokeOptions, point, px};

use crate::audio::ScopeStore;
use crate::config::UiConfig;
use crate::dsp;
use crate::theme::Theme;

/// Seconds of signal shown in a channel scope.
pub const CHANNEL_SPAN: f32 = 0.022;
/// Seconds of signal shown in the master scope.
pub const MASTER_SPAN: f32 = 0.030;

/// The widths a trace can have, in logical pixels.
pub const TRACE_WIDTHS: (f32, f32) = (0.5, 6.0);
/// Seconds to each side of a sample that full smoothing takes in.
const SMOOTHING_REACH: f32 = 0.0008;

/// How the waves are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pen {
    /// Width of the line, in logical pixels.
    pub width: f32,
    /// How much to smooth the waves first, in percent.
    pub smoothing: u32,
}

impl Pen {
    pub fn new(config: &UiConfig) -> Pen {
        let (least, most) = TRACE_WIDTHS;
        // (Written this way round, not a number is the least.)
        Pen { width: config.trace_width.max(least).min(most), smoothing: config.trace_smoothing.min(100) }
    }

    /// Smooths `samples` at `rate` as the pen is set to, for drawing only.
    pub fn smooth(&self, samples: &mut [f32], rate: u32, scratch: &mut Vec<f32>) {
        if self.smoothing > 0 {
            // Two passes, each reaching half as far.
            let reach = SMOOTHING_REACH / 2.0 * self.smoothing as f32 / 100.0;
            dsp::smooth(samples, ((rate as f32 * reach).round() as usize).max(1), scratch);
        }
    }
}

pub fn faded(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: color.a * alpha, ..color }
}

/// Samples shown in a channel scope at `rate`. Twice as many are read, so
/// the trigger has slack on both sides.
pub fn channel_window(rate: u32) -> usize {
    ((rate as f32 * CHANNEL_SPAN) as usize).max(64)
}

/// Samples shown in the master scope at `rate`.
pub fn master_window(rate: u32) -> usize {
    (rate as f32 * MASTER_SPAN) as usize
}

/// Picks a column count for `count` cells in a `width` x `height` area so
/// that cells come out close to three times as wide as they are tall.
pub fn grid(count: usize, width: f32, height: f32) -> (usize, usize) {
    let mut best = (1, count.max(1));
    let mut best_score = f32::MAX;
    for columns in 1..=count.max(1) {
        let rows = count.div_ceil(columns);
        let aspect = (width / columns as f32) / (height / rows as f32).max(1.0);
        // Penalise empty cells a little so full grids win ties.
        let empty = (columns * rows - count) as f32 / count as f32;
        let score = (aspect / 3.0).ln().abs() + empty * 0.35;
        if score < best_score {
            best_score = score;
            best = (columns, rows);
        }
    }
    best
}

/// The edges (left, top, right, bottom) of cell `index` in a grid of
/// `columns` x `rows` over the area at `origin` of `size`, each passed
/// through `snap` to land on whole device pixels.
pub fn cell_edges(
    index: usize,
    columns: usize,
    rows: usize,
    origin: [f32; 2],
    size: [f32; 2],
    snap: impl Fn(f32) -> f32,
) -> [f32; 4] {
    let (cell_width, cell_height) = (size[0] / columns as f32, size[1] / rows as f32);
    let (column, row) = (index % columns, index / columns);
    [
        snap(origin[0] + cell_width * column as f32),
        snap(origin[1] + cell_height * row as f32),
        snap(origin[0] + cell_width * (column + 1) as f32),
        snap(origin[1] + cell_height * (row + 1) as f32),
    ]
}

/// The polyline of `samples` drawn as a waveform across the box at
/// `origin` of `size`, scaled by `gain`, into `points`, with room for a line
/// of `line` wide. Empty when the box or the signal is too small to draw.
///
/// Each pixel column gets the minimum and maximum of the samples under it,
/// so narrow scopes still show the envelope instead of aliasing. `phase` is
/// the fraction of a sample by which the trace is nudged sideways, so that
/// a triggered wave sits still to better than a sample.
#[allow(clippy::too_many_arguments)]
pub fn trace_points(
    origin: [f32; 2],
    size: [f32; 2],
    samples: &[f32],
    phase: f32,
    gain: f32,
    line: f32,
    points: &mut Vec<[f32; 2]>,
) {
    points.clear();
    let width = size[0];
    if samples.len() < 2 || width < 4.0 {
        return;
    }
    let middle = origin[1] + size[1] / 2.0;
    let half = (size[1] / 2.0 - (line / 2.0 + 0.875)).max(0.0);
    let level = |sample: f32| middle - half * (sample * gain).clamp(-1.0, 1.0);

    // One column per 1.5 px keeps the vertex count down without visibly
    // coarsening the line.
    let columns = ((width / 1.5) as usize).clamp(2, samples.len());
    points.reserve(columns * 2);
    let per_column = samples.len() as f32 / columns as f32;
    let mut last = samples[0];
    for column in 0..columns {
        let from = (column as f32 * per_column) as usize;
        let to = (((column + 1) as f32 * per_column) as usize).clamp(from + 1, samples.len());
        let x = origin[0] + (width * (column as f32 + 0.5) / columns as f32 - phase * width / samples.len() as f32);
        if to - from <= 1 {
            last = samples[from];
            points.push([x, level(last)]);
            continue;
        }
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for sample in &samples[from..to] {
            low = low.min(*sample);
            high = high.max(*sample);
        }
        // Visit the nearer extreme first so the line never doubles back.
        let (first, second) = if (last - low).abs() < (last - high).abs() { (low, high) } else { (high, low) };
        points.push([x, level(first)]);
        if (first - second).abs() * gain * half > 0.75 {
            points.push([x, level(second)]);
        }
        last = second;
    }
}

/// What one channel's scope shows in a frame.
pub struct ChannelView {
    /// Where the shown window starts in the samples read.
    pub offset: usize,
    /// Sub-sample nudge for [`trace_points`].
    pub phase: f32,
    pub gain: f32,
}

impl ChannelView {
    /// Triggers on `samples` (twice `window` long, centred on what is
    /// heard) and works out the gain that fits all of `sides`, the waves to
    /// be drawn, updating the channel's trigger `memory` and peak
    /// `follower`. `dt` is the time since the last frame.
    #[allow(clippy::too_many_arguments)]
    pub fn analyse(
        samples: &[f32],
        sides: &[&[f32]],
        window: usize,
        scratch: &mut Vec<f32>,
        memory: &mut Vec<f32>,
        follower: &mut f32,
        playing: bool,
        dt: f32,
    ) -> ChannelView {
        let (offset, phase) = dsp::trigger(samples, window, scratch, memory);

        // Auto-gain: follow the peak up at once and down slowly, so each
        // channel fills its cell without pumping.
        let peak = sides.iter().map(|side| loudest(&side[offset..offset + window])).fold(0.0, f32::max);
        if peak > *follower {
            *follower = peak;
        } else if playing {
            *follower += (peak - *follower) * (dt * 0.9).min(1.0);
        }
        let gain = 0.9 / follower.max(0.02);
        ChannelView { offset, phase, gain }
    }

    /// Whether a wave as loud as `peak` is too quiet to draw as one: a
    /// hairline stands in.
    pub fn silent(&self, peak: f32) -> bool {
        peak * self.gain < 0.01
    }
}

/// The loudest of `samples`.
fn loudest(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
}

/// How a channel's scope is drawn.
pub enum Style {
    /// A flat line across the middle of the cell.
    Hairline(Hsla),
    Trace(Hsla),
}

impl Style {
    /// The look of `channel`'s scope, given whether it is `muted` and
    /// `silent` and its smoothed VU `level`.
    pub fn channel(t: &Theme, channel: usize, coloured: bool, muted: bool, silent: bool, level: f32) -> Style {
        let color = t.channel(channel, coloured);
        if silent {
            Style::Hairline(faded(if muted { t.fg_faint } else { color }, 0.35))
        } else if muted {
            Style::Trace(faded(t.fg_faint, 0.8))
        } else {
            let alpha = 0.8 + 0.2 * level.sqrt().min(1.0);
            Style::Trace(faded(color, alpha))
        }
    }
}

/// The colour of a channel's number in the corner of its scope.
pub fn label_color(t: &Theme, muted: bool, level: f32) -> Hsla {
    if muted || level <= 0.02 { t.fg_faint } else { t.fg_dim }
}

/// Eases a channel's displayed VU `level` towards the engine's `target`:
/// up at once, down at a steady rate.
pub fn smooth_level(level: &mut f32, target: f32, dt: f32) {
    *level = if target > *level { target } else { (*level - dt * 2.2).max(target) };
}

/// One thing to draw, in logical pixels.
pub enum Shape {
    /// A rectangle (left, top, width, height), its edges on device pixels.
    Quad { rect: [f32; 4], color: Hsla },
    /// A line of `width` through `points`.
    Trace { points: Vec<[f32; 2]>, width: f32, color: Hsla },
    /// Text with its baseline at `origin`, one advance per character.
    Text { text: String, origin: [f32; 2], color: Hsla },
}

/// Where the channel numbers go: the distance from a cell's top to their
/// baseline, and one character's advance, in logical pixels.
#[derive(Clone, Copy)]
pub struct LabelGrid {
    pub baseline: f32,
    pub advance: f32,
}

/// What the scopes are to show, and where.
pub struct View<'a> {
    pub theme: &'a Theme,
    /// Each channel in its own colour rather than the accent.
    pub coloured: bool,
    /// Each channel's left above its right, where the store has them.
    pub stereo: bool,
    pub pen: Pen,
    /// The area to fill, in logical pixels, and device pixels to one.
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub scale: f32,
    pub label: LabelGrid,
    /// The channels that get a scope: those that play any notes. With none,
    /// one wide scope of the mix is shown instead.
    pub channels: &'a [usize],
    /// By channel: whether it is muted, and its smoothed VU level.
    pub mutes: &'a [bool],
    pub levels: &'a [f32],
    pub rate: u32,
    /// The output frame being heard.
    pub playhead: u64,
    pub playing: bool,
    /// Seconds since the last frame.
    pub dt: f32,
}

/// What the scopes carry from one frame to the next.
#[derive(Default)]
pub struct Scopes {
    /// What each scope last drew, to hold the next frame's wave against.
    memory: Vec<Vec<f32>>,
    /// Peak follower per channel, for auto-gain.
    peaks: Vec<f32>,
    master_memory: Vec<f32>,
    samples: Vec<f32>,
    samples_right: Vec<f32>,
    /// Both sides of a channel together, which its trigger goes by.
    middle: Vec<f32>,
    scratch: Vec<f32>,
}

impl Scopes {
    /// Works out what to draw for `view` from the signal in `store`.
    pub fn plan(&mut self, store: &ScopeStore, view: &View) -> Vec<Shape> {
        let t = view.theme;
        let [width, height] = view.size;
        let snap = |value: f32| (value * view.scale).round() / view.scale;
        let mut shapes = Vec::new();

        if view.channels.is_empty() {
            // One wide scope of the mix.
            let window_len = master_window(view.rate);
            let total = window_len * 2;
            let end = (view.playhead + (total / 2) as u64).min(store.end);
            self.samples.resize(total, 0.0);
            self.samples_right.resize(total, 0.0);
            store.read_master(0, end, &mut self.samples);
            store.read_master(1, end, &mut self.samples_right);
            for (left, right) in self.samples.iter_mut().zip(&self.samples_right) {
                *left = (*left + *right) * 0.5;
            }
            view.pen.smooth(&mut self.samples, view.rate, &mut self.scratch);
            let (offset, phase) =
                dsp::trigger(&self.samples, window_len, &mut self.scratch, &mut self.master_memory);
            let middle = snap(view.origin[1] + height / 2.0);
            shapes.push(Shape::Quad { rect: [view.origin[0], middle, width, 1.0], color: faded(t.border, 0.7) });
            let mut points = Vec::new();
            let samples = &self.samples[offset..offset + window_len];
            trace_points(view.origin, view.size, samples, phase, 0.9, view.pen.width, &mut points);
            shapes.push(Shape::Trace { points, width: view.pen.width, color: t.accent });
            return shapes;
        }

        let known = view.channels.iter().max().map_or(0, |last| last + 1);
        if self.peaks.len() < known {
            self.peaks.resize(known, 0.0);
            self.memory.resize(known, Vec::new());
        }
        let (columns, rows) = grid(view.channels.len(), width, height);
        let window_len = channel_window(view.rate);
        let total = window_len * 2;
        // Centre the window on what is being heard; the engine has already
        // rendered a little past the playhead.
        let end = (view.playhead + (total / 2) as u64).min(store.end);
        let stereo = view.stereo && store.in_stereo();
        for (index, channel) in view.channels.iter().copied().enumerate() {
            let [left, top, right, bottom] = cell_edges(index, columns, rows, view.origin, view.size, snap);
            let (cell_width, cell_height) = (right - left, bottom - top);
            let muted = view.mutes.get(channel).copied().unwrap_or(false);
            let level = view.levels.get(channel).copied().unwrap_or(0.0);

            // Grid lines along the right and bottom edges.
            shapes.push(Shape::Quad { rect: [right - 1.0, top, 1.0, cell_height], color: t.border });
            shapes.push(Shape::Quad { rect: [left, bottom - 1.0, cell_width, 1.0], color: t.border });

            self.samples.resize(total, 0.0);
            self.samples_right.resize(total, 0.0);
            store.read_channel(channel, 0, end, &mut self.samples);
            store.read_channel(channel, 1, end, &mut self.samples_right);
            for side in [&mut self.samples, &mut self.samples_right] {
                view.pen.smooth(side, view.rate, &mut self.scratch);
            }
            self.middle.clear();
            self.middle.extend(self.samples.iter().zip(&self.samples_right).map(|(left, right)| (left + right) * 0.5));
            let both = [&self.samples[..], &self.samples_right[..]];
            // (Opposite sides cancel out, and leave nothing between them to
            // go by.)
            let opposite = loudest(&self.middle) < 0.05 * loudest(&self.samples);
            let middle = if opposite { &self.samples[..] } else { &self.middle[..] };
            let sides = if stereo { &both[..] } else { &[middle][..] };
            // Both sides are held by one trigger and scaled by one gain, so
            // that they can be compared.
            let shown = ChannelView::analyse(
                middle,
                sides,
                window_len,
                &mut self.scratch,
                &mut self.memory[channel],
                &mut self.peaks[channel],
                view.playing,
                view.dt,
            );
            let (origin, size) = ([left + 1.0, top + 1.0], [cell_width - 3.0, cell_height - 3.0]);
            let size = [size[0], size[1] / sides.len() as f32];
            for (side, samples) in sides.iter().enumerate() {
                let origin = [origin[0], origin[1] + size[1] * side as f32];
                let samples = &samples[shown.offset..shown.offset + window_len];
                let silent = shown.silent(loudest(samples));
                match Style::channel(t, channel, view.coloured, muted, silent, level) {
                    Style::Hairline(color) => {
                        // Silence: a hairline, cheaper than a path.
                        let middle = snap(origin[1] + size[1] / 2.0);
                        shapes.push(Shape::Quad { rect: [origin[0], middle, size[0], 1.0], color });
                    }
                    Style::Trace(color) => {
                        let mut points = Vec::new();
                        trace_points(origin, size, samples, shown.phase, shown.gain, view.pen.width, &mut points);
                        shapes.push(Shape::Trace { points, width: view.pen.width, color });
                    }
                }
            }

            let LabelGrid { baseline, advance } = view.label;
            let origin = [left + advance * 0.6, top + baseline];
            let text = format!("{:02}", channel + 1);
            let after = origin[0] + advance * text.chars().count() as f32;
            shapes.push(Shape::Text { text, origin, color: label_color(t, muted, level) });
            if muted {
                let origin = [after + advance, origin[1]];
                shapes.push(Shape::Text { text: "mute".into(), origin, color: t.fg_faint });
            }
        }
        shapes
    }
}

/// What [`paint`] draws on, in logical pixels.
pub trait Canvas {
    fn quad(&mut self, rect: [f32; 4], color: Hsla);
    fn path(&mut self, path: Path, color: Hsla);
    /// Text in the interface's fixed-width font (see [`Shape::Text`]).
    fn text(&mut self, text: &str, origin: [f32; 2], color: Hsla);
}

/// Draws `shapes`, each over those before it.
pub fn paint(shapes: &[Shape], canvas: &mut impl Canvas) {
    for shape in shapes {
        match shape {
            Shape::Quad { rect, color } => canvas.quad(*rect, *color),
            Shape::Trace { points, width, color } => {
                if let Some(path) = trace_path(points, *width) {
                    canvas.path(path, *color);
                }
            }
            Shape::Text { text, origin, color } => canvas.text(text, *origin, *color),
        }
    }
}

/// The outline of the line of `width` through `points`, if there are any.
pub fn trace_path(points: &[[f32; 2]], width: f32) -> Option<Path> {
    let (first, rest) = points.split_first()?;
    // Sharp corners stick out of a wide line.
    let line_join = if width > 1.5 { LineJoin::Round } else { LineJoin::Miter };
    let options = StrokeOptions { line_width: width, line_join, ..StrokeOptions::default() };
    let mut builder = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(options));
    builder.move_to(point(px(first[0]), px(first[1])));
    for [x, y] in rest {
        builder.line_to(point(px(*x), px(*y)));
    }
    builder.build().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grids_fill_the_area_sensibly() {
        assert_eq!(grid(4, 760.0, 250.0), (2, 2));
        assert_eq!(grid(1, 760.0, 250.0), (1, 1));
        let (columns, rows) = grid(25, 760.0, 250.0);
        assert!(columns * rows >= 25 && columns * rows < 32, "{columns}x{rows}");
        // One spare cell is better than squashing eight into two rows.
        assert_eq!(grid(8, 760.0, 250.0), (3, 3));
    }

    #[test]
    fn a_trace_spans_its_box() {
        let samples: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.05).sin()).collect();
        let mut points = Vec::new();
        trace_points([10.0, 20.0], [300.0, 100.0], &samples, 0.0, 1.0, 1.25, &mut points);
        assert!(points.len() >= 200);
        for [x, y] in &points {
            assert!((10.0..=310.0).contains(x) && (20.0..=120.0).contains(y), "{x}, {y}");
        }
        let top = points.iter().fold(f32::MAX, |top, point| top.min(point[1]));
        assert!(top < 22.0, "a full-scale wave reaches the top: {top}");
        // A wider line keeps its edge inside the box too.
        trace_points([10.0, 20.0], [300.0, 100.0], &samples, 0.0, 1.0, 6.0, &mut points);
        assert!(points.iter().all(|[_, y]| (23.0..=117.0).contains(y)));
        trace_points([0.0, 0.0], [3.0, 100.0], &samples, 0.0, 1.0, 1.25, &mut points);
        assert!(points.is_empty());
    }

    #[test]
    fn a_pen_keeps_within_its_limits() {
        let pen = |trace_width, trace_smoothing| Pen::new(&UiConfig { trace_width, trace_smoothing, ..UiConfig::default() });
        assert_eq!(pen(1.25, 0), Pen::new(&UiConfig::default()));
        assert_eq!(pen(99.0, 400), Pen { width: 6.0, smoothing: 100 });
        assert_eq!((pen(-1.0, 0).width, pen(f32::NAN, 0).width), (0.5, 0.5));
    }

    #[test]
    fn smoothing_takes_the_roughness_and_leaves_the_wave() {
        let tone = |hertz: f32| -> Vec<f32> {
            (0..4800).map(|i| (i as f32 / 48_000.0 * hertz * std::f32::consts::TAU).sin()).collect()
        };
        let left = |hertz: f32, smoothing: u32| {
            let mut samples = tone(hertz);
            Pen { width: 1.0, smoothing }.smooth(&mut samples, 48_000, &mut Vec::new());
            samples[1000..3800].iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()))
        };
        assert!(left(100.0, 100) > 0.95 && left(8000.0, 100) < 0.05);
        assert!(left(8000.0, 10) < left(8000.0, 0) && left(8000.0, 10) > left(8000.0, 100));
        let mut samples = tone(8000.0);
        Pen { width: 1.0, smoothing: 0 }.smooth(&mut samples, 48_000, &mut Vec::new());
        assert_eq!(samples, tone(8000.0));
    }
}
