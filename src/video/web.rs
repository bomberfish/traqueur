//! Encoding a video with the browser's own encoders (WebCodecs), into an MP4
//! file in memory.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::FutureExt;
use muxide::api::{AacProfile, AudioCodec, Muxer, MuxerBuilder};
use piste::export::{AAC_FRAME, Kind, OPUS_FRAME, adts_header};
use web_codecs::{Dimensions, EncodedFrame, VideoEncodeOptions, VideoEncoded, VideoEncoderConfig};
use web_sys::{
    VideoColorPrimaries, VideoColorSpaceInit, VideoFrame, VideoFrameBufferInit, VideoMatrixCoefficients,
    VideoPixelFormat, VideoTransferCharacteristics,
};

use super::{AUDIO_SHARE, Job, RATE, Reel, annexb, bit_rate, frame, new_player};
use crate::config::{VideoCodec, VideoConfig};
use crate::export::Progress;
use crate::export::web::{Turns, audio_config, download, encode, has, said};

/// Frames the encoder may have waiting.
const QUEUE: u32 = 6;

/// The browser's settings for a video, if it can encode it.
async fn video_config(options: &VideoConfig) -> Option<VideoEncoderConfig> {
    if !has("VideoEncoder") {
        return None;
    }
    // The level that allows for so many pixels a second.
    let pixels = options.width as u64 * options.height as u64 * options.fps as u64;
    let level = match pixels {
        0..=27_648_000 => 31,
        ..=62_914_560 => 40,
        ..=133_693_440 => 42,
        ..=251_658_240 => 51,
        _ => 52,
    };
    let names = match options.codec {
        // High profile, then main, then baseline.
        VideoCodec::H264 => ["6400", "4d00", "42e0"].map(|profile| format!("avc1.{profile}{level:02x}")).to_vec(),
        VideoCodec::Hevc => {
            let level = if level == 42 { 41 } else { level };
            vec![format!("hvc1.1.6.L{}.B0", level * 3)]
        }
        VideoCodec::Vp9 => vec![format!("vp09.00.{}.08", if level == 42 { 41 } else { level })],
        VideoCodec::Av1 => {
            // Levels are numbered from 2.0 up, four to a whole one.
            let level = if level == 42 { 41 } else { level };
            vec![format!("av01.0.{:02}M.08", (level / 10 - 2) * 4 + level % 10)]
        }
        // (An MP4 takes neither.)
        VideoCodec::Vp8 | VideoCodec::Prores => return None,
    };
    for name in names {
        let mut config = VideoEncoderConfig::new(name, Dimensions::new(options.width, options.height));
        config.bitrate = Some((bit_rate(options) * 1000).min(u32::MAX as u64) as u32);
        config.framerate = Some(options.fps as f64);
        if config.is_supported().await.unwrap_or(false) {
            return Some(config);
        }
    }
    None
}

/// The codecs videos can be exported with here, and none without an
/// encoder for the sound.
pub(crate) async fn codecs() -> Vec<VideoCodec> {
    if audio_config(Kind::Aac, 256).await.or(audio_config(Kind::Opus, 256).await).is_none() {
        return Vec::new();
    }
    let mut codecs = Vec::new();
    for codec in VideoCodec::ALL {
        if video_config(&VideoConfig { codec, ..VideoConfig::default() }).await.is_some() {
            codecs.push(codec);
        }
    }
    codecs
}

/// Puts what the encoder has made into the file.
struct Packer {
    muxer: Muxer<Cursor<Vec<u8>>>,
    codec: VideoCodec,
    /// The soundtrack's packets and how long each is, in seconds.
    sound: std::vec::IntoIter<EncodedFrame>,
    length: f64,
    sound_at: f64,
    aac: bool,
    parameters: Vec<u8>,
}

impl Packer {
    fn picture(&mut self, frame: &EncodedFrame, encoded: &VideoEncoded) -> Result<(), String> {
        let failed = |error: muxide::api::MuxerError| error.to_string();
        let mut data = Vec::with_capacity(frame.payload.len() + 256);
        // (The others have all they need in the pictures themselves.)
        let described = matches!(self.codec, VideoCodec::H264 | VideoCodec::Hevc);
        if frame.keyframe && described {
            if let Some(record) = encoded.config().and_then(|config| config.description) {
                self.parameters = match self.codec {
                    VideoCodec::Hevc => annexb::parameters_of_hvcc(&record),
                    _ => annexb::parameters_of_avcc(&record),
                }
                .ok_or("the encoder described itself in a way unknown here")?;
            }
            data.extend(&self.parameters);
        }
        if self.parameters.is_empty() {
            // Not described: it is a plain stream already.
            data.extend(&frame.payload);
        } else {
            annexb::append(&frame.payload, &mut data).ok_or("the encoder made a frame unknown here")?;
        }
        let at = frame.timestamp.as_micros() as f64 / 1e6;
        self.muxer.write_video(at, &data, frame.keyframe).map_err(failed)?;
        self.sound_until(at)
    }

    fn sound_until(&mut self, end: f64) -> Result<(), String> {
        while self.sound_at <= end {
            let Some(packet) = self.sound.next() else { break };
            let written = if self.aac {
                let mut framed = adts_header(packet.payload.len()).to_vec();
                framed.extend(&packet.payload);
                self.muxer.write_audio(self.sound_at, &framed)
            } else {
                self.muxer.write_audio(self.sound_at, &packet.payload)
            };
            written.map_err(|error| error.to_string())?;
            self.sound_at += self.length;
        }
        Ok(())
    }
}

/// Says in a VP9 file's header that its colours are BT.709's: muxide leaves
/// numbers there that stand for RGB.
fn name_vp9_colours(file: &mut [u8]) {
    // The header comes first. The three bytes, for primaries, transfer and
    // matrix, are after the box's version, the profile, level and depth.
    const NAME: &[u8] = b"vpcC";
    let Some(at) = file.windows(NAME.len()).position(|bytes| bytes == NAME) else { return };
    if let Some(colours) = file.get_mut(at + NAME.len() + 7..at + NAME.len() + 10) {
        colours.fill(1);
    }
}

/// Encodes the job and downloads it as `name`. Returns its length in
/// seconds.
pub(crate) async fn export(job: Job, name: String, progress: Arc<Progress>) -> Result<f64, String> {
    let options = &job.options;
    let config = video_config(options)
        .await
        .ok_or_else(|| format!("this browser cannot encode {} at that size", options.codec.label()))?;
    let mut turns = Turns::new();
    let step = |done: u32| {
        progress.done.store(done, Ordering::Relaxed);
        if progress.cancelled() { Err("cancelled".to_string()) } else { Ok(()) }
    };

    let (kind, sound_config) = match audio_config(Kind::Aac, 256).await {
        Some(config) => (Kind::Aac, config),
        None => (Kind::Opus, audio_config(Kind::Opus, 256).await.ok_or("this browser cannot encode sound")?),
    };
    let sound = encode(new_player(&job), kind, sound_config, &mut turns, &|done| {
        step((done * AUDIO_SHARE as f32) as u32)
    })
    .await?;
    let seconds = sound.frames as f64 / RATE as f64;

    // Of the packets with nothing but the encoder's delay in them the last
    // stays: a decoder needs it to make out the one after, where the song
    // begins. The picture waits for as long as that makes the sound late.
    let aac = kind == Kind::Aac;
    let packet = if aac { AAC_FRAME } else { OPUS_FRAME } as u64;
    let early = (sound.delay as u64 / packet).saturating_sub(1);
    let late = sound.delay as u64 - early * packet;
    let frames = ((sound.frames + late) * options.fps as u64).div_ceil(RATE as u64).max(1);
    let wanted = (sound.frames + sound.delay as u64).div_ceil(packet).saturating_sub(early);
    let packets: Vec<_> = sound.packets.into_iter().skip(early as usize).take(wanted as usize).collect();

    let video = match options.codec {
        VideoCodec::Hevc => muxide::api::VideoCodec::H265,
        VideoCodec::Vp9 => muxide::api::VideoCodec::Vp9,
        VideoCodec::Av1 => muxide::api::VideoCodec::Av1,
        _ => muxide::api::VideoCodec::H264,
    };
    let mut tags = muxide::api::Metadata::new();
    if !job.metadata.title.is_empty() {
        tags = tags.with_title(job.metadata.title.clone());
    }
    let muxer = MuxerBuilder::new(Cursor::default())
        .video(video, options.width, options.height, options.fps as f64)
        .audio(if aac { AudioCodec::Aac(AacProfile::Lc) } else { AudioCodec::Opus }, RATE, 2)
        .with_metadata(tags)
        .with_fast_start(true)
        .build()
        .map_err(|error| error.to_string())?;
    let mut packer = Packer {
        muxer,
        codec: options.codec,
        sound: packets.into_iter(),
        length: packet as f64 / RATE as f64,
        sound_at: 0.0,
        aac,
        parameters: Vec::new(),
    };

    let (mut encoder, mut encoded) = config.init().map_err(said)?;
    let mut reel = Reel::new(&job);
    reel.late = late;
    let mut painter = reel.painter().ok_or("could not allocate a frame")?;
    let mut picture = Vec::new();
    let color = VideoColorSpaceInit::new();
    color.set_matrix(Some(VideoMatrixCoefficients::Bt709));
    color.set_primaries(Some(VideoColorPrimaries::Bt709));
    color.set_transfer(Some(VideoTransferCharacteristics::Bt709));
    color.set_full_range(Some(false));
    for index in 0..frames {
        frame::to_yuv(painter.paint(&reel.scene(index)), frame::Chroma::Quarter, &mut picture);
        let at = |index: u64| (index * 1_000_000 / options.fps as u64) as f64;
        // (web-sys has the time as 32 bits, which run out after half an hour.)
        let init = VideoFrameBufferInit::new(options.height, options.width, VideoPixelFormat::I420, 0);
        for (name, value) in [("timestamp", at(index)), ("duration", at(index + 1) - at(index))] {
            let _ = js_sys::Reflect::set(&init, &name.into(), &value.into());
        }
        init.set_color_space(&color);
        let raw = VideoFrame::new_with_u8_slice_and_video_frame_buffer_init(&mut picture, &init)
            .map_err(|error| said(error.into()))?;
        // A key frame every four seconds, for seeking.
        let key = index % (options.fps as u64 * 4) == 0;
        encoder.encode(&raw.into(), VideoEncodeOptions { key_frame: Some(key) }).map_err(said)?;
        step(AUDIO_SHARE + (index * (1000 - AUDIO_SHARE) as u64 / frames) as u32)?;
        turns.give().await;
        loop {
            while let Some(made) = encoded.frame().now_or_never() {
                if let Some(made) = made.map_err(said)? {
                    packer.picture(&made, &encoded)?;
                }
            }
            if encoder.queue_size() <= QUEUE {
                break;
            }
            turns.wait().await;
            step(progress.done.load(Ordering::Relaxed))?;
        }
    }
    encoder.flush().await.map_err(said)?;
    drop(encoder);
    while let Some(made) = encoded.frame().await.map_err(said)? {
        packer.picture(&made, &encoded)?;
    }
    packer.sound_until(f64::MAX)?;
    packer.muxer.finish_in_place().map_err(|error| error.to_string())?;
    let mut file = packer.muxer.into_writer().into_inner();
    if options.codec == VideoCodec::Vp9 {
        name_vp9_colours(&mut file);
    }
    download(&name, &[crate::export::web::blob(&file)?])?;
    Ok(seconds)
}
