//! What the channel oscilloscopes show, apart from how it is drawn: the
//! window of signal, its trigger and auto-gain, the trace's geometry, the
//! grid of cells and the colours. The window's scopes (`ui::app::scopes`)
//! and the video export both draw from here, so the two look alike.

use gpui::Hsla;

use crate::dsp;
use crate::theme::Theme;

/// Seconds of signal shown in a channel scope.
pub const CHANNEL_SPAN: f32 = 0.022;
/// Seconds of signal shown in the master scope.
pub const MASTER_SPAN: f32 = 0.030;

/// Width of a trace, in logical pixels.
pub const TRACE_WIDTH: f32 = 1.25;
/// Width and opacity of the glow under a trace on dark themes.
pub const GLOW_WIDTH: f32 = 4.0;
pub const GLOW_ALPHA: f32 = 0.22;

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
/// `origin` of `size`, scaled by `gain`, into `points`. Empty when the box
/// or the signal is too small to draw.
///
/// Each pixel column gets the minimum and maximum of the samples under it,
/// so narrow scopes still show the envelope instead of aliasing. `phase` is
/// the fraction of a sample by which the trace is nudged sideways, so that
/// a triggered wave sits still to better than a sample.
pub fn trace_points(
    origin: [f32; 2],
    size: [f32; 2],
    samples: &[f32],
    phase: f32,
    gain: f32,
    points: &mut Vec<[f32; 2]>,
) {
    points.clear();
    let width = size[0];
    if samples.len() < 2 || width < 4.0 {
        return;
    }
    let middle = origin[1] + size[1] / 2.0;
    let half = size[1] / 2.0 - 1.5;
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
    /// Loudest sample in the window.
    pub peak: f32,
}

impl ChannelView {
    /// Triggers on `samples` (twice `window` long, centred on what is
    /// heard) and works out the gain, updating the channel's trigger
    /// `memory` and peak `follower`. `dt` is the time since the last frame.
    pub fn analyse(
        samples: &[f32],
        window: usize,
        scratch: &mut Vec<f32>,
        memory: &mut Vec<f32>,
        follower: &mut f32,
        playing: bool,
        dt: f32,
    ) -> ChannelView {
        let (offset, phase) = dsp::trigger(samples, window, scratch, memory);
        let view = &samples[offset..offset + window];

        // Auto-gain: follow the peak up at once and down slowly, so each
        // channel fills its cell without pumping.
        let peak = view.iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        if peak > *follower {
            *follower = peak;
        } else if playing {
            *follower += (peak - *follower) * (dt * 0.9).min(1.0);
        }
        let gain = 0.9 / follower.max(0.02);
        ChannelView { offset, phase, gain, peak }
    }

    /// Too quiet to draw as a wave: a hairline stands in.
    pub fn silent(&self) -> bool {
        self.peak * self.gain < 0.01
    }
}

/// How a channel's scope is drawn.
pub enum Style {
    /// A flat line across the middle of the cell.
    Hairline(Hsla),
    Trace { color: Hsla, glow: bool },
}

impl Style {
    /// The look of `channel`'s scope, given whether it is `muted` and
    /// `silent` and its smoothed VU `level`.
    pub fn channel(t: &Theme, channel: usize, coloured: bool, muted: bool, silent: bool, level: f32) -> Style {
        let color = t.channel(channel, coloured);
        if silent {
            Style::Hairline(faded(if muted { t.fg_faint } else { color }, 0.35))
        } else if muted {
            Style::Trace { color: faded(t.fg_faint, 0.8), glow: false }
        } else {
            let alpha = 0.8 + 0.2 * level.sqrt().min(1.0);
            Style::Trace { color: faded(color, alpha), glow: !t.is_light() }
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
        trace_points([10.0, 20.0], [300.0, 100.0], &samples, 0.0, 1.0, &mut points);
        assert!(points.len() >= 200);
        for [x, y] in &points {
            assert!((10.0..=310.0).contains(x) && (20.0..=120.0).contains(y), "{x}, {y}");
        }
        let top = points.iter().fold(f32::MAX, |top, point| top.min(point[1]));
        assert!(top < 22.0, "a full-scale wave reaches the top: {top}");
        trace_points([0.0, 0.0], [3.0, 100.0], &samples, 0.0, 1.0, &mut points);
        assert!(points.is_empty());
    }
}
