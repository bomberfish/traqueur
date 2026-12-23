//! Offline rendering to audio files, through `piste::export`: a whole song,
//! some of its channels, or each channel in a file of its own.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub use piste::export::{Encoding, Kind};
use piste::export::Metadata;
use piste::{Player, Song};

use crate::audio::RenderSettings;

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub use native::{new_folder, render, render_all, save_all};
#[cfg(target_family = "wasm")]
pub(crate) mod web;

/// What the interface watches while an export runs.
#[derive(Default)]
pub struct Progress {
    /// The share done, in thousandths.
    pub done: AtomicU32,
    /// Set to stop the export.
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Which channels to export, and whether together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// Whether each channel is wanted.
    pub channels: Vec<bool>,
    /// A file for each of them, rather than one of their mix.
    pub split: bool,
}

/// One file of an export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    /// What to add to the song's name for it: nothing for the whole song.
    pub label: String,
    /// Channels to leave out.
    pub mutes: Vec<bool>,
}

impl Choice {
    /// Every channel that is `used`, in one file.
    pub fn whole(used: &[bool]) -> Choice {
        Choice { channels: used.to_vec(), split: false }
    }

    pub fn count(&self) -> usize {
        self.channels.iter().filter(|wanted| **wanted).count()
    }

    /// The files to make for a song that plays notes on the channels in
    /// `used`.
    pub fn parts(&self, used: &[bool]) -> Vec<Part> {
        let count = self.channels.len();
        let chosen: Vec<usize> = (0..count).filter(|channel| self.channels[*channel]).collect();
        if self.split {
            let digits = count.to_string().len().max(2);
            let part = |&channel: &usize| Part {
                label: format!("channel {:0digits$}", channel + 1),
                mutes: (0..count).map(|other| other != channel).collect(),
            };
            return chosen.iter().map(part).collect();
        }
        // With all it plays on, it is simply the song.
        if used.iter().enumerate().all(|(channel, used)| !used || self.channels.get(channel) == Some(&true)) {
            return vec![Part { label: String::new(), mutes: Vec::new() }];
        }
        let label = format!("{} {}", if chosen.len() == 1 { "channel" } else { "channels" }, ranges(&chosen));
        vec![Part { label, mutes: self.channels.iter().map(|wanted| !wanted).collect() }]
    }
}

/// Channels as people write them, counted from 1: `1-3, 7`.
fn ranges(channels: &[usize]) -> String {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for &channel in channels {
        match runs.last_mut() {
            Some((_, last)) if *last + 1 == channel => *last = channel,
            _ => runs.push((channel, channel)),
        }
    }
    let run = |&(first, last): &(usize, usize)| match last - first {
        0 => format!("{}", first + 1),
        1 => format!("{}, {}", first + 1, last + 1),
        _ => format!("{}-{}", first + 1, last + 1),
    };
    runs.iter().map(run).collect::<Vec<_>>().join(", ")
}

impl Part {
    /// The file's name without its extension, for a song's `stem`.
    pub fn name(&self, stem: &str) -> String {
        if self.label.is_empty() { stem.to_string() } else { format!("{stem} - {}", self.label) }
    }

    /// A player for this part: the song once through, as the window plays
    /// it apart from the channels muted there.
    fn player(&self, song: &std::sync::Arc<Song>, settings: RenderSettings) -> Player {
        let mut player = Player::new(song.clone(), piste::export::RATE);
        settings.apply(&mut player);
        player.set_repeat(false);
        for (channel, muted) in self.mutes.iter().enumerate() {
            player.set_muted(channel, *muted);
        }
        player
    }

    fn metadata(&self, song: &Song) -> Metadata {
        let mut metadata = Metadata::from_song(song);
        metadata.encoder = "traqueur / piste".into();
        if !self.label.is_empty() && !metadata.title.is_empty() {
            metadata.title = format!("{} ({})", metadata.title, self.label);
        }
        metadata
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(channels: &[u8], split: bool) -> Choice {
        Choice { channels: channels.iter().map(|wanted| *wanted != 0).collect(), split }
    }

    #[test]
    fn all_the_channels_in_use_are_the_song() {
        let used = [true, true, false, true];
        let whole = choice(&[1, 1, 0, 1], false).parts(&used);
        assert_eq!(whole, [Part { label: String::new(), mutes: Vec::new() }]);
        assert_eq!(whole[0].name("song"), "song");
        let some = choice(&[1, 1, 0, 0], false).parts(&used);
        assert_eq!(some[0].mutes, [false, false, true, true]);
        assert_eq!(some[0].name("song"), "song - channels 1, 2");
    }

    #[test]
    fn apart_each_channel_has_the_others_muted() {
        let parts = choice(&[1, 0, 1], true).parts(&[true; 3]);
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[1].name("song").as_str(), &parts[1].mutes[..]), ("song - channel 03", &[true, true, false][..]));
    }

    #[test]
    fn channels_are_written_in_ranges() {
        assert_eq!(ranges(&[0, 1, 2, 6]), "1-3, 7");
        assert_eq!(ranges(&[0, 1, 3, 4, 5]), "1, 2, 4-6");
        assert_eq!(ranges(&[4]), "5");
    }
}
