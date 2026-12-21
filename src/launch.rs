//! Starting the app: the same on every platform once there is a GPUI
//! application to run it in.

use std::borrow::Cow;
use std::path::PathBuf;

use gpui::{
    App, AppContext, Application, Bounds, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, point, px, size,
};

use crate::config::ConfigFile;
use crate::theme::{Theme, resolve_palette};
use crate::ui;
use crate::ui::app::Traqueur;

/// The default UI font, embedded so the app looks the same everywhere.
pub(crate) static BUNDLED_FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Berkeley.ttf");

/// Runs the player in `app`, opening `paths` straight away.
pub fn run(app: Application, cfg: ConfigFile, paths: Vec<PathBuf>) {
    app.run(move |cx: &mut App| {
        if let Err(error) = cx.text_system().add_fonts(vec![Cow::Borrowed(BUNDLED_FONT_BYTES)]) {
            eprintln!("traqueur: could not load bundled font: {error}");
        }
        // A provisional theme so the first frame is already styled; the view
        // refines it once the font is measured.
        let (palette, _) = resolve_palette(&cfg.config);
        cx.set_global(Theme::build(&cfg.config, palette, cfg.config.ui.font.clone().into()));

        ui::app::bind_keys(cx);
        ui::menus::install(cx);

        // For trying the app on a particular screen: its index in the system's
        // list of displays.
        let display = std::env::var("TRAQUEUR_DISPLAY")
            .ok()
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| cx.displays().get(index).map(|display| display.id()));
        if std::env::var_os("TRAQUEUR_FPS_LOG").is_some() {
            for (index, display) in cx.displays().iter().enumerate() {
                eprintln!("display {index}: {:?} {:?}", display.id(), display.bounds());
            }
        }
        let bounds = Bounds::centered(display, size(px(1280.), px(800.)), cx);
        let options = WindowOptions {
            display_id: display,
            // Colours are given in Display P3 where that can be said (see
            // `theme::SURFACE_IS_P3`): a wider gamut on displays that have
            // one, and the same picture as before on those that do not.
            use_display_p3: crate::theme::SURFACE_IS_P3,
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
            // A player usually sits behind other windows, and is watched
            // there: draw at the display's full rate whether or not the
            // window has the focus (GPUI would hold an inactive window to
            // 30 fps), and whatever that rate is: 60, 120, 240. Low Power
            // Mode and a hot machine still slow it down.
            inactive_frame_interval: None,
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
