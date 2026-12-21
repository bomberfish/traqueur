//! The system's media controls: the media keys, headphone buttons and the
//! "now playing" display (Control Centre on macOS, the transport controls
//! on Windows, MPRIS on Linux desktops).

/// What the system asks of the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    Toggle,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Go to this many seconds into the song.
    SeekTo(f64),
    /// Move this many seconds, forwards or back.
    SeekBy(f64),
    /// Bring the window forward.
    Raise,
}

/// What the player tells the system about the song.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowPlaying {
    pub title: String,
    /// The tracker, standing in for an artist.
    pub artist: String,
    /// The format, standing in for an album.
    pub album: String,
    pub duration: f64,
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    use super::*;
    use std::time::Duration;
    use futures::channel::mpsc::{UnboundedReceiver, unbounded};
    use souvlaki::{
        MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig, SeekDirection,
    };

    pub struct Media {
        controls: MediaControls,
        shown: Option<NowPlaying>,
    }

    impl Media {
        /// Connects to the system's media controls for `window`. `None` where
        /// the platform has none or refuses.
        pub fn new(window: &gpui::Window) -> Option<(Media, UnboundedReceiver<Request>)> {
            let hwnd = window_handle(window);
            let config = PlatformConfig { display_name: "traqueur", dbus_name: "traqueur", hwnd };
            let mut controls = MediaControls::new(config).ok()?;
            let (sender, receiver) = unbounded();
            controls
                .attach(move |event| {
                    let request = match event {
                        MediaControlEvent::Toggle => Request::Toggle,
                        MediaControlEvent::Play => Request::Play,
                        MediaControlEvent::Pause => Request::Pause,
                        MediaControlEvent::Stop => Request::Stop,
                        MediaControlEvent::Next => Request::Next,
                        MediaControlEvent::Previous => Request::Previous,
                        MediaControlEvent::SetPosition(MediaPosition(at)) => Request::SeekTo(at.as_secs_f64()),
                        MediaControlEvent::SeekBy(direction, by) => Request::SeekBy(match direction {
                            SeekDirection::Forward => by.as_secs_f64(),
                            SeekDirection::Backward => -by.as_secs_f64(),
                        }),
                        MediaControlEvent::Seek(SeekDirection::Forward) => Request::SeekBy(5.0),
                        MediaControlEvent::Seek(SeekDirection::Backward) => Request::SeekBy(-5.0),
                        MediaControlEvent::Raise => Request::Raise,
                        _ => return,
                    };
                    let _ = sender.unbounded_send(request);
                })
                .ok()?;
            Some((Media { controls, shown: None }, receiver))
        }

        /// Shows a song, or none.
        pub fn show(&mut self, song: Option<&NowPlaying>) {
            if self.shown.as_ref() == song {
                return;
            }
            self.shown = song.cloned();
            match song {
                Some(song) => {
                    let _ = self.controls.set_metadata(MediaMetadata {
                        title: Some(&song.title),
                        artist: (!song.artist.is_empty()).then_some(song.artist.as_str()),
                        album: (!song.album.is_empty()).then_some(song.album.as_str()),
                        duration: (song.duration > 0.0).then(|| Duration::from_secs_f64(song.duration)),
                        cover_url: None,
                    });
                }
                None => {
                    let _ = self.controls.set_metadata(MediaMetadata::default());
                    let _ = self.controls.set_playback(MediaPlayback::Stopped);
                }
            }
        }

        /// Says whether the song is playing and where it is. The system runs
        /// its own clock from here, so this is only needed on changes.
        pub fn playback(&mut self, playing: bool, seconds: f64) {
            let progress = Some(MediaPosition(Duration::from_secs_f64(seconds.max(0.0))));
            let _ = self.controls.set_playback(if playing {
                MediaPlayback::Playing { progress }
            } else {
                MediaPlayback::Paused { progress }
            });
        }
    }

    #[cfg(target_os = "windows")]
    fn window_handle(window: &gpui::Window) -> Option<*mut std::ffi::c_void> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut std::ffi::c_void),
            _ => None,
        }
    }

    #[cfg(not(target_os = "windows"))]
    fn window_handle(_window: &gpui::Window) -> Option<*mut std::ffi::c_void> {
        None
    }
}

/// In a browser the page has no say over the system's media controls.
#[cfg(target_family = "wasm")]
mod imp {
    use super::*;
    use futures::channel::mpsc::UnboundedReceiver;

    pub struct Media;

    impl Media {
        pub fn new(_window: &gpui::Window) -> Option<(Media, UnboundedReceiver<Request>)> {
            None
        }
        pub fn show(&mut self, _song: Option<&NowPlaying>) {}
        pub fn playback(&mut self, _playing: bool, _seconds: f64) {}
    }
}

pub use imp::Media;
