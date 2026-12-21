//! Offline rendering to an audio file, through `piste::export`.

use std::sync::atomic::{AtomicBool, AtomicU32};

/// What the interface watches while an export runs.
#[derive(Default)]
pub struct Progress {
    /// The share done, in thousandths.
    pub done: AtomicU32,
    /// Set to stop the export.
    pub cancel: AtomicBool,
}

#[cfg(not(target_family = "wasm"))]
pub use native::*;

/// The encoders are not built for the browser, where there is no file to
/// write anyway.
#[cfg(not(target_family = "wasm"))]
mod native {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use piste::Song;
    pub use piste::export::{Encoding, Kind};

    use super::Progress;
    use crate::audio::RenderSettings;

    /// Renders the song to `path` with the playback settings given, the song
    /// played once through. Returns the length in seconds.
    pub fn render(
        song: &Arc<Song>,
        path: &Path,
        settings: RenderSettings,
        encoding: Encoding,
        progress: &Progress,
    ) -> Result<f64, String> {
        use piste::export::Metadata;
        let mut player = piste::Player::new(song.clone(), piste::export::RATE);
        settings.apply(&mut player);
        player.set_repeat(false);
        let mut metadata = Metadata::from_song(song);
        metadata.encoder = "traqueur / piste".into();
        piste::export::export(
            &mut player,
            path,
            &encoding,
            &metadata,
            &mut |done| progress.done.store((done * 1000.0) as u32, Ordering::Relaxed),
            &progress.cancel,
        )
        .map_err(|error| error.to_string())
    }
}
