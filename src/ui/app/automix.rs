//! Automix: getting the next song in the playlist ready to mix into, and
//! moving on to it when the engine hands over.
//!
//! As soon as a song is playing, the next one in playlist order is loaded,
//! both are read for tempo and key (off the interface's thread, and only
//! once a song), and the engine is given the song and the plan for mixing
//! into it. The engine starts the transition when the time comes; at the
//! crossfade's midpoint it says so, and the playlist, the now-playing
//! display and the media controls move on.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

use super::*;
use crate::automix::{Analysis, Plan, analyse};

/// Songs read for automix, by path and output rate.
type Analyses = Arc<Mutex<HashMap<(PathBuf, u32), Arc<Analysis>>>>;

#[derive(Default)]
pub(super) struct Automix {
    analyses: Analyses,
    /// What should be queued: after the song with this generation, the
    /// entry with this path, mixed over this many bars.
    wanted: Option<(u64, PathBuf, u32)>,
    /// The generation of the song being got ready.
    request: Option<u64>,
    /// Songs given to the engine to mix into, until it takes one up.
    pending: Vec<Pending>,
}

struct Pending {
    generation: u64,
    index: usize,
    info: Arc<TrackInfo>,
}

/// A song's analysis, read once.
fn analysis(analyses: &Analyses, path: &Path, song: &Arc<piste::Song>, rate: u32) -> Arc<Analysis> {
    let key = (path.to_path_buf(), rate);
    if let Some(found) = analyses.lock().get(&key) {
        return found.clone();
    }
    let found = Arc::new(analyse(song, rate));
    log::info!("automix: {} reads as {}", path.display(), found.summary());
    analyses.lock().insert(key, found.clone());
    found
}

impl Traqueur {
    /// The entry to mix into after the current song, if automix applies:
    /// one asked to play next, or the next in playlist order (round again when the playlist repeats),
    /// not while shuffling or repeating one song.
    fn automix_target(&self) -> Option<(u64, usize, PathBuf, u32)> {
        let playback = &self.cfg.config.playback;
        if !playback.automix || playback.shuffle || playback.repeat == Repeat::One || self.loading {
            return None;
        }
        let track = self.track.as_ref()?;
        let current = self.current?;
        let next = if let Some(queued) = self.queued() {
            queued
        } else if current + 1 < self.playlist.len() {
            current + 1
        } else if playback.repeat == Repeat::All && !self.playlist.is_empty() {
            0
        } else {
            return None;
        };
        let entry = self.playlist.get(next).filter(|entry| !entry.failed)?;
        let bars = playback.automix_bars.clamp(*crate::config::AUTOMIX_BARS.start(), *crate::config::AUTOMIX_BARS.end());
        Some((track.generation, next, entry.path.clone(), bars))
    }

    /// Brings what the engine has queued in line with the playlist and the
    /// settings: call after anything that might change what comes next.
    pub(super) fn refresh_automix(&mut self, cx: &mut Context<Self>) {
        let target = self.automix_target();
        let wanted = target.as_ref().map(|(follows, _, path, bars)| (*follows, path.clone(), *bars));
        if wanted == self.automix.wanted {
            return;
        }
        if self.automix.wanted.take().is_some() {
            self.engine.send(Command::Dequeue);
        }
        self.automix.request = None;
        let Some((follows, index, path, bars)) = target else { return };
        let Some(track) = self.track.as_ref() else { return };
        self.automix.wanted = wanted;

        // A generation of its own, as any song loaded has. (Nothing else is
        // loading: see `automix_target`.)
        self.generation += 1;
        let generation = self.generation;
        self.automix.request = Some(generation);
        let (analyses, rate) = (self.automix.analyses.clone(), self.shared.rate());
        let (playing, song) = (track.path.clone(), track.song.clone());
        cx.spawn(async move |this, cx| {
            #[cfg(target_family = "wasm")]
            let _bytes = crate::web::fetch(&path).await;
            let ready = cx
                .background_executor()
                .spawn(async move {
                    let outgoing = analysis(&analyses, &playing, &song, rate);
                    let loaded = track::load(&path, generation).ok()?;
                    let incoming = analysis(&analyses, &path, &loaded.info.song, rate);
                    let plan = Plan::new(&outgoing, &incoming, bars)?;
                    log::info!(
                        "automix: {} bars from {:.1} s, {}x beats, tempo meeting at {:.3}, {:+} semitones, gain {:.2}",
                        plan.bars,
                        plan.start,
                        plan.beat_ratio,
                        plan.meet,
                        plan.shift,
                        plan.level
                    );
                    Some((loaded, plan))
                })
                .await;
            this.update(cx, |this, _| {
                if this.automix.request != Some(generation) {
                    return;
                }
                this.automix.request = None;
                let Some((loaded, plan)) = ready else { return };
                this.engine.send(Command::Queue { follows, track: loaded.track, plan });
                this.automix.pending.retain(|pending| pending.generation > follows);
                this.automix.pending.push(Pending { generation, index, info: loaded.info });
            })
            .ok();
        })
        .detach();
    }

    /// Calls off what automix had got ready: the song playing is being
    /// replaced by hand. (What it has begun to mix into still may take over
    /// before the replacement has loaded, or if that fails.)
    pub(super) fn reset_automix(&mut self) {
        if self.automix.wanted.take().is_some() {
            self.engine.send(Command::Dequeue);
        }
        self.automix.request = None;
    }

    /// The engine has dropped every song it had, for another.
    pub(super) fn automix_replaced(&mut self) {
        self.automix.pending.clear();
    }

    /// The engine has mixed into a queued song and handed over to it.
    pub(super) fn automix_advanced(&mut self, generation: u64, cx: &mut Context<Self>) {
        let Some(at) = self.automix.pending.iter().position(|pending| pending.generation == generation) else {
            return;
        };
        let pending = self.automix.pending.swap_remove(at);
        self.automix.pending.clear();
        self.automix.wanted = None;
        // The entry may have moved since.
        let index = if self.playlist.get(pending.index).is_some_and(|entry| entry.path == pending.info.path) {
            Some(pending.index)
        } else {
            self.playlist.iter().position(|entry| entry.path == pending.info.path)
        };
        if let Some(index) = index {
            self.up_next.retain(|next| *next != pending.info.path);
            self.current = Some(index);
            self.history.push(index);
            if self.history.len() > 512 {
                self.history.remove(0);
            }
            self.scroll_to_entry(index, ScrollStrategy::Center);
            self.save_session();
        }
        self.adopt(generation, index, pending.info, cx);
        self.refresh_automix(cx);
    }
}
