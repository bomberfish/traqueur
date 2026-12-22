//! The system's media controls: the media keys, headphone buttons and the
//! "now playing" display (Control Centre on macOS, the transport controls
//! on Windows, MPRIS on Linux desktops, the browser's own in a web page).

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

/// In a browser, the Media Session API: the browser's own media menu, and
/// through it the system's now-playing display and the media keys.
#[cfg(target_family = "wasm")]
mod imp {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use futures::channel::mpsc::{UnboundedReceiver, unbounded};
    use js_sys::{Array, Function, Object, Reflect, Uint8Array};
    use wasm_bindgen::prelude::*;
    use web_sys::{Blob, BlobPropertyBag, Event, HtmlAudioElement, Url};

    // web-sys has these only behind its flag for unstable APIs.
    #[wasm_bindgen]
    extern "C" {
        type MediaSession;
        #[wasm_bindgen(method, setter, js_name = metadata)]
        fn set_metadata(this: &MediaSession, metadata: &JsValue);
        #[wasm_bindgen(method, setter, js_name = playbackState)]
        fn set_playback_state(this: &MediaSession, state: &str);
        #[wasm_bindgen(method, catch, js_name = setPositionState)]
        fn set_position_state(this: &MediaSession, state: &Object) -> Result<(), JsValue>;
        #[wasm_bindgen(method, catch, js_name = setActionHandler)]
        fn set_action_handler(this: &MediaSession, action: &str, handler: &Function) -> Result<(), JsValue>;

        type MediaMetadata;
        #[wasm_bindgen(constructor, catch)]
        fn new(init: &Object) -> Result<MediaMetadata, JsValue>;
    }

    fn object(fields: &[(&str, JsValue)]) -> Object {
        let object = Object::new();
        for (name, value) in fields {
            let _ = Reflect::set(&object, &JsValue::from_str(name), value);
        }
        object
    }

    /// Browsers give the controls to a page only while a media element of it
    /// plays, and the music here comes from none. So one plays along: ten
    /// seconds, as short ones do not count, of the smallest value there is
    /// throughout, as some pass over a silent one. A constant is not heard.
    fn companion() -> Option<HtmlAudioElement> {
        const RATE: u32 = 8000;
        let samples = RATE * 10;
        let mut wav = Vec::with_capacity(44 + samples as usize * 2);
        wav.extend(b"RIFF");
        wav.extend((36 + samples * 2).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend([1, 0, 1, 0]);
        wav.extend(RATE.to_le_bytes());
        wav.extend((RATE * 2).to_le_bytes());
        wav.extend([2, 0, 16, 0]);
        wav.extend(b"data");
        wav.extend((samples * 2).to_le_bytes());
        wav.extend((0..samples).flat_map(|_| 1i16.to_le_bytes()));
        let kind = BlobPropertyBag::new();
        kind.set_type("audio/wav");
        let parts = Array::of1(&Uint8Array::from(wav.as_slice()));
        let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &kind).ok()?;
        let audio = HtmlAudioElement::new_with_src(&Url::create_object_url_with_blob(&blob).ok()?).ok()?;
        audio.set_loop(true);
        Some(audio)
    }

    fn start(audio: &HtmlAudioElement) {
        if let Ok(promise) = audio.play() {
            // Refused until the page has been clicked or typed in: `new` has
            // it tried again then.
            wasm_bindgen_futures::spawn_local(async move {
                let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
            });
        }
    }

    pub struct Media {
        session: MediaSession,
        audio: HtmlAudioElement,
        /// Whether `audio` should be playing.
        wanted: Rc<Cell<bool>>,
        shown: Option<NowPlaying>,
    }

    impl Media {
        /// `None` in a browser without the API.
        pub fn new(_window: &gpui::Window) -> Option<(Media, UnboundedReceiver<Request>)> {
            let window = web_sys::window()?;
            let session = Reflect::get(&window.navigator(), &"mediaSession".into()).ok()?;
            if session.is_undefined() || session.is_null() {
                return None;
            }
            let session: MediaSession = session.unchecked_into();
            let audio = companion()?;
            let (sender, receiver) = unbounded();
            // Not the skips of some seconds: where there is room for only one
            // pair of buttons, they would take the place of next and previous.
            for action in ["play", "pause", "stop", "nexttrack", "previoustrack", "seekto"] {
                let sender = sender.clone();
                let handler = Closure::<dyn FnMut(JsValue)>::new(move |details: JsValue| {
                    let request = match action {
                        "play" => Request::Play,
                        "pause" => Request::Pause,
                        "stop" => Request::Stop,
                        "nexttrack" => Request::Next,
                        "previoustrack" => Request::Previous,
                        _ => {
                            let to = Reflect::get(&details, &"seekTime".into()).ok().and_then(|to| to.as_f64());
                            let Some(to) = to else { return };
                            Request::SeekTo(to)
                        }
                    };
                    let _ = sender.unbounded_send(request);
                });
                // An error is an action this browser does not know.
                let _ = session.set_action_handler(action, handler.as_ref().unchecked_ref());
                handler.forget();
            }

            let wanted = Rc::new(Cell::new(false));
            let again = {
                let (audio, wanted) = (audio.clone(), wanted.clone());
                Closure::<dyn FnMut(Event)>::new(move |_| {
                    if wanted.get() && audio.paused() {
                        start(&audio);
                    }
                })
            };
            for event in ["pointerup", "keydown"] {
                let _ = window.add_event_listener_with_callback_and_bool(event, again.as_ref().unchecked_ref(), true);
            }
            again.forget();
            Some((Media { session, audio, wanted, shown: None }, receiver))
        }

        /// Shows a song, or none.
        pub fn show(&mut self, song: Option<&NowPlaying>) {
            if self.shown.as_ref() == song {
                return;
            }
            self.shown = song.cloned();
            let Some(song) = song else {
                self.wanted.set(false);
                let _ = self.audio.pause();
                self.session.set_metadata(&JsValue::NULL);
                self.session.set_playback_state("none");
                return;
            };
            let metadata = MediaMetadata::new(&object(&[
                ("title", song.title.as_str().into()),
                ("artist", song.artist.as_str().into()),
                ("album", song.album.as_str().into()),
            ]));
            if let Ok(metadata) = metadata {
                self.session.set_metadata(&metadata);
            }
        }

        /// Says whether the song is playing and where it is. The browser runs
        /// its own clock from here, so this is only needed on changes.
        pub fn playback(&mut self, playing: bool, seconds: f64) {
            self.wanted.set(playing);
            if !playing {
                let _ = self.audio.pause();
            } else if self.audio.paused() {
                start(&self.audio);
            }
            self.session.set_playback_state(if playing { "playing" } else { "paused" });
            let duration = self.shown.as_ref().map_or(0.0, |song| song.duration);
            if duration > 0.0 {
                // A position past the end is an error.
                let _ = self.session.set_position_state(&object(&[
                    ("duration", duration.into()),
                    ("position", seconds.clamp(0.0, duration).into()),
                ]));
            }
        }
    }
}

pub use imp::Media;
