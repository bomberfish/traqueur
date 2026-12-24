//! Persistent settings, stored as TOML.
//!
//! Location: `$XDG_CONFIG_HOME/traqueur/config.toml`, falling back to
//! `~/.config/traqueur/config.toml`. Every field has a default, so a partial
//! (or absent) file is fine. The file is rewritten when a setting is changed
//! from the UI. The playlist lives next to it in `session.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audio::{Amiga, Interpolation, RenderSettings};
use crate::playlist;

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

/// Who draws the right-click menus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContextMenus {
    /// The system's own, where it has them (macOS and Windows).
    #[default]
    Platform,
    /// Drawn in the window, in the theme's colours.
    Gpui,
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
    /// Their left and right apart, in modules with stereo samples.
    pub stereo_scopes: bool,
    /// Width of the lines all the scopes draw, in pixels.
    pub trace_width: f32,
    /// How much the waves are smoothed for drawing, in percent.
    pub trace_smoothing: u32,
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
    /// Right-click menus: `platform` or `gpui`.
    pub context_menus: ContextMenus,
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
            stereo_scopes: false,
            trace_width: 1.25,
            trace_smoothing: 0,
            scope_share: 0.34,
            master: true,
            smooth_scroll: true,
            channel_colours: false,
            meter_colours: false,
            hex_rows: false,
            columns: "auto".into(),
            fps_meter: false,
            wide_gamut: true,
            context_menus: ContextMenus::default(),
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
    /// Mix songs from the trackers written for a Sound Blaster in its eight
    /// bits, as they did, with the roughness that gives. Only with the
    /// `authentic` interpolation.
    pub sound_blaster: bool,
    /// Take the treble off MultiTracker's songs, as a Sound Blaster Pro did;
    /// with `authentic` interpolation.
    pub sound_blaster_pro_filter: bool,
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
            sound_blaster: true,
            sound_blaster_pro_filter: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    /// `off`, `all` or `one`.
    pub repeat: Repeat,
    pub shuffle: bool,
    /// Restore the playlist from the last session.
    pub restore_session: bool,
    /// Mix each song into the next in the playlist as it ends, matching
    /// their tempo and key, rather than playing one after the other.
    pub automix: bool,
    /// How long an automix transition lasts, in bars.
    pub automix_bars: u32,
}

/// The shortest and longest automix transitions, in bars.
pub const AUTOMIX_BARS: std::ops::RangeInclusive<u32> = 2..=32;

impl Default for PlaybackConfig {
    fn default() -> Self {
        PlaybackConfig {
            repeat: Repeat::default(),
            shuffle: false,
            restore_session: true,
            automix: false,
            automix_bars: 8,
        }
    }
}

/// The video codec of an exported video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    /// H.264, which plays everywhere.
    #[default]
    H264,
    /// HEVC (H.265): smaller files.
    Hevc,
    Vp8,
    Vp9,
    Av1,
    /// ProRes 422, for editing: large files.
    Prores,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 6] = [
        VideoCodec::H264,
        VideoCodec::Hevc,
        VideoCodec::Vp8,
        VideoCodec::Vp9,
        VideoCodec::Av1,
        VideoCodec::Prores,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::H264 => "h.264",
            VideoCodec::Hevc => "hevc",
            VideoCodec::Vp8 => "vp8",
            VideoCodec::Vp9 => "vp9",
            VideoCodec::Av1 => "av1",
            VideoCodec::Prores => "prores",
        }
    }

    /// The codecs to choose from here. ProRes is for Macs: their programs
    /// are what it is for. VP8 does not go in the MP4 a browser makes.
    pub fn offered() -> impl Iterator<Item = VideoCodec> {
        VideoCodec::ALL.into_iter().filter(|codec| match codec {
            VideoCodec::Prores => cfg!(target_os = "macos"),
            VideoCodec::Vp8 => !cfg!(target_family = "wasm"),
            _ => true,
        })
    }

    /// The least and most that a constant rate factor can be.
    pub fn crf_range(self) -> (u32, u32) {
        match self {
            VideoCodec::Vp8 => (4, 63),
            VideoCodec::Vp9 | VideoCodec::Av1 => (0, 63),
            _ => (0, 51),
        }
    }
}

/// The kind of file an exported video goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoFormat {
    #[default]
    Mp4,
    /// QuickTime, which programs for editing prefer.
    Mov,
    /// Matroska.
    Mkv,
    WebM,
}

impl VideoFormat {
    pub const ALL: [VideoFormat; 4] = [VideoFormat::Mp4, VideoFormat::Mov, VideoFormat::Mkv, VideoFormat::WebM];

    pub fn label(self) -> &'static str {
        self.extension()
    }

    pub fn extension(self) -> &'static str {
        match self {
            VideoFormat::Mp4 => "mp4",
            VideoFormat::Mov => "mov",
            VideoFormat::Mkv => "mkv",
            VideoFormat::WebM => "webm",
        }
    }

    pub fn of_extension(extension: &str) -> Option<VideoFormat> {
        VideoFormat::ALL.into_iter().find(|format| format.extension().eq_ignore_ascii_case(extension))
    }

    /// Whether a file of this kind may hold the codec.
    pub fn takes(self, codec: VideoCodec) -> bool {
        use VideoCodec::*;
        match self {
            VideoFormat::Mp4 => !matches!(codec, Prores | Vp8),
            VideoFormat::Mov => matches!(codec, H264 | Hevc | Prores),
            VideoFormat::Mkv => true,
            VideoFormat::WebM => matches!(codec, Vp8 | Vp9 | Av1),
        }
    }
}

/// The kinds of file an export can make.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Wav,
    Flac,
    Mp3,
    /// AAC in an .m4a file.
    Aac,
    /// Ogg Vorbis.
    Vorbis,
    Opus,
}

impl ExportFormat {
    pub const ALL: [ExportFormat; 6] = [
        ExportFormat::Wav,
        ExportFormat::Flac,
        ExportFormat::Mp3,
        ExportFormat::Aac,
        ExportFormat::Vorbis,
        ExportFormat::Opus,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ExportFormat::Wav => "wav",
            ExportFormat::Flac => "flac",
            ExportFormat::Mp3 => "mp3",
            ExportFormat::Aac => "aac",
            ExportFormat::Vorbis => "vorbis",
            ExportFormat::Opus => "opus",
        }
    }

    /// The file extension the save dialog suggests.
    pub fn extension(self) -> &'static str {
        match self {
            ExportFormat::Wav => "wav",
            ExportFormat::Flac => "flac",
            ExportFormat::Mp3 => "mp3",
            ExportFormat::Aac => "m4a",
            ExportFormat::Vorbis => "ogg",
            ExportFormat::Opus => "opus",
        }
    }
}

/// How good an exported video is to look.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoQuality {
    Low,
    #[default]
    Standard,
    High,
    /// As [`VideoConfig::rate`] and what goes with it say.
    Custom,
}

impl VideoQuality {
    pub const ALL: [VideoQuality; 4] =
        [VideoQuality::Low, VideoQuality::Standard, VideoQuality::High, VideoQuality::Custom];

    pub fn label(self) -> &'static str {
        match self {
            VideoQuality::Low => "low",
            VideoQuality::Standard => "standard",
            VideoQuality::High => "high",
            VideoQuality::Custom => "custom",
        }
    }
}

/// What a video of custom quality holds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoRate {
    /// The same bit rate throughout.
    Cbr,
    /// A bit rate on the whole.
    #[default]
    Vbr,
    /// A quality, whatever the bit rate (a constant rate factor).
    Crf,
}

impl VideoRate {
    pub const ALL: [VideoRate; 3] = [VideoRate::Cbr, VideoRate::Vbr, VideoRate::Crf];

    pub fn label(self) -> &'static str {
        match self {
            VideoRate::Cbr => "cbr",
            VideoRate::Vbr => "vbr",
            VideoRate::Crf => "crf",
        }
    }
}

/// How long an encoder in software takes over its work, by the names x264
/// and x265 have for it. The others' numbers are matched to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoPreset {
    UltraFast,
    SuperFast,
    VeryFast,
    Faster,
    Fast,
    #[default]
    Medium,
    Slow,
    Slower,
    VerySlow,
}

impl VideoPreset {
    pub const ALL: [VideoPreset; 9] = [
        VideoPreset::UltraFast,
        VideoPreset::SuperFast,
        VideoPreset::VeryFast,
        VideoPreset::Faster,
        VideoPreset::Fast,
        VideoPreset::Medium,
        VideoPreset::Slow,
        VideoPreset::Slower,
        VideoPreset::VerySlow,
    ];

    pub fn label(self) -> &'static str {
        match self {
            VideoPreset::UltraFast => "ultrafast",
            VideoPreset::SuperFast => "superfast",
            VideoPreset::VeryFast => "veryfast",
            VideoPreset::Faster => "faster",
            VideoPreset::Fast => "fast",
            VideoPreset::Medium => "medium",
            VideoPreset::Slow => "slow",
            VideoPreset::Slower => "slower",
            VideoPreset::VerySlow => "veryslow",
        }
    }
}

/// The shape of a video's picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoShape {
    /// 4:3.
    Classic,
    /// 16:9.
    Wide,
    /// 9:16, for telephones.
    Tall,
}

impl VideoShape {
    pub const ALL: [VideoShape; 3] = [VideoShape::Classic, VideoShape::Wide, VideoShape::Tall];

    pub fn label(self) -> &'static str {
        match self {
            VideoShape::Classic => "4:3",
            VideoShape::Wide => "16:9",
            VideoShape::Tall => "9:16",
        }
    }

    /// The width and height of a picture whose shorter side is so long.
    /// Codecs want even numbers.
    pub fn size(self, short: u32) -> (u32, u32) {
        let wide = (short * 16).div_ceil(9).next_multiple_of(2);
        match self {
            VideoShape::Classic => ((short * 4 / 3).next_multiple_of(2), short),
            VideoShape::Wide => (wide, short),
            VideoShape::Tall => (short, wide),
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
    pub format: VideoFormat,
    pub codec: VideoCodec,
    /// Encode on the graphics chip where it can.
    pub hardware: bool,
    /// How long an encoder in software may take over it.
    pub preset: VideoPreset,
    pub quality: VideoQuality,
    /// Custom quality: `cbr`, `vbr` or `crf`.
    pub rate: VideoRate,
    /// Custom quality, `cbr` and `vbr`: kbit/s.
    pub kbps: u32,
    /// Custom quality, `crf`: from 0, the best, to 51, or 63 for VP8, VP9
    /// and AV1.
    pub crf: u32,
}

/// The least and most of a custom bit rate, in kbit/s.
pub const VIDEO_KBPS: (u32, u32) = (250, 100_000);

impl VideoConfig {
    /// The kind of file to make: the one chosen if it takes the codec, else
    /// the most usual that does.
    pub fn container(&self) -> VideoFormat {
        if cfg!(target_family = "wasm") {
            // All that a browser makes.
            return VideoFormat::Mp4;
        }
        let usual = if self.codec == VideoCodec::Vp8 { VideoFormat::WebM } else { VideoFormat::Mp4 };
        [self.format, usual, VideoFormat::Mov].into_iter().find(|format| format.takes(self.codec)).unwrap_or(VideoFormat::Mkv)
    }

    /// The quality to encode with. ProRes knows no rates.
    pub fn quality(&self) -> VideoQuality {
        match self.quality {
            VideoQuality::Custom if self.codec == VideoCodec::Prores => VideoQuality::Standard,
            quality => quality,
        }
    }

    /// The rate factor asked for, within what the codec knows.
    pub fn crf(&self) -> u32 {
        let (least, most) = self.codec.crf_range();
        self.crf.clamp(least, most)
    }

    /// The picture's shape, if it is one of those to choose from.
    pub fn shape(&self) -> Option<VideoShape> {
        VideoShape::ALL.into_iter().find(|shape| shape.size(self.width.min(self.height)) == (self.width, self.height))
    }
}

impl Default for VideoConfig {
    fn default() -> Self {
        VideoConfig {
            ffmpeg: String::new(),
            width: 1440,
            height: 1080,
            fps: 60,
            format: VideoFormat::default(),
            codec: VideoCodec::default(),
            hardware: true,
            preset: VideoPreset::default(),
            quality: VideoQuality::default(),
            rate: VideoRate::default(),
            kbps: 10_000,
            crf: 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportConfig {
    /// The format the save dialog suggests: `wav`, `flac`, `mp3`, `aac`,
    /// `vorbis` or `opus`. Typing a name with another of their extensions
    /// (.wav .flac .mp3 .m4a .ogg .opus) exports that format instead.
    pub format: ExportFormat,
    /// WAV and FLAC: 16 (dithered) or 24 bits.
    pub bits: u32,
    /// FLAC: 0 (fastest) to 8 (smallest); all lossless.
    pub flac_level: u8,
    /// MP3: `v0` (best) to `v9` for LAME's variable bitrate, or a constant
    /// bitrate in kbit/s such as `320`.
    pub mp3: String,
    /// AAC: kbit/s.
    pub aac_kbps: u32,
    /// Ogg Vorbis: quality from -2 to 10.
    pub vorbis_quality: f32,
    /// Opus: kbit/s.
    pub opus_kbps: u32,
}

impl Default for ExportConfig {
    fn default() -> Self {
        ExportConfig {
            format: ExportFormat::Wav,
            bits: 16,
            flac_level: 5,
            mp3: "v0".into(),
            aac_kbps: 256,
            vorbis_quality: 6.0,
            opus_kbps: 160,
        }
    }
}

impl ExportConfig {
    /// The encoding for a file name: its extension picks the format, the
    /// settings above its quality. A name with no known extension gets the
    /// default format, and its extension added.
    pub fn encoding_for(&self, path: &std::path::Path) -> (std::path::PathBuf, crate::export::Encoding) {
        use crate::export::Kind;
        match Kind::from_path(path) {
            Some(kind) => (path.to_path_buf(), self.encoding(kind)),
            None => {
                let mut name = path.as_os_str().to_owned();
                name.push(".");
                name.push(self.format.extension());
                let kind = Self::kind(self.format);
                (name.into(), self.encoding(kind))
            }
        }
    }

    pub fn kind(format: ExportFormat) -> crate::export::Kind {
        use crate::export::Kind;
        match format {
            ExportFormat::Wav => Kind::Wav,
            ExportFormat::Flac => Kind::Flac,
            ExportFormat::Mp3 => Kind::Mp3,
            ExportFormat::Aac => Kind::Aac,
            ExportFormat::Vorbis => Kind::Vorbis,
            ExportFormat::Opus => Kind::Opus,
        }
    }

    /// A kind of file with the quality set here.
    pub fn encoding(&self, kind: crate::export::Kind) -> crate::export::Encoding {
        use piste::export::{Aac, Depth, Encoding, Flac, Kind, Mp3, Opus, Vorbis, Wav};
        let depth = if self.bits >= 24 { Depth::TwentyFour } else { Depth::Sixteen };
        match kind {
            Kind::Wav => Encoding::Wav(Wav { depth }),
            Kind::Flac => Encoding::Flac(Flac { depth, level: self.flac_level.min(8) }),
            Kind::Mp3 => {
                let text = self.mp3.trim().to_ascii_lowercase();
                let quality = match (text.strip_prefix('v'), text.trim_end_matches('k').parse::<u32>()) {
                    (Some(level), _) => level.parse().map(|level: u8| Mp3::Vbr(level.min(9))).unwrap_or_default(),
                    (None, Ok(kbps)) => Mp3::Cbr(kbps),
                    _ => Mp3::default(),
                };
                Encoding::Mp3(quality)
            }
            Kind::Aac => Encoding::Aac(Aac::Bitrate(self.aac_kbps.clamp(32, 512))),
            Kind::Vorbis => Encoding::Vorbis(Vorbis { quality: self.vorbis_quality.clamp(-2.0, 10.0) }),
            Kind::Opus => Encoding::Opus(Opus { bitrate: self.opus_kbps.clamp(6, 510) }),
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
    pub export: ExportConfig,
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
            sound_blaster: self.audio.sound_blaster,
            sound_blaster_pro_filter: self.audio.sound_blaster_pro_filter,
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
        // Written beside it and then put in its place: a file half written
        // would read as no settings, or no playlist.
        let written = piste::export::Unfinished::new(path).and_then(|file| {
            std::fs::write(file.path(), text)?;
            file.keep()
        });
        if let Err(error) = written {
            log::warn!("could not write {}: {error}", path.display());
        }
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
    /// When the file was last changed, as of reading or writing it.
    seen: Option<crate::time::SystemTime>,
}

/// When a file was last changed, if it is there. (What a browser keeps only
/// the page changes.)
fn modified(path: &Path) -> Option<crate::time::SystemTime> {
    #[cfg(target_family = "wasm")]
    {
        let _ = path;
        None
    }
    #[cfg(not(target_family = "wasm"))]
    std::fs::metadata(path).and_then(|file| file.modified()).ok()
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
        let seen = modified(&path);
        let (config, error) = match read_text(&path) {
            Some(text) => match toml::from_str::<Config>(&text) {
                Ok(config) => (config, None),
                Err(error) => match lenient(&text) {
                    // Values that make no sense are set aside, the rest kept,
                    // and the file can be written again.
                    Some((config, ignored)) => {
                        let note = format!("ignored {} (not understood), using defaults there", ignored.join(", "));
                        return ConfigFile { seen, path, config, error: None, note: Some(note) };
                    }
                    None => (Config::default(), Some(error.message().to_string())),
                },
            },
            // (There, but not to be read as text.)
            None if path.exists() => (Config::default(), Some("could not be read".to_string())),
            None => (Config::default(), None),
        };
        ConfigFile { seen, path, config, error, note: None }
    }

    /// Whether something else has written the file since it was last read or
    /// written here.
    pub fn changed_outside(&self) -> bool {
        let now = modified(&self.path);
        now.is_some() && now != self.seen
    }

    /// Reads the file again. One that cannot be made sense of changes
    /// nothing, but is left alone until it can.
    pub fn reread(&mut self) {
        let read = ConfigFile::load();
        let config = if read.error.is_some() { std::mem::take(&mut self.config) } else { read.config };
        *self = ConfigFile { config, ..read };
    }

    /// Writes the config back. A file that failed to parse is left alone so
    /// a typo never costs the user their settings, and so is one changed by
    /// hand and not read again yet.
    pub fn save(&mut self) {
        if self.error.is_some() || self.changed_outside() {
            return;
        }
        let Ok(text) = toml::to_string_pretty(&self.config) else { return };
        write_text(&self.path, &text);
        self.seen = modified(&self.path);
    }
}

/// What to bring back on the next launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    #[serde(with = "paths")]
    pub playlist: Vec<PathBuf>,
    /// The folder of each entry of `playlist`, in step with it. Apart from
    /// it so that older builds still read the list.
    pub folders: Vec<String>,
    /// The folders shown closed.
    pub collapsed: Vec<String>,
    pub current: Option<usize>,
    /// Modules and folders opened lately, the latest first.
    #[serde(with = "paths")]
    pub recent: Vec<PathBuf>,
}

/// Whether an entry of the last playlist is worth bringing back: its file is
/// there, or its folder is gone with it, as from a disk that is not plugged
/// in now.
pub fn may_come_back(path: &Path) -> bool {
    path.is_file() || path.parent().is_some_and(|folder| !folder.exists())
}

/// Paths as text, but for those that are not: old collections have names in
/// other encodings, which are kept as numbers.
mod paths {
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Kept {
        Text(String),
        /// Bytes, or in Windows UTF-16.
        Raw { raw: Vec<u16> },
    }

    #[cfg(windows)]
    fn units(path: &Path) -> Vec<u16> {
        std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()).collect()
    }

    #[cfg(windows)]
    fn from_units(units: Vec<u16>) -> OsString {
        std::os::windows::ffi::OsStringExt::from_wide(&units)
    }

    #[cfg(unix)]
    fn units(path: &Path) -> Vec<u16> {
        std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()).iter().map(|byte| *byte as u16).collect()
    }

    #[cfg(unix)]
    fn from_units(units: Vec<u16>) -> OsString {
        std::os::unix::ffi::OsStringExt::from_vec(units.into_iter().map(|unit| unit as u8).collect())
    }

    // (A browser's files do not outlast the page.)
    #[cfg(not(any(unix, windows)))]
    fn units(path: &Path) -> Vec<u16> {
        path.to_string_lossy().encode_utf16().collect()
    }

    #[cfg(not(any(unix, windows)))]
    fn from_units(units: Vec<u16>) -> OsString {
        String::from_utf16_lossy(&units).into()
    }

    pub fn serialize<S: Serializer>(paths: &[PathBuf], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(paths.iter().map(|path| match path.to_str() {
            Some(text) => Kept::Text(text.into()),
            None => Kept::Raw { raw: units(path) },
        }))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<PathBuf>, D::Error> {
        let kept = Vec::<Kept>::deserialize(deserializer)?;
        let paths = kept.into_iter().map(|path| match path {
            Kept::Text(text) => text.into(),
            Kept::Raw { raw } => from_units(raw).into(),
        });
        Ok(paths.collect())
    }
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

    /// The entries to bring back, each with its folder: those whose file is
    /// still there. A session from before there were folders, with songs from
    /// several directories, is grouped by them.
    pub fn songs(&self, exists: impl Fn(&Path) -> bool) -> Vec<(PathBuf, String)> {
        let saved = self.folders.len() == self.playlist.len();
        let folder = |index: usize| if saved { playlist::clean(&self.folders[index]) } else { String::new() };
        let mut songs: Vec<(PathBuf, String)> = self
            .playlist
            .iter()
            .enumerate()
            .filter(|(_, path)| exists(path))
            .map(|(index, path)| (path.clone(), folder(index)))
            .collect();
        if !saved && songs.windows(2).any(|pair| pair[0].0.parent() != pair[1].0.parent()) {
            let folders = playlist::by_directory(songs.iter().map(|(path, _)| path.as_path()));
            for ((_, folder), grouped) in songs.iter_mut().zip(folders) {
                *folder = grouped;
            }
        }
        songs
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

    #[cfg(unix)]
    #[test]
    fn a_session_keeps_names_in_any_encoding() {
        use std::os::unix::ffi::OsStrExt;
        let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/songs/caf\xE9.mod"));
        let session = Session { playlist: vec!["/songs/a.mod".into(), odd.clone()], recent: vec![odd], ..Session::default() };
        let text = serde_json::to_string(&session).unwrap();
        assert!(text.contains(r#""/songs/a.mod""#), "{text}");
        let back: Session = serde_json::from_str(&text).unwrap();
        assert_eq!((back.playlist, back.recent), (session.playlist, session.recent));
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_settings_file_changed_by_hand_is_not_written_over() {
        let folder = std::env::temp_dir().join(format!("traqueur-config-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("config.toml");
        let mut file = ConfigFile { path: path.clone(), config: Config::default(), error: None, note: None, seen: None };
        file.save();
        assert!(path.exists() && !file.changed_outside());
        file.config.ui.font_size = 15.0;
        file.save();
        assert!(std::fs::read_to_string(&path).unwrap().contains("font_size = 15"));
        std::fs::write(&path, "[ui]\nfont_size = 20").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
        assert!(file.changed_outside());
        file.save();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[ui]\nfont_size = 20");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn automix_is_off_and_eight_bars_by_default() {
        let config: Config = toml::from_str("[playback]\nshuffle = true").unwrap();
        assert!(!config.playback.automix);
        assert_eq!(config.playback.automix_bars, 8);
        let config: Config = toml::from_str("[playback]\nautomix = true\nautomix_bars = 4").unwrap();
        assert!(config.playback.automix);
        assert_eq!(config.playback.automix_bars, 4);
    }

    #[test]
    fn round_trips() {
        let mut config = Config::default();
        config.playback.repeat = Repeat::One;
        config.colors.insert("accent".into(), "#ff00ff".into());
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn export_encodings_follow_the_extension() {
        use piste::export::{Depth, Encoding, Flac, Mp3, Opus};
        let mut export: ExportConfig = toml::from_str("format = \"opus\"\nbits = 24\nmp3 = \"320\"").unwrap();
        let (path, encoding) = export.encoding_for(std::path::Path::new("/tmp/song.flac"));
        assert_eq!(path, std::path::Path::new("/tmp/song.flac"));
        assert_eq!(encoding, Encoding::Flac(Flac { depth: Depth::TwentyFour, level: 5 }));
        let (_, encoding) = export.encoding_for(std::path::Path::new("song.MP3"));
        assert_eq!(encoding, Encoding::Mp3(Mp3::Cbr(320)));
        // No extension it knows: the default format, added on.
        let (path, encoding) = export.encoding_for(std::path::Path::new("song.final"));
        assert_eq!(path, std::path::Path::new("song.final.opus"));
        assert_eq!(encoding, Encoding::Opus(Opus { bitrate: 160 }));
        export.mp3 = "V2".into();
        assert_eq!(export.encoding_for(std::path::Path::new("a.mp3")).1, Encoding::Mp3(Mp3::Vbr(2)));
    }

    #[test]
    fn sessions_keep_folders_and_old_ones_are_grouped() {
        let session = Session {
            playlist: ["/a/1", "/gone", "/b/2"].map(PathBuf::from).to_vec(),
            folders: ["mine", "mine", "mine//deep/"].map(String::from).to_vec(),
            collapsed: vec!["mine".into()],
            current: Some(2),
            ..Session::default()
        };
        let back: Session = serde_json::from_str(&serde_json::to_string(&session).unwrap()).unwrap();
        assert_eq!(back.collapsed, ["mine"]);
        let here = |path: &Path| path != Path::new("/gone");
        // Each keeps its own folder, the missing one notwithstanding.
        let songs = back.songs(here);
        assert_eq!(songs, [(PathBuf::from("/a/1"), "mine".into()), (PathBuf::from("/b/2"), "mine/deep".into())]);

        let old: Session = serde_json::from_str(r#"{"playlist":["/a/1","/gone","/b/2"],"current":0}"#).unwrap();
        let folders: Vec<String> = old.songs(here).into_iter().map(|(_, folder)| folder).collect();
        assert_eq!(folders, ["a", "b"]);
        let old: Session = serde_json::from_str(r#"{"playlist":["/a/1","/a/2"]}"#).unwrap();
        assert!(old.songs(here).iter().all(|(_, folder)| folder.is_empty()), "one directory stays flat");
    }
}
