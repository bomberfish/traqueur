//! Files made from packets some other encoder made: AAC in an MP4 (.m4a)
//! container and Opus in Ogg. For programs with encoders of their own to
//! use, such as a browser's WebCodecs, or a GPU's.

use std::io::{Cursor, Seek, Write};

use super::codecs::{Finished, encoder_error, ogg_serial};
use super::{Error, Kind, Metadata, RATE, tags};

/// Samples per channel in each packet given to [`OpusFile`]: 20 ms.
pub const OPUS_FRAME: usize = 960;
/// Samples per channel in each packet given to [`AacFile`].
pub const AAC_FRAME: usize = 1024;
/// Opus packets on each Ogg page: about a second.
const OPUS_PAGE: u32 = 50;

/// Ogg Opus as RFC 7845 lays it out: the identification header (with the
/// encoder's look-ahead as pre-skip) and the comment header on pages of
/// their own, then pages of packets whose granule positions count samples
/// decoded, the last one cut back to where the sound ends.
pub(super) struct OggOpus<W: Write> {
    writer: ogg::PacketWriter<'static, W>,
    serial: u32,
    pre_skip: u64,
    granule: u64,
    /// The last packet, held back until it is known whether it ends the
    /// stream.
    held: Option<(Vec<u8>, u64)>,
    packets_on_page: u32,
}

impl<W: Write + Seek> OggOpus<W> {
    pub(super) fn start(out: W, pre_skip: u16, vendor: &str, metadata: &Metadata) -> Result<OggOpus<W>, Error> {
        let serial = ogg_serial(metadata);
        let mut writer = ogg::PacketWriter::new(out);

        let mut head = b"OpusHead".to_vec();
        head.push(1); // version
        head.push(2); // channels
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&RATE.to_le_bytes()); // the input's rate
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // channel mapping family: mono or stereo
        writer.write_packet(head, serial, ogg::PacketWriteEndInfo::EndPage, 0)?;

        let mut comments = b"OpusTags".to_vec();
        let push = |bytes: &mut Vec<u8>, text: &str| {
            bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        };
        push(&mut comments, vendor);
        let list = tags::vorbis_comments(metadata);
        comments.extend_from_slice(&(list.len() as u32).to_le_bytes());
        for (key, value) in &list {
            push(&mut comments, &format!("{key}={value}"));
        }
        writer.write_packet(comments, serial, ogg::PacketWriteEndInfo::EndPage, 0)?;
        Ok(OggOpus { writer, serial, pre_skip: pre_skip as u64, granule: 0, held: None, packets_on_page: 0 })
    }

    pub(super) fn packet(&mut self, packet: Vec<u8>) -> Result<(), Error> {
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
        self.granule += OPUS_FRAME as u64;
        self.held = Some((packet, self.granule));
        Ok(())
    }

    /// Ends the stream after `frames` of sound.
    pub(super) fn end(&mut self, frames: u64) -> Result<(), Error> {
        if let Some((packet, granule)) = self.held.take() {
            let end = (self.pre_skip + frames).min(granule);
            self.writer.write_packet(packet, self.serial, ogg::PacketWriteEndInfo::EndStream, end)?;
        }
        self.writer.inner_mut().flush()?;
        Ok(())
    }
}

/// An `.opus` file from the stereo packets of an Opus encoder run at
/// [`RATE`], [`OPUS_FRAME`] samples each.
pub struct OpusFile(OggOpus<Cursor<Vec<u8>>>);

impl OpusFile {
    /// `pre_skip` is how far the encoder runs behind, in samples (its
    /// look-ahead), and `vendor` its name.
    pub fn new(pre_skip: u16, vendor: &str, metadata: &Metadata) -> Result<OpusFile, Error> {
        Ok(OpusFile(OggOpus::start(Cursor::default(), pre_skip, vendor, metadata)?))
    }

    pub fn packet(&mut self, packet: Vec<u8>) -> Result<(), Error> {
        self.0.packet(packet)
    }

    /// The file, for a song of `frames` samples. Enough packets are wanted
    /// to cover those after the pre-skip.
    pub fn finish(mut self, frames: u64) -> Result<Vec<u8>, Error> {
        self.0.end(frames)?;
        Ok(std::mem::take(self.0.writer.inner_mut()).into_inner())
    }
}

/// The header an AAC-LC packet has in an ADTS stream, which is how the MP4
/// writer takes them: stereo at 48 kHz.
pub fn adts_header(length: usize) -> [u8; 7] {
    let length = length + 7;
    // Low complexity, sampling frequency 3 (48 kHz), channel layout 2.
    [
        0xff,
        0xf1,
        0b01_0011_00,
        0b10_0000_00 | (length >> 11) as u8 & 3,
        (length >> 3) as u8,
        (length << 5) as u8 | 0x1f,
        0xfc,
    ]
}

/// An `.m4a` file from the raw stereo AAC-LC packets of an encoder run at
/// [`RATE`], [`AAC_FRAME`] samples each.
pub struct AacFile {
    muxer: muxide::api::Muxer<Cursor<Vec<u8>>>,
    packets: u64,
}

impl AacFile {
    pub fn new() -> Result<AacFile, Error> {
        let muxer = muxide::api::MuxerBuilder::new(Cursor::default())
            .audio(muxide::api::AudioCodec::Aac(muxide::api::AacProfile::Lc), RATE, 2)
            .with_fast_start(true)
            .build()
            .map_err(encoder_error)?;
        Ok(AacFile { muxer, packets: 0 })
    }

    pub fn packet(&mut self, packet: &[u8]) -> Result<(), Error> {
        let mut framed = adts_header(packet.len()).to_vec();
        framed.extend_from_slice(packet);
        self.packets += 1;
        self.muxer.encode_audio(&framed, AAC_FRAME as u32).map_err(encoder_error)
    }

    /// The file, for a song of `frames` samples from an encoder running
    /// `delay` samples behind.
    pub fn finish(mut self, delay: u32, frames: u64, metadata: &Metadata) -> Result<Vec<u8>, Error> {
        self.muxer.finish_in_place().map_err(encoder_error)?;
        let mut file = self.muxer.into_writer();
        let padding = (self.packets * AAC_FRAME as u64).saturating_sub(delay as u64 + frames) as u32;
        let finished = Finished { gapless: Some((delay, padding, frames)) };
        tags::write(&mut file, Kind::Aac, metadata, &finished)?;
        Ok(file.into_inner())
    }
}
