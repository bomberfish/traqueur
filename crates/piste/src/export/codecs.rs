//! One encoder for each kind of file, all taking the rendered sound a
//! block at a time.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::num::{NonZeroU8, NonZeroU32};
use std::path::Path;

use super::{Aac, Depth, Dither, Encoding, Error, Flac, Metadata, Mp3, Opus, RATE, Vorbis, Wav, tags};

/// What the tags written afterwards need to know about the encoding.
#[derive(Default)]
pub(super) struct Finished {
    /// For AAC: the encoder's delay, the padding after the end and the
    /// frames of real sound, for the iTunes gapless tag.
    pub gapless: Option<(u32, u32, u64)>,
}

pub(super) trait Encoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error>;
    fn finish(self: Box<Self>) -> Result<Finished, Error>;
}

pub(super) fn open(path: &Path, encoding: &Encoding, metadata: &Metadata) -> Result<Box<dyn Encoder>, Error> {
    let file = || -> Result<BufWriter<File>, Error> { Ok(BufWriter::with_capacity(1 << 16, File::create(path)?)) };
    Ok(match *encoding {
        Encoding::Wav(settings) => Box::new(WavEncoder::new(path, settings)?),
        Encoding::Flac(settings) => Box::new(FlacEncoder::new(file()?, settings)?),
        Encoding::Mp3(settings) => Box::new(Mp3Encoder::new(file()?, settings)?),
        Encoding::Aac(settings) => Box::new(AacEncoder::new(file()?, settings)?),
        Encoding::Vorbis(settings) => Box::new(VorbisEncoder::new(file()?, settings, metadata)?),
        Encoding::Opus(settings) => Box::new(OpusEncoder::new(file()?, settings, metadata)?),
    })
}

fn encoder_error(error: impl std::fmt::Display) -> Error {
    Error::Encoder(error.to_string())
}

/// A stream serial for an Ogg file: fixed for a given title, so the same
/// song always makes the same file.
fn ogg_serial(metadata: &Metadata) -> u32 {
    metadata.title.bytes().fold(0x811c_9dc5u32, |hash, byte| (hash ^ byte as u32).wrapping_mul(0x0100_0193))
}

// ---- WAV ------------------------------------------------------------------------

struct WavEncoder {
    writer: hound::WavWriter<BufWriter<File>>,
    depth: Depth,
    dither: Dither,
}

impl WavEncoder {
    fn new(path: &Path, settings: Wav) -> Result<WavEncoder, Error> {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: RATE,
            bits_per_sample: match settings.depth {
                Depth::Sixteen => 16,
                Depth::TwentyFour => 24,
            },
            sample_format: hound::SampleFormat::Int,
        };
        let writer = hound::WavWriter::create(path, spec).map_err(wav_error)?;
        Ok(WavEncoder { writer, depth: settings.depth, dither: Dither::new() })
    }
}

fn wav_error(error: hound::Error) -> Error {
    match error {
        hound::Error::IoError(error) => Error::Io(error),
        other => encoder_error(other),
    }
}

impl Encoder for WavEncoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        for (&left, &right) in left.iter().zip(right) {
            for sample in [left, right] {
                match self.depth {
                    Depth::Sixteen => self.writer.write_sample(self.dither.quantise(sample)),
                    Depth::TwentyFour => self.writer.write_sample(to_24_bits(sample)),
                }
                .map_err(wav_error)?;
            }
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<Finished, Error> {
        self.writer.finalize().map_err(wav_error)?;
        Ok(Finished::default())
    }
}

/// 24 bits need no dither: the rounding is far below anything audible.
fn to_24_bits(sample: f32) -> i32 {
    (sample as f64 * 8_388_607.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32
}

// ---- FLAC ------------------------------------------------------------------------

/// Frames are encoded as the sound comes and written straight out; the
/// stream header, which holds the totals, is written again at the end.
struct FlacEncoder {
    out: BufWriter<File>,
    config: flacenc::error::Verified<flacenc::config::Encoder>,
    info: flacenc::component::StreamInfo,
    buffer: (flacenc::source::FrameBuf, flacenc::source::Context),
    block_size: usize,
    /// Interleaved samples waiting for a whole block.
    pending: Vec<i32>,
    depth: Depth,
    dither: Dither,
    sink: flacenc::bitsink::ByteSink,
}

impl FlacEncoder {
    fn new(mut out: BufWriter<File>, settings: Flac) -> Result<FlacEncoder, Error> {
        use flacenc::error::Verify;
        let bits = match settings.depth {
            Depth::Sixteen => 16,
            Depth::TwentyFour => 24,
        };
        let level = settings.level.min(8);
        let mut config = flacenc::config::Encoder::default();
        // The reference encoder's levels, roughly: fixed predictors only up
        // to 2, then linear prediction of rising order.
        config.block_size = if level <= 2 { 1152 } else { 4096 };
        config.multithread = false;
        config.subframe_coding.use_lpc = level > 2;
        config.subframe_coding.qlpc.lpc_order = match level {
            0..=4 => 8.min(level as usize * 2 + 2),
            5 | 6 => 8,
            7 => 10,
            _ => 12,
        };
        let block_size = config.block_size;
        let config = config.into_verified().map_err(|(_, error)| encoder_error(error))?;
        let mut info = flacenc::component::StreamInfo::new(RATE as usize, 2, bits).map_err(encoder_error)?;
        info.set_block_sizes(block_size, block_size).map_err(encoder_error)?;
        let buffer = (
            flacenc::source::FrameBuf::with_size(2, block_size).map_err(encoder_error)?,
            flacenc::source::Context::new(bits, 2),
        );
        out.write_all(&flac_header(&info)?)?;
        Ok(FlacEncoder {
            out,
            config,
            info,
            buffer,
            block_size,
            pending: Vec::with_capacity(block_size * 4),
            depth: settings.depth,
            dither: Dither::new(),
            sink: flacenc::bitsink::ByteSink::new(),
        })
    }

    fn encode(&mut self, frames: usize) -> Result<(), Error> {
        use flacenc::component::BitRepr;
        use flacenc::source::Fill;
        self.buffer.fill_interleaved(&self.pending[..frames * 2]).map_err(encoder_error)?;
        let number = self.buffer.1.current_frame_number().unwrap_or(0);
        let frame = flacenc::encode_fixed_size_frame(&self.config, &self.buffer.0, number, &self.info)
            .map_err(encoder_error)?;
        self.info.update_frame_info(&frame);
        self.sink.clear();
        frame.write(&mut self.sink).map_err(encoder_error)?;
        self.out.write_all(self.sink.as_slice())?;
        self.pending.drain(..frames * 2);
        Ok(())
    }
}

impl Encoder for FlacEncoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        for (&left, &right) in left.iter().zip(right) {
            for sample in [left, right] {
                self.pending.push(match self.depth {
                    Depth::Sixteen => self.dither.quantise(sample) as i32,
                    Depth::TwentyFour => to_24_bits(sample),
                });
            }
        }
        while self.pending.len() >= self.block_size * 2 {
            self.encode(self.block_size)?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Finished, Error> {
        if !self.pending.is_empty() {
            self.encode(self.pending.len() / 2)?;
        }
        let digest = self.buffer.1.md5_digest();
        self.info.set_md5_digest(&digest);
        let header = flac_header(&self.info)?;
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&header)?;
        self.out.flush()?;
        Ok(Finished::default())
    }
}

/// The `fLaC` marker and the stream information block, which is all
/// the header there is until tags are added.
fn flac_header(info: &flacenc::component::StreamInfo) -> Result<Vec<u8>, Error> {
    use flacenc::component::BitRepr;
    let mut info = info.clone();
    if info.min_frame_size() > info.max_frame_size() {
        // Nothing encoded yet: the sizes are unknown, which is zero.
        info.set_frame_sizes(0, 0).map_err(encoder_error)?;
    }
    let stream = flacenc::component::Stream::with_stream_info(info);
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream.write(&mut sink).map_err(encoder_error)?;
    Ok(sink.as_slice().to_vec())
}

// ---- MP3 --------------------------------------------------------------------------

struct Mp3Encoder {
    out: BufWriter<File>,
    lame: mp3lame_encoder::Encoder,
    buffer: Vec<u8>,
}

impl Mp3Encoder {
    fn new(out: BufWriter<File>, settings: Mp3) -> Result<Mp3Encoder, Error> {
        use mp3lame_encoder::{Bitrate, Builder, Quality, VbrMode};
        let quality = |level: u8| match level {
            0 => Quality::Best,
            1 => Quality::SecondBest,
            2 => Quality::NearBest,
            3 => Quality::VeryNice,
            4 => Quality::Nice,
            5 => Quality::Good,
            6 => Quality::Decent,
            7 => Quality::Ok,
            8 => Quality::SecondWorst,
            _ => Quality::Worst,
        };
        let mut builder = Builder::new().ok_or_else(|| encoder_error("LAME could not start"))?;
        builder.set_num_channels(2).map_err(encoder_error)?;
        builder.set_sample_rate(RATE).map_err(encoder_error)?;
        // The algorithm's thoroughness (LAME's -q), not the bitrate.
        builder.set_quality(Quality::NearBest).map_err(encoder_error)?;
        match settings {
            Mp3::Vbr(level) => {
                builder.set_vbr_mode(VbrMode::Mtrh).map_err(encoder_error)?;
                builder.set_vbr_quality(quality(level)).map_err(encoder_error)?;
            }
            Mp3::Cbr(kbps) => {
                let rates = [
                    (32, Bitrate::Kbps32),
                    (40, Bitrate::Kbps40),
                    (48, Bitrate::Kbps48),
                    (64, Bitrate::Kbps64),
                    (80, Bitrate::Kbps80),
                    (96, Bitrate::Kbps96),
                    (112, Bitrate::Kbps112),
                    (128, Bitrate::Kbps128),
                    (160, Bitrate::Kbps160),
                    (192, Bitrate::Kbps192),
                    (224, Bitrate::Kbps224),
                    (256, Bitrate::Kbps256),
                    (320, Bitrate::Kbps320),
                ];
                let (_, rate) =
                    rates.into_iter().min_by_key(|&(rate, _): &(u32, _)| rate.abs_diff(kbps)).unwrap_or(rates[0]);
                builder.set_vbr_mode(VbrMode::Off).map_err(encoder_error)?;
                builder.set_brate(rate).map_err(encoder_error)?;
            }
        }
        // The Xing/LAME header frame: the length, for seeking, and the
        // encoder's delay and padding, for gapless playback.
        builder.set_to_write_vbr_tag(true).map_err(encoder_error)?;
        let lame = builder.build().map_err(encoder_error)?;
        Ok(Mp3Encoder { out, lame, buffer: Vec::new() })
    }
}

impl Encoder for Mp3Encoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        let left: Vec<f32> = left.iter().map(|sample| sample.clamp(-1.0, 1.0)).collect();
        let right: Vec<f32> = right.iter().map(|sample| sample.clamp(-1.0, 1.0)).collect();
        self.buffer.clear();
        self.buffer.reserve(mp3lame_encoder::max_required_buffer_size(left.len()));
        let input = mp3lame_encoder::DualPcm { left: &left, right: &right };
        self.lame.encode_to_vec(input, &mut self.buffer).map_err(encoder_error)?;
        self.out.write_all(&self.buffer)?;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Finished, Error> {
        self.buffer.clear();
        self.buffer.reserve(7200);
        self.lame.flush_to_vec::<mp3lame_encoder::FlushNoGap>(&mut self.buffer).map_err(encoder_error)?;
        self.out.write_all(&self.buffer)?;
        // The header frame at the start was a placeholder until now.
        let mut header = Vec::with_capacity(self.lame.lame_tag_size());
        if self.lame.lame_tag_encode_to_vec(&mut header).is_some() {
            self.out.seek(SeekFrom::Start(0))?;
            self.out.write_all(&header)?;
        }
        self.out.flush()?;
        Ok(Finished::default())
    }
}

// ---- AAC ----------------------------------------------------------------------------

struct AacEncoder {
    fdk: fdk_aac::enc::Encoder,
    muxer: muxide::api::Muxer<BufWriter<File>>,
    frame_length: u32,
    delay: u32,
    /// Interleaved samples not yet taken by the encoder.
    pending: Vec<i16>,
    output: Vec<u8>,
    frames_in: u64,
    frames_out: u64,
    dither: Dither,
}

impl AacEncoder {
    fn new(out: BufWriter<File>, settings: Aac) -> Result<AacEncoder, Error> {
        use fdk_aac::enc::{AudioObjectType, BitRate, ChannelMode, EncoderParams, Transport};
        let bit_rate = match settings {
            Aac::Vbr(level) => match level.clamp(1, 5) {
                1 => BitRate::VbrVeryLow,
                2 => BitRate::VbrLow,
                3 => BitRate::VbrMedium,
                4 => BitRate::VbrHigh,
                _ => BitRate::VbrVeryHigh,
            },
            Aac::Bitrate(kbps) => BitRate::Cbr(kbps.clamp(32, 512) * 1000),
        };
        let fdk = fdk_aac::enc::Encoder::new(EncoderParams {
            bit_rate,
            sample_rate: RATE,
            // The muxer takes ADTS frames and keeps the raw payload.
            transport: Transport::Adts,
            channels: ChannelMode::Stereo,
            audio_object_type: AudioObjectType::Mpeg4LowComplexity,
        })
        .map_err(encoder_error)?;
        let info = fdk.info().map_err(encoder_error)?;
        // The whole file is put together when it is finished, so the index
        // can come first and players can start before reading it all.
        let muxer = muxide::api::MuxerBuilder::new(out)
            .audio(muxide::api::AudioCodec::Aac(muxide::api::AacProfile::Lc), RATE, 2)
            .with_fast_start(true)
            .build()
            .map_err(encoder_error)?;
        Ok(AacEncoder {
            fdk,
            muxer,
            frame_length: info.frameLength.max(1),
            delay: info.nDelay,
            pending: Vec::new(),
            output: vec![0; (info.maxOutBufBytes as usize).max(8192)],
            frames_in: 0,
            frames_out: 0,
            dither: Dither::new(),
        })
    }

    /// Hands the encoder what it will take and muxes what it gives back.
    fn pump(&mut self) -> Result<(), Error> {
        let mut start = 0;
        while start < self.pending.len() {
            let info = self.fdk.encode(&self.pending[start..], &mut self.output).map_err(encoder_error)?;
            if info.output_size > 0 {
                self.muxer.encode_audio(&self.output[..info.output_size], self.frame_length).map_err(encoder_error)?;
                self.frames_out += self.frame_length as u64;
            }
            if info.input_consumed == 0 && info.output_size == 0 {
                break;
            }
            start += info.input_consumed;
        }
        self.pending.drain(..start.min(self.pending.len()));
        Ok(())
    }
}

impl Encoder for AacEncoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        for (&left, &right) in left.iter().zip(right) {
            self.pending.push(self.dither.quantise(left));
            self.pending.push(self.dither.quantise(right));
        }
        self.frames_in += left.len().min(right.len()) as u64;
        self.pump()
    }

    fn finish(mut self: Box<Self>) -> Result<Finished, Error> {
        // The encoder runs `delay` frames behind: silence pushes the end of
        // the sound out of it, and the gapless tag says what to drop.
        let wanted = self.frames_in + self.delay as u64;
        let silence = vec![0i16; self.frame_length as usize * 2];
        let mut rounds = 0;
        while self.frames_out < wanted && rounds < 64 {
            self.pending.extend_from_slice(&silence);
            self.pump()?;
            rounds += 1;
        }
        let padding = self.frames_out.saturating_sub(wanted) as u32;
        let gapless = Some((self.delay, padding, self.frames_in));
        self.muxer.finish().map_err(encoder_error)?;
        Ok(Finished { gapless })
    }
}

// ---- Vorbis ---------------------------------------------------------------------------

struct VorbisEncoder {
    encoder: vorbis_rs::VorbisEncoder<BufWriter<File>>,
}

impl VorbisEncoder {
    fn new(out: BufWriter<File>, settings: Vorbis, metadata: &Metadata) -> Result<VorbisEncoder, Error> {
        let rate = NonZeroU32::new(RATE).unwrap_or(NonZeroU32::MIN);
        let channels = NonZeroU8::new(2).unwrap_or(NonZeroU8::MIN);
        let mut builder =
            vorbis_rs::VorbisEncoderBuilder::new_with_serial(rate, channels, out, ogg_serial(metadata) as i32);
        builder.bitrate_management_strategy(vorbis_rs::VorbisBitrateManagementStrategy::QualityVbr {
            target_quality: settings.quality.clamp(-2.0, 10.0) / 10.0,
        });
        // libvorbis writes the comment header itself.
        builder.comment_tags(tags::vorbis_comments(metadata)).map_err(encoder_error)?;
        Ok(VorbisEncoder { encoder: builder.build().map_err(encoder_error)? })
    }
}

impl Encoder for VorbisEncoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        if left.is_empty() {
            return Ok(());
        }
        self.encoder.encode_audio_block([left, right]).map_err(encoder_error)
    }

    fn finish(self: Box<Self>) -> Result<Finished, Error> {
        let mut out = self.encoder.finish().map_err(encoder_error)?;
        out.flush()?;
        Ok(Finished::default())
    }
}

// ---- Opus -------------------------------------------------------------------------------

/// Samples per channel in each Opus packet: 20 ms.
const OPUS_FRAME: usize = 960;
/// Packets on each Ogg page: about a second.
const OPUS_PAGE: u32 = 50;

/// Ogg Opus as RFC 7845 lays it out: the identification header (with the
/// encoder's look-ahead as pre-skip) and the comment header on pages of
/// their own, then pages of packets whose granule positions count samples
/// decoded, the last one cut back to where the sound ends.
struct OpusEncoder {
    opus: opus::Encoder,
    writer: ogg::PacketWriter<'static, BufWriter<File>>,
    serial: u32,
    pre_skip: u64,
    /// Interleaved samples waiting for a whole packet.
    pending: Vec<f32>,
    frames_in: u64,
    /// Samples per channel in the packets made so far.
    granule: u64,
    /// The last packet made, held back until it is known whether it ends
    /// the stream.
    held: Option<(Vec<u8>, u64)>,
    packets_on_page: u32,
    packet: Vec<u8>,
}

impl OpusEncoder {
    fn new(out: BufWriter<File>, settings: Opus, metadata: &Metadata) -> Result<OpusEncoder, Error> {
        let mut opus =
            opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::Audio).map_err(encoder_error)?;
        opus.set_bitrate(opus::Bitrate::Bits(settings.bitrate.clamp(6, 510) as i32 * 1000)).map_err(encoder_error)?;
        let pre_skip = opus.get_lookahead().map_err(encoder_error)?.max(0) as u64;
        let serial = ogg_serial(metadata);
        let mut writer = ogg::PacketWriter::new(out);

        let mut head = b"OpusHead".to_vec();
        head.push(1); // version
        head.push(2); // channels
        head.extend_from_slice(&(pre_skip as u16).to_le_bytes());
        head.extend_from_slice(&RATE.to_le_bytes()); // the input's rate
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family: mono or stereo
        writer.write_packet(head, serial, ogg::PacketWriteEndInfo::EndPage, 0)?;

        let mut comments = b"OpusTags".to_vec();
        let vendor = format!("piste with libopus {}", opus::version());
        let push = |bytes: &mut Vec<u8>, text: &str| {
            bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        };
        push(&mut comments, &vendor);
        let list = tags::vorbis_comments(metadata);
        comments.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for (key, value) in &list {
            push(&mut comments, &format!("{key}={value}"));
        }
        writer.write_packet(comments, serial, ogg::PacketWriteEndInfo::EndPage, 0)?;

        Ok(OpusEncoder {
            opus,
            writer,
            serial,
            pre_skip,
            pending: Vec::with_capacity(OPUS_FRAME * 4),
            frames_in: 0,
            granule: 0,
            held: None,
            packets_on_page: 0,
            packet: vec![0; 4000],
        })
    }

    /// Encodes one packet from the front of `pending`.
    fn encode(&mut self) -> Result<(), Error> {
        let size = self.opus.encode_float(&self.pending[..OPUS_FRAME * 2], &mut self.packet).map_err(encoder_error)?;
        self.pending.drain(..OPUS_FRAME * 2);
        self.granule += OPUS_FRAME as u64;
        if let Some((packet, granule)) = self.held.take() {
            self.packets_on_page += 1;
            let end = if self.packets_on_page >= OPUS_PAGE {
                self.packets_on_page = 0;
                ogg::PacketWriteEndInfo::EndPage
            } else {
                ogg::PacketWriteEndInfo::NormalPacket
            };
            self.writer.write_packet(packet, self.serial, end, granule)?;
        }
        self.held = Some((self.packet[..size].to_vec(), self.granule));
        Ok(())
    }
}

impl Encoder for OpusEncoder {
    fn write(&mut self, left: &[f32], right: &[f32]) -> Result<(), Error> {
        for (&left, &right) in left.iter().zip(right) {
            self.pending.push(left);
            self.pending.push(right);
        }
        self.frames_in += left.len().min(right.len()) as u64;
        while self.pending.len() >= OPUS_FRAME * 2 {
            self.encode()?;
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Finished, Error> {
        // The decoder's first `pre_skip` samples are the encoder warming
        // up, so the sound ends that much later than it went in: silence
        // carries it through, and the last granule position marks the end.
        let end = self.pre_skip + self.frames_in;
        while self.granule < end {
            let short = OPUS_FRAME * 2 - self.pending.len() % (OPUS_FRAME * 2);
            self.pending.extend(std::iter::repeat_n(0.0, short));
            while self.pending.len() >= OPUS_FRAME * 2 {
                self.encode()?;
            }
        }
        if let Some((packet, _)) = self.held.take() {
            self.writer.write_packet(packet, self.serial, ogg::PacketWriteEndInfo::EndStream, end)?;
        }
        self.writer.inner_mut().flush()?;
        Ok(Finished::default())
    }
}
