//! The playback engine.
//!
//! A dedicated render thread owns the player. It renders small
//! blocks of audio into a lock-free ring buffer that the cpal output callback
//! drains, and alongside every block it publishes
//!
//!  * a [`Snapshot`] of the song position, stamped with the absolute output
//!    frame at which that position becomes audible, and
//!  * the block's samples (the master mix and each channel's own signal,
//!    which the player renders in the same pass) into the [`ScopeStore`].
//!
//! The UI asks [`Shared::playhead`] which frame is being heard right now and
//! uses that to look up the matching snapshot and scope window, so the
//! pattern view and oscilloscopes stay locked to what comes out of the
//! speakers regardless of buffering.

mod output;
mod scope;
mod scrub;

pub use scope::{SCOPE_CAPACITY, ScopeStore};

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use crate::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use parking_lot::Mutex;

use piste::Player;

use crate::automix::{Deck, Decks, Plan, Rendered};
use scrub::Scrubber;

/// Frames rendered per block. Small enough that row changes are reported
/// with ~5 ms precision.
pub const BLOCK: usize = 256;

/// How samples are read between frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    /// As the music's own tracker played it, on its own hardware.
    #[default]
    Authentic,
    Nearest,
    Linear,
    Cubic,
    Sinc,
}

impl Interpolation {
    pub const ALL: [Interpolation; 5] = [
        Interpolation::Authentic,
        Interpolation::Nearest,
        Interpolation::Linear,
        Interpolation::Cubic,
        Interpolation::Sinc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Interpolation::Authentic => "authentic",
            Interpolation::Nearest => "none",
            Interpolation::Linear => "linear",
            Interpolation::Cubic => "cubic",
            Interpolation::Sinc => "sinc",
        }
    }

    fn to_piste(self) -> piste::Interpolation {
        match self {
            // (Resolved per song where it is applied; sinc stands in.)
            Interpolation::Authentic | Interpolation::Sinc => piste::Interpolation::Sinc,
            Interpolation::Nearest => piste::Interpolation::Nearest,
            Interpolation::Linear => piste::Interpolation::Linear,
            Interpolation::Cubic => piste::Interpolation::Cubic,
        }
    }
}

/// Which Amiga's sound chip and filters MOD files are played through.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Amiga {
    Off,
    A500,
    #[default]
    A1200,
}

impl Amiga {
    pub const ALL: [Amiga; 3] = [Amiga::Off, Amiga::A500, Amiga::A1200];

    pub fn label(self) -> &'static str {
        match self {
            Amiga::Off => "off",
            Amiga::A500 => "a500",
            Amiga::A1200 => "a1200",
        }
    }

    fn to_piste(self) -> piste::Amiga {
        match self {
            Amiga::Off => piste::Amiga::Off,
            Amiga::A500 => piste::Amiga::A500,
            Amiga::A1200 => piste::Amiga::A1200,
        }
    }
}

/// Everything the engine needs to play one module.
pub struct LoadedTrack {
    pub generation: u64,
    pub player: Player,
    pub channels: usize,
    /// Its channels are tapped in stereo, for having stereo samples.
    pub stereo: bool,
}

impl Deck for LoadedTrack {
    fn player(&mut self) -> &mut Player {
        &mut self.player
    }
}

/// Rendering options that apply to whichever module is loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    pub interpolation: Interpolation,
    /// Stereo separation in percent, 0..=200.
    pub separation: u32,
    /// Smooth volume changes to keep them from clicking.
    pub ramping: bool,
    /// Imitate the original trackers' oddities.
    pub quirks: bool,
    /// The Amiga to play MOD files as.
    pub amiga: Amiga,
    /// Mix in a Sound Blaster's eight bits what was made on one.
    pub sound_blaster: bool,
    /// Filter MultiTracker's songs as a Sound Blaster Pro did.
    pub sound_blaster_pro_filter: bool,
    /// Loop the current song forever.
    pub repeat_track: bool,
    pub tempo: f64,
    pub pitch: f64,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings {
            interpolation: Interpolation::default(),
            separation: 100,
            ramping: true,
            quirks: true,
            amiga: Amiga::default(),
            sound_blaster: true,
            sound_blaster_pro_filter: false,
            repeat_track: false,
            tempo: 1.0,
            pitch: 1.0,
        }
    }
}

impl RenderSettings {
    pub fn apply(&self, player: &mut Player) {
        let interpolation = match self.interpolation {
            Interpolation::Authentic => player.song().module.native_interpolation,
            other => other.to_piste(),
        };
        player.set_interpolation(interpolation);
        player.set_native_rate(self.interpolation == Interpolation::Authentic);
        player.set_stereo_separation(self.separation);
        player.set_ramping(self.ramping);
        player.set_quirks(self.quirks);
        player.set_amiga(self.amiga.to_piste());
        player.set_eight_bit(self.sound_blaster);
        player.set_card_filter(self.sound_blaster_pro_filter);
        player.set_repeat(self.repeat_track);
        player.set_tempo_factor(self.tempo);
        player.set_pitch_factor(self.pitch);
    }
}

/// Song state at a given output frame.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub generation: u64,
    /// Absolute output frame at which this state starts being audible.
    pub frame: u64,
    pub order: i32,
    pub pattern: i32,
    pub row: i32,
    pub speed: i32,
    pub tempo: f64,
    pub bpm: f64,
    pub seconds: f64,
    pub playing_channels: i32,
    /// Per-channel left/right VU for the block starting at `frame`.
    pub vu: Vec<[f32; 2]>,
}

pub enum Command {
    Load { track: Box<LoadedTrack>, flush: bool, play: bool },
    Unload,
    Play,
    Pause,
    Stop,
    /// The song is over and nothing follows: stop once its end has been
    /// heard.
    Finish,
    SeekSeconds(f64),
    /// The seek bar is being dragged, with the pointer at this time: while
    /// playing, the song is heard from there.
    Scrub(f64),
    /// The drag ended at this time: carry on from it.
    ScrubEnd(f64),
    SeekOrderRow(i32, i32),
    SetMutes(Vec<bool>),
    SetSettings(RenderSettings),
    /// Automix: mix into this song when the song with generation `follows`
    /// nears its end, as planned. Ignored if that song is not playing.
    Queue { follows: u64, track: Box<LoadedTrack>, plan: Plan },
    /// Automix: forget the queued song.
    Dequeue,
    /// Audition an instrument (one-based) at the given note.
    PlayNote { instrument: usize, note: u8 },
    Quit,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The song with this generation rendered its last frame.
    Finished(u64),
    /// Automix: the queued song with this generation took over, at the
    /// midpoint of the crossfade into it.
    Advanced(u64),
    DeviceReady { name: String, rate: u32, channels: u16 },
    DeviceError(String),
}

/// Output clock sample, written by the audio callback under a seqlock.
#[derive(Default)]
struct Clock {
    seq: AtomicU32,
    frames: AtomicU64,
    nanos: AtomicU64,
}

/// State shared between the render thread, the audio callback and the UI.
pub struct Shared {
    epoch: Instant,
    pub sample_rate: AtomicU32,
    /// The callback consumes audio while this is set.
    pub playing: AtomicBool,
    /// The render thread hit the end of the song.
    pub ended: AtomicBool,
    volume: AtomicU32,
    /// Absolute frames consumed by the callback.
    read_frames: AtomicU64,
    /// Frames below this index are skipped instead of played (seek flush).
    discard_until: AtomicU64,
    latency_frames: AtomicU32,
    callback_frames: AtomicU32,
    clock: Clock,
    pub underruns: AtomicU64,
    device_lost: AtomicBool,
    /// In a browser there is no render thread: the sound callback asks for
    /// more audio through this before it reads.
    #[cfg(target_family = "wasm")]
    pump: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Render time divided by audio time, as f32 bits.
    load: AtomicU32,
    pub timeline: Mutex<VecDeque<Snapshot>>,
    pub scopes: Mutex<ScopeStore>,
}

impl Shared {
    fn new() -> Self {
        Shared {
            epoch: Instant::now(),
            sample_rate: AtomicU32::new(48_000),
            playing: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            read_frames: AtomicU64::new(0),
            discard_until: AtomicU64::new(0),
            latency_frames: AtomicU32::new(0),
            callback_frames: AtomicU32::new(0),
            clock: Clock::default(),
            underruns: AtomicU64::new(0),
            device_lost: AtomicBool::new(false),
            #[cfg(target_family = "wasm")]
            pump: Mutex::new(None),
            load: AtomicU32::new(0),
            timeline: Mutex::new(VecDeque::new()),
            scopes: Mutex::new(ScopeStore::new()),
        }
    }

    /// Renders ahead from inside the sound callback, where nothing else
    /// would while the page is in the background.
    #[cfg(target_family = "wasm")]
    pub(crate) fn pump_from_callback(&self) {
        if let Some(mut pump) = self.pump.try_lock() {
            if let Some(pump) = pump.as_mut() {
                pump();
            }
        }
    }

    pub fn rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }

    /// Fraction of real time spent rendering (0.0..).
    pub fn load(&self) -> f32 {
        f32::from_bits(self.load.load(Ordering::Relaxed))
    }

    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }

    /// Estimated output latency in seconds.
    pub fn latency_seconds(&self) -> f32 {
        self.latency_frames.load(Ordering::Relaxed) as f32 / self.rate().max(1) as f32
    }

    /// The absolute frame that is being heard right now.
    pub fn playhead(&self) -> u64 {
        let read = self.read_frames.load(Ordering::Acquire);
        if !self.is_playing() {
            return read;
        }
        let (frames, nanos) = loop {
            let before = self.clock.seq.load(Ordering::Acquire);
            let frames = self.clock.frames.load(Ordering::Acquire);
            let nanos = self.clock.nanos.load(Ordering::Acquire);
            let after = self.clock.seq.load(Ordering::Acquire);
            if before == after && before & 1 == 0 {
                break (frames, nanos);
            }
            std::hint::spin_loop();
        };
        let now = self.epoch.elapsed().as_nanos() as u64;
        let rate = self.rate() as f64;
        // Extrapolate from the last callback, but never past what a callback
        // could plausibly have delivered.
        let limit = self.callback_frames.load(Ordering::Relaxed).max(64) as f64 * 2.0;
        let elapsed = (now.saturating_sub(nanos) as f64 * 1e-9 * rate).min(limit);
        let estimate = frames as f64 + elapsed;
        let latency = self.latency_frames.load(Ordering::Relaxed) as f64;
        (estimate - latency).max(0.0) as u64
    }
}

/// UI-side handle to the engine.
pub struct Engine {
    pub shared: Arc<Shared>,
    commands: Sender<Command>,
    #[cfg(not(target_family = "wasm"))]
    thread: Option<std::thread::JoinHandle<()>>,
    /// With no thread to run it, the renderer is turned by hand: see `pump`.
    #[cfg(target_family = "wasm")]
    renderer: Arc<Mutex<Renderer>>,
}

impl Engine {
    #[cfg(not(target_family = "wasm"))]
    pub fn new(events: UnboundedSender<Event>) -> Engine {
        let shared = Arc::new(Shared::new());
        let (commands, receiver) = mpsc::channel();
        let thread_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name("traqueur-render".into())
            .spawn(move || Renderer::new(thread_shared, receiver, events).run())
            .expect("failed to spawn render thread");
        Engine { shared, commands, thread: Some(thread) }
    }

    /// A browser page has one thread. The renderer does a round of its work
    /// whenever the interface draws a frame and whenever the sound callback
    /// is about to read, which keeps audio going while the page is hidden.
    #[cfg(target_family = "wasm")]
    pub fn new(events: UnboundedSender<Event>) -> Engine {
        let shared = Arc::new(Shared::new());
        let (commands, receiver) = mpsc::channel();
        let renderer = Arc::new(Mutex::new(Renderer::new(shared.clone(), receiver, events)));
        let weak = Arc::downgrade(&renderer);
        *shared.pump.lock() = Some(Box::new(move || {
            let Some(renderer) = weak.upgrade() else { return };
            // Busy means the frame loop is already at it.
            if let Some(mut renderer) = renderer.try_lock() {
                renderer.pump(false);
            };
        }));
        Engine { shared, commands, renderer }
    }

    /// Gives the renderer a turn where it has no thread of its own; does
    /// nothing elsewhere.
    pub fn pump(&self) {
        #[cfg(target_family = "wasm")]
        if let Some(mut renderer) = self.renderer.try_lock() {
            renderer.pump(true);
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Renderer {
    shared: Arc<Shared>,
    commands: Receiver<Command>,
    events: UnboundedSender<Event>,
    output: Option<output::Output>,
    next_device_attempt: Instant,
    device_error_reported: bool,
    /// The song playing, any song queued to mix into, and the mix.
    decks: Decks<Box<LoadedTrack>>,
    settings: RenderSettings,
    mutes: Vec<bool>,
    /// The seek bar is being dragged while the song plays.
    scrub: Option<Scrubber>,
    /// Where a drag has got to while nothing is heard: only the last of
    /// the moves waiting is sought.
    seek_pending: Option<f64>,
    /// Absolute frames pushed into the ring so far.
    written: u64,
    left: Vec<f32>,
    right: Vec<f32>,
    /// Channel signals of the block being rendered, `channels` planes of
    /// `BLOCK` frames.
    taps: Vec<f32>,
    /// Nothing follows the song that has ended: when to stop at the latest,
    /// if its end has still not been heard.
    finishing: Option<Instant>,
    load: f32,
}

impl Renderer {
    fn new(shared: Arc<Shared>, commands: Receiver<Command>, events: UnboundedSender<Event>) -> Self {
        Renderer {
            shared,
            commands,
            events,
            output: None,
            next_device_attempt: Instant::now(),
            device_error_reported: false,
            decks: Decks::default(),
            settings: RenderSettings::default(),
            mutes: Vec::new(),
            scrub: None,
            seek_pending: None,
            written: 0,
            left: vec![0.0; BLOCK],
            right: vec![0.0; BLOCK],
            taps: Vec::new(),
            finishing: None,
            load: 0.0,
        }
    }

    /// One round of the render loop, without waiting. The sound device is
    /// only opened or replaced when `maintain` is set: never from inside
    /// its own callback.
    #[cfg(target_family = "wasm")]
    fn pump(&mut self, maintain: bool) {
        while let Ok(command) = self.commands.try_recv() {
            // A page may only make sound once its user has acted, so the
            // device is nudged whenever playback is asked for.
            if matches!(command, Command::Play | Command::Load { .. } | Command::PlayNote { .. }) {
                if let Some(output) = &self.output {
                    output.resume();
                }
            }
            self.handle(command);
        }
        self.settle();
        self.wind_up();
        if maintain {
            self.maintain_output();
        }
        for _ in 0..64 {
            if !self.wants_block() {
                break;
            }
            self.render_block();
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn run(mut self) {
        loop {
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Quit) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(command) => self.handle(command),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }

            self.settle();
            self.wind_up();
            self.maintain_output();

            if self.wants_block() {
                self.render_block();
                continue;
            }

            let idle = if self.shared.is_playing() { 2 } else { 15 };
            match self.commands.recv_timeout(Duration::from_millis(idle)) {
                Ok(Command::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(command) => self.handle(command),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    /// Opens the output device, and reopens it after it was lost or changed.
    fn maintain_output(&mut self) {
        if self.shared.device_lost.swap(false, Ordering::AcqRel) {
            self.output = None;
            self.next_device_attempt = Instant::now() + Duration::from_millis(250);
        }
        if self.output.is_some() || Instant::now() < self.next_device_attempt {
            return;
        }
        // No callback is running now, so the read position can be moved.
        self.shared.read_frames.store(self.written, Ordering::Release);
        self.shared.discard_until.store(self.written, Ordering::Release);
        match output::Output::open(self.shared.clone()) {
            Ok(output) => {
                self.shared.sample_rate.store(output.rate, Ordering::Release);
                let _ = self.events.unbounded_send(Event::DeviceReady {
                    name: output.name.clone(),
                    rate: output.rate,
                    channels: output.channels,
                });
                self.device_error_reported = false;
                self.output = Some(output);
            }
            Err(error) => {
                if !self.device_error_reported {
                    let _ = self.events.unbounded_send(Event::DeviceError(error));
                    self.device_error_reported = true;
                }
                self.next_device_attempt = Instant::now() + Duration::from_secs(1);
            }
        }
    }

    fn wants_block(&self) -> bool {
        let Some(output) = &self.output else { return false };
        if self.decks.current().is_none() || self.shared.ended.load(Ordering::Relaxed) {
            return false;
        }
        if output.producer.slots() < BLOCK * 2 {
            return false;
        }
        let rate = output.rate as u64;
        let callback = self.shared.callback_frames.load(Ordering::Relaxed) as u64;
        let target = if self.scrub.is_some() {
            // Kept short, for the sound to follow the pointer closely.
            (callback * 2 + BLOCK as u64 * 2).max(BLOCK as u64 * 4)
        } else {
            (rate / 20).max(callback * 3).max(BLOCK as u64 * 4)
        };
        let read = self.shared.read_frames.load(Ordering::Acquire);
        self.written.saturating_sub(read) < target
    }

    /// Drops everything that is buffered but not yet played.
    fn flush(&mut self) {
        self.shared.discard_until.store(self.written, Ordering::Release);
        self.shared.timeline.lock().clear();
    }

    fn apply_settings(&mut self) {
        let settings = self.settings;
        self.decks.for_each(|player| settings.apply(player));
        self.decks.set_user(settings.tempo, settings.pitch);
        if settings.repeat_track {
            // A song that never ends is never mixed out of.
            self.decks.dequeue();
        }
    }

    fn apply_mutes(&mut self) {
        let Some(track) = self.decks.current_mut() else { return };
        for channel in 0..track.channels {
            track.player.set_muted(channel, self.mutes.get(channel).copied().unwrap_or(false));
        }
    }

    /// Seeks to where a silent drag has got to.
    fn settle(&mut self) {
        if let Some(seconds) = self.seek_pending.take() {
            self.seek(|player| player.seek_exact(seconds));
        }
    }

    /// Stops after the last song, once all of it has been heard.
    fn wind_up(&mut self) {
        let heard = self.shared.read_frames.load(Ordering::Acquire) >= self.written;
        if self.finishing.is_some_and(|latest| heard || Instant::now() >= latest) {
            self.handle(Command::Stop);
        }
    }

    /// Whether a drag of the seek bar is to be heard.
    fn audible(&self) -> bool {
        self.output.is_some() && self.shared.is_playing() && self.decks.current().is_some()
    }

    fn scrub_to(&mut self, seconds: f64) {
        if !self.audible() {
            self.scrub = None;
            self.seek_pending = Some(seconds);
        } else if let Some(scrub) = &mut self.scrub {
            scrub.move_to(seconds);
        } else {
            // What is buffered plays out: dropping it would click.
            self.decks.cancel();
            self.shared.ended.store(false, Ordering::Release);
            self.shared.timeline.lock().clear();
            self.scrub = Some(Scrubber::new(seconds));
        }
    }

    fn handle(&mut self, command: Command) {
        if !matches!(command, Command::Scrub(_)) {
            // It comes after any drag before it.
            self.settle();
        }
        let aside = matches!(
            command,
            Command::SetMutes(_) | Command::SetSettings(_) | Command::Queue { .. } | Command::Dequeue | Command::PlayNote { .. }
        );
        if !aside {
            self.finishing = None;
        }
        match command {
            Command::Load { track, flush, play } => {
                self.taps.clear();
                self.taps.resize(track.channels * if track.stereo { 2 } else { 1 } * BLOCK, 0.0);
                self.shared.scopes.lock().reset(track.generation, track.channels, track.stereo);
                self.decks.set_current(Some(track));
                self.scrub = None;
                self.mutes.clear();
                self.apply_settings();
                self.shared.ended.store(false, Ordering::Release);
                if flush {
                    self.flush();
                }
                if play {
                    self.shared.playing.store(true, Ordering::Release);
                }
            }
            Command::Unload => {
                self.decks.set_current(None);
                self.scrub = None;
                self.shared.playing.store(false, Ordering::Release);
                self.shared.ended.store(false, Ordering::Release);
                self.flush();
                self.shared.scopes.lock().reset(0, 0, false);
            }
            Command::Play => {
                if self.shared.ended.load(Ordering::Relaxed) {
                    self.seek(|player| player.seek(0, 0));
                }
                self.shared.playing.store(true, Ordering::Release);
            }
            Command::Pause => {
                self.shared.playing.store(false, Ordering::Release);
                // Silent from here: the drag, if any, only moves.
                if let (Some(scrub), Some(track)) = (self.scrub.take(), self.decks.current_mut()) {
                    track.player.seek_exact(scrub.target());
                }
            }
            Command::Stop => {
                self.decks.cancel();
                self.shared.playing.store(false, Ordering::Release);
                self.seek(|player| player.seek(0, 0));
            }
            Command::Finish => {
                // (Should the device not take it up, not for ever.)
                self.finishing = Some(Instant::now() + Duration::from_secs(1));
            }
            Command::SeekSeconds(seconds) => self.seek(|player| player.seek_exact(seconds)),
            Command::Scrub(seconds) => self.scrub_to(seconds),
            Command::ScrubEnd(seconds) => match &mut self.scrub {
                Some(scrub) if self.shared.is_playing() => {
                    scrub.release(seconds);
                    self.shared.timeline.lock().clear();
                }
                _ => {
                    self.scrub = None;
                    self.seek_pending = Some(seconds);
                }
            },
            Command::SeekOrderRow(order, row) => {
                self.seek(|player| player.seek(order.max(0) as usize, row.max(0) as usize))
            }
            Command::SetMutes(mutes) => {
                self.mutes = mutes;
                self.apply_mutes();
            }
            Command::SetSettings(settings) => {
                self.settings = settings;
                self.apply_settings();
            }
            Command::Queue { follows, mut track, plan } => {
                let playing = self.decks.current().is_some_and(|current| current.generation == follows);
                if playing && !self.settings.repeat_track {
                    self.settings.apply(&mut track.player);
                    track.player.set_rate(self.shared.rate());
                    self.decks.queue(track, plan);
                }
            }
            Command::Dequeue => self.decks.dequeue(),
            Command::PlayNote { instrument, note } => {
                if let Some(track) = self.decks.current_mut() {
                    track.player.play_note(instrument, note);
                }
            }
            Command::Quit => {}
        }
    }

    /// Repositions the player and drops what was buffered from before.
    /// A transition under way is called off: the song on show plays on.
    fn seek(&mut self, reposition: impl Fn(&mut Player)) {
        self.scrub = None;
        self.decks.cancel();
        let Some(track) = self.decks.current_mut() else { return };
        reposition(&mut track.player);
        // Seeking starts the player afresh; put the mutes back.
        self.apply_mutes();
        self.shared.ended.store(false, Ordering::Release);
        self.flush();
    }

    fn render_block(&mut self) {
        let Some(output) = self.output.as_mut() else { return };
        let rate = output.rate;
        let started = Instant::now();
        let factor = self.settings.tempo * self.decks.tempo_factor();
        let Some(track) = self.decks.current_mut() else { return };
        let player = &mut track.player;
        player.set_rate(rate);

        // (The levels are the last block's: this one may end with another
        // song on show.)
        let snapshot = Snapshot {
            generation: track.generation,
            frame: self.written,
            order: player.order() as i32,
            pattern: player.pattern() as i32,
            row: player.row() as i32,
            speed: player.speed() as i32,
            tempo: player.tempo() as f64,
            bpm: player.tempo() as f64 * factor,
            seconds: player.position_seconds(),
            playing_channels: player.active_voices() as i32,
            vu: (0..track.channels).map(|channel| player.channel_level(channel)).collect(),
        };

        let rendered = match &mut self.scrub {
            // (Around automix, which would take a jump for the song's own.)
            Some(scrub) => {
                scrub.render(player, &mut self.left, &mut self.right, Some(&mut self.taps));
                if scrub.done(rate) {
                    self.scrub = None;
                }
                Rendered { frames: BLOCK, ..Rendered::default() }
            }
            None => self.decks.render(self.written, rate, &mut self.left, &mut self.right, Some(&mut self.taps)),
        };
        let frames = rendered.frames;
        if frames == 0 {
            self.shared.ended.store(true, Ordering::Release);
            if let Some(track) = self.decks.current() {
                let _ = self.events.unbounded_send(Event::Finished(track.generation));
            }
            return;
        }

        if let Ok(mut chunk) = output.producer.write_chunk(frames * 2) {
            let (first, second) = chunk.as_mut_slices();
            let samples = self.left[..frames]
                .iter()
                .zip(&self.right[..frames])
                .flat_map(|(left, right)| [*left, *right]);
            for (slot, sample) in first.iter_mut().chain(second.iter_mut()).zip(samples) {
                *slot = sample;
            }
            chunk.commit_all();
        }

        self.shared.scopes.lock().write(
            self.written,
            &self.left[..frames],
            &self.right[..frames],
            &self.taps,
            BLOCK,
        );

        {
            let mut timeline = self.shared.timeline.lock();
            timeline.push_back(snapshot);
            // The UI drains this; bound it in case no window is drawing.
            while timeline.len() > 4096 {
                timeline.pop_front();
            }
        }

        self.written += frames as u64;

        if rendered.handed_over {
            // The incoming song is on show from here: its scopes, its mutes.
            if let Some(track) = self.decks.current() {
                let (generation, channels, stereo) = (track.generation, track.channels, track.stereo);
                self.taps.clear();
                self.taps.resize(channels * if stereo { 2 } else { 1 } * BLOCK, 0.0);
                self.shared.scopes.lock().reset(generation, channels, stereo);
                self.mutes.clear();
                let _ = self.events.unbounded_send(Event::Advanced(generation));
            }
        }

        let ratio = started.elapsed().as_secs_f32() / (frames as f32 / rate as f32);
        self.load += (ratio - self.load) * 0.02;
        self.shared.load.store(self.load.to_bits(), Ordering::Relaxed);
    }
}
