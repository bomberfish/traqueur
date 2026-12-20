//! Loading modules: builds the engine's [`LoadedTrack`] and the UI-facing
//! [`TrackInfo`] (metadata plus lazily formatted pattern data).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use rayon::prelude::*;

use crate::audio::{Isolation, LoadedTrack, Voice};
use crate::mpt::{CELL_WIDTH, Interpolation, Module};

/// Upper bound on the memory spent on per-channel scope voices, estimated
/// as file size times voice count.
const VOICE_BUDGET_BYTES: u64 = 768 * 1024 * 1024;
const MAX_VOICES: usize = 64;

/// One formatted pattern cell.
#[derive(Clone, Copy)]
pub struct Cell {
    /// `"C-5 01v64 A0F"`
    pub text: [u8; CELL_WIDTH],
    /// libopenmpt highlight class per character (`n`, `i`, `u`, `v`, `e`, `f`, `m`, `.`, ` `).
    pub class: [u8; CELL_WIDTH],
    /// One-based instrument number, 0 if the cell has none.
    pub instrument: u8,
    /// True when the cell triggers a note.
    pub note: bool,
}

pub struct PatternData {
    pub rows: usize,
    pub channels: usize,
    pub rows_per_beat: usize,
    pub rows_per_measure: usize,
    cells: Vec<Cell>,
}

impl PatternData {
    #[inline]
    pub fn cell(&self, row: usize, channel: usize) -> &Cell {
        &self.cells[row * self.channels + channel]
    }
}

struct PatternSource {
    module: Module,
    cache: HashMap<i32, Arc<PatternData>>,
}

pub struct TrackInfo {
    pub generation: u64,
    pub path: PathBuf,
    pub file_name: String,
    pub file_size: u64,
    pub title: String,
    pub artist: String,
    pub format: String,
    pub format_long: String,
    pub tracker: String,
    pub container: String,
    pub date: String,
    pub message: String,
    pub warnings: String,
    pub duration: f64,
    pub channels: usize,
    /// Pattern index for each order.
    pub orders: Vec<i32>,
    /// Row count of each pattern.
    pub pattern_rows: Vec<i32>,
    pub instruments: Vec<String>,
    pub samples: Vec<String>,
    pub channel_names: Vec<String>,
    pub subsongs: Vec<String>,
    /// Length of each subsong in seconds.
    pub subsong_durations: Vec<f64>,
    /// Which channels have an oscilloscope voice.
    pub voiced: Vec<bool>,
    /// Why per-channel scopes are unavailable, if they are.
    pub scope_note: Option<String>,
    /// The raw file, kept for exporting and the waveform overview.
    pub data: Arc<Vec<u8>>,
    patterns: Mutex<PatternSource>,
}

impl TrackInfo {
    /// The best human-readable name for this track.
    pub fn display_title(&self) -> &str {
        let title = self.title.trim();
        if title.is_empty() { &self.file_name } else { title }
    }

    pub fn order_pattern(&self, order: i32) -> Option<i32> {
        usize::try_from(order).ok().and_then(|order| self.orders.get(order)).copied()
    }

    pub fn rows_in_pattern(&self, pattern: i32) -> usize {
        usize::try_from(pattern)
            .ok()
            .and_then(|pattern| self.pattern_rows.get(pattern))
            .map_or(0, |rows| (*rows).max(0) as usize)
    }

    /// Returns formatted pattern data, formatting it on first use.
    pub fn pattern(&self, pattern: i32) -> Option<Arc<PatternData>> {
        if pattern < 0 || pattern as usize >= self.pattern_rows.len() {
            return None;
        }
        let mut source = self.patterns.lock();
        if let Some(data) = source.cache.get(&pattern) {
            return Some(data.clone());
        }
        let data = Arc::new(format_pattern(&source.module, pattern, self.channels));
        source.cache.insert(pattern, data.clone());
        Some(data)
    }

    /// Formats every pattern in play order so that the UI never has to wait.
    pub fn prewarm(self: &Arc<Self>) {
        let info = self.clone();
        std::thread::Builder::new()
            .name("traqueur-patterns".into())
            .spawn(move || {
                let mut seen = Vec::new();
                for pattern in info.orders.iter().copied() {
                    if !seen.contains(&pattern) {
                        seen.push(pattern);
                        info.pattern(pattern);
                    }
                    // Stop early if the UI has moved on to another track.
                    if Arc::strong_count(&info) == 1 {
                        break;
                    }
                }
            })
            .ok();
    }
}

fn format_pattern(module: &Module, pattern: i32, channels: usize) -> PatternData {
    let rows = module.pattern_num_rows(pattern).max(0) as usize;
    let mut cells = Vec::with_capacity(rows * channels);
    for row in 0..rows {
        for channel in 0..channels {
            let (text, class) = module.format_cell(pattern, row as i32, channel as i32);
            let mut cell = Cell {
                text: [b' '; CELL_WIDTH],
                class: [b' '; CELL_WIDTH],
                instrument: module.pattern_command(pattern, row as i32, channel as i32, 1),
                note: false,
            };
            for (slot, byte) in cell.text.iter_mut().zip(text.bytes()) {
                *slot = if byte.is_ascii_graphic() { byte } else { b' ' };
            }
            for (slot, byte) in cell.class.iter_mut().zip(class.bytes()) {
                *slot = byte;
            }
            cell.note = cell.class[0] == b'n';
            cells.push(cell);
        }
    }
    PatternData {
        rows,
        channels,
        rows_per_beat: module.pattern_rows_per_beat(pattern).max(0) as usize,
        rows_per_measure: module.pattern_rows_per_measure(pattern).max(0) as usize,
        cells,
    }
}

/// Channels that trigger at least one note anywhere in the order list.
fn used_channels(module: &Module, orders: &[i32], channels: usize) -> Vec<bool> {
    let mut used = vec![false; channels];
    let mut seen = Vec::new();
    for pattern in orders.iter().copied() {
        if seen.contains(&pattern) {
            continue;
        }
        seen.push(pattern);
        let rows = module.pattern_num_rows(pattern);
        for channel in 0..channels {
            if used[channel] {
                continue;
            }
            used[channel] =
                (0..rows).any(|row| module.pattern_command(pattern, row, channel as i32, 0) != 0);
        }
        if used.iter().all(|used| *used) {
            break;
        }
    }
    used
}

fn names(count: i32, name: impl Fn(i32) -> String) -> Vec<String> {
    (0..count.max(0)).map(|index| sanitize(&name(index))).collect()
}

/// Drops control characters and trailing padding from module text.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn sanitize_multiline(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .lines()
        .map(sanitize)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

pub struct Loaded {
    pub track: Box<LoadedTrack>,
    pub info: Arc<TrackInfo>,
}

/// Loads a module from disk. With `scopes`, also loads one isolated voice
/// per used channel to drive the per-channel oscilloscopes.
pub fn load(path: &Path, generation: u64, scopes: bool) -> Result<Loaded, String> {
    let data = std::fs::read(path).map_err(|error| format!("could not read file: {error}"))?;
    let data = Arc::new(data);
    let file_name = path
        .file_name()
        .map(|name| sanitize(&name.to_string_lossy()))
        .unwrap_or_default();

    let main = Module::load(&data, &[])?;
    // A second, sample-less instance answers pattern queries from the UI
    // thread without contending with the render thread.
    let info_module = Module::load(&data, &[("load.skip_samples", "1"), ("load.skip_plugins", "1")])?;

    let channels = main.num_channels().max(0) as usize;
    let orders: Vec<i32> = (0..main.num_orders()).map(|order| main.order_pattern(order)).collect();
    let pattern_rows: Vec<i32> =
        (0..main.num_patterns()).map(|pattern| main.pattern_num_rows(pattern)).collect();
    let format = main.metadata("type").to_ascii_uppercase();
    let isolation = if format == "S3M" { Isolation::Volume } else { Isolation::Mute };

    let mut voiced = vec![false; channels];
    let mut scope_note = None;
    let mut voices = Vec::new();
    if scopes && channels > 0 {
        let used = used_channels(&info_module, &orders, channels);
        let wanted: Vec<usize> = (0..channels).filter(|channel| used[*channel]).collect();
        let estimate = data.len() as u64 * wanted.len() as u64;
        if wanted.len() > MAX_VOICES {
            scope_note = Some(format!("{} channels is too many for per-channel scopes", wanted.len()));
        } else if estimate > VOICE_BUDGET_BYTES {
            scope_note = Some("module is too large for per-channel scopes".to_string());
        } else {
            let loaded: Vec<Option<Voice>> = wanted
                .par_iter()
                .map(|&channel| {
                    let mut module = Module::load(&data, &[("load.skip_plugins", "0")]).ok()?;
                    module.set_interpolation(Interpolation::Linear);
                    if isolation == Isolation::Mute {
                        // Never unmute: channels the file itself mutes must
                        // stay muted or the voice would play different data.
                        for other in 0..channels {
                            if other != channel {
                                module.set_channel_mute(other as i32, true);
                            }
                        }
                    }
                    Some(Voice::new(channel, module))
                })
                .collect();
            for voice in loaded.into_iter().flatten() {
                voiced[voice.channel] = true;
                voices.push(voice);
            }
        }
    }

    // Measure each subsong on a throwaway instance so the selection of the
    // modules that play and answer queries is left alone.
    let mut subsong_durations = Vec::new();
    if main.num_subsongs() > 1 {
        if let Ok(mut scratch) =
            Module::load(&data, &[("load.skip_samples", "1"), ("load.skip_plugins", "1")])
        {
            for subsong in 0..main.num_subsongs() {
                scratch.select_subsong(subsong);
                subsong_durations.push(scratch.duration());
            }
        }
    }

    let info = TrackInfo {
        generation,
        path: path.to_path_buf(),
        file_name,
        file_size: data.len() as u64,
        title: sanitize(&main.metadata("title")),
        artist: sanitize(&main.metadata("artist")),
        format,
        format_long: sanitize(&main.metadata("type_long")),
        tracker: sanitize(&main.metadata("tracker")),
        container: sanitize(&main.metadata("container_long")),
        date: sanitize(&main.metadata("date")),
        message: sanitize_multiline(&main.metadata("message_raw")),
        warnings: sanitize_multiline(&main.metadata("warnings")),
        duration: main.duration(),
        channels,
        orders,
        pattern_rows,
        instruments: names(main.num_instruments(), |index| main.instrument_name(index)),
        samples: names(main.num_samples(), |index| main.sample_name(index)),
        channel_names: names(channels as i32, |index| main.channel_name(index)),
        subsongs: names(main.num_subsongs(), |index| main.subsong_name(index)),
        subsong_durations,
        voiced,
        scope_note,
        data,
        patterns: Mutex::new(PatternSource { module: info_module, cache: HashMap::new() }),
    };

    Ok(Loaded {
        track: Box::new(LoadedTrack { generation, main, voices, isolation, channels }),
        info: Arc::new(info),
    })
}

/// Lightweight metadata for playlist rows.
#[derive(Clone, Debug)]
pub struct Probe {
    pub title: String,
    pub format: String,
    pub duration: f64,
    pub channels: usize,
}

/// Reads just enough of a module to describe it in the playlist.
pub fn probe(path: &Path) -> Option<Probe> {
    let data = std::fs::read(path).ok()?;
    let module = Module::load(&data, &[("load.skip_samples", "1"), ("load.skip_plugins", "1")]).ok()?;
    Some(Probe {
        title: sanitize(&module.metadata("title")),
        format: module.metadata("type").to_ascii_uppercase(),
        duration: module.duration(),
        channels: module.num_channels().max(0) as usize,
    })
}

/// A min/max amplitude envelope of the whole song, for the seek bar.
pub fn overview(data: &[u8], buckets: usize) -> Option<Vec<[f32; 2]>> {
    const RATE: u32 = 11_025;
    let mut module = Module::load(data, &[("load.skip_plugins", "1")]).ok()?;
    module.set_interpolation(Interpolation::Nearest);
    module.set_repeat_count(0);
    let duration = module.duration().clamp(0.0, 3600.0);
    if duration <= 0.0 || buckets == 0 {
        return None;
    }
    let total = (duration * RATE as f64) as usize;
    let per_bucket = (total / buckets).max(1);
    let mut envelope = Vec::with_capacity(buckets);
    let mut block = vec![0.0f32; per_bucket];
    for _ in 0..buckets {
        let frames = module.read_mono(RATE, &mut block);
        if frames == 0 {
            envelope.push([0.0, 0.0]);
            continue;
        }
        let (mut low, mut high) = (0.0f32, 0.0f32);
        for sample in &block[..frames] {
            low = low.min(*sample);
            high = high.max(*sample);
        }
        envelope.push([low, high]);
    }
    let peak = envelope.iter().fold(1e-6f32, |peak, [low, high]| peak.max(-low).max(*high));
    for bucket in &mut envelope {
        bucket[0] /= peak;
        bucket[1] /= peak;
    }
    Some(envelope)
}

/// Recursively collects loadable modules from files and folders.
pub fn collect_modules(paths: &[PathBuf]) -> Vec<PathBuf> {
    let extensions = crate::mpt::supported_extensions();
    let supported = |path: &Path| {
        let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
        let Some(name) = name else { return false };
        // Amiga-style names put the format first: `mod.spacedebris`.
        let suffix = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
        let prefix = name.split('.').next().unwrap_or("").to_string();
        suffix.is_some_and(|suffix| extensions.contains(&suffix))
            || (name.contains('.') && extensions.contains(&prefix))
    };

    fn walk(path: &Path, depth: usize, supported: &dyn Fn(&Path) -> bool, out: &mut Vec<PathBuf>) {
        if depth > 8 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(path) else { return };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        entries.sort_by_key(|path| path.to_string_lossy().to_lowercase());
        for entry in entries {
            let hidden = entry
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'));
            if hidden {
                continue;
            }
            if entry.is_dir() {
                walk(&entry, depth + 1, supported, out);
            } else if supported(&entry) {
                out.push(entry);
            }
        }
    }

    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            walk(path, 0, &supported, &mut out);
        } else if path.is_file() {
            // Explicitly chosen files are always tried, whatever their name.
            out.push(path.clone());
        }
    }
    out
}
