//! Rendering a song to an audio file: WAV, FLAC, MP3, AAC (in .m4a), Ogg
//! Vorbis or Opus, with tags.
//!
//! Each format has its own encoder crate, all building their C code from
//! bundled sources: `hound`, `flacenc`, `mp3lame-encoder`, `fdk-aac` with
//! `muxide` for the MP4 container, `vorbis_rs`, and `opus` with `ogg`.
//! Tags are written by `lofty` where the encoder cannot write them itself.
//!
//! Only built with the `export` feature.

mod codecs;
mod tags;
#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::player::Player;
use crate::song::Song;

/// Every export is rendered at this rate. Opus needs it, and the other
/// formats take it as well as any other.
pub const RATE: u32 = 48_000;
/// Songs that never end (or are told to repeat) are cut off here, in
/// seconds of output.
pub const MAX_SECONDS: f64 = 3600.0;
/// Frames rendered and handed to the encoder at a time.
const BLOCK: usize = 4096;

/// The kinds of file an export can make, without their settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Wav,
    Flac,
    Mp3,
    Aac,
    Vorbis,
    Opus,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Wav, Kind::Flac, Kind::Mp3, Kind::Aac, Kind::Vorbis, Kind::Opus];

    /// A short lower-case name, for menus and settings files.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Wav => "wav",
            Kind::Flac => "flac",
            Kind::Mp3 => "mp3",
            Kind::Aac => "aac",
            Kind::Vorbis => "vorbis",
            Kind::Opus => "opus",
        }
    }

    /// The inverse of [`label`](Self::label).
    pub fn from_label(label: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.label().eq_ignore_ascii_case(label))
    }

    /// The usual file extension, without the dot.
    pub fn extension(self) -> &'static str {
        self.extensions()[0]
    }

    /// Every extension taken to mean this kind, the usual one first.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Kind::Wav => &["wav", "wave"],
            Kind::Flac => &["flac"],
            Kind::Mp3 => &["mp3"],
            Kind::Aac => &["m4a", "mp4"],
            Kind::Vorbis => &["ogg", "oga"],
            Kind::Opus => &["opus"],
        }
    }

    /// The kind an extension (without the dot, in any case) stands for.
    pub fn from_extension(extension: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.extensions().iter().any(|known| known.eq_ignore_ascii_case(extension)))
    }

    /// The kind a file name's extension stands for.
    pub fn from_path(path: &Path) -> Option<Kind> {
        Kind::from_extension(path.extension()?.to_str()?)
    }

    /// This kind with its default settings.
    pub fn default_encoding(self) -> Encoding {
        match self {
            Kind::Wav => Encoding::Wav(Wav::default()),
            Kind::Flac => Encoding::Flac(Flac::default()),
            Kind::Mp3 => Encoding::Mp3(Mp3::default()),
            Kind::Aac => Encoding::Aac(Aac::default()),
            Kind::Vorbis => Encoding::Vorbis(Vorbis::default()),
            Kind::Opus => Encoding::Opus(Opus::default()),
        }
    }
}

/// Bits per sample for the lossless formats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Depth {
    /// With triangular dither, so quiet fades stay clean.
    #[default]
    Sixteen,
    TwentyFour,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Wav {
    pub depth: Depth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flac {
    pub depth: Depth,
    /// 0 (fastest) to 8 (smallest), after the reference encoder's levels.
    /// Every level is lossless.
    pub level: u8,
}

impl Default for Flac {
    fn default() -> Self {
        Flac { depth: Depth::Sixteen, level: 5 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mp3 {
    /// LAME's variable bitrate quality, 0 (best, about 245 kbit/s) to 9.
    Vbr(u8),
    /// A constant bitrate in kbit/s: 128, 160, 192, 224, 256 or 320 (others
    /// are taken to the nearest of LAME's rates).
    Cbr(u32),
}

impl Default for Mp3 {
    fn default() -> Self {
        Mp3::Vbr(0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aac {
    /// The encoder's variable bitrate modes, 1 (smallest) to 5 (best,
    /// roughly 200 to 250 kbit/s for stereo).
    Vbr(u8),
    /// A target bitrate in kbit/s.
    Bitrate(u32),
}

impl Default for Aac {
    fn default() -> Self {
        Aac::Bitrate(256)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Vorbis {
    /// -2 (smallest) to 10 (best); 6 is about 190 kbit/s.
    pub quality: f32,
}

impl Default for Vorbis {
    fn default() -> Self {
        Vorbis { quality: 6.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opus {
    /// kbit/s for the stereo pair, 6 to 510.
    pub bitrate: u32,
}

impl Default for Opus {
    fn default() -> Self {
        Opus { bitrate: 160 }
    }
}

/// A file format together with its quality settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Encoding {
    Wav(Wav),
    Flac(Flac),
    Mp3(Mp3),
    /// AAC-LC in an MP4 (.m4a) container.
    Aac(Aac),
    Vorbis(Vorbis),
    Opus(Opus),
}

impl Default for Encoding {
    fn default() -> Self {
        Kind::Wav.default_encoding()
    }
}

impl Encoding {
    pub fn kind(&self) -> Kind {
        match self {
            Encoding::Wav(_) => Kind::Wav,
            Encoding::Flac(_) => Kind::Flac,
            Encoding::Mp3(_) => Kind::Mp3,
            Encoding::Aac(_) => Kind::Aac,
            Encoding::Vorbis(_) => Kind::Vorbis,
            Encoding::Opus(_) => Kind::Opus,
        }
    }

    /// The default encoding for a file name's extension.
    pub fn from_path(path: &Path) -> Option<Encoding> {
        Kind::from_path(path).map(Kind::default_encoding)
    }

    pub fn extension(&self) -> &'static str {
        self.kind().extension()
    }
}

/// Tags for the file. Fields left empty are not written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub comment: String,
    pub date: String,
    pub track: Option<u32>,
    pub genre: String,
    /// The program that made the file.
    pub encoder: String,
    /// Anything else, as name and value: free-form Vorbis comments, ID3v2
    /// `TXXX` frames and iTunes `----` atoms. RIFF INFO has no place for
    /// them, so a WAV file keeps them in its ID3v2 chunk only.
    pub extra: Vec<(String, String)>,
}

impl Metadata {
    /// Tags taken from the module: its title, its message as the comment,
    /// and the tracker and file format as `TRACKER` and `MODULE_FORMAT`.
    pub fn from_song(song: &Song) -> Metadata {
        let module = &song.module;
        let mut extra = Vec::new();
        if !module.tracker.trim().is_empty() {
            extra.push(("TRACKER".to_string(), module.tracker.trim().to_string()));
        }
        if !module.format_name.trim().is_empty() {
            extra.push(("MODULE_FORMAT".to_string(), module.format_name.trim().to_string()));
        }
        Metadata {
            title: module.title.trim().to_string(),
            comment: message(&module.message),
            encoder: "piste".to_string(),
            extra,
            ..Metadata::default()
        }
    }
}

/// A song message as a comment: lines ended the usual way, trailing blank
/// space gone.
fn message(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    lines.join("\n").trim_matches('\n').to_string()
}

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The encoder refused its settings or its input.
    Encoder(String),
    /// The sound was written but the tags could not be.
    Tags(String),
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "{error}"),
            Error::Encoder(message) => write!(f, "encoder: {message}"),
            Error::Tags(message) => write!(f, "tags: {message}"),
            Error::Cancelled => write!(f, "cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Error::Io(error)
    }
}

/// Renders the player's song to `path` and returns the length of the file
/// in seconds.
///
/// The player is used as the caller has set it up (interpolation, tempo,
/// repeat and so on) but renders at [`RATE`]; output stops when the song
/// ends or at [`MAX_SECONDS`]. `progress` is told the share done, from 0.0
/// to 1.0, after each block. Setting `cancel` stops the export and removes
/// the unfinished file, as does any failure.
pub fn export(
    player: &mut Player,
    path: &Path,
    encoding: &Encoding,
    metadata: &Metadata,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<f64, Error> {
    let result = render(player, path, encoding, metadata, progress, cancel);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn render(
    player: &mut Player,
    path: &Path,
    encoding: &Encoding,
    metadata: &Metadata,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<f64, Error> {
    let mut encoder = codecs::open(path, encoding, metadata)?;
    player.set_rate(RATE);
    // The share done is the song's own clock against its length: both run
    // at the song's tempo, so a tempo setting changes neither.
    let song_length = player.song().duration().max(0.001);
    let start = player.position_seconds();
    let limit = (MAX_SECONDS * RATE as f64) as u64;

    let mut left = vec![0f32; BLOCK];
    let mut right = vec![0f32; BLOCK];
    let mut frames_total: u64 = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let wanted = BLOCK.min((limit - frames_total) as usize);
        let frames = player.render(&mut left[..wanted], &mut right[..wanted], None);
        encoder.write(&left[..frames], &right[..frames])?;
        frames_total += frames as u64;
        let done = ((player.position_seconds() - start) / song_length).max(frames_total as f64 / limit as f64);
        progress(done.clamp(0.0, 1.0) as f32);
        if frames < wanted || frames_total >= limit {
            break;
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    let finished = encoder.finish()?;
    tags::write(path, encoding.kind(), metadata, &finished)?;
    Ok(frames_total as f64 / RATE as f64)
}

/// Rounds to 16 bits with triangular dither, from a fixed seed so the same
/// song always makes the same file.
pub(crate) struct Dither {
    state: u32,
}

impl Dither {
    pub(crate) fn new() -> Dither {
        Dither { state: 0x2545_f491 }
    }

    fn noise(&mut self) -> f32 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 17;
        self.state ^= self.state << 5;
        self.state as f32 / u32::MAX as f32
    }

    pub(crate) fn quantise(&mut self, sample: f32) -> i16 {
        let dither = self.noise() - self.noise();
        (sample * 32767.0 + dither).round().clamp(-32768.0, 32767.0) as i16
    }
}
