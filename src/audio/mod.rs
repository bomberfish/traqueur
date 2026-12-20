//! The playback engine.
//!
//! A dedicated render thread owns the libopenmpt modules. It renders small
//! blocks of audio into a lock-free ring buffer that the cpal output callback
//! drains, and alongside every block it publishes
//!
//!  * a [`Snapshot`] of the song position, stamped with the absolute output
//!    frame at which that position becomes audible, and
//!  * the block's samples (master mix and every isolated channel voice) into
//!    the [`ScopeStore`].
//!
//! The UI asks [`Shared::playhead`] which frame is being heard right now and
//! uses that to look up the matching snapshot and scope window, so the
//! pattern view and oscilloscopes stay locked to what comes out of the
//! speakers regardless of buffering.

mod output;
mod scope;

pub use scope::{SCOPE_CAPACITY, ScopeStore};

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use futures::channel::mpsc::UnboundedSender;
use parking_lot::Mutex;
use rayon::prelude::*;

use crate::mpt::{Interpolation, Module};

/// Frames rendered per block. Small enough that row changes are reported
/// with ~5 ms precision.
pub const BLOCK: usize = 256;

/// How a voice module is reduced to a single channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Isolation {
    /// Mute every other channel. Exact for most formats.
    Mute,
    /// Zero every other channel's volume before each block. Needed for
    /// Scream Tracker modules, where muted channels stop processing effects
    /// (which would let a voice drift away from the main mix).
    Volume,
}

/// A copy of the module that only plays one channel, feeding its scope.
pub struct Voice {
    pub channel: usize,
    pub module: Module,
    buffer: Vec<f32>,
}

impl Voice {
    pub fn new(channel: usize, module: Module) -> Self {
        Voice { channel, module, buffer: vec![0.0; BLOCK] }
    }
}

/// Everything the engine needs to play one module.
pub struct LoadedTrack {
    pub generation: u64,
    pub main: Module,
    pub voices: Vec<Voice>,
    pub isolation: Isolation,
    pub channels: usize,
}

/// Rendering options that apply to whichever module is loaded.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    pub interpolation: Interpolation,
    /// Stereo separation in percent, 0..=200.
    pub separation: i32,
    /// Volume ramping strength, -1 (default) or 0..=10.
    pub ramping: i32,
    /// Emulate the Amiga's Paula chip for MOD files.
    pub amiga: bool,
    /// Loop the current song forever.
    pub repeat_track: bool,
    pub tempo: f64,
    pub pitch: f64,
}

impl Default for RenderSettings {
    fn default() -> Self {
        RenderSettings {
            interpolation: Interpolation::Default,
            separation: 100,
            ramping: -1,
            amiga: true,
            repeat_track: false,
            tempo: 1.0,
            pitch: 1.0,
        }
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
    SeekSeconds(f64),
    SeekOrderRow(i32, i32),
    SetMutes(Vec<bool>),
    SetSettings(RenderSettings),
    SelectSubsong(i32),
    /// Audition an instrument (zero-based) at the given note.
    PlayNote { instrument: i32, note: i32 },
    Quit,
}

#[derive(Clone, Debug)]
pub enum Event {
    /// The song with this generation rendered its last frame.
    Finished(u64),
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
            load: AtomicU32::new(0),
            timeline: Mutex::new(VecDeque::new()),
            scopes: Mutex::new(ScopeStore::new()),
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
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Engine {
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

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }
}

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
    track: Option<Box<LoadedTrack>>,
    settings: RenderSettings,
    mutes: Vec<bool>,
    audition: Option<i32>,
    /// Absolute frames pushed into the ring so far.
    written: u64,
    left: Vec<f32>,
    right: Vec<f32>,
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
            track: None,
            settings: RenderSettings::default(),
            mutes: Vec::new(),
            audition: None,
            written: 0,
            left: vec![0.0; BLOCK],
            right: vec![0.0; BLOCK],
            load: 0.0,
        }
    }

    fn run(mut self) {
        loop {
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Quit) | Err(mpsc::TryRecvError::Disconnected) => return,
                    Ok(command) => self.handle(command),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }

            self.maintain_output();

            if self.wants_block() {
                self.render_block();
                continue;
            }

            let idle = if self.shared.is_playing() { 2 } else { 15 };
            match self.commands.recv_timeout(Duration::from_millis(idle)) {
                Ok(Command::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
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
        if self.track.is_none() || self.shared.ended.load(Ordering::Relaxed) {
            return false;
        }
        if output.producer.slots() < BLOCK * 2 {
            return false;
        }
        let rate = output.rate as u64;
        let callback = self.shared.callback_frames.load(Ordering::Relaxed) as u64;
        let target = (rate / 20).max(callback * 3).max(BLOCK as u64 * 4);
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
        let Some(track) = self.track.as_mut() else { return };
        track.main.set_interpolation(settings.interpolation);
        track.main.set_stereo_separation(settings.separation);
        track.main.set_volume_ramping(settings.ramping);
        track.main.ctl_set_boolean("render.resampler.emulate_amiga", settings.amiga);
        let repeat = if settings.repeat_track { -1 } else { 0 };
        track.main.set_repeat_count(repeat);
        track.main.set_tempo_factor(settings.tempo);
        track.main.set_pitch_factor(settings.pitch);
        for voice in &mut track.voices {
            voice.module.ctl_set_boolean("render.resampler.emulate_amiga", settings.amiga);
            voice.module.set_repeat_count(repeat);
            voice.module.set_tempo_factor(settings.tempo);
            voice.module.set_pitch_factor(settings.pitch);
        }
    }

    fn apply_mutes(&mut self) {
        let Some(track) = self.track.as_mut() else { return };
        for (channel, mute) in self.mutes.iter().enumerate() {
            track.main.set_channel_mute(channel as i32, *mute);
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Load { track, flush, play } => {
                self.shared.scopes.lock().reset(track.generation, track.channels, &track.voices);
                self.track = Some(track);
                self.mutes.clear();
                self.audition = None;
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
                self.track = None;
                self.shared.playing.store(false, Ordering::Release);
                self.shared.ended.store(false, Ordering::Release);
                self.flush();
                self.shared.scopes.lock().reset(0, 0, &[]);
            }
            Command::Play => {
                if self.shared.ended.load(Ordering::Relaxed) {
                    self.seek(|module| {
                        module.set_position_order_row(0, 0);
                    });
                }
                self.shared.playing.store(true, Ordering::Release);
            }
            Command::Pause => self.shared.playing.store(false, Ordering::Release),
            Command::Stop => {
                self.shared.playing.store(false, Ordering::Release);
                self.seek(|module| {
                    module.set_position_order_row(0, 0);
                });
            }
            Command::SeekSeconds(seconds) => self.seek(|module| {
                module.set_position_seconds(seconds);
            }),
            Command::SeekOrderRow(order, row) => self.seek(|module| {
                module.set_position_order_row(order, row);
            }),
            Command::SetMutes(mutes) => {
                self.mutes = mutes;
                self.apply_mutes();
            }
            Command::SetSettings(settings) => {
                self.settings = settings;
                self.apply_settings();
            }
            Command::SelectSubsong(subsong) => {
                self.seek(|module| {
                    module.select_subsong(subsong);
                    module.set_position_order_row(0, 0);
                });
                // Selecting a subsong resets the repeat count.
                self.apply_settings();
            }
            Command::PlayNote { instrument, note } => {
                if let Some(track) = self.track.as_mut() {
                    if let Some(channel) = self.audition.take() {
                        track.main.stop_note(channel);
                    }
                    self.audition = track.main.play_note(instrument, note, 1.0, 0.5);
                }
            }
            Command::Quit => {}
        }
    }

    /// Applies the same repositioning to the main module and every voice so
    /// that they stay sample-locked.
    fn seek(&mut self, reposition: impl Fn(&mut Module)) {
        let Some(track) = self.track.as_mut() else { return };
        reposition(&mut track.main);
        for voice in &mut track.voices {
            reposition(&mut voice.module);
        }
        self.audition = None;
        self.shared.ended.store(false, Ordering::Release);
        self.flush();
    }

    fn render_block(&mut self) {
        let (Some(track), Some(output)) = (self.track.as_mut(), self.output.as_mut()) else {
            return;
        };
        let rate = output.rate;
        let started = Instant::now();

        let mut snapshot = Snapshot {
            generation: track.generation,
            frame: self.written,
            order: track.main.current_order(),
            pattern: track.main.current_pattern(),
            row: track.main.current_row(),
            speed: track.main.current_speed(),
            tempo: track.main.current_tempo(),
            bpm: track.main.current_bpm(),
            seconds: track.main.position_seconds(),
            playing_channels: 0,
            vu: Vec::new(),
        };

        let frames = track.main.read_stereo(rate, &mut self.left, &mut self.right);
        if frames == 0 {
            self.shared.ended.store(true, Ordering::Release);
            let _ = self.events.unbounded_send(Event::Finished(track.generation));
            return;
        }

        let isolation = track.isolation;
        let channels = track.channels as i32;
        let render_voice = |voice: &mut Voice| {
            if isolation == Isolation::Volume {
                for other in 0..channels {
                    if other as usize != voice.channel {
                        voice.module.set_channel_volume(other, 0.0);
                    }
                }
            }
            let got = voice.module.read_mono(rate, &mut voice.buffer[..frames]);
            voice.buffer[got..frames].fill(0.0);
        };
        if track.voices.len() >= 8 {
            track.voices.par_iter_mut().for_each(render_voice);
        } else {
            track.voices.iter_mut().for_each(render_voice);
        }

        // Safety net: a voice that wandered off (some exotic effect behaving
        // differently when its neighbours are silenced) is snapped back.
        let order = track.main.current_order();
        let row = track.main.current_row();
        for voice in &mut track.voices {
            if voice.module.current_order() != order || voice.module.current_row() != row {
                voice.module.set_position_order_row(order, row);
            }
        }

        snapshot.playing_channels = track.main.current_playing_channels();
        snapshot.vu = (0..channels).map(|channel| track.main.channel_vu(channel)).collect();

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
            &track.voices,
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

        let ratio = started.elapsed().as_secs_f32() / (frames as f32 / rate as f32);
        self.load += (ratio - self.load) * 0.02;
        self.shared.load.store(self.load.to_bits(), Ordering::Relaxed);
    }
}

impl Voice {
    pub(crate) fn samples(&self, frames: usize) -> &[f32] {
        &self.buffer[..frames]
    }
}
