//! traqueur: a tracker module player.

use std::path::PathBuf;

use traqueur::config::ConfigFile;

fn main() {
    let cfg = ConfigFile::load();
    // Modules and folders named on the command line open at launch.
    let paths: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    traqueur::launch::run(gpui_platform::application(), cfg, paths);
}
