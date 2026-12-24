//! The channel oscilloscopes drawn without a window, one video frame at a
//! time: [`crate::oscilloscope`]'s drawing, as in the window, on a canvas
//! that GPUI's wgpu renderer turns into pixels.
//!
//! Drawing comes in two steps so frames can be painted in parallel:
//! [`Frames::plan`] works out a frame in order, carrying each scope's
//! trigger and gain from frame to frame; any [`Painter`] can then paint what
//! it gives.

use ab_glyph::{Font, FontRef, OutlineCurve, ScaleFont};
use gpui::{
    Bounds, ContentMask, DevicePixels, FillOptions, FillRule, Hsla, PaintedPath, Path, PathBuilder,
    PathStyle, Pixels, Quad, ScaledPixels, point, px, size,
};

use crate::audio::ScopeStore;
use crate::oscilloscope::{Canvas, LabelGrid, Pen, Scopes, Shape, View, paint, smooth_level};
use crate::theme::Theme;

/// A frame is laid out this many logical pixels along its shorter side and
/// drawn scaled up to the video's size, as the window is on a high-density
/// display: at 1080p every line is twice as thick as one logical pixel.
const LOGICAL_SIDE: f32 = 540.0;

/// How the frames look.
#[derive(Clone)]
pub struct Look {
    /// Colours for an sRGB surface (see [`Theme::build_for`]).
    pub theme: Theme,
    /// Each channel in its own colour rather than the accent.
    pub coloured: bool,
    /// Each channel's left above its right, in a module with stereo samples.
    pub stereo: bool,
    pub pen: Pen,
}

/// The channel numbers in the corners, in the app's bundled font.
#[derive(Clone)]
struct Labels {
    font: FontRef<'static>,
    /// Logical pixels per unit of the font's outlines.
    unit: f32,
    grid: LabelGrid,
}

impl Labels {
    fn new(font_size: f32) -> Option<Labels> {
        let font = FontRef::try_from_slice(crate::launch::BUNDLED_FONT_BYTES).ok()?;
        // As the window's scope labels: a little under the text size, on a
        // line half as tall again.
        let small = (font_size * 0.85).round();
        let unit = small / font.units_per_em()?;
        let scaled = font.as_scaled(unit * font.height_unscaled());
        let (ascent, descent) = (scaled.ascent(), scaled.descent().abs());
        let baseline = (small * 1.5 - ascent - descent) / 2.0 + ascent;
        let advance = scaled.h_advance(font.glyph_id('0'));
        Some(Labels { font, unit, grid: LabelGrid { baseline, advance } })
    }
}

/// The size of the frames and their labels: what a [`Painter`] needs to know.
#[derive(Clone)]
pub struct Format {
    pub width: u32,
    pub height: u32,
    /// Device pixels per logical pixel.
    scale: f32,
    labels: Option<Labels>,
}

/// Works out successive frames, carrying each channel's trigger memory,
/// peak follower and VU level from one to the next as the window does.
pub struct Frames {
    pub format: Format,
    look: Look,
    rate: u32,
    /// The channels that get a scope: those that play any notes.
    channels: Vec<usize>,
    mutes: Vec<bool>,
    levels: Vec<f32>,
    scopes: Scopes,
}

impl Frames {
    /// Frames of `width` x `height` pixels for a module whose channels
    /// play notes where `used` is set (none: the master bus is shown
    /// instead), with the channels in `mutes` shown muted. `font_size`
    /// is the interface's text size, for the labels.
    pub fn new(width: u32, height: u32, look: Look, font_size: f32, rate: u32, used: &[bool], mutes: &[bool]) -> Frames {
        let scale = width.min(height).max(1) as f32 / LOGICAL_SIDE;
        Frames {
            format: Format { width, height, scale, labels: Labels::new(font_size) },
            look,
            rate,
            channels: (0..used.len()).filter(|channel| used[*channel]).collect(),
            mutes: mutes.to_vec(),
            levels: vec![0.0; used.len()],
            scopes: Scopes::default(),
        }
    }

    /// Works out the frame heard at output frame `playhead`, from the
    /// signal in `store`. `vu` holds each channel's level from the engine
    /// at that moment and `dt` is the time since the previous frame, in
    /// seconds.
    pub fn plan(&mut self, store: &ScopeStore, playhead: u64, vu: &[f32], dt: f32) -> Vec<Shape> {
        for (channel, level) in self.levels.iter_mut().enumerate() {
            smooth_level(level, vu.get(channel).copied().unwrap_or(0.0).min(1.0), dt);
        }
        let Format { width, height, scale, labels } = &self.format;
        let size = [*width as f32 / scale, *height as f32 / scale];
        let view = View {
            theme: &self.look.theme,
            coloured: self.look.coloured,
            stereo: self.look.stereo,
            pen: self.look.pen,
            origin: [0.0, 0.0],
            size,
            scale: *scale,
            label: labels.as_ref().map_or(LabelGrid { baseline: 0.0, advance: 0.0 }, |labels| labels.grid),
            channels: &self.channels,
            mutes: &self.mutes,
            levels: &self.levels,
            rate: self.rate,
            playhead,
            playing: true,
            dt,
        };
        let mut shapes = vec![Shape::Quad { rect: [0.0, 0.0, size[0], size[1]], color: self.look.theme.bg }];
        shapes.extend(self.scopes.plan(store, &view));
        shapes
    }
}

/// A frame being put together for GPUI's renderer.
struct Sheet<'a> {
    scene: &'a mut gpui::Scene,
    format: &'a Format,
}

impl Sheet<'_> {
    /// All of the frame.
    fn mask(&self) -> ContentMask<Pixels> {
        let Format { width, height, scale, .. } = *self.format;
        let size = size(px(width as f32 / scale), px(height as f32 / scale));
        ContentMask { bounds: Bounds::new(point(px(0.0), px(0.0)), size) }
    }
}

impl Canvas for Sheet<'_> {
    fn quad(&mut self, [left, top, width, height]: [f32; 4], color: Hsla) {
        // Edges go on whole device pixels, as the window puts them.
        let snap = |value: f32| ScaledPixels::from((value * self.format.scale).round());
        self.scene.insert_primitive(Quad {
            bounds: Bounds::from_corners(point(snap(left), snap(top)), point(snap(left + width), snap(top + height))),
            content_mask: self.mask().scale(self.format.scale),
            background: color.into(),
            ..Quad::default()
        });
    }

    fn path(&mut self, path: Path, color: Hsla) {
        self.scene.insert_primitive(PaintedPath::new(path, self.format.scale, self.mask(), color.into()));
    }

    fn text(&mut self, text: &str, origin: [f32; 2], color: Hsla) {
        let Some(Labels { font, unit, grid }) = &self.format.labels else { return };
        // Whole device pixels, as text is placed in the window.
        let snap = |value: f32| (value * self.format.scale).round() / self.format.scale;
        let mut builder =
            PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule: FillRule::NonZero }));
        for (index, character) in text.chars().enumerate() {
            let Some(outline) = font.outline(font.glyph_id(character)) else { continue };
            let left = snap(origin[0] + grid.advance * index as f32);
            let place = |at: ab_glyph::Point| point(px(left + at.x * unit), px(snap(origin[1]) - at.y * unit));
            let mut pen = None;
            for curve in outline.curves {
                let (from, to) = match curve {
                    OutlineCurve::Line(from, to)
                    | OutlineCurve::Quad(from, _, to)
                    | OutlineCurve::Cubic(from, _, _, to) => (from, to),
                };
                if pen != Some(from) {
                    builder.move_to(place(from));
                }
                match curve {
                    OutlineCurve::Line(..) => builder.line_to(place(to)),
                    OutlineCurve::Quad(_, by, _) => builder.curve_to(place(to), place(by)),
                    OutlineCurve::Cubic(_, a, b, _) => builder.cubic_bezier_to(place(to), place(a), place(b)),
                }
                pen = Some(to);
            }
        }
        if let Ok(path) = builder.build() {
            self.path(path, color);
        }
    }
}

/// Paints planned frames on the GPU, into images.
#[cfg(not(target_family = "wasm"))]
pub struct Painter {
    renderer: gpui_renderer_wgpu::WgpuHeadlessRenderer,
    scene: gpui::Scene,
    format: Format,
}

#[cfg(not(target_family = "wasm"))]
impl Painter {
    /// Fails where there is no graphics adapter at all. A software one (WARP
    /// on Windows, Mesa's llvmpipe on Linux) will do, only slowly.
    pub fn new(format: Format) -> Result<Painter, String> {
        let renderer = gpui_renderer_wgpu::WgpuHeadlessRenderer::new()
            .map_err(|error| format!("video export needs a graphics card or driver to draw with: {error:#}"))?;
        Ok(Painter { renderer, scene: gpui::Scene::default(), format })
    }

    /// Paints `shapes`, returning the frame as opaque RGBA.
    pub fn paint(&mut self, shapes: &[Shape]) -> Result<Vec<u8>, String> {
        compose(&mut self.scene, &self.format, shapes);
        let image = self.renderer.render_to_image(&self.scene, device_size(&self.format));
        image.map(|image| image.into_raw()).map_err(|error| format!("could not draw a frame: {error:#}"))
    }
}

/// Paints planned frames on the GPU, onto a canvas that is not on the page.
#[cfg(target_family = "wasm")]
pub struct Painter {
    canvas: web_sys::HtmlCanvasElement,
    renderer: gpui_renderer_wgpu::WgpuRenderer,
    scene: gpui::Scene,
    format: Format,
}

#[cfg(target_family = "wasm")]
impl Painter {
    pub async fn new(format: Format) -> Result<Painter, String> {
        use gpui_renderer_wgpu::{PreparedWebGraphics, WebBackendPreference, WgpuContext, WgpuRenderer, WgpuSurfaceConfig};
        use wasm_bindgen::JsCast;

        let failed = |error: anyhow::Error| format!("this browser gave nothing to draw with: {error:#}");
        let canvas = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.create_element("canvas").ok())
            .and_then(|element| element.dyn_into::<web_sys::HtmlCanvasElement>().ok())
            .ok_or("could not make a canvas")?;
        canvas.set_width(format.width);
        canvas.set_height(format.height);
        let PreparedWebGraphics { context, surface } =
            WgpuContext::new_web(&canvas, WebBackendPreference::Auto).await.map_err(failed)?;
        let config = WgpuSurfaceConfig {
            size: device_size(&format),
            transparent: false,
            preferred_present_mode: None,
        };
        let renderer = WgpuRenderer::new_from_surface(&context, surface, config).map_err(failed)?;
        Ok(Painter { canvas, renderer, scene: gpui::Scene::default(), format })
    }

    /// Paints `shapes` on the canvas, which has them until the browser gets
    /// its turn.
    pub fn paint(&mut self, shapes: &[Shape]) -> Result<&web_sys::HtmlCanvasElement, String> {
        compose(&mut self.scene, &self.format, shapes);
        // The first try only gets the surface ready where it was out of date.
        if self.renderer.draw(&self.scene) || self.renderer.draw(&self.scene) {
            Ok(&self.canvas)
        } else {
            Err("the browser stopped drawing".into())
        }
    }
}

fn device_size(format: &Format) -> gpui::Size<DevicePixels> {
    size(DevicePixels(format.width as i32), DevicePixels(format.height as i32))
}

fn compose(scene: &mut gpui::Scene, format: &Format, shapes: &[Shape]) {
    scene.clear();
    paint(shapes, &mut Sheet { scene, format });
    scene.finish();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::theme::resolve_palette;

    fn look(coloured: bool) -> Look {
        let config = Config::default();
        let (palette, _) = resolve_palette(&config);
        Look { theme: Theme::build_for(&config, palette, "".into(), false), coloured, stereo: false, pen: Pen::new(&config.ui) }
    }

    /// A store holding `channels` sines of different pitches, the second
    /// silent, `frames` long.
    fn store(channels: usize, frames: usize) -> ScopeStore {
        let mut store = ScopeStore::new();
        store.reset(1, channels, false);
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

    /// A painted frame, as RGBA.
    struct Picture(Vec<u8>, u32);

    impl Picture {
        fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
            let at = (y * self.1 + x) as usize * 4;
            [self.0[at], self.0[at + 1], self.0[at + 2]]
        }
    }

    /// Paints with the GPU, or says so and gives nothing where there is none.
    fn picture(frames: &Frames, shapes: &[Shape]) -> Option<Picture> {
        let mut painter = Painter::new(frames.format.clone())
            .inspect_err(|error| eprintln!("not tested: {error}"))
            .ok()?;
        Some(Picture(painter.paint(shapes).unwrap(), frames.format.width))
    }

    fn lit(picture: &Picture, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
        let mut count = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if picture.pixel(x, y).into_iter().max() > Some(128) {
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
        let store = store(4, 8192);
        let mut scene = frames.plan(&store, 4096, &[0.5, 0.0, 0.5, 0.5], 1.0 / 60.0);
        for _ in 0..2 {
            scene = frames.plan(&store, 4096, &[0.5, 0.0, 0.5, 0.5], 1.0 / 60.0);
        }
        let Some(picture) = picture(&frames, &scene) else { return };
        // Four channels in a wide area make a 2 x 2 grid.
        let (half_width, half_height) = (width / 2, height / 2);
        let cells = [
            (0, 0, half_width, half_height),
            (half_width, 0, width, half_height),
            (0, half_height, half_width, height),
            (half_width, half_height, width, height),
        ];
        // Skip the label corner and the grid lines.
        let inner = |(x0, y0, x1, y1): (u32, u32, u32, u32)| lit(&picture, x0 + 30, y0 + 20, x1 - 4, y1 - 4);
        assert!(inner(cells[0]) > 500, "channel 1 lit: {}", inner(cells[0]));
        assert_eq!(inner(cells[1]), 0, "channel 2 is silent");
        assert!(inner(cells[2]) > 500 && inner(cells[3]) > 500);
        // The background stays black around the traces.
        let dark = (0..half_height).filter(|y| picture.pixel(half_width / 2, *y)[0] == 0).count();
        assert!(dark as u32 > half_height / 2, "{dark}");
        // The label of channel 1 is drawn in its corner.
        assert!(lit(&picture, 0, 0, 30, 20) > 0 || frames.format.labels.is_none());
    }

    #[test]
    fn a_channel_in_stereo_has_its_left_above_its_right() {
        let wave = |level: f32| (0..8192).map(move |frame| (frame as f32 / 15.0).sin() * level);
        // Louder on the left; on the left alone; and opposite.
        let taps: Vec<f32> = [0.5, 0.25, 0.5, 0.0, 0.5, -0.5].into_iter().flat_map(wave).collect();
        let mut store = ScopeStore::new();
        store.reset(1, 3, true);
        store.write(0, &[0.0; 8192], &[0.0; 8192], &taps, 8192);
        // The heights each trace covers, from the top of the picture.
        let traces = |stereo: bool| -> Vec<[f32; 2]> {
            let look = Look { stereo, ..look(false) };
            let mut frames = Frames::new(300, 300, look, 12.0, 48_000, &[true; 3], &[]);
            let shapes = frames.plan(&store, 4096, &[0.5; 3], 1.0 / 60.0);
            let covered = |points: &Vec<[f32; 2]>| {
                points.iter().fold([f32::MAX, f32::MIN], |[top, bottom], [_, y]| [top.min(*y), bottom.max(*y)])
            };
            shapes.iter().filter_map(|shape| match shape {
                Shape::Trace { points, .. } => Some(covered(points)),
                _ => None,
            }).collect()
        };
        let heights = traces(true);
        assert_eq!(heights.len(), 5, "a silent side is a hairline");
        let tall = |index: usize| heights[index][1] - heights[index][0];
        assert!(heights[0][1] < heights[1][0], "{heights:?}");
        assert!((tall(0) / tall(1) - 2.0).abs() < 0.1, "one gain for both: {heights:?}");
        assert!(heights[3][1] < heights[4][0] && (tall(3) - tall(4)).abs() < 1.0, "{heights:?}");
        // Together, the opposite sides would be silence.
        assert_eq!(traces(false).len(), 3);
    }

    #[test]
    fn channel_colours_and_mutes_show() {
        let used = [true, true, true];
        let mut frames = Frames::new(480, 270, look(true), 12.0, 48_000, &used, &[false, false, true]);
        let store = store(3, 8192);
        let shapes = frames.plan(&store, 4096, &[0.5, 0.0, 0.5], 1.0 / 60.0);
        let Some(picture) = picture(&frames, &shapes) else { return };
        // Three cells this wide are stacked in rows. Channel 1 is blue in
        // the default theme: find a bluish pixel.
        let mut blue = false;
        let mut grey_only = true;
        for y in 0..270 {
            for x in 0..480 {
                let [r, g, b] = picture.pixel(x, y).map(i32::from);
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
    fn a_module_without_notes_shows_the_master_bus() {
        let mut store = ScopeStore::new();
        store.reset(1, 0, false);
        let left: Vec<f32> = (0..8192).map(|frame| (frame as f32 / 40.0).sin()).collect();
        store.write(0, &left, &left, &[], 8192);
        let mut frames = Frames::new(1280, 720, look(false), 12.0, 48_000, &[false, false], &[]);
        let shapes = frames.plan(&store, 4096, &[], 1.0 / 60.0);
        let Some(picture) = picture(&frames, &shapes) else { return };
        assert!(lit(&picture, 0, 0, 1280, 720) > 2000);
    }

    #[test]
    fn frames_of_any_shape_are_filled() {
        let store = store(4, 8192);
        for (width, height) in [(1080, 1920), (480, 854), (640, 480), (3840, 2160)] {
            let mut frames = Frames::new(width, height, look(false), 12.0, 48_000, &[true; 4], &[]);
            let shapes = frames.plan(&store, 4096, &[0.5; 4], 1.0 / 60.0);
            let Some(picture) = picture(&frames, &shapes) else { return };
            assert_eq!(picture.0.len(), (width * height * 4) as usize);
            // The grid's last lines are along the far edges.
            let edge = picture.pixel(width - 1, height / 3);
            assert!(edge != [0, 0, 0] && edge == picture.pixel(width / 3, height - 1), "{width}x{height}: {edge:?}");
        }
    }
}
