//! Exporting to files on disk.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use piste::Song;

use super::{Encoding, Part, Progress};
use crate::audio::RenderSettings;

/// Renders a part of the song to `path` with the playback settings given,
/// the song played once through. Returns the length in seconds.
pub fn render(
    song: &Arc<Song>,
    part: &Part,
    path: &Path,
    settings: RenderSettings,
    encoding: Encoding,
    progress: &Progress,
) -> Result<f64, String> {
    piste::export::export(
        &mut part.player(song, settings),
        path,
        &encoding,
        &part.metadata(song),
        &mut |done| progress.done.store((done * 1000.0) as u32, Ordering::Relaxed),
        &progress.cancel,
    )
    .map_err(|error| error.to_string())
}

/// Renders several parts to files in `folder`, named after `stem`, a few at
/// a time. If one fails, or the export is stopped, none are kept.
pub fn render_all(
    song: &Arc<Song>,
    parts: &[Part],
    folder: &Path,
    stem: &str,
    settings: RenderSettings,
    encoding: Encoding,
    progress: &Progress,
) -> Result<f64, String> {
    let paths: Vec<PathBuf> =
        parts.iter().map(|part| folder.join(format!("{}.{}", part.name(stem), encoding.extension()))).collect();
    let shares: Vec<AtomicU32> = parts.iter().map(|_| AtomicU32::new(0)).collect();
    let next = AtomicUsize::new(0);
    let result = Mutex::new(Ok(0.0f64));
    // Leave the machine half its cores: a song may be playing.
    let workers = std::thread::available_parallelism().map_or(2, |cores| cores.get() / 2).clamp(1, parts.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(part) = parts.get(index) else { break };
                    let mut report = |done: f32| {
                        shares[index].store((done * 1000.0) as u32, Ordering::Relaxed);
                        let sum: u32 = shares.iter().map(|share| share.load(Ordering::Relaxed)).sum();
                        progress.done.store(sum / parts.len() as u32, Ordering::Relaxed);
                    };
                    let made = piste::export::export(
                        &mut part.player(song, settings),
                        &paths[index],
                        &encoding,
                        &part.metadata(song),
                        &mut report,
                        &progress.cancel,
                    );
                    let mut result = result.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    match made {
                        Ok(seconds) => *result = result.clone().map(|longest| longest.max(seconds)),
                        Err(error) => {
                            // The first failure is the one to tell of; the
                            // rest stop.
                            if result.is_ok() {
                                *result = Err(error.to_string());
                            }
                            progress.cancel.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
            });
        }
    });
    let result = result.into_inner().unwrap_or_else(|poisoned| poisoned.into_inner());
    if result.is_err() {
        for path in &paths {
            let _ = std::fs::remove_file(path);
        }
        // Only if there is nothing else in it.
        let _ = std::fs::remove_dir(folder);
    }
    result
}

/// Makes a folder of this name in `parent`, or of the first name after it
/// that is free, so that nothing is ever written over.
pub fn new_folder(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let mut number = 1;
    loop {
        let folder = parent.join(if number == 1 { name.to_string() } else { format!("{name} {number}") });
        match std::fs::create_dir(&folder) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && number < 1000 => number += 1,
            made => return made.map(|()| folder),
        }
    }
}

/// Writes files to a new folder called `name` in `parent`, and returns that.
/// If one fails, none are kept.
pub fn save_all(parent: &Path, name: &str, files: &[piste::samples::SampleFile]) -> io::Result<PathBuf> {
    let folder = new_folder(parent, name)?;
    for (index, file) in files.iter().enumerate() {
        if let Err(error) = std::fs::write(folder.join(&file.name), &file.bytes) {
            for file in &files[..=index] {
                let _ = std::fs::remove_file(folder.join(&file.name));
            }
            let _ = std::fs::remove_dir(&folder);
            return Err(error);
        }
    }
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_in_a_folder_of_their_own() {
        let parent = std::env::temp_dir().join(format!("traqueur-save-{}", std::process::id()));
        std::fs::create_dir_all(&parent).unwrap();
        let file = |name: &str| piste::samples::SampleFile { name: name.into(), bytes: vec![1, 2] };
        let first = save_all(&parent, "song samples", &[file("01 a.wav"), file("02.wav")]).unwrap();
        assert_eq!(std::fs::read(first.join("02.wav")).unwrap(), [1, 2]);
        // A second time goes beside it, and one that fails leaves nothing.
        let second = save_all(&parent, "song samples", &[file("01 a.wav")]).unwrap();
        assert_eq!(second, parent.join("song samples 2"));
        assert!(save_all(&parent, "bad", &[file("01.wav"), file("no/folder.wav")]).is_err());
        assert!(!parent.join("bad").exists());
        std::fs::remove_dir_all(&parent).unwrap();
    }
}
