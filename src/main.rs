//! traqueur: a tracker module player.

use std::borrow::Cow;
use std::path::PathBuf;

use gpui::{
    App, AppContext, Bounds, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};
use traqueur::config::ConfigFile;
use traqueur::theme::{Theme, resolve_palette};
use traqueur::ui;
use traqueur::ui::app::Traqueur;

/// The default UI font, embedded so the app looks the same everywhere.
static BUNDLED_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Berkeley.ttf");

fn main() {
    let cfg = ConfigFile::load();
    // Modules and folders named on the command line open at launch.
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();

    gpui_platform::application().run(move |cx: &mut App| {
        if let Err(error) = cx.text_system().add_fonts(vec![Cow::Borrowed(BUNDLED_FONT_BYTES)]) {
            eprintln!("traqueur: could not load bundled font: {error}");
        }
        // A provisional theme so the first frame is already styled; the view
        // refines it once the font is measured.
        let (palette, _) = resolve_palette(&cfg.config);
        cx.set_global(Theme::build(&cfg.config, palette, cfg.config.ui.font.clone().into()));

        ui::app::bind_keys(cx);
        ui::menus::install(cx);

        let bounds = Bounds::centered(None, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // The top bar doubles as the title bar: one less row of chrome.
            titlebar: Some(TitlebarOptions {
                title: Some("traqueur".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(9.), px(7.))),
            }),
            window_min_size: Some(size(px(640.), px(400.))),
            // macOS: AppKit would otherwise treat a double-click anywhere in
            // the top strip, buttons included, as a title-bar zoom. The top
            // bar does its own dragging and double-click instead.
            app_owns_titlebar_drag: true,
            // A player usually sits behind other windows; keep the scopes
            // fluid there instead of GPUI's default 30 fps.
            inactive_frame_interval: Some(std::time::Duration::from_micros(16_667)),
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| cx.new(|cx| Traqueur::new(cfg, paths, window, cx)))
            .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
