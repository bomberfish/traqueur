//! Exporting in a browser: WAV and FLAC through piste's own encoders, AAC
//! and Opus through the browser's (WebCodecs), all in memory and handed over
//! as a download. Several files go in one archive, as a page may only start
//! one download without being asked about it.
//!
//! The page has one thread, so everything here works a few milliseconds at
//! a time and lets the page go on in between.

use std::io::{self, Cursor, Seek, SeekFrom, Write};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::FutureExt;
use js_sys::{Array, Reflect, Uint8Array};
use piste::export::{AAC_FRAME, Aac, AacFile, Exporter, OPUS_FRAME, Opus, OpusFile, RATE, Rendering};
use piste::{Player, Song};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_codecs::{AudioData, AudioEncoderConfig, EncodedFrame, Timestamp};
use web_sys::{Blob, BlobPropertyBag, HtmlAnchorElement, MessageChannel, Url};

use super::{Encoding, Kind, Metadata, Part, Progress};
use crate::audio::RenderSettings;

/// How long to work before letting the page go on, in milliseconds.
const SLICE: f64 = 8.0;
/// Packets of sound an encoder may have waiting.
const QUEUE: u32 = 16;

fn now() -> f64 {
    js_sys::Date::now()
}

/// Turns taken with the rest of the page.
pub(crate) struct Turns {
    since: f64,
    channel: Option<MessageChannel>,
}

impl Turns {
    pub(crate) fn new() -> Turns {
        Turns { since: now(), channel: MessageChannel::new().ok() }
    }

    /// Lets the page go on if this turn has been long enough.
    pub(crate) async fn give(&mut self) {
        if now() - self.since >= SLICE {
            self.wait().await;
        }
    }

    /// Lets the page go on. By a message to ourselves: timers are held back
    /// to one a second while the page is out of sight.
    pub(crate) async fn wait(&mut self) {
        if let Some(channel) = &self.channel {
            let back = js_sys::Promise::new(&mut |done, _| channel.port1().set_onmessage(Some(&done)));
            if channel.port2().post_message(&JsValue::NULL).is_ok() {
                let _ = JsFuture::from(back).await;
            }
        }
        self.since = now();
    }
}

/// Whether the browser has a class of this name: calling one that is not
/// there would bring the app down.
pub(crate) fn has(class: &str) -> bool {
    Reflect::has(&js_sys::global(), &class.into()).unwrap_or(false)
}

/// What an encoder's error says.
pub(crate) fn said(error: web_codecs::Error) -> String {
    match error {
        web_codecs::Error::Unknown(value) => {
            let message = Reflect::get(&value, &"message".into()).ok().and_then(|message| message.as_string());
            message.unwrap_or_else(|| format!("{value:?}"))
        }
        other => other.to_string(),
    }
}

/// The browser's settings for a format at a bit rate, if it can encode it:
/// at the nearest rate it takes, as some take only a few.
pub(crate) async fn audio_config(kind: Kind, kbps: u32) -> Option<AudioEncoderConfig> {
    let codec = match kind {
        Kind::Aac => "mp4a.40.2",
        Kind::Opus => "opus",
        _ => return None,
    };
    if !has("AudioEncoder") {
        return None;
    }
    let mut rates = vec![320, 256, 192, 160, 128, 96];
    rates.sort_by_key(|rate: &u32| rate.abs_diff(kbps));
    rates.insert(0, kbps);
    for rate in rates {
        let mut config = AudioEncoderConfig::new(codec);
        config.channel_count = Some(2);
        config.sample_rate = Some(RATE);
        config.bitrate = Some(rate * 1000);
        if config.is_supported().await.unwrap_or(false) {
            return Some(config);
        }
    }
    None
}

/// The formats that can be exported here.
pub(crate) async fn kinds() -> Vec<Kind> {
    let mut kinds = vec![Kind::Wav, Kind::Flac];
    for kind in [Kind::Aac, Kind::Opus] {
        if audio_config(kind, 160).await.is_some() {
            kinds.push(kind);
        }
    }
    kinds
}

/// A song encoded by the browser.
pub(crate) struct Encoded {
    pub packets: Vec<EncodedFrame>,
    /// How far the encoder runs behind, in samples.
    pub delay: u32,
    /// Samples of the song.
    pub frames: u64,
}

/// Sound for an encoder. (`AudioData::new` of web-codecs 0.3.10 puts every
/// channel but the first in the wrong place.)
fn audio_data(left: &[f32], right: &[f32], at: Timestamp) -> Result<AudioData, web_codecs::Error> {
    let both = js_sys::Float32Array::new_with_length((left.len() + right.len()) as u32);
    both.subarray(0, left.len() as u32).copy_from(left);
    both.subarray(left.len() as u32, both.length()).copy_from(right);
    let init = web_sys::AudioDataInit::new(
        &both,
        web_sys::AudioSampleFormat::F32Planar,
        2,
        left.len() as u32,
        RATE as f32,
        at.as_micros() as i32,
    );
    // (Its timestamp takes 32 bits here, and the page's 64.)
    Reflect::set(&init, &"timestamp".into(), &(at.as_micros() as f64).into())?;
    Ok(web_sys::AudioData::new(&init)?.into())
}

/// Renders the player's song and encodes it with the browser's encoder.
/// `done` is told the share done, and may stop it.
pub(crate) async fn encode(
    mut player: Player,
    kind: Kind,
    config: AudioEncoderConfig,
    turns: &mut Turns,
    done: &dyn Fn(f32) -> Result<(), String>,
) -> Result<Encoded, String> {
    let described = config.clone();
    let (mut encoder, mut encoded) = config.init().map_err(said)?;
    let mut rendering = Rendering::new(&mut player);
    let mut packets = Vec::new();
    let mut fed = 0u64;
    let mut feed = |encoder: &mut web_codecs::AudioEncoder, left: &[f32], right: &[f32]| {
        if left.is_empty() {
            return Ok(());
        }
        let at = Timestamp::from_micros(fed * 1_000_000 / RATE as u64);
        fed += left.len() as u64;
        audio_data(left, right, at).and_then(|data| encoder.encode(&data)).map_err(said)
    };
    while let Some((left, right)) = rendering.block(&mut player) {
        feed(&mut encoder, left, right)?;
        done(rendering.done(&player))?;
        turns.give().await;
        loop {
            while let Some(packet) = encoded.frame().now_or_never() {
                packets.extend(packet.map_err(said)?);
            }
            if encoder.queue_size() <= QUEUE {
                break;
            }
            turns.wait().await;
        }
    }
    // Silence to push the end of the song out of it, whatever its delay.
    let silence = [0.0; 4096];
    feed(&mut encoder, &silence, &silence)?;
    encoder.flush().await.map_err(said)?;
    let about = encoded.config();
    drop(encoder);
    while let Some(packet) = encoded.frame().await.map_err(said)? {
        packets.push(packet);
    }
    let delay = match kind {
        // Its pre-skip, from the header it describes itself with.
        Kind::Opus => about
            .and_then(|about| about.description)
            .and_then(|head| Some(u16::from_le_bytes([*head.get(10)?, *head.get(11)?]) as u32))
            .unwrap_or(312),
        _ => aac_delay(described).await,
    };
    Ok(Encoded { packets, delay, frames: rendering.frames() })
}

/// An AAC encoder's delay, which a browser does not tell, and which is the
/// system's own: a burst of noise is encoded and decoded, and looked for.
async fn aac_delay(config: AudioEncoderConfig) -> u32 {
    thread_local! {
        static KNOWN: RefCell<Vec<(Option<u32>, u32)>> = const { RefCell::new(Vec::new()) };
    }
    let rate = config.bitrate;
    let known = KNOWN.with_borrow(|known| known.iter().find(|(of, _)| *of == rate).map(|(_, delay)| *delay));
    if let Some(delay) = known {
        return delay;
    }
    // (Failing that, what Apple's encoder has.)
    let delay = measure_delay(config).await.ok().flatten().unwrap_or(2112);
    KNOWN.with_borrow_mut(|known| known.push((rate, delay)));
    delay
}

async fn measure_delay(config: AudioEncoderConfig) -> Result<Option<u32>, web_codecs::Error> {
    const BURST: usize = 1024;
    if !has("AudioDecoder") {
        return Ok(None);
    }
    let mut noise = 1u32;
    let burst: Vec<f32> = (0..BURST)
        .map(|at| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let window = (std::f32::consts::PI * at as f32 / BURST as f32).sin();
            (noise as i32 as f32 / i32::MAX as f32) * window * 0.5
        })
        .collect();
    let mut sound = vec![0.0; 8 * AAC_FRAME];
    sound[..BURST].copy_from_slice(&burst);

    let (mut encoder, mut encoded) = config.init()?;
    encoder.encode(&audio_data(&sound, &sound, Timestamp::from_micros(0))?)?;
    encoder.flush().await?;
    let Some(about) = encoded.config() else { return Ok(None) };
    drop(encoder);
    let (decoder, mut decoded) = about.build()?;
    while let Some(packet) = encoded.frame().await? {
        decoder.decode(packet)?;
    }
    decoder.flush().await?;
    drop(decoder);
    let mut heard: Vec<f32> = Vec::new();
    while let Some(data) = decoded.next().await? {
        let samples = js_sys::Float32Array::new_with_length(data.number_of_frames());
        let options = web_sys::AudioDataCopyToOptions::new(0);
        options.set_format(web_sys::AudioSampleFormat::F32Planar);
        data.copy_to_with_buffer_source(&samples, &options)?;
        heard.extend(samples.to_vec());
    }
    let likeness = |at: usize| -> f32 { burst.iter().zip(&heard[at..]).map(|(a, b)| a * b).sum() };
    let last = heard.len().saturating_sub(BURST).min(6 * AAC_FRAME);
    let best = (0..last).map(|at| (at, likeness(at))).max_by(|a, b| a.1.total_cmp(&b.1));
    let own: f32 = burst.iter().map(|value| value * value).sum();
    Ok(best.filter(|(_, likeness)| *likeness > own / 2.0).map(|(at, _)| at as u32))
}

/// Renders one part to a file in memory.
async fn file(
    player: Player,
    encoding: Encoding,
    metadata: Metadata,
    turns: &mut Turns,
    done: &dyn Fn(f32) -> Result<(), String>,
) -> Result<(Vec<u8>, f64), String> {
    let kind = encoding.kind();
    let kbps = match encoding {
        Encoding::Wav(_) | Encoding::Flac(_) => {
            let mut exporter = Exporter::new(player, &encoding, metadata).map_err(|error| error.to_string())?;
            while let Some(share) = exporter.step().map_err(|error| error.to_string())? {
                done(share)?;
                turns.give().await;
            }
            return exporter.finish().map_err(|error| error.to_string());
        }
        Encoding::Aac(Aac::Bitrate(kbps)) | Encoding::Opus(Opus { bitrate: kbps }) => kbps,
        Encoding::Aac(Aac::Vbr(_)) => 256,
        Encoding::Mp3(_) | Encoding::Vorbis(_) => {
            return Err(format!("browsers have no {} encoder", kind.label()));
        }
    };
    let config =
        audio_config(kind, kbps).await.ok_or_else(|| format!("this browser has no {} encoder", kind.label()))?;
    let encoded = encode(player, kind, config, turns, done).await?;
    let seconds = encoded.frames as f64 / RATE as f64;
    let made = if kind == Kind::Opus {
        OpusFile::new(encoded.delay as u16, "piste with WebCodecs", &metadata).and_then(|mut file| {
            let wanted = (encoded.delay as u64 + encoded.frames).div_ceil(OPUS_FRAME as u64);
            for packet in encoded.packets.into_iter().take(wanted as usize) {
                file.packet(packet.payload.to_vec())?;
            }
            file.finish(encoded.frames)
        })
    } else {
        AacFile::new().and_then(|mut file| {
            for packet in &encoded.packets {
                file.packet(&packet.payload)?;
            }
            file.finish(encoded.delay, encoded.frames, &metadata)
        })
    };
    Ok((made.map_err(|error| error.to_string())?, seconds))
}

/// Renders the parts and downloads them. Returns the name of the download
/// and the length in seconds.
pub(crate) async fn render(
    song: Arc<Song>,
    parts: Vec<Part>,
    stem: String,
    settings: RenderSettings,
    encoding: Encoding,
    progress: Arc<Progress>,
) -> Result<(String, f64), String> {
    let mut turns = Turns::new();
    let count = parts.len().max(1) as f32;
    let share = |index: usize| {
        let progress = progress.clone();
        move |done: f32| {
            progress.done.store(((index as f32 + done) / count * 1000.0) as u32, Ordering::Relaxed);
            if progress.cancelled() { Err("cancelled".to_string()) } else { Ok(()) }
        }
    };
    let named = |part: &Part| format!("{}.{}", part.name(&stem), encoding.extension());
    if let [part] = &parts[..] {
        let made = file(part.player(&song, settings), encoding, part.metadata(&song), &mut turns, &share(0)).await?;
        let name = named(part);
        download(&name, &[blob(&made.0)?])?;
        return Ok((name, made.1));
    }

    let failed = |error: zip::result::ZipError| error.to_string();
    let pile = Pile::default();
    let mut archive = zip::ZipWriter::new(pile.clone());
    let mut longest = 0f64;
    for (index, part) in parts.iter().enumerate() {
        let (bytes, seconds) =
            file(part.player(&song, settings), encoding, part.metadata(&song), &mut turns, &share(index)).await?;
        longest = longest.max(seconds);
        let before = pile.length();
        // Sound does not deflate by much.
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .last_modified_time(today());
        archive.start_file(named(part), options).map_err(failed)?;
        // The file before this one has now been seen to: the archive will not
        // go back past here.
        pile.settle(before)?;
        archive.write_all(&bytes).map_err(|error| error.to_string())?;
    }
    archive.finish().map_err(failed)?;
    pile.settle(pile.length())?;
    let name = format!("{stem} channels.zip");
    download(&name, &pile.0.borrow().settled)?;
    Ok((name, longest))
}

/// Downloads files as one archive.
pub(crate) fn save_all(name: &str, files: &[piste::samples::SampleFile]) -> Result<(), String> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .last_modified_time(today());
    for file in files {
        archive.start_file(file.name.as_str(), options).map_err(|error| error.to_string())?;
        archive.write_all(&file.bytes).map_err(|error| error.to_string())?;
    }
    let made = archive.finish().map_err(|error| error.to_string())?;
    download(name, &[blob(made.get_ref())?])
}

fn today() -> zip::DateTime {
    let date = js_sys::Date::new_0();
    zip::DateTime::from_date_and_time(
        date.get_full_year() as u16,
        date.get_month() as u8 + 1,
        date.get_date() as u8,
        date.get_hours() as u8,
        date.get_minutes() as u8,
        date.get_seconds() as u8,
    )
    .unwrap_or_default()
}

/// Bytes handed to the browser, which may keep them on disk.
pub(crate) fn blob(bytes: &[u8]) -> Result<Blob, String> {
    let parts = Array::of1(&Uint8Array::from(bytes));
    Blob::new_with_u8_array_sequence(&parts).map_err(|_| "the browser is out of memory".to_string())
}

/// Offers `parts`, one after another, as a file to download.
pub(crate) fn download(name: &str, parts: &[Blob]) -> Result<(), String> {
    let failed = |_: JsValue| "the browser would not save the file".to_string();
    let options = BlobPropertyBag::new();
    options.set_type("application/octet-stream");
    let parts: Array = parts.iter().collect();
    let whole = Blob::new_with_blob_sequence_and_options(&parts, &options).map_err(failed)?;
    let url = Url::create_object_url_with_blob(&whole).map_err(failed)?;
    let window = web_sys::window().ok_or("no window")?;
    let document = window.document().ok_or("no document")?;
    let link: HtmlAnchorElement = document.create_element("a").map_err(failed)?.unchecked_into();
    link.set_href(&url);
    link.set_download(name);
    link.click();
    // The browser needs the address for a while yet.
    let let_go = Closure::once_into_js(move || {
        let _ = Url::revoke_object_url(&url);
    });
    let wait = Duration::from_secs(120).as_millis() as i32;
    let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(let_go.unchecked_ref(), wait);
    Ok(())
}

/// An archive as it is written: what is settled is handed to the browser,
/// so only the file being added takes up the app's memory.
#[derive(Clone, Default)]
struct Pile(Rc<RefCell<Heap>>);

#[derive(Default)]
struct Heap {
    settled: Vec<Blob>,
    /// How many bytes those are.
    base: u64,
    rest: Cursor<Vec<u8>>,
}

impl Pile {
    fn length(&self) -> u64 {
        let heap = self.0.borrow();
        heap.base + heap.rest.get_ref().len() as u64
    }

    /// Lets go of everything before `end`.
    fn settle(&self, end: u64) -> Result<(), String> {
        let mut heap = self.0.borrow_mut();
        let count = (end - heap.base) as usize;
        if count > 0 {
            let done = blob(&heap.rest.get_ref()[..count])?;
            heap.settled.push(done);
            heap.rest.get_mut().drain(..count);
            let at = heap.rest.position().saturating_sub(count as u64);
            heap.rest.set_position(at);
            heap.base = end;
        }
        Ok(())
    }
}

impl Write for Pile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().rest.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Pile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let mut heap = self.0.borrow_mut();
        let base = heap.base;
        let to = match to {
            SeekFrom::Start(at) => SeekFrom::Start(at.checked_sub(base).ok_or(io::ErrorKind::InvalidInput)?),
            other => other,
        };
        Ok(base + heap.rest.seek(to)?)
    }
}
