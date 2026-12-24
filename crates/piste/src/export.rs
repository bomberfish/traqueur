//! Rendering a song to an audio file: WAV, FLAC, MP3, AAC (in .m4a), Ogg
//! Vorbis or Opus, with tags.
//!
//! Each format has its own encoder crate, all building their C code from
//! bundled sources: `hound`, `flacenc`, `mp3lame-encoder`, `fdk-aac` with
//! `muxide` for the MP4 container, `vorbis_rs`, and `opus` with `ogg`.
//! Tags are written by `lofty` where the encoder cannot write them itself.
//!
//! Only built with the `export` feature. `export-pure` is the part of it
//! that is all Rust, which also builds for WebAssembly: WAV and FLAC, and
//! files made of AAC or Opus packets from elsewhere ([`AacFile`],
//! [`OpusFile`]). There [`Exporter`] works a block at a time, in memory.

mod codecs;
mod mp4;
mod packets;
mod tags;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::File;
use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::player::Player;
use crate::song::Song;
pub use mp4::declare_delay;
pub use packets::{AAC_FRAME, AacFile, OPUS_FRAME, OpusFile, adts_header};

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
/// muted channels, repeat and so on) but renders at [`RATE`]; output stops
/// when the song ends or at [`MAX_SECONDS`]. `progress` is told the share
/// done, from 0.0 to 1.0, after each block. Setting `cancel` stops the
/// export and removes the unfinished file, as does any failure; a file that
/// was at `path` before is only replaced once the new one is whole.
pub fn export(
    player: &mut Player,
    path: &Path,
    encoding: &Encoding,
    metadata: &Metadata,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<f64, Error> {
    let unfinished = Unfinished::new(path)?;
    let file = File::create(unfinished.path())?;
    let (seconds, finished) = export_to(player, Box::new(file), encoding, metadata, progress, cancel)?;
    let mut file = File::options().read(true).write(true).open(unfinished.path())?;
    tags::write(&mut file, encoding.kind(), metadata, &finished)?;
    drop(file);
    unfinished.keep()?;
    Ok(seconds)
}

/// A file being made under a name of its own beside where it is to go, and
/// put there once it is whole: until then, whatever has the name is left as
/// it is. Dropped before that, it is deleted.
pub struct Unfinished {
    target: PathBuf,
    path: PathBuf,
}

impl Unfinished {
    pub fn new(target: &Path) -> io::Result<Unfinished> {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let existing = std::fs::metadata(target).ok();
        // (Through a link, to the file itself.)
        let target = existing.as_ref().and_then(|_| target.canonicalize().ok()).unwrap_or_else(|| target.to_path_buf());
        if existing.as_ref().is_some_and(|existing| !existing.is_file()) {
            // Not something to put a file in the place of, such as a pipe.
            return Ok(Unfinished { path: target.clone(), target });
        }
        if existing.as_ref().is_some_and(|existing| existing.permissions().readonly()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let path = target.with_file_name(format!(".piste-{}-{number}.part", std::process::id()));
        match File::create(&path) {
            Ok(_) => Ok(Unfinished { target, path }),
            // A folder that takes no new files, but has one to write to.
            Err(_) if existing.is_some() => Ok(Unfinished { path: target.clone(), target }),
            Err(error) => Err(error),
        }
    }

    /// Where to write it.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// It is whole: puts it where it was to go.
    pub fn keep(mut self) -> io::Result<()> {
        if self.path != self.target {
            if let Ok(before) = std::fs::metadata(&self.target) {
                std::fs::set_permissions(&self.path, before.permissions())?;
            }
            std::fs::rename(&self.path, &self.target)?;
            self.path = self.target.clone();
        }
        Ok(())
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.path != self.target {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn export_to(
    player: &mut Player,
    out: Box<dyn codecs::Output>,
    encoding: &Encoding,
    metadata: &Metadata,
    progress: &mut dyn FnMut(f32),
    cancel: &AtomicBool,
) -> Result<(f64, codecs::Finished), Error> {
    let mut encoder = codecs::open(out, encoding, metadata)?;
    let mut rendering = Rendering::new(player);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let Some((left, right)) = rendering.block(player) else { break };
        encoder.write(left, right)?;
        progress(rendering.done(player));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Cancelled);
    }
    Ok((rendering.seconds(), encoder.finish()?))
}

/// A song rendered for export a block at a time, at [`RATE`]: what
/// [`export`] does, for a caller with an encoder of its own.
pub struct Rendering {
    left: Vec<f32>,
    right: Vec<f32>,
    frames: u64,
    start: f64,
    song_length: f64,
    ended: bool,
}

impl Rendering {
    /// Sets `player` to render from where it is. The same player has to be
    /// given to the other functions.
    pub fn new(player: &mut Player) -> Rendering {
        player.set_rate(RATE);
        Rendering {
            left: vec![0.0; BLOCK],
            right: vec![0.0; BLOCK],
            frames: 0,
            start: player.position_seconds(),
            // The share done is the song's own clock against its length:
            // both run at the song's tempo, so a tempo setting changes
            // neither.
            song_length: player.song().duration().max(0.001),
            ended: false,
        }
    }

    /// The next block, left and right, or `None` once the song has ended or
    /// has reached [`MAX_SECONDS`].
    pub fn block(&mut self, player: &mut Player) -> Option<(&[f32], &[f32])> {
        let limit = (MAX_SECONDS * RATE as f64) as u64;
        let wanted = BLOCK.min((limit - self.frames) as usize);
        if self.ended || wanted == 0 {
            return None;
        }
        let frames = player.render(&mut self.left[..wanted], &mut self.right[..wanted], None);
        self.frames += frames as u64;
        self.ended = frames < wanted;
        Some((&self.left[..frames], &self.right[..frames]))
    }

    /// The share done, from 0.0 to 1.0.
    pub fn done(&self, player: &Player) -> f32 {
        let song = (player.position_seconds() - self.start) / self.song_length;
        song.max(self.frames as f64 / (MAX_SECONDS * RATE as f64)).clamp(0.0, 1.0) as f32
    }

    /// Frames rendered so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / RATE as f64
    }
}

/// An export to memory, a block at a time: for where there are no files or
/// no thread to spend on it, as in a browser.
pub struct Exporter {
    player: Player,
    rendering: Rendering,
    encoder: Box<dyn codecs::Encoder>,
    memory: Memory,
    kind: Kind,
    metadata: Metadata,
}

impl Exporter {
    /// `player` as for [`export`].
    pub fn new(mut player: Player, encoding: &Encoding, metadata: Metadata) -> Result<Exporter, Error> {
        let memory = Memory::default();
        Ok(Exporter {
            encoder: codecs::open(Box::new(memory.clone()), encoding, &metadata)?,
            rendering: Rendering::new(&mut player),
            player,
            memory,
            kind: encoding.kind(),
            metadata,
        })
    }

    /// Does one block (some 85 ms of sound) and returns the share done, or
    /// `None` when there is nothing left but to [`finish`](Self::finish).
    pub fn step(&mut self) -> Result<Option<f32>, Error> {
        let Some((left, right)) = self.rendering.block(&mut self.player) else { return Ok(None) };
        self.encoder.write(left, right)?;
        Ok(Some(self.rendering.done(&self.player)))
    }

    /// The file and its length in seconds.
    pub fn finish(self) -> Result<(Vec<u8>, f64), Error> {
        let finished = self.encoder.finish()?;
        let mut file = std::mem::take(&mut *self.memory.lock());
        tags::write(&mut file, self.kind, &self.metadata, &finished)?;
        Ok((file.into_inner(), self.rendering.seconds()))
    }
}

/// A file in memory, which the encoder writes and we keep.
#[derive(Clone, Default)]
struct Memory(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Memory {
    fn lock(&self) -> MutexGuard<'_, Cursor<Vec<u8>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Write for Memory {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.lock().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Memory {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.lock().seek(to)
    }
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
