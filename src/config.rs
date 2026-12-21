//! Persistent settings, stored as TOML.
//!
//! Location: `$XDG_CONFIG_HOME/traqueur/config.toml`, falling back to
//! `~/.config/traqueur/config.toml`. Every field has a default, so a partial
//! (or absent) file is fine. The file is rewritten when a setting is changed
//! from the UI. The playlist lives next to it in `session.json`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::audio::{Amiga, Interpolation, RenderSettings};

/// Family name of the bundled font.
pub const BUNDLED_FONT: &str = "Berkeley Mono";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repeat {
    #[default]
    Off,
    /// Loop the playlist.
    All,
    /// Loop the current song seamlessly.
    One,
}

impl Repeat {
    pub fn next(self) -> Repeat {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::All => "all",
            Repeat::One => "one",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// A built-in theme name or one defined under `[themes.<name>]`.
    pub theme: String,
    /// Font family for the whole UI.
    pub font: String,
    pub font_size: f32,
    /// Row height as a multiple of the font size.
    pub line_height: f32,
    /// Base padding in pixels.
    pub padding: f32,
    /// Corner radius in pixels.
    pub radius: f32,
    /// Square window corners (macOS draws them rounded by default).
    pub square_corners: bool,
    /// Playlist pane.
    pub sidebar: bool,
    pub sidebar_width: f32,
    /// Module details pane.
    pub detail: bool,
    pub detail_width: f32,
    /// Per-channel oscilloscopes above the pattern.
    pub scopes: bool,
    /// Share of the centre column given to the oscilloscopes.
    pub scope_share: f32,
    /// Spectrum, master scope and vectorscope in the details pane.
    pub master: bool,
    /// Glide between rows instead of stepping.
    pub smooth_scroll: bool,
    /// Give each channel its own colour instead of the accent.
    pub channel_colours: bool,
    /// Colour the spectrum and level meters by loudness (green, yellow,
    /// red) instead of the accent.
    pub meter_colours: bool,
    /// Row numbers in hexadecimal.
    pub hex_rows: bool,
    /// How much of each pattern cell to show: `auto` (as much as fits),
    /// `full`, `medium`, `compact` or `note`.
    pub columns: String,
    /// Show frames/s in the status bar.
    pub fps_meter: bool,
    /// Draw the default theme's colours in the display's wider gamut
    /// (Display P3) where there is one, rather than within sRGB.
    pub wide_gamut: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig {
            theme: crate::theme::DEFAULT_THEME.into(),
            font: BUNDLED_FONT.into(),
            font_size: 12.0,
            line_height: 1.4,
            padding: 4.0,
            radius: 0.0,
            square_corners: true,
            sidebar: true,
            sidebar_width: 230.0,
            detail: true,
            detail_width: 290.0,
            scopes: true,
            scope_share: 0.34,
            master: true,
            smooth_scroll: true,
            channel_colours: false,
            meter_colours: false,
            hex_rows: false,
            columns: "auto".into(),
            fps_meter: false,
            wide_gamut: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// 0.0..=1.0
    pub volume: f32,
    /// `nearest`, `linear`, `cubic` or `sinc`.
    pub interpolation: Interpolation,
    /// Stereo separation in percent, 0..=200.
    pub separation: u32,
    /// Smooth volume changes over a millisecond or so, to stop clicks.
    pub ramping: bool,
    /// Imitate the oddities of the trackers each format came from. Off
    /// plays every format by the same idealised rules.
    pub quirks: bool,
    /// Play MOD files through an emulation of the Amiga's sound chip:
    /// `a500` (with its fixed low-pass), `a1200` (brighter) or `off`.
    pub amiga: Amiga,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            volume: 1.0,
            interpolation: Interpolation::default(),
            separation: 100,
            ramping: true,
            quirks: true,
            amiga: Amiga::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    /// `off`, `all` or `one`.
    pub repeat: Repeat,
    pub shuffle: bool,
    /// Restore the playlist from the last session.
    pub restore_session: bool,
}

/// The video codec of an exported video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    /// H.264 in MP4: plays everywhere.
    #[default]
    H264,
    /// HEVC (H.265) in MP4: smaller files.
    Hevc,
    /// Apple ProRes 422 in MOV, for editing.
    Prores,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Prores];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "h.264",
            VideoCodec::Hevc => "hevc",
            VideoCodec::Prores => "prores",
        }
    }

    /// The file name extension of the container it goes in.
    pub fn extension(self) -> &'static str {
        match self {
            VideoCodec::H264 | VideoCodec::Hevc => "mp4",
            VideoCodec::Prores => "mov",
        }
    }
}

/// How much of the bit rate an exported video may spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoQuality {
    Low,
    #[default]
    Standard,
    High,
}

impl VideoQuality {
    pub const ALL: [VideoQuality; 3] = [VideoQuality::Low, VideoQuality::Standard, VideoQuality::High];

    pub fn label(self) -> &'static str {
        match self {
            VideoQuality::Low => "low",
            VideoQuality::Standard => "standard",
            VideoQuality::High => "high",
        }
    }
}

/// Options for exporting the oscilloscopes as a video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoConfig {
    /// The `ffmpeg` executable to use. Empty looks next to traqueur, then
    /// on the `PATH`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ffmpeg: String,
    pub width: u32,
    pub height: u32,
    /// Frames per second.
    pub fps: u32,
    pub codec: VideoCodec,
    pub quality: VideoQuality,
}

impl Default for VideoConfig {
    fn default() -> Self {
        VideoConfig {
            ffmpeg: String::new(),
            width: 1920,
            height: 1080,
            fps: 60,
            codec: VideoCodec::default(),
            quality: VideoQuality::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub ui: UiConfig,
    pub audio: AudioConfig,
    pub playback: PlaybackConfig,
    pub video: VideoConfig,
    /// Color overrides applied on top of the selected theme.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub colors: BTreeMap<String, String>,
    /// User-defined themes: `[themes.<name>]` with color slots and an
    /// optional `base` naming a built-in theme to start from.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub themes: BTreeMap<String, BTreeMap<String, String>>,
}

impl Config {
    /// The engine's render settings, given the session's tempo and pitch.
    pub fn render_settings(&self, tempo: f64, pitch: f64) -> RenderSettings {
        RenderSettings {
            interpolation: self.audio.interpolation,
            separation: self.audio.separation.min(200),
            ramping: self.audio.ramping,
            quirks: self.audio.quirks,
            amiga: self.audio.amiga,
            repeat_track: self.playback.repeat == Repeat::One,
            tempo,
            pitch,
        }
    }
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("traqueur")
}

/// Reads a settings file: from disk, or in a browser from the page's own
/// storage, under the file's name.
fn read_text(path: &std::path::Path) -> Option<String> {
    #[cfg(target_family = "wasm")]
    {
        let storage = web_sys::window()?.local_storage().ok()??;
        storage.get_item(&format!("traqueur/{}", path.file_name()?.to_string_lossy())).ok()?
    }
    #[cfg(not(target_family = "wasm"))]
    std::fs::read_to_string(path).ok()
}

/// Writes a settings file where `read_text` will find it.
fn write_text(path: &std::path::Path, text: &str) {
    #[cfg(target_family = "wasm")]
    {
        let storage = web_sys::window().and_then(|window| window.local_storage().ok().flatten());
        if let (Some(storage), Some(name)) = (storage, path.file_name()) {
            let _ = storage.set_item(&format!("traqueur/{}", name.to_string_lossy()), text);
        }
    }
    #[cfg(not(target_family = "wasm"))]
    {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, text);
    }
}

/// A config together with where it lives and what went wrong reading it.
pub struct ConfigFile {
    pub path: PathBuf,
    pub config: Config,
    /// The file could not be read as TOML at all; it is then never
    /// overwritten, so a typo cannot cost the rest of the settings.
    pub error: Option<String>,
    /// Something to tell the user about the file that did not stop it
    /// loading, such as settings that were set aside.
    pub note: Option<String>,
}

/// Reads a config whose TOML is sound but some of whose values are not
/// (a mistyped name, a setting from another version): keeps every setting
/// that makes sense and names the ones it had to leave out. `None` if the
/// text is not TOML at all.
fn lenient(text: &str) -> Option<(Config, Vec<String>)> {
    let table: toml::Table = toml::from_str(text).ok()?;
    let fits = |table: &toml::Table| toml::Value::Table(table.clone()).try_into::<Config>().is_ok();
    let mut kept = toml::Table::new();
    let mut ignored = Vec::new();
    for (section, value) in table {
        match value {
            toml::Value::Table(entries) => {
                kept.insert(section.clone(), toml::Value::Table(toml::Table::new()));
                for (key, entry) in entries {
                    let mut trial = kept.clone();
                    if let Some(toml::Value::Table(target)) = trial.get_mut(&section) {
                        target.insert(key.clone(), entry);
                    }
                    if fits(&trial) {
                        kept = trial;
                    } else {
                        ignored.push(format!("{section}.{key}"));
                    }
                }
            }
            other => {
                let mut trial = kept.clone();
                trial.insert(section.clone(), other);
                if fits(&trial) {
                    kept = trial;
                } else {
                    ignored.push(section);
                }
            }
        }
    }
    let config = toml::Value::Table(kept).try_into::<Config>().ok()?;
    Some((config, ignored))
}

impl ConfigFile {
    pub fn load() -> ConfigFile {
        let path = config_dir().join("config.toml");
        let (config, error) = match read_text(&path) {
            Some(text) => match toml::from_str::<Config>(&text) {
                Ok(config) => (config, None),
                Err(error) => match lenient(&text) {
                    // Values that make no sense are set aside, the rest kept,
                    // and the file can be written again.
                    Some((config, ignored)) => {
                        let note = format!("ignored {} (not understood), using defaults there", ignored.join(", "));
                        return ConfigFile { path, config, error: None, note: Some(note) };
                    }
                    None => (Config::default(), Some(error.message().to_string())),
                },
            },
            None => {
                let mut config = Config::default();
                config.playback.restore_session = true;
                (config, None)
            }
        };
        ConfigFile { path, config, error, note: None }
    }

    /// Writes the config back. A file that failed to parse is left alone so
    /// a typo never costs the user their settings.
    pub fn save(&self) {
        if self.error.is_some() {
            return;
        }
        let Ok(text) = toml::to_string_pretty(&self.config) else { return };
        write_text(&self.path, &text);
    }
}

/// What to bring back on the next launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub playlist: Vec<PathBuf>,
    pub current: Option<usize>,
    /// Modules and folders opened lately, the latest first.
    pub recent: Vec<PathBuf>,
}

/// How many recently opened modules are remembered.
pub const RECENT: usize = 8;

impl Session {
    fn path() -> PathBuf {
        config_dir().join("session.json")
    }

    pub fn load() -> Session {
        // A browser's files do not outlast the page, so there is no
        // playlist to bring back there.
        if cfg!(target_family = "wasm") {
            return Session::default();
        }
        read_text(&Self::path()).and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        if cfg!(target_family = "wasm") {
            return;
        }
        if let Ok(text) = serde_json::to_string(self) {
            write_text(&Self::path(), &text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_make_no_sense_are_set_aside_not_the_rest() {
        let text = "[ui]\ntheme = \"nord\"\n[audio]\nvolume = 0.5\ninterpolation = \"default\"\nramping = -1\n";
        let (config, ignored) = lenient(text).unwrap();
        assert_eq!(config.ui.theme, "nord");
        assert_eq!(config.audio.volume, 0.5);
        assert_eq!(ignored, ["audio.interpolation", "audio.ramping"]);
        assert!(lenient("not = [toml").is_none());
    }

    #[test]
    fn empty_and_partial_files_parse() {
        assert_eq!(toml::from_str::<Config>("").unwrap(), Config::default());
        let config: Config = toml::from_str("[ui]\ntheme = \"nord\"\n[audio]\nseparation = 40").unwrap();
        assert_eq!(config.ui.theme, "nord");
        assert_eq!(config.audio.separation, 40);
        assert_eq!(config.ui.font_size, UiConfig::default().font_size);
    }

    #[test]
    fn round_trips() {
        let mut config = Config::default();
        config.playback.repeat = Repeat::One;
        config.colors.insert("accent".into(), "#ff00ff".into());
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }
}
