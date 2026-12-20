//! Persistent settings, stored as TOML.
//!
//! Location: `$XDG_CONFIG_HOME/traqueur/config.toml`, falling back to
//! `~/.config/traqueur/config.toml`. Every field has a default, so a partial
//! (or absent) file is fine. The file is rewritten when a setting is changed
//! from the UI. The playlist lives next to it in `session.json`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::audio::RenderSettings;
use crate::mpt::Interpolation;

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
    /// Row numbers in hexadecimal.
    pub hex_rows: bool,
    /// How much of each pattern cell to show: `auto` (as much as fits),
    /// `full`, `medium`, `compact` or `note`.
    pub columns: String,
    /// Show frames/s in the status bar.
    pub fps_meter: bool,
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
            hex_rows: false,
            columns: "auto".into(),
            fps_meter: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    /// 0.0..=1.0
    pub volume: f32,
    /// `default`, `nearest`, `linear`, `cubic` or `sinc`.
    pub interpolation: Interpolation,
    /// Stereo separation in percent, 0..=200.
    pub separation: i32,
    /// Volume ramping strength: -1 (automatic) or 0..=10.
    pub ramping: i32,
    /// Emulate the Amiga's sound chip for MOD files.
    pub amiga: bool,
    /// Load an isolated copy of the module per channel to drive the
    /// per-channel oscilloscopes. Costs memory and a little CPU.
    pub channel_scopes: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        AudioConfig {
            volume: 1.0,
            interpolation: Interpolation::Default,
            separation: 100,
            ramping: -1,
            amiga: true,
            channel_scopes: true,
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

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub ui: UiConfig,
    pub audio: AudioConfig,
    pub playback: PlaybackConfig,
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
            separation: self.audio.separation.clamp(0, 200),
            ramping: self.audio.ramping.clamp(-1, 10),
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

/// A config together with where it lives and what went wrong reading it.
pub struct ConfigFile {
    pub path: PathBuf,
    pub config: Config,
    pub error: Option<String>,
}

impl ConfigFile {
    pub fn load() -> ConfigFile {
        let path = config_dir().join("config.toml");
        let (config, error) = match std::fs::read_to_string(&path) {
            Ok(text) => match toml::from_str::<Config>(&text) {
                Ok(config) => (config, None),
                Err(error) => (Config::default(), Some(error.message().to_string())),
            },
            Err(_) => {
                let mut config = Config::default();
                config.playback.restore_session = true;
                (config, None)
            }
        };
        ConfigFile { path, config, error }
    }

    /// Writes the config back. A file that failed to parse is left alone so
    /// a typo never costs the user their settings.
    pub fn save(&self) {
        if self.error.is_some() {
            return;
        }
        let Ok(text) = toml::to_string_pretty(&self.config) else { return };
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&self.path, text);
    }
}

/// What to bring back on the next launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub playlist: Vec<PathBuf>,
    pub current: Option<usize>,
}

impl Session {
    fn path() -> PathBuf {
        config_dir().join("session.json")
    }

    pub fn load() -> Session {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
