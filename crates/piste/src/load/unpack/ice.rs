//! Pack-Ice (`Ice!` and `ICE!`), a packer from the Atari ST that was also
//! used on modules. Written after reading the depacker in libxmp (Alice
//! Rowan, MIT), which credits nocash's description of the format.
//!
//! From version 2.1 the file is a signature, the packed length (header
//! included) and the unpacked length, both big-endian, then the stream.
//! Version 1.13 has no header: the stream starts the file, and the unpacked
//! length and `Ice!` are its last eight bytes.
//!
//! The stream is read backwards from its end and the output is written
//! backwards from its end. Control bits come in units of 8 bits (2.2 and
//! later) or 32 bits (1.13 to 2.1), most significant first, with literal
//! bytes lying between the units. The lowest set bit of the first unit only
//! marks where its bits end. `Ice!` with a header is used by both sizes of
//! unit, so both are tried; a wrong choice does not survive the checks.
//!
//! Literal runs and matches alternate until the output is full. From 2.1 a
//! last bit then says whether a picture filter is to be applied: the packer
//! may turn Atari ST bitplanes (four words to sixteen pixels of four bits)
//! into packed pixels first, and this turns them back.

use super::MAX_UNPACKED;
use crate::load::{LoadError, Result};

const HEADER_LEN: usize = 12;
const TRAILER_LEN: usize = 8;
const END_SIGNATURE: &[u8] = b"Ice!";
/// Unpacked bytes per stream byte at the very best: a match of 1033 bytes
/// costs at least 21 bits.
const MAX_RATIO: usize = 394;
/// Eight-byte groups the filter covers when the stream does not say: one
/// Atari ST screen of 32000 bytes.
const SCREEN_GROUPS: usize = 4000;

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Byte,
    Long,
}

#[derive(Clone, Copy, PartialEq)]
enum Version {
    /// 1.13: 32-bit units, a wider long literal run, no filter.
    Old,
    /// 2.1 and later.
    New,
}

/// The stream, read from its last byte towards its first.
struct Stream<'a> {
    data: &'a [u8],
    /// Bytes not yet taken: the next one is `data[left - 1]`.
    left: usize,
    unit: Unit,
    /// Unread control bits, at the top.
    current: u32,
    bits_left: u32,
}

impl<'a> Stream<'a> {
    fn new(data: &'a [u8], unit: Unit) -> Result<Stream<'a>> {
        let mut stream = Stream { data, left: data.len(), unit, current: 0, bits_left: 0 };
        stream.load()?;
        if stream.current == 0 {
            return Err(LoadError::Invalid("Pack-Ice stream without an end mark"));
        }
        // The lowest set bit ends the first unit and is not data. It is
        // left in `current`, below the bits counted.
        stream.bits_left = 31 - stream.current.trailing_zeros();
        Ok(stream)
    }

    fn load(&mut self) -> Result<()> {
        (self.current, self.bits_left) = match self.unit {
            Unit::Byte => ((self.byte()? as u32) << 24, 8),
            Unit::Long => {
                let start = self.left.checked_sub(4).ok_or(LoadError::Truncated)?;
                let bytes = self.data.get(start..self.left).and_then(|b| b.try_into().ok());
                self.left = start;
                (u32::from_be_bytes(bytes.ok_or(LoadError::Truncated)?), 32)
            }
        };
        Ok(())
    }

    fn byte(&mut self) -> Result<u8> {
        self.left = self.left.checked_sub(1).ok_or(LoadError::Truncated)?;
        self.data.get(self.left).copied().ok_or(LoadError::Truncated)
    }

    fn bit(&mut self) -> Result<bool> {
        if self.bits_left == 0 {
            self.load()?;
        }
        let bit = self.current >> 31 != 0;
        self.current <<= 1;
        self.bits_left -= 1;
        Ok(bit)
    }

    fn bits(&mut self, count: u32) -> Result<usize> {
        let mut value = 0usize;
        for _ in 0..count {
            value = value << 1 | self.bit()? as usize;
        }
        Ok(value)
    }

    fn is_spent(&self) -> bool {
        self.left == 0 && self.bits_left == 0
    }

    /// How many literal bytes come next, which may be none.
    fn literal_count(&mut self, version: Version) -> Result<usize> {
        if !self.bit()? {
            return Ok(0);
        }
        if !self.bit()? {
            return Ok(1);
        }
        // Each field with all its bits set passes on to the next.
        let mut count = 2;
        for width in [2, 2, 3] {
            let value = self.bits(width)?;
            count += value;
            if value != (1 << width) - 1 {
                return Ok(count);
            }
        }
        // `count` is 15 here.
        if version == Version::Old {
            return Ok(count + self.bits(10)?);
        }
        let value = self.bits(8)?;
        if value != 255 {
            return Ok(count + value);
        }
        Ok(270 + self.bits(15)?)
    }

    fn match_length(&mut self) -> Result<usize> {
        // Up to four set bits choose the range.
        let mut ones = 0;
        while ones < 4 && self.bit()? {
            ones += 1;
        }
        Ok(match ones {
            0 => 2,
            1 => 3,
            2 => 4 + self.bits(1)?,
            3 => 6 + self.bits(2)?,
            _ => 10 + self.bits(10)?,
        })
    }

    /// How far back the match starts, as stored: at least 1.
    fn match_distance(&mut self, length: usize) -> Result<usize> {
        Ok(if length == 2 {
            if self.bit()? { 65 + self.bits(9)? } else { 1 + self.bits(6)? }
        } else if !self.bit()? {
            33 + self.bits(8)?
        } else if !self.bit()? {
            1 + self.bits(5)?
        } else {
            289 + self.bits(12)?
        })
    }
}

/// Unpacks the whole of `stream`, which must be used up exactly.
fn decode(stream: &[u8], unit: Unit, version: Version, unpacked_len: usize) -> Result<Vec<u8>> {
    let mut bits = Stream::new(stream, unit)?;
    // Built last byte first and turned round at the end, so that it only
    // grows as far as the stream really goes.
    let mut out = Vec::new();
    loop {
        let count = bits.literal_count(version)?;
        if count > unpacked_len - out.len() {
            return Err(LoadError::Invalid("Pack-Ice output overrun"));
        }
        for _ in 0..count {
            out.push(bits.byte()?);
        }
        if out.len() == unpacked_len {
            break;
        }

        let length = bits.match_length()?;
        let stored = bits.match_distance(length)?;
        // The distance from the byte about to be written to its source.
        // 32-bit streams cannot overlap a match with itself; 8-bit ones
        // can only with the stored value 1, which repeats one byte.
        let distance = match unit {
            Unit::Long => stored + length - 1,
            Unit::Byte if stored > 1 => stored + length - 2,
            Unit::Byte => 1,
        };
        if length > unpacked_len - out.len() {
            return Err(LoadError::Invalid("Pack-Ice output overrun"));
        }
        let Some(start) = out.len().checked_sub(distance) else {
            return Err(LoadError::Invalid("Pack-Ice match reaches outside the data"));
        };
        for index in start..start + length {
            let byte = *out.get(index).ok_or(LoadError::Invalid("Pack-Ice match reaches outside the data"))?;
            out.push(byte);
        }
    }
    out.reverse();

    if version == Version::New && bits.bit()? {
        // Versions 2.34 and later may give the size filtered.
        let groups = if !bits.is_spent() && bits.bit()? { bits.bits(16)? + 1 } else { SCREEN_GROUPS };
        let start = out
            .len()
            .checked_sub(groups * 8)
            .ok_or(LoadError::Invalid("Pack-Ice filter longer than the data"))?;
        unfilter(out.get_mut(start..).unwrap_or_default());
    }
    if !bits.is_spent() {
        return Err(LoadError::Invalid("Pack-Ice stream not used up"));
    }
    Ok(out)
}

/// Turns each group of eight bytes from packed pixels back into four
/// bitplane words. The last word holds the first pixels.
fn unfilter(data: &mut [u8]) {
    for group in data.as_chunks_mut::<8>().0 {
        let mut planes = [0u16; 4];
        for &pair in group.as_chunks::<2>().0.iter().rev() {
            let mut word = u16::from_be_bytes(pair);
            for _pixel in 0..4 {
                for plane in &mut planes {
                    *plane = *plane << 1 | word >> 15;
                    word <<= 1;
                }
            }
        }
        for (pair, plane) in group.as_chunks_mut::<2>().0.iter_mut().zip(planes) {
            *pair = plane.to_be_bytes();
        }
    }
}

fn long_at(data: &[u8], offset: usize) -> Option<usize> {
    let bytes = data.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(bytes)).ok()
}

fn check_unpacked_len(unpacked_len: usize, stream_len: usize) -> Result<()> {
    if unpacked_len == 0 || unpacked_len > MAX_UNPACKED || unpacked_len > stream_len.saturating_mul(MAX_RATIO) {
        return Err(LoadError::Invalid("Pack-Ice unpacked length"));
    }
    Ok(())
}

/// Unpacks a Pack-Ice file. [`LoadError::NotThisFormat`] unless `data`
/// starts with one of its signatures or ends with that of version 1.13.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    let units: &[Unit] = match data.get(..4) {
        // 2.1 and 2.2: 8-bit first, as fewer of those streams pass as the
        // other kind.
        Some(b"Ice!") => &[Unit::Byte, Unit::Long],
        // 2.3 and later.
        Some(b"ICE!") => &[Unit::Byte],
        // Signatures others patched over 2.1's.
        Some(b"-CJ-" | b"MICK" | b"SHE!" | b"TMM!" | b"TSM!") => &[Unit::Long],
        _ => return unpack_old(data),
    };
    let (Some(packed_len), Some(unpacked_len)) = (long_at(data, 4), long_at(data, 8)) else {
        return Err(LoadError::Truncated);
    };
    // Anything after the packed length is not looked at, as on the ST.
    if packed_len > data.len() {
        return Err(LoadError::Truncated);
    }
    let stream = data.get(HEADER_LEN..packed_len).ok_or(LoadError::Invalid("Pack-Ice packed length"))?;
    check_unpacked_len(unpacked_len, stream.len())?;
    let mut error = LoadError::Truncated;
    for &unit in units {
        match decode(stream, unit, Version::New, unpacked_len) {
            Ok(out) => return Ok(out),
            Err(next) => error = next,
        }
    }
    Err(error)
}

/// Version 1.13, known by its last four bytes.
fn unpack_old(data: &[u8]) -> Result<Vec<u8>> {
    if !data.ends_with(END_SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    let stream_len = data.len().checked_sub(TRAILER_LEN).ok_or(LoadError::Truncated)?;
    let stream = data.get(..stream_len).ok_or(LoadError::Truncated)?;
    let unpacked_len = long_at(data, stream_len).ok_or(LoadError::Truncated)?;
    check_unpacked_len(unpacked_len, stream.len())?;
    decode(stream, Unit::Long, Version::Old, unpacked_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Item {
        Bit(bool),
        Byte(u8),
    }

    /// Writes a stream for the reader above: bits and literal bytes in the
    /// order the unpacker will read them.
    #[derive(Default)]
    struct Writer {
        items: Vec<Item>,
    }

    impl Writer {
        fn put(&mut self, value: usize, count: u32) -> &mut Writer {
            for bit in (0..count).rev() {
                self.items.push(Item::Bit(value >> bit & 1 != 0));
            }
            self
        }

        /// Literal bytes, in the order they are read: the last one of the
        /// output first. The count is written by the caller.
        fn bytes(&mut self, bytes: &[u8]) -> &mut Writer {
            self.items.extend(bytes.iter().rev().map(|&byte| Item::Byte(byte)));
            self
        }

        fn stream(&self, unit: Unit) -> Vec<u8> {
            let width = if unit == Unit::Byte { 8 } else { 32 };
            let total = self.items.iter().filter(|item| matches!(item, Item::Bit(_))).count();
            // The first unit holds what does not fill a whole one.
            let first = total % width;
            // Laid out in reading order, then turned round.
            let mut reversed = vec![0u8; width / 8];
            let (mut used, mut room) = (0, first);
            // Each unit's place and value; the first has the end mark.
            let mut units = vec![(0, 1u32 << (31 - first))];
            for item in &self.items {
                match item {
                    Item::Byte(byte) => reversed.push(*byte),
                    Item::Bit(bit) => {
                        if used == room {
                            units.push((reversed.len(), 0));
                            reversed.resize(reversed.len() + width / 8, 0);
                            (used, room) = (0, width);
                        }
                        units.last_mut().unwrap().1 |= (*bit as u32) << (31 - used);
                        used += 1;
                    }
                }
            }
            for (at, value) in units {
                for (index, byte) in value.to_be_bytes().iter().take(width / 8).enumerate() {
                    reversed[at + width / 8 - 1 - index] = *byte;
                }
            }
            reversed.reverse();
            reversed
        }

        fn file(&self, signature: &[u8], unit: Unit, unpacked_len: usize) -> Vec<u8> {
            let stream = self.stream(unit);
            let mut file = signature.to_vec();
            file.extend_from_slice(&((stream.len() + HEADER_LEN) as u32).to_be_bytes());
            file.extend_from_slice(&(unpacked_len as u32).to_be_bytes());
            file.extend_from_slice(&stream);
            file
        }

        fn old_file(&self, unpacked_len: usize) -> Vec<u8> {
            let mut file = self.stream(Unit::Long);
            file.extend_from_slice(&(unpacked_len as u32).to_be_bytes());
            file.extend_from_slice(END_SIGNATURE);
            file
        }
    }

    /// "abcabc" for either size of unit: three literals, a match of three,
    /// no more literals.
    fn abcabc(unit: Unit) -> Writer {
        let mut writer = Writer::default();
        writer.put(0b11, 2).put(1, 2).bytes(b"abc");
        // Length 3; distance 3 is stored as 1 for 32-bit units and as 2
        // for 8-bit ones.
        let stored = if unit == Unit::Long { 1 } else { 2 };
        writer.put(0b10, 2).put(0b10, 2).put(stored - 1, 5);
        writer.put(0, 1);
        writer
    }

    #[test]
    fn rejects_other_data() {
        for data in [b"".as_slice(), b"Ice", b"IMPM plain module data", b"Ice? not quite", b"ends Ice?"] {
            assert_eq!(unpack(data), Err(LoadError::NotThisFormat));
        }
    }

    #[test]
    fn each_signature_and_unit() {
        let expected = Ok(b"abcabc".to_vec());
        for (signature, unit) in [
            (b"ICE!", Unit::Byte),
            (b"Ice!", Unit::Byte),
            (b"Ice!", Unit::Long),
            (b"-CJ-", Unit::Long),
            (b"TSM!", Unit::Long),
        ] {
            let mut writer = abcabc(unit);
            writer.put(0, 1); // no filter
            let mut file = writer.file(signature, unit, 6);
            assert_eq!(unpack(&file), expected);
            // Padding after the packed length is ignored.
            file.push(0);
            assert_eq!(unpack(&file), expected);
        }
        assert_eq!(unpack(&abcabc(Unit::Long).old_file(6)), expected);
    }

    #[test]
    fn repeated_byte() {
        // One literal, then the longest short match at stored distance 1.
        let mut writer = Writer::default();
        writer.put(0b10, 2).bytes(b"z").put(0b1111, 4).put(2, 10).put(0b10, 2).put(0, 5).put(0, 1).put(0, 1);
        assert_eq!(unpack(&writer.file(b"ICE!", Unit::Byte, 13)), Ok(vec![b'z'; 13]));
    }

    #[test]
    fn long_literal_runs() {
        let bytes: Vec<u8> = (0..400).map(|n| (n * 7) as u8).collect();
        // 270 and up take a further 15 bits.
        let mut writer = Writer::default();
        writer.put(0b11, 2).put(3, 2).put(3, 2).put(7, 3).put(255, 8).put(400 - 270, 15).bytes(&bytes).put(0, 1);
        assert_eq!(unpack(&writer.file(b"ICE!", Unit::Byte, 400)).as_ref(), Ok(&bytes));
        // 1.13 has a single field of 10 bits.
        let mut writer = Writer::default();
        writer.put(0b11, 2).put(3, 2).put(3, 2).put(7, 3).put(400 - 15, 10).bytes(&bytes);
        assert_eq!(unpack(&writer.old_file(400)), Ok(bytes));
    }

    #[test]
    fn filter_turns_pixels_into_planes() {
        // The first pixel (top of the last word) is colour 8, the last
        // (bottom of the first word) colour 1. A colour's high bit goes to
        // the first plane.
        let mut group = [0x00, 0x01, 0, 0, 0, 0, 0x80, 0x00];
        unfilter(&mut group);
        assert_eq!(group, [0x80, 0x00, 0, 0, 0, 0, 0x00, 0x01]);

        // Through a file, with the size given as one group of nine bytes.
        let data = [0xAA, 0, 1, 0, 0, 0, 0, 0x80, 0];
        let mut writer = Writer::default();
        // Nine literals: 2 + 3 + 3 + 1. Then both filter bits and the size.
        writer.put(0b11, 2).put(3, 2).put(3, 2).put(1, 3).bytes(&data).put(1, 1).put(1, 1).put(0, 16);
        let expected = vec![0xAA, 0x80, 0x00, 0, 0, 0, 0, 0x00, 0x01];
        assert_eq!(unpack(&writer.file(b"ICE!", Unit::Byte, 9)), Ok(expected));
    }

    #[test]
    fn filter_longer_than_the_data_is_an_error() {
        // The flag set and nothing after it: a whole screen.
        let mut writer = abcabc(Unit::Byte);
        writer.put(1, 1);
        assert_eq!(
            unpack(&writer.file(b"ICE!", Unit::Byte, 6)),
            Err(LoadError::Invalid("Pack-Ice filter longer than the data"))
        );
    }

    #[test]
    fn damage_is_an_error() {
        let mut writer = abcabc(Unit::Byte);
        writer.put(0, 1);
        let file = writer.file(b"ICE!", Unit::Byte, 6);
        for len in 0..file.len() {
            assert!(unpack(&file[..len]).is_err());
        }
        // A length no stream of this size could reach, and none at all.
        for claimed in [0, u32::MAX as usize, 100_000] {
            assert_eq!(
                unpack(&writer.file(b"ICE!", Unit::Byte, claimed)),
                Err(LoadError::Invalid("Pack-Ice unpacked length"))
            );
        }
        // Shorter and longer than the stream gives.
        assert!(unpack(&writer.file(b"ICE!", Unit::Byte, 5)).is_err());
        assert!(unpack(&writer.file(b"ICE!", Unit::Byte, 60)).is_err());
        // Bits left over.
        writer.put(0, 8);
        assert_eq!(
            unpack(&writer.file(b"ICE!", Unit::Byte, 6)),
            Err(LoadError::Invalid("Pack-Ice stream not used up"))
        );
        // A match before anything has been written.
        let mut writer = Writer::default();
        writer.put(0, 1).put(0, 1).put(0, 7).put(0, 1);
        assert_eq!(
            unpack(&writer.file(b"ICE!", Unit::Byte, 6)),
            Err(LoadError::Invalid("Pack-Ice match reaches outside the data"))
        );
        assert!(unpack(b"ICE!\0\0\0\x10\0\0\0\x08\0\0\0\0").is_err());
        assert!(unpack(b"Ice!").is_err());
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut seed = 0x1234_5678u32;
        for round in 0..3000 {
            let mut data: Vec<u8> = (0..round % 90)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            let _ = decode(&data, Unit::Byte, Version::New, 4096);
            let _ = decode(&data, Unit::Long, Version::New, 4096);
            data.extend_from_slice(b"\0\0\x10\0Ice!");
            let _ = unpack(&data);
        }
    }
}
