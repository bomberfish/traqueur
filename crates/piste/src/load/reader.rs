//! Bounds-checked reading of module files, shared by every loader.
//!
//! Module files in the wild are frequently truncated or malformed, so
//! nothing here can panic: every read returns a [`Result`], and the
//! lenient helpers return what is there.

/// Why a file could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// Not a file of the format the loader handles.
    NotThisFormat,
    /// The file ends before the data it promises.
    Truncated,
    /// The file is recognised but uses something unsupported.
    Unsupported(&'static str),
    /// The file contradicts itself.
    Invalid(&'static str),
}

impl core::fmt::Display for LoadError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            LoadError::NotThisFormat => write!(f, "not a recognised module"),
            LoadError::Truncated => write!(f, "the file is cut short"),
            LoadError::Unsupported(what) => write!(f, "unsupported: {what}"),
            LoadError::Invalid(what) => write!(f, "invalid file: {what}"),
        }
    }
}

impl std::error::Error for LoadError {}

pub type Result<T> = core::result::Result<T, LoadError>;

/// A cursor over the file.
#[derive(Clone, Copy)]
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, pos: 0 }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    /// Moves to an absolute offset, which must lie within the file.
    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return Err(LoadError::Truncated);
        }
        self.pos = pos;
        Ok(())
    }

    pub fn skip(&mut self, count: usize) -> Result<()> {
        self.seek(self.pos.checked_add(count).ok_or(LoadError::Truncated)?)
    }

    /// A reader positioned at an absolute offset, leaving this one alone.
    pub fn at(&self, pos: usize) -> Result<Reader<'a>> {
        let mut reader = *self;
        reader.seek(pos)?;
        Ok(reader)
    }

    /// The next `count` bytes.
    pub fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(count).ok_or(LoadError::Truncated)?;
        let bytes = self.data.get(self.pos..end).ok_or(LoadError::Truncated)?;
        self.pos = end;
        Ok(bytes)
    }

    /// Up to `count` bytes: fewer if the file ends first. For sample data,
    /// which truncated files commonly lack the tail of.
    pub fn bytes_lenient(&mut self, count: usize) -> &'a [u8] {
        let end = self.pos.saturating_add(count).min(self.data.len());
        let bytes = &self.data[self.pos.min(end)..end];
        self.pos = end;
        bytes
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.u8()? as i8)
    }

    pub fn u16le(&mut self) -> Result<u16> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub fn u16be(&mut self) -> Result<u16> {
        let bytes = self.bytes(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    pub fn u32le(&mut self) -> Result<u32> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn u32be(&mut self) -> Result<u32> {
        let bytes = self.bytes(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// A fixed-width text field: stops at the first NUL, trailing spaces
    /// trimmed, bytes above 127 read as code page 437.
    pub fn string(&mut self, width: usize) -> Result<String> {
        Ok(decode_text(self.bytes(width)?))
    }
}

/// Code page 437's upper half, the encoding PC trackers wrote names in.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ', 'ô',
    'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º',
    '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗',
    '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', 'α', 'ß', 'Γ', 'π',
    'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈',
    '°', '∙', '·', '√', 'ⁿ', '²', '■', ' ',
];

/// Decodes a text field: up to the first NUL, control characters as
/// spaces, high bytes as code page 437, trailing whitespace trimmed.
pub fn decode_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    let text: String = bytes[..end]
        .iter()
        .map(|byte| match *byte {
            0..=31 | 127 => ' ',
            byte @ 32..=126 => byte as char,
            byte => CP437_HIGH[byte as usize - 128],
        })
        .collect();
    text.trim_end().to_string()
}

/// How PCM sample data is laid out on disk.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pcm {
    pub bits16: bool,
    /// Unsigned on disk (S3M, some IT) rather than two's complement.
    pub unsigned: bool,
    /// Each value is the difference from the one before (XM, IT option).
    pub delta: bool,
    pub big_endian: bool,
    /// Two channels: `Some(true)` interleaved, `Some(false)` left block
    /// then right block.
    pub stereo: Option<bool>,
}

impl Pcm {
    /// Bytes on disk for `frames` frames.
    pub fn byte_len(&self, frames: usize) -> usize {
        frames
            .saturating_mul(if self.bits16 { 2 } else { 1 })
            .saturating_mul(if self.stereo.is_some() { 2 } else { 1 })
    }

    /// Decodes up to `frames` frames from `bytes` into 16-bit values: the
    /// left (or only) channel, and the right channel, which is empty for
    /// mono data. If `bytes` is short the result is padded with silence to
    /// `frames`.
    pub fn decode(&self, bytes: &[u8], frames: usize) -> (Vec<i16>, Vec<i16>) {
        let width = if self.bits16 { 2 } else { 1 };
        let channels = if self.stereo.is_some() { 2 } else { 1 };
        // One channel's values, starting at `offset` and `stride` bytes apart.
        let channel = |offset: usize, stride: usize| -> Vec<i16> {
            let mut out = Vec::with_capacity(frames);
            let mut previous: i16 = 0;
            for frame in 0..frames {
                let at = offset + frame * stride;
                let raw: i16 = if self.bits16 {
                    match bytes.get(at..at + 2) {
                        Some(pair) if self.big_endian => i16::from_be_bytes([pair[0], pair[1]]),
                        Some(pair) => i16::from_le_bytes([pair[0], pair[1]]),
                        None => break,
                    }
                } else {
                    match bytes.get(at) {
                        Some(byte) => *byte as i8 as i16,
                        None => break,
                    }
                };
                let value = if self.delta {
                    // Deltas wrap at the sample's own width.
                    let sum = previous.wrapping_add(raw);
                    previous = if self.bits16 { sum } else { sum as i8 as i16 };
                    previous
                } else {
                    raw
                };
                let signed = if self.unsigned {
                    if self.bits16 { (value as u16 ^ 0x8000) as i16 } else { (value as u8 ^ 0x80) as i8 as i16 }
                } else {
                    value
                };
                out.push(if self.bits16 { signed } else { signed << 8 });
            }
            out.resize(frames, 0);
            out
        };

        match self.stereo {
            None => (channel(0, width), Vec::new()),
            Some(true) => (channel(0, width * channels), channel(width, width * channels)),
            Some(false) => (channel(0, width), channel(frames * width, width)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stop_at_the_end() {
        let mut reader = Reader::new(&[1, 2, 3]);
        assert_eq!(reader.u16le(), Ok(0x0201));
        assert_eq!(reader.u16le(), Err(LoadError::Truncated));
        assert_eq!(reader.u8(), Ok(3));
        assert_eq!(reader.bytes_lenient(10), &[] as &[u8]);
        assert!(reader.seek(4).is_err());
    }

    #[test]
    fn text_fields() {
        assert_eq!(decode_text(b"hello  \0junk"), "hello");
        assert_eq!(decode_text(&[b'a', 0x81, b'b']), "aüb");
        assert_eq!(decode_text(&[b'x', 1, b'y']), "x y");
    }

    #[test]
    fn pcm_decoding() {
        let mono = |pcm: Pcm, bytes: &[u8], frames: usize| pcm.decode(bytes, frames).0;
        let pcm8 = Pcm::default();
        assert_eq!(mono(pcm8, &[0x7F, 0x80, 0x01], 4), vec![0x7F00, -0x8000, 0x0100, 0]);
        let unsigned8 = Pcm { unsigned: true, ..Pcm::default() };
        assert_eq!(mono(unsigned8, &[0x80, 0xFF, 0x00], 3), vec![0, 0x7F00, -0x8000]);
        let delta8 = Pcm { delta: true, ..Pcm::default() };
        assert_eq!(mono(delta8, &[1, 1, 0xFE], 3), vec![0x0100, 0x0200, 0]);
        let le16 = Pcm { bits16: true, ..Pcm::default() };
        assert_eq!(mono(le16, &[0x34, 0x12, 0xFF, 0xFF], 2), vec![0x1234, -1]);
        let delta16 = Pcm { bits16: true, delta: true, ..Pcm::default() };
        assert_eq!(mono(delta16, &[0x10, 0x00, 0x10, 0x00], 2), vec![0x10, 0x20]);
        assert!(pcm8.decode(&[1, 2], 2).1.is_empty());

        let split = Pcm { stereo: Some(false), ..Pcm::default() };
        assert_eq!(split.decode(&[0x10, 0x20, 0x30, 0x40], 2), (vec![0x1000, 0x2000], vec![0x3000, 0x4000]));
        assert_eq!(split.byte_len(2), 4);
        let interleaved = Pcm { stereo: Some(true), ..Pcm::default() };
        assert_eq!(interleaved.decode(&[0x10, 0x20, 0x30, 0x40], 2), (vec![0x1000, 0x3000], vec![0x2000, 0x4000]));
        // A stereo delta stream keeps a running value per channel.
        let delta = Pcm { stereo: Some(false), delta: true, ..Pcm::default() };
        assert_eq!(delta.decode(&[1, 1, 2, 2], 2), (vec![0x0100, 0x0200], vec![0x0200, 0x0400]));
    }
}

/// ModPlug's 4-bit packing of 8-bit samples: a table of sixteen steps, then
/// half a byte a frame, low half first, each naming the step to take from
/// the frame before. Returns `frames` frames (silence where the data runs
/// out) and whether the data was all there.
pub fn modplug_adpcm(table: &[u8], packed: &[u8], frames: usize) -> (Vec<i16>, bool) {
    let mut data = Vec::with_capacity(frames + 1);
    let mut value = 0i8;
    if table.len() == 16 {
        for byte in packed {
            for step in [byte & 15, byte >> 4] {
                value = value.wrapping_add(table[step as usize] as i8);
                data.push((value as i16) << 8);
            }
        }
    }
    let complete = data.len() >= frames;
    data.resize(frames, 0);
    (data, complete)
}
