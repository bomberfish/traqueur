//! Loading modules: the engine's [`LoadedTrack`] and the interface's
//! [`TrackInfo`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use piste::module::Module;
use piste::text::{CELL_WIDTH, format_cell};
use piste::{Interpolation, Player, Song};

use crate::audio::LoadedTrack;

/// One formatted pattern cell.
#[derive(Clone, Copy)]
pub struct Cell {
    /// `"C-5 01v64 A0F"`
    pub text: [u8; CELL_WIDTH],
    /// What each character is (see [`piste::text::Class`]), as its byte.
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

pub struct TrackInfo {
    pub generation: u64,
    pub path: PathBuf,
    pub file_name: String,
    pub file_size: u64,
    pub title: String,
    /// Short format name: `IT`, `XM`.
    pub format: String,
    pub format_long: String,
    pub tracker: String,
    pub message: String,
    pub warnings: String,
    pub duration: f64,
    pub channels: usize,
    /// Pattern index for each order; -1 for markers.
    pub orders: Vec<i32>,
    /// Row count of each pattern.
    pub pattern_rows: Vec<i32>,
    pub instruments: Vec<String>,
    pub samples: Vec<String>,
    /// Which channels play any notes; the rest get no oscilloscope.
    pub used: Vec<bool>,
    pub song: Arc<Song>,
    /// Patterns formatted for display, filled in as they are first shown.
    patterns: Mutex<HashMap<i32, Arc<PatternData>>>,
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
        let module = &self.song.module;
        let source = module.patterns.get(usize::try_from(pattern).ok()?)?;
        let mut cache = self.patterns.lock();
        if let Some(data) = cache.get(&pattern) {
            return Some(data.clone());
        }
        let cells = source
            .cells
            .iter()
            .map(|cell| {
                let (text, class) = format_cell(module.format, cell);
                Cell {
                    text,
                    class: class.map(|class| class as u8),
                    instrument: cell.instrument,
                    note: (1..=120).contains(&cell.note),
                }
            })
            .collect();
        let data = Arc::new(PatternData {
            rows: source.rows,
            channels: module.channels,
            rows_per_beat: module.rows_per_beat as usize,
            rows_per_measure: module.rows_per_measure as usize,
            cells,
        });
        cache.insert(pattern, data.clone());
        Some(data)
    }
}

/// Channels that trigger at least one note anywhere in the song.
fn used_channels(module: &Module) -> Vec<bool> {
    let mut used = vec![false; module.channels];
    for pattern in &module.patterns {
        for (index, cell) in pattern.cells.iter().enumerate() {
            if (1..=120).contains(&cell.note) {
                used[index % module.channels] = true;
            }
        }
    }
    used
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

fn short_format(module: &Module) -> String {
    module.type_name.to_ascii_uppercase()
}

pub struct Loaded {
    pub track: Box<LoadedTrack>,
    pub info: Arc<TrackInfo>,
}

/// Files that exist only in memory. A browser hands the app a file's bytes
/// and never a path, so such files stand in the playlist under made-up
/// paths and are read from here.
static HELD: parking_lot::Mutex<std::collections::BTreeMap<PathBuf, Arc<[u8]>>> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

/// Keeps a file's bytes in memory and returns the path it will answer to.
pub fn hold(name: &str, bytes: Vec<u8>) -> PathBuf {
    let mut held = HELD.lock();
    // A folder per file, so two files of one name stay apart.
    let name = Path::new(name).file_name().map_or_else(|| "module".into(), |name| name.to_os_string());
    let path = Path::new("/held").join(held.len().to_string()).join(name);
    held.insert(path.clone(), bytes.into());
    path
}

fn is_held(path: &Path) -> bool {
    HELD.lock().contains_key(path)
}

/// A file's contents, from memory if it is held there, else from disk.
fn read(path: &Path) -> std::io::Result<Arc<[u8]>> {
    if let Some(bytes) = HELD.lock().get(path) {
        return Ok(bytes.clone());
    }
    std::fs::read(path).map(Into::into)
}

/// Whether there is no longer a file to load at `path`.
pub fn is_missing(path: &Path) -> bool {
    !is_held(path) && matches!(path.try_exists(), Ok(false))
}

/// The paths whose contents are the same as an earlier one's: the copies a
/// playlist can do without. Files that cannot be read are never among them.
pub fn duplicates(paths: &[PathBuf]) -> Vec<PathBuf> {
    // Only files of one length need reading.
    let mut lengths: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for path in paths {
        let held = HELD.lock().get(path).map(|bytes| bytes.len() as u64);
        if let Some(length) = held.or_else(|| std::fs::metadata(path).ok().map(|file| file.len())) {
            lengths.entry(length).or_default().push(path);
        }
    }
    let mut copies = Vec::new();
    for alike in lengths.into_values().filter(|alike| alike.len() > 1) {
        let mut seen = std::collections::HashSet::new();
        for path in alike {
            if read(path).is_ok_and(|bytes| !seen.insert(bytes)) {
                copies.push(path.clone());
            }
        }
    }
    copies
}

/// Loads a module from disk.
pub fn load(path: &Path, generation: u64) -> Result<Loaded, String> {
    let data = read(path).map_err(|error| format!("could not read file: {error}"))?;
    let song = Song::load(&data).map_err(|error| error.to_string())?;
    let module = &song.module;
    let file_name = path
        .file_name()
        .map(|name| sanitize(&name.to_string_lossy()))
        .unwrap_or_default();

    let orders = module
        .orders
        .iter()
        .map(|pattern| if (*pattern as usize) < module.patterns.len() { *pattern as i32 } else { -1 })
        .collect();
    let info = TrackInfo {
        generation,
        path: path.to_path_buf(),
        file_name,
        file_size: data.len() as u64,
        title: sanitize(&module.title),
        format: short_format(module),
        format_long: sanitize(&module.format_name),
        tracker: sanitize(&module.tracker),
        message: sanitize_multiline(&module.message),
        warnings: module.warnings.join("\n"),
        duration: song.duration(),
        channels: module.channels,
        orders,
        pattern_rows: module.patterns.iter().map(|pattern| pattern.rows as i32).collect(),
        instruments: module.instruments.iter().map(|instrument| sanitize(&instrument.name)).collect(),
        samples: module.samples.iter().map(|sample| sanitize(&sample.name)).collect(),
        used: used_channels(module),
        song: song.clone(),
        patterns: Mutex::new(HashMap::new()),
    };

    Ok(Loaded {
        track: Box::new(LoadedTrack { generation, player: Player::new(song, 48_000), channels: info.channels }),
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

/// Reads a module to describe it in the playlist.
pub fn probe(path: &Path) -> Option<Probe> {
    let data = read(path).ok()?;
    let song = Song::load(&data).ok()?;
    Some(Probe {
        title: sanitize(&song.module.title),
        format: short_format(&song.module),
        duration: song.duration(),
        channels: song.module.channels,
    })
}

/// A min/max amplitude envelope of the whole song, for the seek bar.
pub fn overview(song: &Arc<Song>, buckets: usize) -> Option<Vec<[f32; 2]>> {
    const RATE: u32 = 11_025;
    let duration = song.duration().clamp(0.0, 3600.0);
    if duration <= 0.0 || buckets == 0 {
        return None;
    }
    let mut player = Player::new(song.clone(), RATE);
    player.set_interpolation(Interpolation::Nearest);
    player.set_ramping(false);
    let total = (duration * RATE as f64) as usize;
    let per_bucket = (total / buckets).max(1);
    let mut envelope = Vec::with_capacity(buckets);
    let mut left = vec![0.0f32; per_bucket];
    let mut right = vec![0.0f32; per_bucket];
    for _ in 0..buckets {
        let frames = player.render(&mut left, &mut right, None);
        let (mut low, mut high) = (0.0f32, 0.0f32);
        for (left, right) in left[..frames].iter().zip(&right[..frames]) {
            let sample = (left + right) * 0.5;
            low = low.min(sample);
            high = high.max(sample);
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

/// File extensions of the formats piste plays.
pub const EXTENSIONS: &[&str] = piste::EXTENSIONS;

/// Recursively collects loadable modules from files and folders.
pub fn collect_modules(paths: &[PathBuf]) -> Vec<PathBuf> {
    let supported = |path: &Path| {
        let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
        let Some(name) = name else { return false };
        // Amiga-style names put the format first: `mod.spacedebris`.
        let suffix = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
        let prefix = name.split('.').next().unwrap_or("").to_string();
        suffix.is_some_and(|suffix| EXTENSIONS.contains(&suffix.as_str()))
            || (name.contains('.') && EXTENSIONS.contains(&prefix.as_str()))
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
        } else if path.is_file() || is_held(path) {
            // Explicitly chosen files are always tried, whatever their name.
            out.push(path.clone());
        }
    }
    out
}

#[cfg(test)]
mod duplicate_tests {
    use super::*;

    #[test]
    fn copies_and_missing_files_are_found_by_content() {
        let folder = std::env::temp_dir().join(format!("traqueur-duplicates-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |name: &str, contents: &str| {
            let path = folder.join(name);
            std::fs::write(&path, contents).unwrap();
            path
        };
        let paths = [file("a", "song"), file("b", "tune"), file("c", "song"), folder.join("gone")];
        assert_eq!(duplicates(&paths), [paths[2].clone()]);
        assert!(is_missing(&paths[3]) && !is_missing(&paths[0]));
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
