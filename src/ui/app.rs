//! The main view: state, playback control, actions, key bindings, render().
//!
//! The regions of the window are split out into `app/*.rs` as further
//! `impl Traqueur` blocks.

mod automix;
mod chrome;
mod detail;
mod export;
mod folders;
mod list;
mod menu;
mod pattern;
mod playlist;
mod scopes;
mod settings;
mod video;
mod welcome;

use list::SortKey;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use crate::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    App, Bounds, ClipboardItem, Context, Div, DragMoveEvent, Entity, ExternalPaths, FocusHandle, Focusable,
    Hsla, KeyBinding, MouseButton, Pixels, ScrollStrategy, SharedString,
    UniformListScrollHandle, Window, actions, div, prelude::*, px,
};

use crate::audio::{Command, Engine, Event, Shared, Snapshot};
use crate::config::{ConfigFile, Repeat, Session};
use crate::dsp::Spectrum;
use crate::oscilloscope::Scopes;
use crate::playlist::{self as order, Landing, Row, Selection};
use crate::theme::{Theme, resolve_palette, theme_names};
use crate::track::{self, Probe, TrackInfo};
use crate::ui::glyphs::Mono;
use crate::ui::tip::mod_key;

actions!(
    traqueur,
    [
        PlayPause,
        Stop,
        NextTrack,
        PrevTrack,
        SeekForward,
        SeekBackward,
        NextOrder,
        PrevOrder,
        VolumeUp,
        VolumeDown,
        CycleRepeat,
        ToggleShuffle,
        ToggleAutomix,
        OpenFiles,
        OpenFolder,
        ClearPlaylist,
        ToggleSidebar,
        ToggleDetail,
        ToggleScopes,
        ToggleSettings,
        ToggleHelp,
        NextTheme,
        PrevTheme,
        FontBigger,
        FontSmaller,
        TempoUp,
        TempoDown,
        PitchUp,
        PitchDown,
        ResetTempoPitch,
        UnmuteAll,
        ExportAudio,
        ExportVideo,
        RevealFile,
        OpenConfig,
        Dismiss,
        Minimize,
        Zoom,
        ToggleFullscreen,
        Quit,
        MuteChannel1,
        MuteChannel2,
        MuteChannel3,
        MuteChannel4,
        MuteChannel5,
        MuteChannel6,
        MuteChannel7,
        MuteChannel8,
        MuteChannel9,
        MuteChannel10,
        SelectPrev,
        SelectNext,
        ExtendPrev,
        ExtendNext,
        SelectFirst,
        SelectLast,
        ExtendFirst,
        ExtendLast,
        SelectAll,
        ClearSelection,
        PlaySelected,
        PlayNext,
        RemoveSelected,
        RemoveFromPlaylist,
        KeepSelected,
        UndoRemove,
        MoveUp,
        MoveDown,
        SortByTitle,
        SortByFilename,
        SortByFormat,
        SortByLength,
        ReverseOrder,
        ShuffleOrder,
        RemoveDuplicates,
        RemoveMissing,
        CollapseFolder,
        ExpandFolder,
        CollapseAll,
        ExpandAll,
        GroupByFolder,
    ]
);

pub const ROOT_CONTEXT: &str = "Traqueur";
/// The playlist pane's, for the keys that work there and nowhere else.
pub const PLAYLIST_CONTEXT: &str = "Playlist";

pub(crate) const TITLEBAR_HEIGHT: f32 = 26.;
pub(crate) const TRAFFIC_LIGHTS_WIDTH: f32 = 74.;

/// Shown for the output device when there is none.
const NO_AUDIO: &str = "no audio";

/// The narrowest the playlist, the details pane, and what lies between them.
const SIDEBAR_MIN: f32 = 140.;
const DETAIL_MIN: f32 = 200.;
const CENTRE_MIN: f32 = 320.;

/// How wide the playlist and the details pane (each `None` where hidden) are
/// in a window `total` wide. In a narrow one both give way towards their
/// narrowest, so the song between them keeps some room; the widths in the
/// settings stay for when the window is wide again.
fn pane_widths(total: f32, sidebar: Option<f32>, detail: Option<f32>) -> (f32, f32) {
    let sidebar = sidebar.map_or(0.0, |width| width.clamp(SIDEBAR_MIN, 600.));
    let detail = detail.map_or(0.0, |width| width.clamp(DETAIL_MIN, 700.));
    let slack = [(sidebar - SIDEBAR_MIN).max(0.0), (detail - DETAIL_MIN).max(0.0)];
    let spare = slack[0] + slack[1];
    let excess = (sidebar + detail + CENTRE_MIN - total).clamp(0.0, spare);
    if excess <= 0.0 {
        return (sidebar, detail);
    }
    let share = excess / spare;
    ((sidebar - slack[0] * share).round(), (detail - slack[1] * share).round())
}

pub fn bind_keys(cx: &mut App) {
    let root = Some(ROOT_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("space", PlayPause, root),
        KeyBinding::new(".", Stop, root),
        KeyBinding::new("n", NextTrack, root),
        KeyBinding::new("p", PrevTrack, root),
        KeyBinding::new(mod_key!("-right"), NextTrack, root),
        KeyBinding::new(mod_key!("-left"), PrevTrack, root),
        KeyBinding::new("right", SeekForward, root),
        KeyBinding::new("left", SeekBackward, root),
        KeyBinding::new("shift-right", NextOrder, root),
        KeyBinding::new("shift-left", PrevOrder, root),
        KeyBinding::new("up", VolumeUp, root),
        KeyBinding::new("down", VolumeDown, root),
        KeyBinding::new("r", CycleRepeat, root),
        KeyBinding::new("s", ToggleShuffle, root),
        KeyBinding::new("m", ToggleAutomix, root),
        KeyBinding::new(mod_key!("-o"), OpenFiles, root),
        KeyBinding::new(mod_key!("-shift-o"), OpenFolder, root),
        KeyBinding::new(mod_key!("-backspace"), ClearPlaylist, root),
        KeyBinding::new(mod_key!("-b"), ToggleSidebar, root),
        KeyBinding::new(mod_key!("-i"), ToggleDetail, root),
        KeyBinding::new("v", ToggleScopes, root),
        KeyBinding::new(mod_key!("-,"), ToggleSettings, root),
        KeyBinding::new("?", ToggleHelp, root),
        KeyBinding::new(mod_key!("-t"), NextTheme, root),
        KeyBinding::new(mod_key!("-shift-t"), PrevTheme, root),
        KeyBinding::new(mod_key!("-="), FontBigger, root),
        KeyBinding::new(mod_key!("--"), FontSmaller, root),
        KeyBinding::new("]", TempoUp, root),
        KeyBinding::new("[", TempoDown, root),
        KeyBinding::new("=", PitchUp, root),
        KeyBinding::new("-", PitchDown, root),
        KeyBinding::new("backspace", ResetTempoPitch, root),
        KeyBinding::new("u", UnmuteAll, root),
        KeyBinding::new(mod_key!("-e"), ExportAudio, root),
        KeyBinding::new(mod_key!("-shift-e"), ExportVideo, root),
        KeyBinding::new(mod_key!("-shift-r"), RevealFile, root),
        KeyBinding::new("escape", Dismiss, root),
        KeyBinding::new(mod_key!("-q"), Quit, None),
        KeyBinding::new(mod_key!("-w"), Quit, root),
        KeyBinding::new("1", MuteChannel1, root),
        KeyBinding::new("2", MuteChannel2, root),
        KeyBinding::new("3", MuteChannel3, root),
        KeyBinding::new("4", MuteChannel4, root),
        KeyBinding::new("5", MuteChannel5, root),
        KeyBinding::new("6", MuteChannel6, root),
        KeyBinding::new("7", MuteChannel7, root),
        KeyBinding::new("8", MuteChannel8, root),
        KeyBinding::new("9", MuteChannel9, root),
        KeyBinding::new("0", MuteChannel10, root),
        KeyBinding::new(mod_key!("-z"), UndoRemove, root),
    ]);
    // Deeper than the root, so these win while the playlist has the keys.
    // Each hands the key on when there is nothing for it to do.
    let list = Some(PLAYLIST_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectPrev, list),
        KeyBinding::new("down", SelectNext, list),
        KeyBinding::new("shift-up", ExtendPrev, list),
        KeyBinding::new("shift-down", ExtendNext, list),
        KeyBinding::new("home", SelectFirst, list),
        KeyBinding::new("end", SelectLast, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        KeyBinding::new(mod_key!("-a"), SelectAll, list),
        KeyBinding::new("escape", ClearSelection, list),
        KeyBinding::new("enter", PlaySelected, list),
        KeyBinding::new(mod_key!("-enter"), PlayNext, list),
        KeyBinding::new("backspace", RemoveSelected, list),
        KeyBinding::new("delete", RemoveSelected, list),
        KeyBinding::new("alt-up", MoveUp, list),
        KeyBinding::new("alt-down", MoveDown, list),
        KeyBinding::new("left", CollapseFolder, list),
        KeyBinding::new("right", ExpandFolder, list),
    ]);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Sidebar,
    Detail,
    Scopes,
}

/// Drag payload for the dividers between panes.
#[derive(Clone)]
struct ResizeDrag(Pane);

/// Drags show nothing under the cursor; the divider itself moves.
struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The playlist or the details pane as a view of its own, so that GPUI keeps
/// its layout and paint from one frame to the next. While a song plays the
/// window redraws at the display's rate, and these panes are the same in
/// almost every one of those frames.
///
/// The pane is still built by `Traqueur`, which notifies it when what it
/// shows has changed (see `refresh_panes`).
struct PaneView {
    owner: gpui::WeakEntity<Traqueur>,
    pane: Pane,
}

impl Render for PaneView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.pane;
        self.owner
            .update(cx, |this, cx| {
                let t = Theme::get(cx).clone();
                match pane {
                    Pane::Sidebar => this.render_sidebar(&t, cx),
                    _ => this.render_detail(&t, cx),
                }
            })
            .unwrap_or_else(|_| div())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DetailTab {
    Info,
    Samples,
    Instruments,
    Message,
}

/// How much of each pattern cell is shown.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Columns {
    /// Note, instrument, volume and effect.
    Full,
    /// Note, instrument and effect.
    Medium,
    /// Note and instrument.
    Compact,
    /// Note only.
    Note,
}

pub(crate) struct Entry {
    pub path: PathBuf,
    pub name: SharedString,
    pub probe: Option<Probe>,
    pub failed: bool,
    /// Where in the playlist's tree it is: `chiptunes/xm`, or empty at the
    /// top. Not a directory on disk.
    pub folder: SharedString,
}

impl Entry {
    /// An entry not yet read.
    fn new(path: PathBuf, folder: String) -> Entry {
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Entry { path, name: name.into(), probe: None, failed: false, folder: folder.into() }
    }

    /// The song's own title, or the file's name where it has none.
    pub(crate) fn title(&self) -> &str {
        match &self.probe {
            Some(probe) if !probe.title.trim().is_empty() => probe.title.trim(),
            _ => &self.name,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoticeLevel {
    Info,
    Error,
}

pub(crate) struct Notice {
    pub text: SharedString,
    pub level: NoticeLevel,
    since: Instant,
}

impl Notice {
    fn new(text: SharedString, level: NoticeLevel) -> Notice {
        Notice { text, level, since: Instant::now() }
    }

    /// Whether it went up a moment ago and may not have been read yet.
    pub fn fresh(&self) -> bool {
        self.since.elapsed() < Duration::from_secs(6)
    }

    /// Passing remarks go by themselves; an error stays until something
    /// takes its place.
    fn stale(&self) -> bool {
        self.level == NoticeLevel::Info && !self.fresh()
    }
}

/// What the mouse is dragging, for sliders drawn on canvases.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Drag {
    Seek,
    Volume,
    /// A video's own bit rate, or rate factor.
    VideoRate,
}

/// Per-frame visual state shared with the paint closures.
pub(crate) struct Visuals {
    pub spectrum: Spectrum,
    /// The channel scopes.
    pub scopes: Scopes,
    /// What the master scope last drew.
    pub master_memory: Vec<f32>,
    /// Smoothed VU per channel, 0.0..=1.0.
    pub vu: Vec<f32>,
    /// Master peak meters with hold, left and right.
    pub master: [f32; 2],
    pub master_hold: [f32; 2],
    /// Peak followers for the master scope and vectorscope auto-gain.
    pub master_peak: f32,
    pub vector_peak: f32,
    /// Activity flash per instrument or sample row, 1.0 fading to 0.0.
    pub flash: Vec<f32>,
    /// Horizontal scroll of the pattern view in pixels.
    pub pattern_scroll: f32,
    /// Horizontal scroll of the order strip in cells, eased.
    pub order_scroll: f32,
    pub last_frame: Instant,
    /// Seconds since the previous frame.
    pub dt: f32,
    pub scratch: Vec<f32>,
    pub samples: Vec<f32>,
    pub samples_right: Vec<f32>,
    /// Where the seek bar and volume slider were last painted.
    pub seek_bounds: Bounds<Pixels>,
    pub volume_bounds: Bounds<Pixels>,
    pub rate_bounds: Bounds<Pixels>,
}

pub struct Traqueur {
    focus: FocusHandle,
    cfg: ConfigFile,
    cfg_dirty: bool,
    engine: Engine,
    shared: Arc<Shared>,
    mono: Option<Rc<Mono>>,
    measured_font: Option<(SharedString, Pixels)>,
    applied_square: Option<bool>,
    started: Instant,

    playlist: Vec<Entry>,
    /// The playlist as the pane shows it, folders and all. Kept up to date
    /// by `list_changed`, not worked out every frame.
    rows: Vec<Row>,
    /// The folders shown closed.
    collapsed: BTreeSet<String>,
    /// The folder last clicked, and the song the cursor was put on with it:
    /// what the left and right arrows act on while the cursor is still there.
    pointed: Option<(String, usize)>,
    /// Modules opened lately, the latest first, for the welcome screen.
    recent: Vec<PathBuf>,
    /// The system's media controls, where there are any.
    media: Option<crate::media::Media>,
    /// What they were last told: playing or not, at what song time, when.
    media_told: Option<(bool, f64, Instant)>,
    current: Option<usize>,
    /// Indices played so far, for "previous" while shuffling.
    history: Vec<usize>,
    playlist_scroll: UniformListScrollHandle,
    random: u64,
    /// The entries selected, apart from the one playing.
    selection: Selection,
    /// Has the keys while the playlist was last clicked.
    playlist_focus: FocusHandle,
    /// Bumped by every change to which entries are where, and to which
    /// folders are collapsed.
    list_revision: u64,
    /// Where what is being dragged would be dropped.
    drop_at: Option<Landing>,
    undo: Vec<list::Removal>,
    /// Entries asked to play next where their place in the list does not say
    /// so (while shuffling, or from another folder), the first first.
    up_next: Vec<PathBuf>,
    context_menu: Option<menu::OpenMenu>,

    track: Option<Arc<TrackInfo>>,
    overview: Option<Arc<Vec<[f32; 2]>>>,
    /// Generation of the newest load request.
    generation: u64,
    /// The next song got ready to mix into.
    automix: automix::Automix,
    loading: bool,
    failures: usize,
    /// The song being loaded was asked for as the one before: if it will not
    /// load, so is the next one tried.
    heading_back: bool,
    /// Counts what the user has asked to hear.
    asked: u64,
    /// When the window was last drawn.
    drawn: Instant,
    mutes: Vec<bool>,
    tempo: f64,
    pitch_semitones: i32,

    snap: Snapshot,
    /// Output frame at which the current row started, and the length of
    /// the row before it, for gliding between rows.
    row_start: u64,
    row_frames: u64,
    /// The next row's start frame, once the engine has rendered that far.
    next_row: Option<(u64, i32, i32)>,
    /// The playhead with the audio callback's timing jitter filtered out:
    /// it advances with the frame clock and is steered towards the engine's.
    clock: f64,
    /// Keep animating until this time even if nothing is playing.
    wake_until: Instant,

    visuals: Rc<RefCell<Visuals>>,
    tab: DetailTab,
    show_settings: bool,
    show_help: bool,
    notice: Option<Notice>,
    drag: Option<Drag>,
    /// Position shown while dragging the seek bar, in seconds.
    seek_preview: Option<f64>,
    /// Where along the seek bar the pointer rests, 0.0..=1.0.
    seek_hover: Option<f32>,
    bar_drag: bool,
    device: SharedString,
    /// The export running, if one is: what it makes and how far it is.
    exporting: Option<(&'static str, Arc<crate::export::Progress>)>,
    video_export: Option<Arc<crate::export::Progress>>,
    /// The panel for exporting audio, if it is open.
    export_panel: Option<export::ExportPanel>,
    /// Whether the panel with a video export's options is open.
    video_panel: bool,
    /// The formats and video codecs the browser can encode.
    #[cfg(target_family = "wasm")]
    encoders: (Vec<crate::export::Kind>, Vec<crate::config::VideoCodec>),
    /// The `ffmpeg` a video export would use.
    #[cfg(not(target_family = "wasm"))]
    ffmpeg: video::Ffmpeg,
    frames: FrameMeter,
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    debug_at: Option<Instant>,
    sidebar_view: Entity<PaneView>,
    detail_view: Entity<PaneView>,
    /// Digests of what each cached pane last showed.
    sidebar_shown: u64,
    detail_shown: u64,
    /// Bumped whenever the theme or layout settings change.
    look: u64,
}

/// Counts frames drawn per second.
#[derive(Default)]
struct FrameMeter {
    count: u32,
    since: Option<Instant>,
    fps: u32,
}

impl FrameMeter {
    fn frame(&mut self) {
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        self.count += 1;
        if now.duration_since(since) >= Duration::from_secs(1) {
            if std::env::var_os("TRAQUEUR_FPS_LOG").is_some() {
                eprintln!("fps {}", self.count);
            }
            self.fps = self.count;
            self.count = 0;
            self.since = Some(now);
        }
    }
}

pub(crate) fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

impl Traqueur {
    pub fn new(cfg: ConfigFile, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut media_slot = None;
        let (events, mut receiver) = futures::channel::mpsc::unbounded();
        let engine = Engine::new(events);
        let shared = engine.shared.clone();

        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.next().await {
                if this.update(cx, |this, cx| this.engine_event(event, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // Media keys and the system's now-playing controls.
        let media_requests = match crate::media::Media::new(window) {
            Some((media, requests)) => {
                media_slot = Some(media);
                Some(requests)
            }
            None => None,
        };
        if let Some(mut requests) = media_requests {
            cx.spawn(async move |this, cx| {
                while let Some(request) = requests.next().await {
                    if this.update(cx, |this, cx| this.media_request(request, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        // A window out of sight (a page, or one covered or minimised) draws no
        // frames, while its music and the system's media controls go on: those
        // are seen to from here.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let seen_to = this.update(cx, |this, _| this.keep_up_unseen());
                if seen_to.is_err() {
                    break;
                }
            }
        })
        .detach();

        // In a browser, files arrive from the page: chosen or dropped.
        #[cfg(target_family = "wasm")]
        {
            let mut files = crate::web::intake();
            cx.spawn(async move |this, cx| {
                while let Some(paths) = files.next().await {
                    if this.update(cx, |this, cx| this.add_paths(paths, true, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        let now = Instant::now();
        let seed = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .map_or(0x9e37_79b9_7f4a_7c15, |elapsed| elapsed.as_nanos() as u64 | 1);

        let owner = cx.entity().downgrade();
        let sidebar_view = cx.new(|_| PaneView { owner: owner.clone(), pane: Pane::Sidebar });
        let detail_view = cx.new(|_| PaneView { owner, pane: Pane::Detail });

        let mut this = Traqueur {
            focus: cx.focus_handle(),
            cfg,
            cfg_dirty: false,
            engine,
            shared,
            mono: None,
            measured_font: None,
            applied_square: None,
            started: now,
            playlist: Vec::new(),
            rows: Vec::new(),
            collapsed: BTreeSet::new(),
            pointed: None,
            recent: crate::config::Session::load().recent.into_iter().filter(|path| path.exists()).collect(),
            media: media_slot,
            media_told: None,
            current: None,
            history: Vec::new(),
            playlist_scroll: UniformListScrollHandle::new(),
            random: seed,
            selection: Selection::default(),
            playlist_focus: cx.focus_handle(),
            list_revision: 0,
            drop_at: None,
            undo: Vec::new(),
            up_next: Vec::new(),
            context_menu: None,
            track: None,
            overview: None,
            generation: 0,
            automix: Default::default(),
            loading: false,
            failures: 0,
            heading_back: false,
            asked: 0,
            drawn: now,
            mutes: Vec::new(),
            tempo: 1.0,
            pitch_semitones: 0,
            snap: Snapshot::default(),
            row_start: 0,
            row_frames: 0,
            next_row: None,
            clock: 0.0,
            wake_until: now,
            visuals: Rc::new(RefCell::new(Visuals {
                spectrum: Spectrum::new(),
                scopes: Scopes::default(),
                master_memory: Vec::new(),
                vu: Vec::new(),
                master: [0.0; 2],
                master_hold: [0.0; 2],
                master_peak: 0.0,
                vector_peak: 0.0,
                flash: Vec::new(),
                pattern_scroll: 0.0,
                order_scroll: 0.0,
                last_frame: now,
                dt: 0.016,
                scratch: Vec::new(),
                samples: Vec::new(),
                samples_right: Vec::new(),
                seek_bounds: Bounds::default(),
                volume_bounds: Bounds::default(),
                rate_bounds: Bounds::default(),
            })),
            tab: DetailTab::Info,
            show_settings: false,
            show_help: false,
            notice: None,
            drag: None,
            seek_preview: None,
            seek_hover: None,
            bar_drag: false,
            device: "".into(),
            exporting: None,
            video_export: None,
            export_panel: None,
            video_panel: false,
            #[cfg(target_family = "wasm")]
            encoders: Default::default(),
            #[cfg(not(target_family = "wasm"))]
            ffmpeg: video::Ffmpeg::default(),
            frames: FrameMeter::default(),
            debug_at: None,
            sidebar_view,
            detail_view,
            sidebar_shown: 0,
            detail_shown: 0,
            look: 0,
        };

        this.apply_config(cx);
        this.find_encoders(cx);
        if let Some(note) = this.cfg.note.take() {
            this.error(format!("config.toml: {note}"));
        }
        if let Some(error) = this.cfg.error.clone() {
            this.error(format!("config.toml: {error}"));
        }

        if this.cfg.config.playback.restore_session {
            this.restore_session(Session::load(), cx);
        }
        if !paths.is_empty() {
            this.add_paths(paths, true, cx);
        }

        // Settings changed with the keyboard are written out lazily, and old
        // notices cleared away.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let alive = this.update(cx, |this, cx| {
                    this.reread_config(cx);
                    if std::mem::take(&mut this.cfg_dirty) {
                        this.cfg.save();
                    }
                    if this.notice.as_ref().is_some_and(Notice::stale) {
                        this.notice = None;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Closing the window quits; make sure nothing is left unsaved. (By
        // the time of quitting, a closed window has no view left to ask.)
        let view = cx.entity().downgrade();
        window.on_window_should_close(cx, move |_, cx| {
            view.update(cx, |this, _| this.save_all()).ok();
            true
        });
        cx.on_app_quit(|this, _| {
            this.save_all();
            async {}
        })
        .detach();

        #[cfg(debug_assertions)]
        if std::env::var_os("TRAQUEUR_DEBUG").is_some() {
            let ticks: u64 = std::env::var("TRAQUEUR_DEBUG_AT")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(90);
            this.debug_at = Some(now + Duration::from_millis(ticks * 1000 / 30));
            this.wake_until = now + Duration::from_secs(3600);
        }

        window.focus(&this.focus, cx);
        this
    }

    // ---- configuration ---------------------------------------------------

    /// Pushes the config into the theme global and the engine.
    fn apply_config(&mut self, cx: &mut Context<Self>) {
        let config = &self.cfg.config;
        let (palette, problems) = resolve_palette(config);
        let mut theme = Theme::build(config, palette, config.ui.font.clone().into());
        if let Some(previous) = cx.try_global::<Theme>() {
            if previous.font == theme.font && previous.font_size == theme.font_size {
                theme.ch = previous.ch;
            }
        }
        cx.set_global(theme);
        self.look += 1;
        for problem in problems {
            self.error(problem);
        }
        self.shared.set_volume(Self::volume_gain(self.cfg.config.audio.volume.clamp(0.0, 1.0)));
        self.send_settings();
        cx.notify();
    }

    /// Perceptual taper: the slider's midpoint is about -12 dB.
    fn volume_gain(volume: f32) -> f32 {
        volume * volume
    }

    fn send_settings(&self) {
        let pitch = 2f64.powf(self.pitch_semitones as f64 / 12.0);
        self.engine.send(Command::SetSettings(self.cfg.config.render_settings(self.tempo, pitch)));
    }

    /// Call after changing `self.cfg.config` from the UI.
    pub(crate) fn config_changed(&mut self, cx: &mut Context<Self>) {
        self.apply_config(cx);
        self.cfg_dirty = true;
        self.refresh_automix(cx);
    }

    fn save_all(&mut self) {
        if std::mem::take(&mut self.cfg_dirty) {
            self.cfg.save();
        }
        self.save_session();
    }

    /// Takes up what was changed in the settings file by hand.
    fn reread_config(&mut self, cx: &mut Context<Self>) {
        if !self.cfg.changed_outside() {
            return;
        }
        self.cfg.reread();
        self.cfg_dirty = false;
        if let Some(note) = self.cfg.note.take() {
            self.error(format!("config.toml: {note}"));
        }
        match self.cfg.error.clone() {
            Some(error) => self.error(format!("config.toml: {error}")),
            None => {
                self.apply_config(cx);
                self.refresh_automix(cx);
            }
        }
        cx.notify();
    }

    fn save_session(&self) {
        Session {
            playlist: self.playlist.iter().map(|entry| entry.path.clone()).collect(),
            folders: self.playlist.iter().map(|entry| entry.folder.to_string()).collect(),
            collapsed: self.collapsed_in_use(),
            current: self.current,
            recent: self.recent.clone(),
        }
        .save();
    }

    pub(crate) fn info(&mut self, text: impl Into<SharedString>) {
        // An error only just up is worth more than a passing remark.
        if self.notice.as_ref().is_some_and(|notice| notice.level == NoticeLevel::Error && notice.fresh()) {
            return;
        }
        self.notice = Some(Notice::new(text.into(), NoticeLevel::Info));
    }

    pub(crate) fn error(&mut self, text: impl Into<SharedString>) {
        self.notice = Some(Notice::new(text.into(), NoticeLevel::Error));
    }

    fn wake(&mut self, cx: &mut Context<Self>) {
        self.wake_until = self.wake_until.max(Instant::now() + Duration::from_millis(400));
        cx.notify();
    }

    // ---- playlist ----------------------------------------------------------

    /// Adds files (and the modules inside folders) to the playlist. With
    /// `play`, the first of them starts playing, whether or not it was in
    /// the playlist already.
    pub(crate) fn add_paths(&mut self, paths: Vec<PathBuf>, play: bool, cx: &mut Context<Self>) {
        // What the user opened (files and folders alike; not a session being
        // brought back) is remembered among the recently opened.
        if play {
            for path in paths.iter().rev() {
                self.recent.retain(|recent| recent != path);
                self.recent.insert(0, path.clone());
            }
            self.recent.truncate(crate::config::RECENT);
            self.save_session();
            self.asked += 1;
        }
        let asked = self.asked;
        cx.spawn(async move |this, cx| {
            // Each thing added by itself: a directory's songs go in a folder
            // of its name.
            let found = cx
                .background_executor()
                .spawn(async move {
                    let found = track::without_companions(paths).into_iter().map(|path| {
                        let root = track::is_dir(&path).then(|| path.clone());
                        (root, track::collect_modules(&[path]))
                    });
                    found.collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |this, cx| {
                // Reading a large folder takes a while, in which something
                // else may have been asked for.
                let play = play && this.asked == asked;
                this.add_found(found, play, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Puts the modules found into the playlist, each directory's in its
    /// folder.
    fn add_found(&mut self, found: Vec<(Option<PathBuf>, Vec<PathBuf>)>, play: bool, cx: &mut Context<Self>) {
        let first = found.iter().find_map(|(_, modules)| modules.first().cloned());
        let mut have: HashSet<PathBuf> = self.playlist.iter().map(|entry| entry.path.clone()).collect();
        let mut added = Vec::new();
        for (root, modules) in found {
            let top = root.as_ref().map(|root| {
                let entries = self.playlist.iter().map(|entry| (entry.path.as_path(), entry.folder.as_ref()));
                order::folder_for(entries, root)
            });
            for path in modules {
                if !have.insert(path.clone()) {
                    continue;
                }
                let folder = match (&top, &root) {
                    (Some(top), Some(root)) => order::folder_under(top, root, &path),
                    _ => String::new(),
                };
                added.push(path.clone());
                self.playlist.push(Entry::new(path, folder));
            }
        }
        // More songs for a folder already there go to it.
        if !added.is_empty() {
            self.settle(cx);
        }
        match first.and_then(|first| self.position_of(&first)) {
            None => self.info("no modules found"),
            Some(index) => {
                if !added.is_empty() {
                    let count = added.len();
                    self.info(format!("added {count} module{}", if count == 1 { "" } else { "s" }));
                }
                if play {
                    self.play_index(index, true, cx);
                } else if self.current.is_none() {
                    self.current = Some(index);
                }
            }
        }
        self.save_session();
        self.refresh_automix(cx);
        cx.notify();
        self.probe_entries(added, cx);
    }

    /// Brings back the playlist as it was left, folders and all.
    fn restore_session(&mut self, session: Session, cx: &mut Context<Self>) {
        // By path: entries gone since leave the others' places changed.
        let current = session.current.and_then(|index| session.playlist.get(index).cloned());
        let mut have = HashSet::new();
        for (path, folder) in session.songs(crate::config::may_come_back) {
            if have.insert(path.clone()) {
                self.playlist.push(Entry::new(path, folder));
            }
        }
        if self.playlist.is_empty() {
            return;
        }
        self.collapsed = session.collapsed.into_iter().collect();
        self.settle(cx);
        self.current = current.and_then(|path| self.position_of(&path)).or(Some(0));
        let count = self.playlist.len();
        self.info(format!("added {count} module{}", if count == 1 { "" } else { "s" }));
        self.save_session();
        self.probe_entries(self.playlist.iter().map(|entry| entry.path.clone()).collect(), cx);
    }

    /// Reads titles and durations, which arrive as each file is read.
    fn probe_entries(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            // Where each entry is, made afresh when the list changes rather
            // than searched for anew for every file.
            let mut places: (Option<u64>, HashMap<PathBuf, usize>) = Default::default();
            for path in paths {
                let probe_path = path.clone();
                #[cfg(target_family = "wasm")]
                let _bytes = crate::web::fetch(&path).await;
                let probe = cx
                    .background_executor()
                    .spawn(async move { track::probe(&probe_path) })
                    .await;
                let alive = this.update(cx, |this, cx| {
                    if places.0 != Some(this.list_revision) {
                        let found = this.playlist.iter().enumerate();
                        places = (Some(this.list_revision), found.map(|(at, entry)| (entry.path.clone(), at)).collect());
                    }
                    if let Some(entry) = places.1.get(&path).and_then(|&at| this.playlist.get_mut(at)) {
                        entry.failed = probe.is_none();
                        entry.probe = probe;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn unload(&mut self, cx: &mut Context<Self>) {
        self.reset_automix();
        self.automix_replaced();
        self.generation += 1;
        self.loading = false;
        // There is nothing for these to export.
        self.export_panel = None;
        self.video_panel = false;
        self.track = None;
        self.overview = None;
        self.snap = Snapshot::default();
        self.engine.send(Command::Unload);
        self.wake(cx);
    }

    pub(crate) fn next_random(&mut self) -> u64 {
        // xorshift64
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        self.random
    }

    /// The entry after (or before) the current one. `automatic` is set when
    /// a song ended on its own, where the end of the list stops playback
    /// unless the playlist repeats.
    fn neighbour(&mut self, forward: bool, automatic: bool) -> Option<usize> {
        let count = self.playlist.len();
        if count == 0 {
            return None;
        }
        let Some(current) = self.current else { return self.queued().or(Some(0)) };
        if !forward {
            if self.cfg.config.playback.shuffle {
                // The top of the history is the current track.
                self.history.pop();
                if let Some(previous) = self.history.pop() {
                    return Some(previous.min(count - 1));
                }
            }
            return Some((current + count - 1) % count);
        }
        // Entries asked for by name come before chance, and before order.
        if let Some(index) = self.queued() {
            return Some(index);
        }
        if self.cfg.config.playback.shuffle && count > 1 {
            let mut pick = (self.next_random() % (count as u64 - 1)) as usize;
            if pick >= current {
                pick += 1;
            }
            return Some(pick);
        }
        if current + 1 < count {
            Some(current + 1)
        } else if !automatic || self.cfg.config.playback.repeat == Repeat::All {
            Some(0)
        } else {
            None
        }
    }

    /// The first of the entries asked to play next.
    fn queued(&self) -> Option<usize> {
        self.up_next.iter().find_map(|path| self.position_of(path))
    }

    /// Loads and plays a playlist entry. `flush` cuts off what is playing;
    /// without it the previous song's tail plays out first.
    pub(crate) fn play_index(&mut self, index: usize, flush: bool, cx: &mut Context<Self>) {
        let Some(entry) = self.playlist.get(index) else { return };
        let path = entry.path.clone();
        self.reset_automix();
        self.heading_back = false;
        if flush {
            self.asked += 1;
        }
        self.up_next.retain(|next| *next != path);
        self.current = Some(index);
        self.history.push(index);
        if self.history.len() > 512 {
            self.history.remove(0);
        }
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        self.scroll_to_entry(index, ScrollStrategy::Center);
        self.save_session();

        cx.spawn(async move |this, cx| {
            let loading = path.clone();
            #[cfg(target_family = "wasm")]
            let _bytes = crate::web::fetch(&loading).await;
            let result = cx
                .background_executor()
                .spawn(async move { track::load(&loading, generation) })
                .await;
            this.update(cx, |this, cx| this.loaded(generation, path, result, flush, cx)).ok();
        })
        .detach();
        self.wake(cx);
    }

    fn loaded(
        &mut self,
        generation: u64,
        path: PathBuf,
        result: Result<track::Loaded, String>,
        flush: bool,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            // A newer request superseded this one.
            return;
        }
        self.loading = false;
        // The entry may have moved since.
        let index = self.position_of(&path);
        match result {
            Ok(track::Loaded { track, info }) => {
                self.failures = 0;
                self.automix_replaced();
                self.engine.send(Command::Load { track, flush, play: true });
                if index.is_some() && self.current != index {
                    // Automix moved on to another meanwhile.
                    self.current = index;
                    self.save_session();
                }
                self.adopt(generation, index, info, cx);
                self.refresh_automix(cx);
            }
            Err(error) => {
                let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                if let Some(entry) = index.and_then(|index| self.playlist.get_mut(index)) {
                    entry.failed = true;
                }
                self.error(format!("{name}: {error}"));
                self.failures += 1;
                // Skip files that will not load, but not around in circles.
                let back = self.heading_back;
                let next = if self.failures < self.playlist.len().min(8) { self.neighbour(!back, true) } else { None };
                match next {
                    Some(next) => {
                        self.play_index(next, flush, cx);
                        self.heading_back = back;
                    }
                    None => self.nothing_loaded(cx),
                }
            }
        }
        self.wake(cx);
    }

    /// None of what was asked for will load: the song that was playing is
    /// still the current one, or over by now.
    fn nothing_loaded(&mut self, cx: &mut Context<Self>) {
        self.failures = 0;
        let playing = self.track.as_ref().and_then(|track| self.position_of(&track.path));
        if playing.is_some() && playing != self.current {
            self.current = playing;
            self.history.extend(playing);
            self.save_session();
        }
        if self.shared.ended.load(std::sync::atomic::Ordering::Relaxed) {
            self.engine.send(Command::Finish);
        }
        self.refresh_automix(cx);
    }

    /// Shows a song the engine is now playing (from playlist entry `index`,
    /// where it is one): its details, fresh meters and scopes, its overview.
    fn adopt(&mut self, generation: u64, index: Option<usize>, info: Arc<TrackInfo>, cx: &mut Context<Self>) {
        if let Some(entry) = index.and_then(|index| self.playlist.get_mut(index)) {
            entry.failed = false;
            entry.probe = Some(Probe {
                title: info.title.clone(),
                format: info.format.clone(),
                duration: info.duration,
                channels: info.channels,
            });
        }
        self.mutes = vec![false; info.channels];
        self.overview = None;
        self.seek_preview = None;
        self.snap = Snapshot { generation, ..Snapshot::default() };
        self.row_start = 0;
        self.row_frames = 0;
        self.next_row = None;
        {
            let mut visuals = self.visuals.borrow_mut();
            visuals.scopes = Scopes::default();
            visuals.vu = vec![0.0; info.channels];
            visuals.flash = vec![0.0; info.instruments.len().max(info.samples.len())];
            visuals.pattern_scroll = 0.0;
        }
        if !info.warnings.is_empty() {
            self.info(info.warnings.lines().next().unwrap_or_default().to_string());
        } else if self.notice.as_ref().is_some_and(|notice| !notice.fresh()) {
            // Not a fresh one: it may say why the song before was skipped.
            self.notice = None;
        }

        let song = info.song.clone();
        cx.spawn(async move |this, cx| {
            let overview = cx
                .background_executor()
                .spawn(async move { track::overview(&song, 1200) })
                .await;
            this.update(cx, |this, cx| {
                if this.track.as_ref().is_some_and(|track| track.generation == generation) {
                    this.overview = overview.map(Arc::new);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();

        self.track = Some(info);
    }

    fn engine_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Finished(generation) => {
                // (While another is loading, that is what comes next.)
                if !self.loading && self.track.as_ref().is_some_and(|track| track.generation == generation) {
                    match self.neighbour(true, true) {
                        Some(next) => self.play_index(next, false, cx),
                        None => self.engine.send(Command::Finish),
                    }
                }
            }
            Event::Advanced(generation) => self.automix_advanced(generation, cx),
            Event::DeviceReady { name, rate, channels } => {
                // Only the device's own trouble is over, not anyone else's.
                if self.device.as_ref() == NO_AUDIO
                    && self.notice.as_ref().is_some_and(|notice| notice.level == NoticeLevel::Error)
                {
                    self.notice = None;
                }
                self.device = format!("{name} {:.1}k {channels}ch", rate as f32 / 1000.0).into();
            }
            Event::DeviceError(error) => {
                self.device = NO_AUDIO.into();
                self.error(error);
            }
        }
        self.wake(cx);
    }

    // ---- transport ---------------------------------------------------------

    /// Acts on the system's media controls.
    fn media_request(&mut self, request: crate::media::Request, cx: &mut Context<Self>) {
        use crate::media::Request;
        // (For where the song has got to.)
        self.keep_up_unseen();
        match request {
            Request::Toggle => self.toggle_play(cx),
            Request::Play if !self.is_playing() => self.toggle_play(cx),
            Request::Pause if self.is_playing() => self.toggle_play(cx),
            Request::Play | Request::Pause => {}
            Request::Stop => self.stop(cx),
            Request::Next => self.step_track(true, cx),
            Request::Previous => self.step_track(false, cx),
            Request::SeekTo(seconds) => self.seek_to(seconds, cx),
            Request::SeekBy(seconds) => self.seek_to(self.position() + seconds, cx),
            Request::Raise => cx.activate(true),
        }
        // Answer at once rather than on the next frame.
        self.media_told = None;
        self.keep_up_unseen();
        cx.notify();
    }

    /// What drawing a frame does besides drawing, if none has been drawn
    /// lately.
    fn keep_up_unseen(&mut self) {
        if self.drawn.elapsed() < Duration::from_millis(400) {
            return;
        }
        self.sync();
        self.tell_media();
    }

    /// Keeps the system's now-playing display in step: the song, and the
    /// playing state and position whenever they change other than by the
    /// clock running on.
    fn tell_media(&mut self) {
        // Told where a drag ends, not of every move in it.
        if self.seek_preview.is_some() {
            return;
        }
        let Some(media) = self.media.as_mut() else { return };
        let song = self.track.as_ref().map(|track| crate::media::NowPlaying {
            title: track.display_title().to_string(),
            artist: track.tracker.clone(),
            album: track.format_long.clone(),
            duration: track.duration,
        });
        media.show(song.as_ref());
        if song.is_none() {
            self.media_told = None;
            return;
        }
        let playing = self.shared.is_playing();
        let seconds = self.snap.seconds;
        let now = Instant::now();
        let current = match self.media_told {
            Some((was_playing, at, when)) => {
                let expected = if was_playing { at + now.duration_since(when).as_secs_f64() } else { at };
                was_playing == playing && (seconds - expected).abs() < 1.0
            }
            None => false,
        };
        if !current {
            media.playback(playing, seconds);
            self.media_told = Some((playing, seconds, now));
        }
    }

    pub(crate) fn is_playing(&self) -> bool {
        self.track.is_some() && self.shared.is_playing()
    }

    pub(crate) fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.track.is_some() {
            if self.shared.is_playing() {
                self.engine.send(Command::Pause);
            } else {
                self.engine.send(Command::Play);
            }
        } else if !self.playlist.is_empty() && !self.loading {
            self.play_index(self.current.or_else(|| self.queued()).unwrap_or(0), true, cx);
        }
        self.wake(cx);
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        self.engine.send(Command::Stop);
        self.wake(cx);
    }

    pub(crate) fn step_track(&mut self, forward: bool, cx: &mut Context<Self>) {
        // Like a CD player: "previous" restarts a song that is under way.
        if !forward && self.snap.seconds > 3.0 && self.track.is_some() {
            self.seek_to(0.0, cx);
            return;
        }
        if let Some(index) = self.neighbour(forward, false) {
            self.play_index(index, true, cx);
            self.heading_back = !forward;
        }
    }

    pub(crate) fn duration(&self) -> f64 {
        self.track.as_ref().map_or(0.0, |track| track.duration)
    }

    pub(crate) fn position(&self) -> f64 {
        self.seek_preview.unwrap_or(self.snap.seconds)
    }

    pub(crate) fn seek_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.seek_with(Command::SeekSeconds, seconds, cx);
    }

    /// The seek bar is being dragged, with the pointer at `seconds`.
    pub(crate) fn scrub_to(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.seek_with(Command::Scrub, seconds, cx);
    }

    /// The drag ended at `seconds`.
    pub(crate) fn end_scrub(&mut self, seconds: f64, cx: &mut Context<Self>) {
        self.seek_with(Command::ScrubEnd, seconds, cx);
    }

    fn seek_with(&mut self, command: fn(f64) -> Command, seconds: f64, cx: &mut Context<Self>) {
        if self.track.is_none() {
            return;
        }
        let seconds = seconds.clamp(0.0, (self.duration() - 0.05).max(0.0));
        self.engine.send(command(seconds));
        self.snap.seconds = seconds;
        self.wake(cx);
    }

    pub(crate) fn seek_order(&mut self, order: i32, row: i32, cx: &mut Context<Self>) {
        let Some(track) = &self.track else { return };
        let order = order.clamp(0, track.orders.len().saturating_sub(1) as i32);
        self.engine.send(Command::SeekOrderRow(order, row.max(0)));
        self.wake(cx);
    }

    pub(crate) fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        // Not `config_changed`: a drag sends many of these, and nothing else
        // depends on the level.
        let volume = volume.clamp(0.0, 1.0);
        self.cfg.config.audio.volume = volume;
        self.shared.set_volume(Self::volume_gain(volume));
        self.cfg_dirty = true;
        cx.notify();
    }

    pub(crate) fn toggle_mute(&mut self, channel: usize, solo: bool, cx: &mut Context<Self>) {
        if channel >= self.mutes.len() {
            return;
        }
        if solo {
            let already = self.mutes.iter().enumerate().all(|(index, mute)| *mute == (index != channel));
            for (index, mute) in self.mutes.iter_mut().enumerate() {
                *mute = !already && index != channel;
            }
        } else {
            self.mutes[channel] = !self.mutes[channel];
        }
        self.engine.send(Command::SetMutes(self.mutes.clone()));
        self.wake(cx);
    }

    pub(crate) fn audition(&mut self, instrument: usize, cx: &mut Context<Self>) {
        if self.track.is_none() {
            return;
        }
        // C-5; notes only sound while the engine is rendering.
        self.engine.send(Command::PlayNote { instrument: instrument + 1, note: 61 });
        if !self.shared.is_playing() {
            self.engine.send(Command::Play);
        }
        self.wake(cx);
    }

    pub(crate) fn set_tempo(&mut self, tempo: f64, cx: &mut Context<Self>) {
        self.tempo = (tempo * 20.0).round().clamp(5.0, 80.0) / 20.0;
        self.send_settings();
        self.info(format!("tempo {:.0}%", self.tempo * 100.0));
        self.wake(cx);
    }

    pub(crate) fn set_pitch(&mut self, semitones: i32, cx: &mut Context<Self>) {
        self.pitch_semitones = semitones.clamp(-24, 24);
        self.send_settings();
        self.info(format!("pitch {:+} st", self.pitch_semitones));
        self.wake(cx);
    }

    // ---- frame sync ----------------------------------------------------------

    /// Brings the view's idea of the song position up to the audible
    /// playhead, and advances the per-frame visual state.
    fn sync(&mut self) -> u64 {
        // In a browser this frame is the renderer's turn to work.
        self.engine.pump();
        let measured = self.shared.playhead() as f64;
        let rate = self.shared.rate() as f64;
        let elapsed = self.visuals.borrow().last_frame.elapsed().as_secs_f64().min(0.1);
        let predicted = self.clock + elapsed * rate;
        let error = measured - predicted;
        // Within a few callbacks' worth, glide; beyond that (a seek, a
        // pause, a new device) jump.
        self.clock = if self.shared.is_playing() && error.abs() < rate * 0.06 {
            predicted + error * 0.06
        } else {
            measured
        };
        let playhead = self.clock.max(0.0) as u64;
        let generation = self.track.as_ref().map_or(0, |track| track.generation);
        let mut row_changed = false;
        {
            let mut timeline = self.shared.timeline.lock();
            while timeline.front().is_some_and(|snapshot| snapshot.frame <= playhead) {
                let Some(snapshot) = timeline.pop_front() else { break };
                if snapshot.generation != generation {
                    continue;
                }
                if snapshot.order != self.snap.order || snapshot.row != self.snap.row {
                    let length = snapshot.frame.saturating_sub(self.row_start);
                    // A plausible row lasts between a few ms and two seconds.
                    let rate = self.shared.rate() as u64;
                    self.row_frames = if length > 0 && length < rate * 2 { length } else { 0 };
                    self.row_start = snapshot.frame;
                    row_changed = true;
                }
                self.snap = snapshot;
            }
            // Peek ahead for the start of the next row.
            self.next_row = timeline
                .iter()
                .filter(|snapshot| snapshot.generation == generation)
                .find(|snapshot| snapshot.order != self.snap.order || snapshot.row != self.snap.row)
                .map(|snapshot| (snapshot.frame, snapshot.order, snapshot.row));
        }

        let now = Instant::now();
        let mut visuals = self.visuals.borrow_mut();
        let dt = now.duration_since(visuals.last_frame).as_secs_f32().clamp(0.0, 0.1);
        visuals.last_frame = now;
        visuals.dt = dt;

        let playing = self.shared.is_playing();
        let channels = self.snap.vu.len();
        if visuals.vu.len() != channels {
            visuals.vu.resize(channels, 0.0);
        }
        for (channel, level) in visuals.vu.iter_mut().enumerate() {
            let target = if playing {
                let [left, right] = self.snap.vu[channel];
                left.max(right).min(1.0)
            } else {
                0.0
            };
            crate::oscilloscope::smooth_level(level, target, dt);
        }
        for flash in &mut visuals.flash {
            *flash = (*flash - dt * 2.5).max(0.0);
        }
        if row_changed && playing {
            if let Some(track) = &self.track {
                if let Some(pattern) = track.pattern(self.snap.pattern) {
                    let row = self.snap.row.max(0) as usize;
                    if row < pattern.rows {
                        for channel in 0..pattern.channels {
                            let cell = pattern.cell(row, channel);
                            if cell.note && cell.instrument > 0 {
                                if let Some(flash) = visuals.flash.get_mut(cell.instrument as usize - 1) {
                                    *flash = 1.0;
                                }
                            }
                        }
                    }
                }
            }
        }
        playhead
    }

    /// How far through the current row playback is, 0.0..1.0, for gliding.
    pub(crate) fn row_fraction(&self, playhead: u64) -> f32 {
        if !self.cfg.config.ui.smooth_scroll || self.track.is_none() {
            return 0.0;
        }
        let Some(track) = &self.track else { return 0.0 };
        let rows = track.rows_in_pattern(self.snap.pattern) as i32;
        let (length, glides) = match self.next_row {
            Some((frame, order, row)) => {
                let consecutive = (order == self.snap.order && row == self.snap.row + 1)
                    || (order == self.snap.order + 1 && row == 0 && self.snap.row + 1 >= rows);
                (frame.saturating_sub(self.row_start), consecutive)
            }
            None => (self.row_frames, true),
        };
        if !glides || length == 0 {
            return 0.0;
        }
        (playhead.saturating_sub(self.row_start) as f32 / length as f32).clamp(0.0, 1.0)
    }

    /// Rebuilds a cached pane only when something it shows has changed.
    fn refresh_panes(&mut self, cx: &mut Context<Self>) {
        use std::hash::{Hash, Hasher};
        let digest = |write: &dyn Fn(&mut std::collections::hash_map::DefaultHasher)| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            write(&mut hasher);
            hasher.finish()
        };

        let sidebar = digest(&|hasher| {
            self.look.hash(hasher);
            self.list_revision.hash(hasher);
            self.selection.hash(hasher);
            self.drop_at.hash(hasher);
            self.current.hash(hasher);
            self.is_playing().hash(hasher);
            for entry in &self.playlist {
                entry.failed.hash(hasher);
                entry.probe.as_ref().map(|probe| probe.duration.to_bits()).hash(hasher);
            }
        });
        if sidebar != self.sidebar_shown {
            self.sidebar_shown = sidebar;
            self.sidebar_view.update(cx, |_, cx| cx.notify());
        }

        let detail = digest(&|hasher| {
            self.look.hash(hasher);
            self.track.as_ref().map(|track| track.generation).hash(hasher);
            (self.tab as u8).hash(hasher);
            self.tempo.to_bits().hash(hasher);
            self.pitch_semitones.hash(hasher);
            self.mutes.hash(hasher);
            self.exporting.is_some().hash(hasher);
            (self.video_export.is_some(), self.can_export_video()).hash(hasher);
            // The name lists light up as notes trigger: follow the flashes
            // coarsely, and only while one of those lists is showing.
            if matches!(self.tab, DetailTab::Samples | DetailTab::Instruments) {
                for flash in &self.visuals.borrow().flash {
                    ((flash * 12.0) as u8).hash(hasher);
                }
            }
        });
        if detail != self.detail_shown {
            self.detail_shown = detail;
            self.detail_view.update(cx, |_, cx| cx.notify());
        }
    }

    // ---- debug hooks -----------------------------------------------------------

    /// Drags for three seconds, moving every 8 ms: on by 20 s, back, then
    /// at rest. Prints how long the sound ran dry in that time.
    #[cfg(debug_assertions)]
    fn debug_scrub(&mut self, from: f64, cx: &mut Context<Self>) {
        let xruns = |this: &Self| this.shared.underruns.load(std::sync::atomic::Ordering::Relaxed);
        let before = xruns(self);
        self.drag = Some(Drag::Seek);
        cx.spawn(async move |this, cx| {
            for step in 0..375u32 {
                let at = match step {
                    0..125 => from + step as f64 * 0.16,
                    125..250 => from + 20.0 - (step - 125) as f64 * 0.08,
                    _ => from + 10.0,
                };
                let moved = this.update(cx, |this, cx| {
                    this.seek_preview = Some(at);
                    this.scrub_to(at, cx);
                });
                if moved.is_err() {
                    return;
                }
                cx.background_executor().timer(std::time::Duration::from_millis(8)).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.end_drag(cx);
                eprintln!("scrub done: {} underruns, released at {:.3}", xruns(this) - before, from + 10.0);
            });
            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
            let _ = this.update(cx, |this, _| eprintln!("a second later: {:.3}", this.snap.seconds));
        })
        .detach();
    }

    /// Debug builds read `TRAQUEUR_DEBUG` and put the UI into a state a few
    /// seconds after launch, for screenshots without synthetic input.
    #[cfg(debug_assertions)]
    fn debug_hook(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(value) = std::env::var("TRAQUEUR_DEBUG") else { return };
        for part in value.split(',') {
            match part.split_once(':').unwrap_or((part, "")) {
                ("settings", _) => self.show_settings = true,
                ("help", _) => self.show_help = true,
                ("tab", "samples") => self.tab = DetailTab::Samples,
                ("tab", "instruments") => self.tab = DetailTab::Instruments,
                ("tab", "message") => self.tab = DetailTab::Message,
                ("seek", seconds) => {
                    if let Ok(seconds) = seconds.parse() {
                        self.seek_to(seconds, cx);
                    }
                }
                ("pause", _) => self.engine.send(Command::Pause),
                // `scrub:200`: as if the seek bar were dragged from there.
                ("scrub", from) => {
                    if let Ok(from) = from.parse() {
                        self.debug_scrub(from, cx);
                    }
                }
                // `size:640x400`: the window, in points.
                ("size", dimensions) => {
                    if let Some((width, height)) = dimensions.split_once('x')
                        && let (Ok(width), Ok(height)) = (width.parse::<f32>(), height.parse::<f32>())
                    {
                        window.resize(gpui::size(px(width), px(height)));
                    }
                }
                ("tempo", percent) => {
                    if let Ok(percent) = percent.parse::<f64>() {
                        self.set_tempo(percent / 100.0, cx);
                    }
                }
                // As if the pointer were that far along the seek bar.
                ("hover-seek", percent) => {
                    self.seek_hover = percent.parse::<f32>().ok().map(|percent| percent / 100.0);
                }
                ("error", text) => self.error(text.to_string()),
                ("mute", channel) => {
                    if let Ok(channel) = channel.parse() {
                        self.toggle_mute(channel, false, cx);
                    }
                }
                ("solo", channel) => {
                    if let Ok(channel) = channel.parse() {
                        self.toggle_mute(channel, true, cx);
                    }
                }
                ("theme", name) => {
                    self.cfg.config.ui.theme = name.to_string();
                    // As the settings panel does: applied, and written out.
                    self.config_changed(cx);
                }
                // `select:0+2+3`, as if command-clicked.
                ("select", indices) => {
                    self.selection.clear();
                    for index in indices.split('+').filter_map(|index| index.parse().ok()) {
                        if index < self.playlist.len() {
                            self.selection.toggle(index);
                        }
                    }
                }
                ("menu", which) => {
                    let (items, at) = match which {
                        "entry" => (self.entry_menu(), (60., 110.)),
                        "playlist" => (self.playlist_menu(), (60., 300.)),
                        "song" => (self.song_menu(), (330., 16.)),
                        "pattern" => (self.pattern_menu(), (480., 460.)),
                        "master" => (self.master_menu(), (1100., 700.)),
                        // The first folder's, as if right-clicked.
                        "folder" => match self.rows.iter().find_map(|row| match row {
                            Row::Folder { path, songs, .. } => Some((path.clone(), songs.clone())),
                            _ => None,
                        }) {
                            Some((path, songs)) => {
                                self.selection.range(songs, false);
                                (self.folder_menu(&path), (60., 110.))
                            }
                            None => continue,
                        },
                        _ => continue,
                    };
                    let at = gpui::point(px(at.0), px(at.1));
                    self.open_menu(items, at, window, cx);
                }
                ("playnext", _) => self.play_selected_next(cx),
                ("add", path) => self.add_paths(vec![PathBuf::from(path)], false, cx),
                // `collapse:chiptunes/xm` or `collapse:all`, and `expand` alike.
                ("collapse", "all") => self.set_all_collapsed(true, cx),
                ("expand", "all") => self.set_all_collapsed(false, cx),
                ("collapse", folder) => self.set_collapsed(folder, true, cx),
                ("expand", folder) => self.set_collapsed(folder, false, cx),
                ("group", _) => self.group_by_folder(cx),
                ("ungroup", folder) => self.ungroup(folder, cx),
                ("sort", by) => {
                    if let Some(key) = SortKey::ALL.into_iter().find(|key| key.label().to_lowercase().ends_with(by)) {
                        self.sort_playlist(key, cx);
                    }
                }
                ("remove", _) => self.remove_selected(cx),
                ("undo", _) => self.undo_remove(cx),
                ("unload", _) => {
                    self.current = None;
                    self.unload(cx);
                }
                _ => {}
            }
        }
        cx.notify();
    }

    // ---- actions ---------------------------------------------------------------

    fn on_play_pause(&mut self, _: &PlayPause, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_play(cx);
    }

    fn on_stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
        self.stop(cx);
    }

    fn on_next_track(&mut self, _: &NextTrack, _: &mut Window, cx: &mut Context<Self>) {
        self.step_track(true, cx);
    }

    fn on_prev_track(&mut self, _: &PrevTrack, _: &mut Window, cx: &mut Context<Self>) {
        self.step_track(false, cx);
    }

    fn on_seek_forward(&mut self, _: &SeekForward, _: &mut Window, cx: &mut Context<Self>) {
        self.seek_to(self.snap.seconds + 5.0, cx);
    }

    fn on_seek_backward(&mut self, _: &SeekBackward, _: &mut Window, cx: &mut Context<Self>) {
        self.seek_to(self.snap.seconds - 5.0, cx);
    }

    fn on_next_order(&mut self, _: &NextOrder, _: &mut Window, cx: &mut Context<Self>) {
        self.seek_order(self.snap.order + 1, 0, cx);
    }

    fn on_prev_order(&mut self, _: &PrevOrder, _: &mut Window, cx: &mut Context<Self>) {
        // Restart the pattern first, then step back.
        let order = if self.snap.row > 8 { self.snap.order } else { self.snap.order - 1 };
        self.seek_order(order, 0, cx);
    }

    fn on_volume_up(&mut self, _: &VolumeUp, _: &mut Window, cx: &mut Context<Self>) {
        self.set_volume(self.cfg.config.audio.volume + 0.05, cx);
    }

    fn on_volume_down(&mut self, _: &VolumeDown, _: &mut Window, cx: &mut Context<Self>) {
        self.set_volume(self.cfg.config.audio.volume - 0.05, cx);
    }

    fn on_cycle_repeat(&mut self, _: &CycleRepeat, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.playback.repeat = self.cfg.config.playback.repeat.next();
        self.config_changed(cx);
    }

    fn on_toggle_shuffle(&mut self, _: &ToggleShuffle, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.playback.shuffle = !self.cfg.config.playback.shuffle;
        self.config_changed(cx);
    }

    fn on_toggle_automix(&mut self, _: &ToggleAutomix, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.playback.automix = !self.cfg.config.playback.automix;
        self.config_changed(cx);
    }

    /// In a browser the page's own choosers stand in.
    #[cfg(target_family = "wasm")]
    pub(crate) fn open_dialog(&mut self, folders: bool, _cx: &mut Context<Self>) {
        if folders {
            crate::web::choose_folder();
        } else {
            crate::web::choose_files();
        }
    }

    /// What is in the way of opening a folder properly, if anything is: the
    /// buttons for it are greyed out then, and say this.
    pub(crate) fn folder_trouble() -> Option<&'static str> {
        #[cfg(target_family = "wasm")]
        if !crate::web::has_folder_picker() {
            return Some(
                "this browser does not give pages access to folders. It offers an upload field instead, \
                 though nothing leaves your computer. Dropping a folder on the page works too.",
            );
        }
        None
    }

    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn open_dialog(&mut self, folders: bool, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: !folders,
            directories: folders,
            multiple: true,
            prompt: Some(if folders { "Add Folder".into() } else { "Add Modules".into() }),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update(cx, |this, cx| this.add_paths(paths, true, cx)).ok();
            }
        })
        .detach();
    }

    fn on_open_files(&mut self, _: &OpenFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.open_dialog(false, cx);
    }

    fn on_open_folder(&mut self, _: &OpenFolder, _: &mut Window, cx: &mut Context<Self>) {
        self.open_dialog(true, cx);
    }

    fn on_clear_playlist(&mut self, _: &ClearPlaylist, _: &mut Window, cx: &mut Context<Self>) {
        self.clear_playlist(cx);
    }

    fn on_toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.ui.sidebar = !self.cfg.config.ui.sidebar;
        self.config_changed(cx);
    }

    fn on_toggle_detail(&mut self, _: &ToggleDetail, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.ui.detail = !self.cfg.config.ui.detail;
        self.config_changed(cx);
    }

    fn on_toggle_scopes(&mut self, _: &ToggleScopes, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.ui.scopes = !self.cfg.config.ui.scopes;
        self.config_changed(cx);
    }

    fn on_toggle_settings(&mut self, _: &ToggleSettings, _: &mut Window, cx: &mut Context<Self>) {
        self.show_settings = !self.show_settings;
        self.show_help = false;
        self.close_export_panels(cx);
    }

    fn on_toggle_help(&mut self, _: &ToggleHelp, _: &mut Window, cx: &mut Context<Self>) {
        self.show_help = !self.show_help;
        self.show_settings = false;
        self.close_export_panels(cx);
    }

    fn on_dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        if self.close_menu(cx) {
            return;
        }
        self.show_help = false;
        self.show_settings = false;
        self.close_export_panels(cx);
    }

    pub(crate) fn step_theme(&mut self, delta: isize, cx: &mut Context<Self>) {
        let names = theme_names(&self.cfg.config);
        let current = names.iter().position(|name| *name == self.cfg.config.ui.theme).unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(names.len() as isize) as usize;
        self.cfg.config.ui.theme = names[next].clone();
        self.info(format!("theme: {}", names[next]));
        self.config_changed(cx);
    }

    fn on_next_theme(&mut self, _: &NextTheme, _: &mut Window, cx: &mut Context<Self>) {
        self.step_theme(1, cx);
    }

    fn on_prev_theme(&mut self, _: &PrevTheme, _: &mut Window, cx: &mut Context<Self>) {
        self.step_theme(-1, cx);
    }

    fn on_font_bigger(&mut self, _: &FontBigger, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.ui.font_size = (self.cfg.config.ui.font_size + 1.0).min(40.0);
        self.config_changed(cx);
    }

    fn on_font_smaller(&mut self, _: &FontSmaller, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg.config.ui.font_size = (self.cfg.config.ui.font_size - 1.0).max(8.0);
        self.config_changed(cx);
    }

    fn on_tempo_up(&mut self, _: &TempoUp, _: &mut Window, cx: &mut Context<Self>) {
        self.set_tempo(self.tempo + 0.05, cx);
    }

    fn on_tempo_down(&mut self, _: &TempoDown, _: &mut Window, cx: &mut Context<Self>) {
        self.set_tempo(self.tempo - 0.05, cx);
    }

    fn on_pitch_up(&mut self, _: &PitchUp, _: &mut Window, cx: &mut Context<Self>) {
        self.set_pitch(self.pitch_semitones + 1, cx);
    }

    fn on_pitch_down(&mut self, _: &PitchDown, _: &mut Window, cx: &mut Context<Self>) {
        self.set_pitch(self.pitch_semitones - 1, cx);
    }

    fn on_reset_tempo_pitch(&mut self, _: &ResetTempoPitch, _: &mut Window, cx: &mut Context<Self>) {
        self.tempo = 1.0;
        self.pitch_semitones = 0;
        self.send_settings();
        self.info("tempo and pitch reset");
        self.wake(cx);
    }

    fn on_unmute_all(&mut self, _: &UnmuteAll, _: &mut Window, cx: &mut Context<Self>) {
        self.mutes.iter_mut().for_each(|mute| *mute = false);
        self.engine.send(Command::SetMutes(self.mutes.clone()));
        self.wake(cx);
    }

    fn on_reveal_file(&mut self, _: &RevealFile, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(track) = &self.track {
            cx.reveal_path(&track.path);
        }
    }

    fn on_open_config(&mut self, _: &OpenConfig, _: &mut Window, cx: &mut Context<Self>) {
        self.cfg_dirty = false;
        self.cfg.save();
        if self.cfg.path.exists() {
            cx.open_with_system(&self.cfg.path);
        }
    }

    fn on_minimize(&mut self, _: &Minimize, window: &mut Window, _: &mut Context<Self>) {
        window.minimize_window();
    }

    fn on_zoom(&mut self, _: &Zoom, window: &mut Window, _: &mut Context<Self>) {
        window.zoom_window();
    }

    fn on_toggle_fullscreen(&mut self, _: &ToggleFullscreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }

    fn on_quit(&mut self, _: &Quit, _: &mut Window, cx: &mut Context<Self>) {
        self.save_all();
        cx.quit();
    }

    fn mute_key(&mut self, channel: usize, cx: &mut Context<Self>) {
        self.toggle_mute(channel, false, cx);
    }

    pub(crate) fn copy(&mut self, text: String, what: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.info(format!("copied {what}"));
        cx.notify();
    }

    // ---- small view helpers ------------------------------------------------------

    pub(crate) fn chip(&self, label: impl Into<SharedString>, active: bool, t: &Theme) -> Div {
        self.chip_base(active, t).child(label.into())
    }

    /// A chip with an icon and an optional label. Active icon chips are lit
    /// rather than filled: several sit side by side in the top bar, and a
    /// row of solid blocks would outweigh everything around them.
    pub(crate) fn icon_chip(
        &self,
        kind: crate::ui::icons::Icon,
        label: Option<SharedString>,
        active: bool,
        t: &Theme,
    ) -> Div {
        let hover = t.bg_hover;
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(t.row)
            .px(t.pad)
            .gap(t.pad)
            .rounded(t.radius)
            .cursor_pointer()
            .occlude()
            .text_color(if active { t.fg } else { t.fg_dim })
            .when(active, |d| d.bg(t.bg_sel))
            .hover(move |s| s.bg(hover))
            .child(crate::ui::icons::icon(kind, if active { t.accent } else { t.fg_faint }, t.font_size))
            .children(label)
    }

    /// The "-" or "+" of a stepper: wider than its one character needs, to
    /// be easier to hit.
    pub(crate) fn step_chip(&self, sign: &'static str, t: &Theme) -> Div {
        self.chip(sign, false, t).w(t.ch * 3.).px_0().justify_center()
    }

    pub(crate) fn chip_base(&self, active: bool, t: &Theme) -> Div {
        let hover = t.bg_hover;
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(t.row)
            .px(t.pad)
            .rounded(t.radius)
            .cursor_pointer()
            // Buttons swallow the mouse so the top bar under them never drags or zooms.
            .occlude()
            .when(active, |d| d.bg(t.accent).text_color(t.bg))
            .when(!active, |d| d.text_color(t.fg_dim).hover(move |s| s.bg(hover)))
    }

    pub(crate) fn stat(
        &self,
        value: impl Into<SharedString>,
        unit: &'static str,
        color: Hsla,
        t: &Theme,
    ) -> Div {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(3.))
            .child(div().text_color(t.fg_faint).child(unit))
            .child(div().text_color(color).child(value.into()))
    }

    pub(crate) fn sep(&self, t: &Theme) -> Div {
        div().flex_none().w(px(1.)).h(t.row * 0.7).bg(t.border)
    }

    fn resize_handle(&self, pane: Pane, t: &Theme) -> impl IntoElement {
        let hover = t.accent;
        let horizontal = pane == Pane::Scopes;
        div()
            .id(match pane {
                Pane::Sidebar => "resize-sidebar",
                Pane::Detail => "resize-detail",
                Pane::Scopes => "resize-scopes",
            })
            .flex_none()
            .bg(t.border)
            .when(horizontal, |d| d.h(px(3.)).w_full().cursor_row_resize())
            .when(!horizontal, |d| d.w(px(3.)).h_full().cursor_col_resize())
            .hover(move |s| s.bg(hover))
            .on_drag(ResizeDrag(pane), |_, _, _, cx| cx.new(|_| DragGhost))
    }
}

impl Focusable for Traqueur {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Traqueur {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames.frame();
        self.drawn = Instant::now();

        let square = self.cfg.config.ui.square_corners;
        if self.applied_square != Some(square) {
            self.applied_square = Some(square);
            crate::corners::set_square(window, square);
        }

        // Measure the character cell once per font and size so columns line up.
        let key = {
            let t = Theme::get(cx);
            (t.font.clone(), t.font_size)
        };
        if self.measured_font.as_ref() != Some(&key) {
            let mono = Mono::new(key.0.clone(), window);
            let ch = mono.advance(key.1, window);
            if ch > px(1.) {
                let mut theme = Theme::get(cx).clone();
                theme.ch = ch;
                cx.set_global(theme);
            }
            self.mono = Some(Rc::new(mono));
            self.measured_font = Some(key);
        }
        let t = Theme::get(cx).clone();

        #[cfg(debug_assertions)]
        if self.debug_at.is_some_and(|at| Instant::now() >= at) {
            self.debug_at = None;
            self.debug_hook(window, cx);
        }

        let playhead = self.sync();
        self.tell_media();
        // The welcome screen's logo is drawn at the display's own rate.
        let animating =
            self.is_playing() || self.loading || self.track.is_none() || Instant::now() < self.wake_until;
        if animating {
            window.request_animation_frame();
        }

        let title = match &self.track {
            Some(track) => format!("{} - traqueur", track.display_title()),
            None => "traqueur".to_string(),
        };
        window.set_window_title(&title);

        let ui = self.cfg.config.ui.clone();
        // A hidden playlist has nowhere to send its keys.
        if !ui.sidebar && self.playlist_focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        let mut main = div().flex().flex_1().min_h_0().w_full();
        let (sidebar_width, detail_width) = pane_widths(
            window.viewport_size().width / px(1.),
            ui.sidebar.then_some(ui.sidebar_width),
            ui.detail.then_some(ui.detail_width),
        );
        self.refresh_panes(cx);
        if ui.sidebar {
            let style = gpui::StyleRefinement::default().flex_none().h_full().w(px(sidebar_width));
            main = main
                .child(gpui::AnyView::from(self.sidebar_view.clone()).cached(style))
                .child(self.resize_handle(Pane::Sidebar, &t));
        }
        let mut centre = div().flex().flex_col().flex_1().min_w_0().h_full().overflow_hidden();
        if let Some(track) = self.track.clone() {
            if ui.scopes {
                let share = ui.scope_share.clamp(0.1, 0.8);
                centre = centre
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .w_full()
                            .h(gpui::relative(share))
                            .child(self.render_scopes(&track, playhead, &t, cx)),
                    )
                    .child(self.resize_handle(Pane::Scopes, &t));
            }
            centre = centre
                .child(self.render_orders(&track, &t, cx))
                .child(self.render_pattern(&track, playhead, &t, cx));
        } else {
            centre = centre.child(self.render_welcome(&t, cx));
        }
        main = main.child(centre);
        if ui.detail {
            let style = gpui::StyleRefinement::default().flex_1().min_h_0().w_full();
            let mut column = div()
                .flex()
                .flex_col()
                .flex_none()
                .h_full()
                .w(px(detail_width))
                .child(gpui::AnyView::from(self.detail_view.clone()).cached(style));
            // The master visuals move every frame, so they stay out of the
            // cached pane.
            if ui.master {
                column = column
                    .child(div().flex_none().h(px(1.)).bg(t.border))
                    .child(
                        div()
                            .flex_none()
                            .on_mouse_down(MouseButton::Right, Self::menu_on_right_click(cx, Self::master_menu))
                            .child(self.render_master(playhead, &t)),
                    );
            }
            main = main.child(self.resize_handle(Pane::Detail, &t)).child(column);
        }

        let drop_tint = {
            let mut tint = t.accent;
            tint.a = 0.08;
            tint
        };
        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.fg)
            .font_family(t.font.clone())
            .font_features(gpui::FontFeatures::disable_ligatures())
            .text_size(t.font_size)
            .line_height(t.row)
            .key_context(ROOT_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::on_play_pause))
            .on_action(cx.listener(Self::on_stop))
            .on_action(cx.listener(Self::on_next_track))
            .on_action(cx.listener(Self::on_prev_track))
            .on_action(cx.listener(Self::on_seek_forward))
            .on_action(cx.listener(Self::on_seek_backward))
            .on_action(cx.listener(Self::on_next_order))
            .on_action(cx.listener(Self::on_prev_order))
            .on_action(cx.listener(Self::on_volume_up))
            .on_action(cx.listener(Self::on_volume_down))
            .on_action(cx.listener(Self::on_cycle_repeat))
            .on_action(cx.listener(Self::on_toggle_shuffle))
            .on_action(cx.listener(Self::on_toggle_automix))
            .on_action(cx.listener(Self::on_open_files))
            .on_action(cx.listener(Self::on_open_folder))
            .on_action(cx.listener(Self::on_clear_playlist))
            .on_action(cx.listener(Self::on_toggle_sidebar))
            .on_action(cx.listener(Self::on_toggle_detail))
            .on_action(cx.listener(Self::on_toggle_scopes))
            .on_action(cx.listener(Self::on_toggle_settings))
            .on_action(cx.listener(Self::on_toggle_help))
            .on_action(cx.listener(Self::on_dismiss))
            .on_action(cx.listener(Self::on_next_theme))
            .on_action(cx.listener(Self::on_prev_theme))
            .on_action(cx.listener(Self::on_font_bigger))
            .on_action(cx.listener(Self::on_font_smaller))
            .on_action(cx.listener(Self::on_tempo_up))
            .on_action(cx.listener(Self::on_tempo_down))
            .on_action(cx.listener(Self::on_pitch_up))
            .on_action(cx.listener(Self::on_pitch_down))
            .on_action(cx.listener(Self::on_reset_tempo_pitch))
            .on_action(cx.listener(Self::on_unmute_all))
            .on_action(cx.listener(Self::on_export_audio))
            .on_action(cx.listener(Self::on_export_video))
            .on_action(cx.listener(Self::on_reveal_file))
            .on_action(cx.listener(Self::on_open_config))
            .on_action(cx.listener(Self::on_minimize))
            .on_action(cx.listener(Self::on_zoom))
            .on_action(cx.listener(Self::on_toggle_fullscreen))
            .on_action(cx.listener(Self::on_quit))
            // The playlist's edits are reachable from the menu bar, so they
            // are answered here rather than in the pane.
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.selection.all(this.playlist.len());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RemoveFromPlaylist, _, cx| this.remove_selected(cx)))
            .on_action(cx.listener(|this, _: &KeepSelected, _, cx| this.keep_selected(cx)))
            .on_action(cx.listener(|this, _: &UndoRemove, _, cx| this.undo_remove(cx)))
            .on_action(cx.listener(|this, _: &PlayNext, _, cx| this.play_selected_next(cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_selected_by_one(false, cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_selected_by_one(true, cx)))
            .on_action(cx.listener(|this, _: &SortByTitle, _, cx| this.sort_playlist(SortKey::Title, cx)))
            .on_action(cx.listener(|this, _: &SortByFilename, _, cx| this.sort_playlist(SortKey::Filename, cx)))
            .on_action(cx.listener(|this, _: &SortByFormat, _, cx| this.sort_playlist(SortKey::Format, cx)))
            .on_action(cx.listener(|this, _: &SortByLength, _, cx| this.sort_playlist(SortKey::Length, cx)))
            .on_action(cx.listener(|this, _: &ReverseOrder, _, cx| this.reverse_playlist(cx)))
            .on_action(cx.listener(|this, _: &ShuffleOrder, _, cx| this.shuffle_playlist(cx)))
            .on_action(cx.listener(|this, _: &RemoveDuplicates, _, cx| this.remove_duplicates(cx)))
            .on_action(cx.listener(|this, _: &RemoveMissing, _, cx| this.remove_missing(cx)))
            .on_action(cx.listener(|this, _: &CollapseAll, _, cx| this.set_all_collapsed(true, cx)))
            .on_action(cx.listener(|this, _: &ExpandAll, _, cx| this.set_all_collapsed(false, cx)))
            .on_action(cx.listener(|this, _: &GroupByFolder, _, cx| this.group_by_folder(cx)))
            .on_action(cx.listener(|this, _: &MuteChannel1, _, cx| this.mute_key(0, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel2, _, cx| this.mute_key(1, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel3, _, cx| this.mute_key(2, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel4, _, cx| this.mute_key(3, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel5, _, cx| this.mute_key(4, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel6, _, cx| this.mute_key(5, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel7, _, cx| this.mute_key(6, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel8, _, cx| this.mute_key(7, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel9, _, cx| this.mute_key(8, cx)))
            .on_action(cx.listener(|this, _: &MuteChannel10, _, cx| this.mute_key(9, cx)))
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<ResizeDrag>, window, cx| {
                let position = event.event.position;
                let viewport = window.viewport_size();
                match event.drag(cx).0 {
                    Pane::Sidebar => {
                        this.cfg.config.ui.sidebar_width = (position.x / px(1.)).clamp(SIDEBAR_MIN, 600.)
                    }
                    Pane::Detail => {
                        this.cfg.config.ui.detail_width =
                            ((viewport.width - position.x) / px(1.)).clamp(DETAIL_MIN, 700.)
                    }
                    Pane::Scopes => {
                        let t = Theme::get(cx);
                        let top = chrome::bar_height(t) + chrome::seek_height(t);
                        let height = viewport.height - top - t.row;
                        if height > px(1.) {
                            this.cfg.config.ui.scope_share = ((position.y - top) / height).clamp(0.1, 0.8);
                        }
                    }
                }
                this.cfg_dirty = true;
                cx.notify();
            }))
            // Sliders follow the mouse at the window level: a drag has to
            // keep working over elements that swallow mouse events (the
            // top bar's own controls do) and after leaving the slider.
            .child(
                gpui::canvas(|_, _, _| (), {
                    let entity = cx.entity();
                    move |_, _, window, _| {
                        let moved = entity.clone();
                        window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                            if phase != gpui::DispatchPhase::Capture {
                                return;
                            }
                            moved.update(cx, |this, cx| {
                                if event.pressed_button != Some(MouseButton::Left) {
                                    this.bar_drag = false;
                                }
                                if this.drag.is_some() {
                                    if event.pressed_button == Some(MouseButton::Left) {
                                        this.drag_to(event.position, cx);
                                    } else {
                                        this.end_drag(cx);
                                    }
                                }
                            });
                        });
                        let released = entity.clone();
                        window.on_mouse_event(move |event: &gpui::MouseUpEvent, phase, _, cx| {
                            if phase == gpui::DispatchPhase::Capture && event.button == MouseButton::Left {
                                released.update(cx, |this, cx| {
                                    // Wherever the button is let go: the bar
                                    // hears of it only over itself.
                                    this.bar_drag = false;
                                    this.end_drag(cx);
                                });
                            }
                        });
                    }
                })
                .absolute()
                .size_0(),
            )
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_tint))
            // Dropping modules (or folders of them) opens the first one.
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.add_paths(paths.paths().to_vec(), true, cx);
            }))
            .child(self.render_top_bar(&t, window, cx))
            .child(self.render_seek_bar(&t, cx))
            .child(main)
            .child(self.render_status_bar(&t));

        if self.show_settings {
            root = root.child(self.render_settings(&t, window, cx));
        }
        if self.show_help {
            root = root.child(self.render_help(&t, cx));
        }
        if let Some(panel) = self.render_export_panel(&t, cx) {
            root = root.child(panel);
        }
        if let Some(panel) = self.render_video_panel(&t, cx) {
            root = root.child(panel);
        }
        root = root.children(self.render_window_edges(window, cx));
        if let Some(menu) = self.render_context_menu(&t, cx) {
            root = root.child(menu);
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_give_way_in_a_narrow_window() {
        // Room enough: as configured, within limits.
        assert_eq!(pane_widths(1280., Some(230.), Some(290.)), (230., 290.));
        assert_eq!(pane_widths(1280., Some(20.), None), (SIDEBAR_MIN, 0.));
        // Too narrow: both shrink, down to their least and no further.
        let (sidebar, detail) = pane_widths(760., Some(230.), Some(290.));
        assert!(sidebar < 230. && detail < 290.);
        assert!((sidebar + detail + CENTRE_MIN - 760.).abs() <= 1.);
        assert_eq!(pane_widths(400., Some(230.), Some(290.)), (SIDEBAR_MIN, DETAIL_MIN));
        // One pane alone does not lose more than it must.
        assert_eq!(pane_widths(640., Some(230.), None), (230., 0.));
    }
}
