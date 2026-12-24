//! Loading modules: the engine's [`LoadedTrack`] and the interface's
//! [`TrackInfo`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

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

/// Files that are not on a disk this process can see. A browser hands the
/// app a file and never a path, so such files stand in the playlist under
/// made-up paths, and their bytes are here only while somebody is using them
/// (see `lend`).
static HELD: parking_lot::Mutex<BTreeMap<PathBuf, Held>> = parking_lot::Mutex::new(BTreeMap::new());

struct Held {
    size: u64,
    bytes: Option<Weak<[u8]>>,
}

/// Records a file of `size` bytes under a made-up path.
pub fn hold(path: PathBuf, size: u64) {
    HELD.lock().insert(path, Held { size, bytes: None });
}

/// The bytes of a held file, if somebody is using them.
pub fn lent(path: &Path) -> Option<Arc<[u8]>> {
    HELD.lock().get(path)?.bytes.as_ref()?.upgrade()
}

/// Makes a held file's bytes readable for as long as what is returned lives.
pub fn lend(path: &Path, bytes: Vec<u8>) -> Arc<[u8]> {
    let bytes: Arc<[u8]> = bytes.into();
    if let Some(held) = HELD.lock().get_mut(path) {
        held.bytes = Some(Arc::downgrade(&bytes));
    }
    bytes
}

fn is_held(path: &Path) -> bool {
    HELD.lock().contains_key(path)
}

/// The held files under the directory `path`, in the order a walk of a
/// directory on disk would find them.
fn held_under(path: &Path) -> Vec<PathBuf> {
    let held = HELD.lock();
    let after = held.range::<Path, _>((Bound::Excluded(path), Bound::Unbounded));
    let mut under: Vec<PathBuf> =
        after.map(|(file, _)| file).take_while(|file| file.starts_with(path)).cloned().collect();
    under.sort_by_cached_key(|file| {
        file.iter().map(|name| name.to_string_lossy().to_lowercase()).collect::<Vec<_>>()
    });
    under
}

/// Whether `path` is a directory, on disk or among the held files.
pub fn is_dir(path: &Path) -> bool {
    if path.is_dir() {
        return true;
    }
    let held = HELD.lock();
    let mut after = held.range::<Path, _>((Bound::Excluded(path), Bound::Unbounded));
    after.next().is_some_and(|(file, _)| file.starts_with(path))
}

/// A file's contents, from the page if it is held, else from disk.
fn read(path: &Path) -> std::io::Result<Arc<[u8]>> {
    if let Some(held) = HELD.lock().get(path) {
        return held.bytes.as_ref().and_then(Weak::upgrade).ok_or_else(|| std::io::Error::other("the browser did not give it up"));
    }
    std::fs::read(path).map(Into::into)
}

/// The paths that are of the same length as another: the only ones that
/// could be copies.
pub fn same_length(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut lengths: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for path in paths {
        let held = HELD.lock().get(path).map(|held| held.size);
        if let Some(length) = held.or_else(|| std::fs::metadata(path).ok().map(|file| file.len())) {
            lengths.entry(length).or_default().push(path);
        }
    }
    lengths.into_values().filter(|alike| alike.len() > 1).flatten().cloned().collect()
}

/// Whether there is no longer a file to load at `path`.
pub fn is_missing(path: &Path) -> bool {
    !is_held(path) && matches!(path.try_exists(), Ok(false))
}

/// The paths whose contents are the same as an earlier one's: the copies a
/// playlist can do without. Files that cannot be read are never among them.
pub fn duplicates(paths: &[PathBuf]) -> Vec<PathBuf> {
    // Only files of one length need reading. Those are compared in the
    // order they came in, so the first of each set is the one kept.
    let alike: HashSet<PathBuf> = same_length(paths).into_iter().collect();
    let mut seen = HashSet::new();
    let mut copies = Vec::new();
    for path in paths.iter().filter(|path| alike.contains(*path)) {
        if read(path).is_ok_and(|bytes| !seen.insert(bytes)) {
            copies.push(path.clone());
        }
    }
    copies
}

/// A file's song, with the sounds it keeps in another file beside it, if it
/// does.
fn song(path: &Path, data: &[u8]) -> Result<Arc<Song>, piste::LoadError> {
    let mut module = piste::load::load(data)?;
    if module.wants_companion() {
        companions(path).any(|more| read(&more).is_ok_and(|more| module.add_companion(&more)));
    }
    Ok(Song::new(module))
}

/// The samples of the module at `path`, as files. (Read again, as a song that
/// is loaded keeps only what it plays of them.)
pub fn samples(path: &Path) -> Result<Vec<piste::samples::SampleFile>, String> {
    let data = read(path).map_err(|error| format!("could not read file: {error}"))?;
    let module = piste::load::load(&data).map_err(|error| error.to_string())?;
    let samples = piste::samples::export(&module);
    if samples.is_empty() { Err("the module has no samples".into()) } else { Ok(samples) }
}

/// Loads a module from disk.
pub fn load(path: &Path, generation: u64) -> Result<Loaded, String> {
    let data = read(path).map_err(|error| format!("could not read file: {error}"))?;
    let song = song(path, &data).map_err(|error| error.to_string())?;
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
        track: Box::new(LoadedTrack {
            generation,
            stereo: song.has_stereo_samples(),
            player: Player::new(song, 48_000),
            channels: info.channels,
        }),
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
    let song = song(path, &data).ok()?;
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

/// Whether a file is named like a module.
pub fn is_module(path: &Path) -> bool {
    let name = path.file_name().map(|name| name.to_string_lossy().to_ascii_lowercase());
    let Some(name) = name else { return false };
    // Amiga-style names put the format first: `mod.spacedebris`.
    let suffix = path.extension().map(|ext| ext.to_string_lossy().to_ascii_lowercase());
    let prefix = name.split('.').next().unwrap_or("").to_string();
    // (`mod.name.nt` is one's second file.)
    if suffix.as_ref().is_some_and(|suffix| piste::load::COMPANIONS.contains(&suffix.as_str())) {
        return false;
    }
    suffix.is_some_and(|suffix| EXTENSIONS.contains(&suffix.as_str()))
        || (name.contains('.') && EXTENSIONS.contains(&prefix.as_str()))
}

/// The name of a song's file without what says its format: the ending of
/// `song.mod`, the start of `mod.song`.
pub fn stem(path: &Path) -> String {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let known = |part: &str| EXTENSIONS.contains(&part.to_ascii_lowercase().as_str());
    match (name.split_once('.'), name.rsplit_once('.')) {
        (_, Some((stem, suffix))) if known(suffix) && !stem.is_empty() => stem.into(),
        (Some((prefix, rest)), _) if known(prefix) && !rest.is_empty() => rest.into(),
        (_, Some((stem, _))) if !stem.is_empty() => stem.into(),
        _ => name,
    }
}

/// Whether a file is named like the second file of a song, which has some of
/// its sounds: `name.mod.nt`.
pub fn is_companion(path: &Path) -> bool {
    path.extension().is_some_and(|suffix| piste::load::COMPANIONS.iter().any(|other| suffix == *other))
        && is_module(&path.with_extension(""))
}

/// The names such files of a song may have.
pub fn companions(path: &Path) -> impl Iterator<Item = PathBuf> {
    piste::load::COMPANIONS.iter().map(move |suffix| {
        let mut name = path.as_os_str().to_owned();
        name.push(".");
        name.push(suffix);
        name.into()
    })
}

/// What was chosen, less the files that go with a song chosen too: its
/// second file is no song itself.
pub fn without_companions(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let whole = |path: &PathBuf| !(is_companion(path) && paths.contains(&path.with_extension("")));
    paths.iter().filter(|path| whole(path)).cloned().collect()
}

/// How many folders down from the one opened modules are looked for.
pub const MAX_DEPTH: usize = 8;

/// Recursively collects loadable modules from files and folders.
pub fn collect_modules(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(path: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if depth > MAX_DEPTH {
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
                walk(&entry, depth + 1, out);
            } else if is_module(&entry) {
                out.push(entry);
            }
        }
    }

    let mut out = Vec::new();
    for path in &without_companions(paths.to_vec()) {
        if path.is_dir() {
            walk(path, 0, &mut out);
        } else if path.is_file() || is_held(path) {
            // Explicitly chosen files are always tried, whatever their name.
            out.push(path.clone());
        } else {
            // A folder from a browser: only modules were held from it, and
            // what goes with them.
            out.extend(held_under(path).into_iter().filter(|path| !is_companion(path)));
        }
    }
    out
}

#[cfg(test)]
mod duplicate_tests {
    use super::*;

    #[test]
    fn a_song_is_called_what_its_file_is_less_the_format() {
        for (name, wanted) in [
            ("song.mod", "song"), ("mod.axelf", "axelf"), ("MOD.Axel F v1.2", "Axel F v1.2"), ("mod.two.xm", "mod.two"),
            ("a.b.it", "a.b"), ("song", "song"), ("song.zip", "song"), (".it", ".it"), ("mod.", "mod"),
        ] {
            assert_eq!(stem(Path::new(name)), wanted, "{name}");
        }
    }

    #[test]
    fn a_songs_second_file_is_not_a_song() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(without_companions(paths(&["a/x.mod.nt", "a/x.mod", "b.xm"])), paths(&["a/x.mod", "b.xm"]));
        // By itself it was asked for.
        assert_eq!(without_companions(paths(&["a/x.mod.nt"])), paths(&["a/x.mod.nt"]));
    }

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

#[cfg(test)]
mod held_tests {
    use super::*;

    #[test]
    fn a_held_folder_is_walked_like_one_on_disk() {
        let root = Path::new("/held/test-walk/Tunes");
        for name in ["b.mod", "A/z.xm", "a.it", "C/d/e.s3m"] {
            hold(root.join(name), 4);
        }
        hold(Path::new("/held/test-walk/Tunes 2/x.mod").into(), 4);
        assert!(is_dir(root) && !is_dir(&root.join("a.it")));
        let found = collect_modules(&[root.to_path_buf()]);
        assert_eq!(found, ["A/z.xm", "a.it", "b.mod", "C/d/e.s3m"].map(|name| root.join(name)));
    }

    #[test]
    fn held_bytes_are_there_only_while_lent() {
        let path = Path::new("/held/test-lend/a.mod");
        hold(path.into(), 4);
        assert!(read(path).is_err() && !is_missing(path));
        let lease = lend(path, b"song".to_vec());
        assert_eq!(read(path).unwrap(), lease);
        drop(lease);
        assert!(lent(path).is_none() && read(path).is_err());
    }
}
