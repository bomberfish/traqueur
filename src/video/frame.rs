//! The channel oscilloscopes drawn without a window, one video frame at a
//! time, with tiny-skia: the same grid, triggered traces, auto-gain,
//! colours, glow and labels as the window's scopes (`ui::app::scopes`),
//! from the same [`crate::oscilloscope`] logic.
//!
//! Drawing comes in two steps so frames can be rasterised in parallel:
//! [`Frames::plan`] works out a frame in order, carrying each scope's
//! trigger and gain from frame to frame, and gives a [`Scene`]; any
//! [`Painter`] can then paint that.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont, point};
use gpui::{Hsla, Rgba};
use tiny_skia::{Color, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::audio::ScopeStore;
use crate::oscilloscope::{
    ChannelView, GLOW_ALPHA, GLOW_WIDTH, Style, TRACE_WIDTH, cell_edges, channel_window, faded, grid, label_color,
    master_window, smooth_level, trace_points,
};
use crate::theme::Theme;

/// A frame is laid out this many logical pixels tall and drawn scaled up
/// to the video's height, as the window is on a high-density display: at
/// 1080p every line is twice as thick as one logical pixel.
const LOGICAL_HEIGHT: f32 = 540.0;

/// How the frames look.
#[derive(Clone)]
pub struct Look {
    /// Colours for an sRGB surface (see [`Theme::build_for`]).
    pub theme: Theme,
    /// Each channel in its own colour rather than the accent.
    pub coloured: bool,
}

/// The channel numbers in the corners, in the app's bundled font.
#[derive(Clone)]
struct Labels {
    font: FontRef<'static>,
    scale: PxScale,
    /// Distance from a cell's top to the baseline, and one character's
    /// advance, in logical pixels.
    baseline: f32,
    advance: f32,
}

impl Labels {
    fn new(font_size: f32, ui_scale: f32) -> Option<Labels> {
        let font = FontRef::try_from_slice(crate::launch::BUNDLED_FONT_BYTES).ok()?;
        // As the window's scope labels: a little under the text size, on a
        // line half as tall again.
        let small = (font_size * 0.85).round();
        let em = small * ui_scale;
        let scale = PxScale::from(em * font.height_unscaled() / font.units_per_em()?);
        let scaled = font.as_scaled(scale);
        let (ascent, descent) = (scaled.ascent() / ui_scale, scaled.descent().abs() / ui_scale);
        let baseline = (small * 1.5 - ascent - descent) / 2.0 + ascent;
        let advance = scaled.h_advance(font.glyph_id('0')) / ui_scale;
        Some(Labels { font, scale, baseline, advance })
    }
}

/// One thing to draw, in logical pixels.
enum Shape {
    Quad { rect: [f32; 4], color: Hsla },
    Trace { points: Vec<[f32; 2]>, color: Hsla, glow: bool },
    /// Text with its baseline at `origin`, one advance per character.
    Text { text: String, origin: [f32; 2], color: Hsla },
}

/// A frame worked out, ready to paint.
pub struct Scene {
    background: Hsla,
    shapes: Vec<Shape>,
}

/// Works out successive frames, carrying each channel's trigger memory,
/// peak follower and VU level from one to the next as the window does.
pub struct Frames {
    /// Logical size of a frame.
    size: [f32; 2],
    /// Device pixels per logical pixel.
    scale: f32,
    look: Look,
    rate: u32,
    /// The channels that get a scope: those that play any notes.
    channels: Vec<usize>,
    mutes: Vec<bool>,
    memory: Vec<Vec<f32>>,
    peaks: Vec<f32>,
    levels: Vec<f32>,
    master_memory: Vec<f32>,
    samples: Vec<f32>,
    samples_right: Vec<f32>,
    scratch: Vec<f32>,
    labels: Option<Labels>,
}

fn color(color: Hsla) -> Color {
    let Rgba { r, g, b, a } = color.into();
    Color::from_rgba(r.clamp(0.0, 1.0), g.clamp(0.0, 1.0), b.clamp(0.0, 1.0), a.clamp(0.0, 1.0))
        .unwrap_or(Color::BLACK)
}

impl Frames {
    /// Frames of `width` x `height` pixels for a module whose channels
    /// play notes where `used` is set (none: the master bus is shown
    /// instead), with the channels in `mutes` shown muted. `font_size`
    /// is the interface's text size, for the labels.
    pub fn new(width: u32, height: u32, look: Look, font_size: f32, rate: u32, used: &[bool], mutes: &[bool]) -> Frames {
        let scale = height.max(1) as f32 / LOGICAL_HEIGHT;
        let count = used.len();
        Frames {
            size: [width as f32 / scale, LOGICAL_HEIGHT],
            scale,
            look,
            rate,
            channels: (0..count).filter(|channel| used[*channel]).collect(),
            mutes: (0..count).map(|channel| mutes.get(channel).copied().unwrap_or(false)).collect(),
            memory: vec![Vec::new(); count],
            peaks: vec![0.0; count],
            levels: vec![0.0; count],
            master_memory: Vec::new(),
            samples: Vec::new(),
            samples_right: Vec::new(),
            scratch: Vec::new(),
            labels: Labels::new(font_size, scale),
        }
    }

    fn snap(&self, value: f32) -> f32 {
        (value * self.scale).round() / self.scale
    }

    /// Works out the frame heard at output frame `playhead`, from the
    /// signal in `store`. `vu` holds each channel's level from the engine
    /// at that moment and `dt` is the time since the previous frame, in
    /// seconds.
    pub fn plan(&mut self, store: &ScopeStore, playhead: u64, vu: &[f32], dt: f32) -> Scene {
        let t = &self.look.theme;
        let mut shapes = Vec::new();
        let [width, height] = self.size;
        let glow = !t.is_light();

        if self.channels.is_empty() {
            // One wide scope of the mix.
            let window_len = master_window(self.rate);
            let total = window_len * 2;
            let end = (playhead + (total / 2) as u64).min(store.end);
            self.samples.resize(total, 0.0);
            self.samples_right.resize(total, 0.0);
            store.read_master(0, end, &mut self.samples);
            store.read_master(1, end, &mut self.samples_right);
            for (left, right) in self.samples.iter_mut().zip(&self.samples_right) {
                *left = (*left + *right) * 0.5;
            }
            let (offset, phase) =
                crate::dsp::trigger(&self.samples, window_len, &mut self.scratch, &mut self.master_memory);
            let middle = self.snap(height / 2.0);
            shapes.push(Shape::Quad { rect: [0.0, middle, width, 1.0], color: faded(t.border, 0.7) });
            let mut points = Vec::new();
            let view = &self.samples[offset..offset + window_len];
            trace_points([0.0, 0.0], [width, height], view, phase, 0.9, &mut points);
            shapes.push(Shape::Trace { points, color: t.accent, glow });
            return Scene { background: t.bg, shapes };
        }

        let count = self.channels.len();
        let (columns, rows) = grid(count, width, height);
        let window_len = channel_window(self.rate);
        let total = window_len * 2;
        // Centre the window on what is being heard.
        let end = (playhead + (total / 2) as u64).min(store.end);
        let scale = self.scale;
        let snap = |value: f32| (value * scale).round() / scale;
        for (index, channel) in self.channels.iter().copied().enumerate() {
            let [left, top, right, bottom] = cell_edges(index, columns, rows, [0.0, 0.0], [width, height], snap);
            let (cell_width, cell_height) = (right - left, bottom - top);
            let muted = self.mutes[channel];
            smooth_level(&mut self.levels[channel], vu.get(channel).copied().unwrap_or(0.0).min(1.0), dt);
            let level = self.levels[channel];

            // Grid lines along the right and bottom edges.
            shapes.push(Shape::Quad { rect: [right - 1.0, top, 1.0, cell_height], color: t.border });
            shapes.push(Shape::Quad { rect: [left, bottom - 1.0, cell_width, 1.0], color: t.border });

            self.samples.resize(total, 0.0);
            store.read_channel(channel, end, &mut self.samples);
            let view = ChannelView::analyse(
                &self.samples,
                window_len,
                &mut self.scratch,
                &mut self.memory[channel],
                &mut self.peaks[channel],
                true,
                dt,
            );
            let inner = ([left + 1.0, top + 1.0], [cell_width - 3.0, cell_height - 3.0]);
            match Style::channel(t, channel, self.look.coloured, muted, view.silent(), level) {
                Style::Hairline(color) => {
                    let middle = snap(inner.0[1] + inner.1[1] / 2.0);
                    shapes.push(Shape::Quad { rect: [inner.0[0], middle, inner.1[0], 1.0], color });
                }
                Style::Trace { color, glow } => {
                    let mut points = Vec::new();
                    let samples = &self.samples[view.offset..view.offset + window_len];
                    trace_points(inner.0, inner.1, samples, view.phase, view.gain, &mut points);
                    shapes.push(Shape::Trace { points, color, glow });
                }
            }

            if let Some(labels) = &self.labels {
                let origin = [left + labels.advance * 0.6, top + labels.baseline];
                let text = format!("{:02}", channel + 1);
                let after = origin[0] + labels.advance * text.chars().count() as f32;
                shapes.push(Shape::Text { text, origin, color: label_color(t, muted, level) });
                if muted {
                    let origin = [after + labels.advance, origin[1]];
                    shapes.push(Shape::Text { text: "mute".into(), origin, color: t.fg_faint });
                }
            }
        }
        Scene { background: t.bg, shapes }
    }

    /// A painter for these frames.
    pub fn painter(&self) -> Option<Painter> {
        let (width, height) = ((self.size[0] * self.scale).round() as u32, (self.size[1] * self.scale).round() as u32);
        Some(Painter { pixmap: Pixmap::new(width, height)?, scale: self.scale, labels: self.labels.clone() })
    }
}

/// Paints [`Scene`]s into a frame of its own.
pub struct Painter {
    pixmap: Pixmap,
    /// Device pixels per logical pixel.
    scale: f32,
    labels: Option<Labels>,
}

impl Painter {
    /// Paints `scene`, returning the frame as premultiplied RGBA (opaque
    /// throughout).
    pub fn paint(&mut self, scene: &Scene) -> &Pixmap {
        self.pixmap.fill(color(scene.background));
        for shape in &scene.shapes {
            match shape {
                Shape::Quad { rect, color } => self.quad(*rect, *color),
                Shape::Trace { points, color, glow } => self.trace(points, *color, *glow),
                Shape::Text { text, origin, color } => self.text(text, *origin, *color),
            }
        }
        &self.pixmap
    }

    fn quad(&mut self, [left, top, width, height]: [f32; 4], fill: Hsla) {
        let Some(rect) = Rect::from_xywh(left, top, width, height) else { return };
        let mut paint = Paint::default();
        paint.set_color(color(fill));
        // Edges are snapped to whole device pixels already.
        paint.anti_alias = false;
        self.pixmap.fill_rect(rect, &paint, Transform::from_scale(self.scale, self.scale), None);
    }

    /// Strokes a polyline as GPUI strokes paths in the window, with a glow
    /// under it if asked.
    fn trace(&mut self, points: &[[f32; 2]], line: Hsla, glow: bool) {
        let Some((first, rest)) = points.split_first() else { return };
        let mut builder = PathBuilder::new();
        builder.move_to(first[0], first[1]);
        for [x, y] in rest {
            builder.line_to(*x, *y);
        }
        let Some(path) = builder.finish() else { return };
        let transform = Transform::from_scale(self.scale, self.scale);
        let stroke = Stroke {
            width: TRACE_WIDTH,
            miter_limit: 4.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            ..Stroke::default()
        };
        let mut paint = Paint { anti_alias: true, ..Paint::default() };
        if glow {
            // A soft halo under the line, as a lit tube has.
            paint.set_color(color(faded(line, GLOW_ALPHA)));
            let halo = Stroke { width: GLOW_WIDTH, ..stroke.clone() };
            self.pixmap.stroke_path(&path, &paint, &halo, transform, None);
        }
        paint.set_color(color(line));
        self.pixmap.stroke_path(&path, &paint, &stroke, transform, None);
    }

    fn text(&mut self, text: &str, origin: [f32; 2], fill: Hsla) {
        let Some(labels) = &self.labels else { return };
        let Rgba { r, g, b, a } = fill.into();
        let (width, height) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let data = self.pixmap.data_mut();
        let mut x = origin[0];
        for character in text.chars() {
            let mut glyph = labels.font.glyph_id(character).with_scale(labels.scale);
            // Whole device pixels, as text is placed in the window.
            glyph.position = point((x * self.scale).round(), (origin[1] * self.scale).round());
            if let Some(outline) = labels.font.outline_glyph(glyph) {
                let bounds = outline.px_bounds();
                outline.draw(|gx, gy, coverage| {
                    let (px, py) = (bounds.min.x as i32 + gx as i32, bounds.min.y as i32 + gy as i32);
                    if px < 0 || py < 0 || px >= width || py >= height {
                        return;
                    }
                    let alpha = (coverage * a).clamp(0.0, 1.0);
                    let index = (py * width + px) as usize * 4;
                    for (channel, value) in [r, g, b, 1.0].into_iter().enumerate() {
                        let under = data[index + channel] as f32;
                        data[index + channel] = (value * 255.0 * alpha + under * (1.0 - alpha)).round() as u8;
                    }
                });
            }
            x += labels.advance;
        }
    }
}

/// How colour is subsampled in [`to_yuv`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    /// Half the width and height: `yuv420p`, for H.264 and HEVC.
    Quarter,
    /// Full resolution: `yuv444p`, for ProRes, which keeps more than 4:2:0.
    Full,
}

impl Chroma {
    /// FFmpeg's name for the planar layout [`to_yuv`] writes.
    pub fn pix_fmt(self) -> &'static str {
        match self {
            Chroma::Quarter => "yuv420p",
            Chroma::Full => "yuv444p",
        }
    }
}

/// BT.709's matrix in limited range, for components in 0..=255, in
/// fractions of 65536: whole numbers, which the compiler makes into vector
/// instructions.
const LUMA: [i32; 3] = [11_966, 40_254, 4_064];
const BLUE: [i32; 3] = [-6_596, -22_188, 28_784];
const RED: [i32; 3] = [28_784, -26_145, -2_639];

/// One component of the pixels in `sum`, that many of them added up as a
/// power of two.
fn component([r, g, b]: [i32; 3], matrix: [i32; 3], zero: i32, power: u32) -> u8 {
    let shift = 16 + power;
    ((matrix[0] * r + matrix[1] * g + matrix[2] * b + (zero << shift) + (1 << (shift - 1))) >> shift) as u8
}

/// Converts an opaque frame to 8-bit planar Y'CbCr with BT.709's matrix in
/// limited range, as video wants, into `out`. Doing this here, on the
/// painters' threads, keeps the pipe to ffmpeg narrow: 4:2:0 is three
/// eighths the size of RGBA.
pub fn to_yuv(pixmap: &Pixmap, chroma: Chroma, out: &mut Vec<u8>) {
    let (width, height) = (pixmap.width() as usize, pixmap.height() as usize);
    let pixels = pixmap.data().as_chunks::<4>().0;
    let one = |[r, g, b, _]: [u8; 4]| [r as i32, g as i32, b as i32];
    let (across, down) = match chroma {
        Chroma::Full => (width, height),
        Chroma::Quarter => (width / 2, height / 2),
    };
    out.resize(width * height + across * down * 2, 0);
    let (luma, rest) = out.split_at_mut(width * height);
    let (blue, red) = rest.split_at_mut(across * down);
    for (out, pixel) in luma.iter_mut().zip(pixels) {
        *out = component(one(*pixel), LUMA, 16, 0);
    }
    match chroma {
        Chroma::Full => {
            for ((blue, red), pixel) in blue.iter_mut().zip(red).zip(pixels) {
                *blue = component(one(*pixel), BLUE, 128, 0);
                *red = component(one(*pixel), RED, 128, 0);
            }
        }
        Chroma::Quarter => {
            // The average of each 2 x 2 block, at its centre (as MPEG-1
            // sites chroma; close enough to MPEG-2's left siting for lines
            // this fine).
            let lines = blue.chunks_exact_mut(across).zip(red.chunks_exact_mut(across));
            for ((blue, red), rows) in lines.zip(pixels.chunks_exact(width * 2)) {
                let (upper, lower) = rows.split_at(width);
                let blocks = upper.as_chunks::<2>().0.iter().zip(lower.as_chunks::<2>().0);
                for ((blue, red), ([a, b], [c, d])) in blue.iter_mut().zip(red).zip(blocks) {
                    let (a, b, c, d) = (one(*a), one(*b), one(*c), one(*d));
                    let sum = [a[0] + b[0] + c[0] + d[0], a[1] + b[1] + c[1] + d[1], a[2] + b[2] + c[2] + d[2]];
                    *blue = component(sum, BLUE, 128, 2);
                    *red = component(sum, RED, 128, 2);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::theme::resolve_palette;

    fn look(coloured: bool) -> Look {
        let config = Config::default();
        let (palette, _) = resolve_palette(&config);
        Look { theme: Theme::build_for(&config, palette, "".into(), false), coloured }
    }

    /// A store holding `channels` sines of different pitches, the second
    /// silent, `frames` long.
    fn store(channels: usize, frames: usize) -> ScopeStore {
        let mut store = ScopeStore::new();
        store.reset(1, channels);
        let mut taps = vec![0.0; channels * frames];
        for channel in 0..channels {
            if channel == 1 {
                continue;
            }
            for frame in 0..frames {
                let period = 60.0 + channel as f32 * 25.0;
                taps[channel * frames + frame] = (frame as f32 * std::f32::consts::TAU / period).sin() * 0.5;
            }
        }
        let mix = vec![0.0; frames];
        store.write(0, &mix, &mix, &taps, frames);
        store
    }

    fn lit(pixmap: &Pixmap, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
        let mut count = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                let pixel = pixmap.pixel(x, y).unwrap();
                if pixel.red().max(pixel.green()).max(pixel.blue()) > 128 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn traces_light_their_cells_and_silence_does_not() {
        let (width, height) = (640, 360);
        let used = [true, true, true, true];
        let mut frames = Frames::new(width, height, look(false), 12.0, 48_000, &used, &[]);
        let mut painter = frames.painter().unwrap();
        let store = store(4, 8192);
        let mut scene = frames.plan(&store, 4096, &[0.5, 0.0, 0.5, 0.5], 1.0 / 60.0);
        for _ in 0..2 {
            scene = frames.plan(&store, 4096, &[0.5, 0.0, 0.5, 0.5], 1.0 / 60.0);
        }
        let pixmap = painter.paint(&scene);
        // Four channels in a wide area make a 2 x 2 grid.
        let (half_width, half_height) = (width / 2, height / 2);
        let cells = [
            (0, 0, half_width, half_height),
            (half_width, 0, width, half_height),
            (0, half_height, half_width, height),
            (half_width, half_height, width, height),
        ];
        // Skip the label corner and the grid lines.
        let inner = |(x0, y0, x1, y1): (u32, u32, u32, u32)| lit(pixmap, x0 + 30, y0 + 20, x1 - 4, y1 - 4);
        assert!(inner(cells[0]) > 500, "channel 1 lit: {}", inner(cells[0]));
        assert_eq!(inner(cells[1]), 0, "channel 2 is silent");
        assert!(inner(cells[2]) > 500 && inner(cells[3]) > 500);
        // The background stays black around the traces.
        let dark = (0..half_height).filter(|y| pixmap.pixel(half_width / 2, *y).unwrap().red() == 0).count();
        assert!(dark as u32 > half_height / 2, "{dark}");
        // The label of channel 1 is drawn in its corner.
        assert!(lit(pixmap, 0, 0, 30, 20) > 0 || frames.labels.is_none());
    }

    #[test]
    fn channel_colours_and_mutes_show() {
        let used = [true, true, true];
        let mut frames = Frames::new(480, 270, look(true), 12.0, 48_000, &used, &[false, false, true]);
        let mut painter = frames.painter().unwrap();
        let store = store(3, 8192);
        let pixmap = painter.paint(&frames.plan(&store, 4096, &[0.5, 0.0, 0.5], 1.0 / 60.0));
        // Three cells this wide are stacked in rows. Channel 1 is blue in
        // the default theme: find a bluish pixel.
        let mut blue = false;
        let mut grey_only = true;
        for y in 0..270 {
            for x in 0..480 {
                let pixel = pixmap.pixel(x, y).unwrap();
                let (r, g, b) = (pixel.red() as i32, pixel.green() as i32, pixel.blue() as i32);
                if b > 150 && b > r + 60 {
                    blue = true;
                }
                // The muted third channel's trace is grey.
                if y >= 182 && ((r - g).abs() > 12 || (g - b).abs() > 12) {
                    grey_only = false;
                }
            }
        }
        assert!(blue);
        assert!(grey_only);
    }

    #[test]
    fn colours_convert_to_limited_range_bt709() {
        let mut pixmap = Pixmap::new(4, 2).unwrap();
        pixmap.fill(Color::WHITE);
        pixmap.fill_rect(Rect::from_xywh(0.0, 0.0, 2.0, 2.0).unwrap(), &Paint::default(), Transform::identity(), None);
        let mut out = Vec::new();
        to_yuv(&pixmap, Chroma::Quarter, &mut out);
        // Black then white luma, then a neutral chroma sample per block.
        assert_eq!(out.len(), 8 + 2 + 2);
        assert_eq!(&out[..4], &[16, 16, 235, 235]);
        assert_eq!(&out[8..], &[128, 128, 128, 128]);
        let mut red = Pixmap::new(2, 2).unwrap();
        red.fill(Color::from_rgba8(255, 0, 0, 255));
        to_yuv(&red, Chroma::Full, &mut out);
        // BT.709 red: Y' 63, Cb 102, Cr 240.
        assert_eq!((out[0], out[4], out[8]), (63, 102, 240));
    }

    #[test]
    fn whole_numbers_convert_as_well_as_fractions() {
        let (kr, kb) = (0.2126f64, 0.0722f64);
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(15) {
                for b in (0..=255).step_by(15) {
                    let [fr, fg, fb] = [r, g, b].map(|part| part as f64);
                    let y = kr * fr + (1.0 - kr - kb) * fg + kb * fb;
                    let wanted = [
                        16.0 + y * 219.0 / 255.0,
                        128.0 + (fb - y) / (2.0 * (1.0 - kb)) * 224.0 / 255.0,
                        128.0 + (fr - y) / (2.0 * (1.0 - kr)) * 224.0 / 255.0,
                    ];
                    let found = [(LUMA, 16), (BLUE, 128), (RED, 128)]
                        .map(|(matrix, zero)| component([r, g, b], matrix, zero, 0) as f64);
                    for (found, wanted) in found.iter().zip(wanted) {
                        assert!((found - wanted).abs() < 0.51, "{r} {g} {b}: {found} for {wanted}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_module_without_notes_shows_the_master_bus() {
        let mut store = ScopeStore::new();
        store.reset(1, 0);
        let left: Vec<f32> = (0..8192).map(|frame| (frame as f32 / 40.0).sin()).collect();
        store.write(0, &left, &left, &[], 8192);
        let mut frames = Frames::new(320, 180, look(false), 12.0, 48_000, &[false, false], &[]);
        let mut painter = frames.painter().unwrap();
        assert!(lit(painter.paint(&frames.plan(&store, 4096, &[], 1.0 / 60.0)), 0, 0, 320, 180) > 300);
    }
}
