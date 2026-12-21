//! PowerPacker 2.0 data files (`PP20`), the usual way Amiga modules were
//! crunched.
//!
//! The file is the signature, four "efficiency" bytes (the offset widths
//! for matches of two, three, four and more bytes), the packed stream, and
//! a four-byte trailer: the unpacked length in 24 bits and the number of
//! unused bits at the end of the stream. The stream is read backwards
//! from the trailer, and the output is written backwards from its end, so
//! a match copies from bytes *after* the one being written.

use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = b"PP20";
const HEADER_LEN: usize = 8;
const TRAILER_LEN: usize = 4;
/// Unpacked bytes per stream byte at the very best: 8 bits * 7 / 3.
const MAX_RATIO: usize = 19;

/// Reads the stream from its last byte towards its first; within a byte
/// the low bit comes first, and a value's first bit is its highest.
struct BackwardBits<'a> {
    data: &'a [u8],
    /// Bytes not yet taken: the next one is `data[left - 1]`.
    left: usize,
    current: u8,
    bits_left: u32,
}

impl BackwardBits<'_> {
    fn bit(&mut self) -> Result<u32> {
        if self.bits_left == 0 {
            self.left = self.left.checked_sub(1).ok_or(LoadError::Truncated)?;
            self.current = *self.data.get(self.left).ok_or(LoadError::Truncated)?;
            self.bits_left = 8;
        }
        let bit = self.current & 1;
        self.current >>= 1;
        self.bits_left -= 1;
        Ok(bit as u32)
    }

    fn bits(&mut self, count: u32) -> Result<usize> {
        let mut value = 0usize;
        for _ in 0..count {
            value = value << 1 | self.bit()? as usize;
        }
        Ok(value)
    }
}

/// Unpacks a PowerPacker file. [`LoadError::NotThisFormat`] unless `data`
/// starts with a valid PowerPacker header.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    let Some(header) = data.get(..HEADER_LEN) else { return Err(LoadError::NotThisFormat) };
    let (signature, efficiency) = header.split_at(SIGNATURE.len());
    if signature != SIGNATURE || efficiency.iter().any(|width| !(9..=15).contains(width)) {
        return Err(LoadError::NotThisFormat);
    }
    let Some(stream_len) = data.len().checked_sub(HEADER_LEN + TRAILER_LEN) else {
        return Err(LoadError::Truncated);
    };
    // The cruncher works in 32-bit words; an odd length means the trailer
    // is not where it should be.
    if data.len() % 2 != 0 {
        return Err(LoadError::Invalid("PowerPacker file of odd length"));
    }
    let stream = data.get(HEADER_LEN..HEADER_LEN + stream_len).ok_or(LoadError::Truncated)?;
    let trailer = data.get(HEADER_LEN + stream_len..).ok_or(LoadError::Truncated)?;
    let &[high, middle, low, unused_bits] = trailer else { return Err(LoadError::Truncated) };
    // 24 bits: at most 16 MB, well under the limit for unpacked data.
    let unpacked_len = (high as usize) << 16 | (middle as usize) << 8 | low as usize;
    if unpacked_len == 0 {
        return Err(LoadError::Invalid("PowerPacker file that unpacks to nothing"));
    }
    // The longest match costs three bits for every seven bytes, so no
    // stream unpacks to more than this; a length beyond it is damage, and
    // is not worth 16 MB of buffer to find out.
    if unpacked_len > stream.len().saturating_mul(MAX_RATIO).saturating_add(16) {
        return Err(LoadError::Invalid("PowerPacker unpacked length"));
    }

    let mut bits = BackwardBits { data: stream, left: stream.len(), current: 0, bits_left: 0 };
    bits.bits(unused_bits as u32)?;

    let mut out = vec![0u8; unpacked_len];
    // Bytes still to write: the next goes to `out[left - 1]`.
    let mut left = unpacked_len;
    while left > 0 {
        if bits.bit()? == 0 {
            // A run of literal bytes; its length continues while the two
            // bits read are both set.
            let mut count = 1usize;
            loop {
                let more = bits.bits(2)?;
                count += more;
                if more != 3 {
                    break;
                }
            }
            for _ in 0..count.min(left) {
                let byte = bits.bits(8)? as u8;
                left -= 1;
                *out.get_mut(left).ok_or(LoadError::Invalid("PowerPacker output overrun"))? = byte;
            }
            if left == 0 {
                break;
            }
        }

        // A match always follows a literal run.
        let mode = bits.bits(2)?;
        let mut count = mode + 2;
        let width = *efficiency.get(mode).ok_or(LoadError::Invalid("PowerPacker match mode"))? as u32;
        let offset = if mode == 3 {
            let offset = if bits.bit()? != 0 { bits.bits(width)? } else { bits.bits(7)? };
            loop {
                let more = bits.bits(3)?;
                count += more;
                if more != 7 {
                    break;
                }
            }
            offset
        } else {
            bits.bits(width)?
        };
        for _ in 0..count.min(left) {
            // `offset` 0 repeats the byte written last, at `out[left]`.
            let byte =
                *out.get(left + offset).ok_or(LoadError::Invalid("PowerPacker match reaches outside the data"))?;
            left -= 1;
            *out.get_mut(left).ok_or(LoadError::Invalid("PowerPacker output overrun"))? = byte;
        }
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Writes a stream for the reader above: values in the order the
    /// unpacker will read them.
    #[derive(Default)]
    pub(crate) struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        pub(crate) fn put(&mut self, value: usize, count: u32) -> &mut Writer {
            for bit in (0..count).rev() {
                self.bits.push(value >> bit & 1 != 0);
            }
            self
        }

        /// A literal run of 1 to 3 bytes.
        pub(crate) fn literals(&mut self, bytes: &[u8]) -> &mut Writer {
            assert!((1..=3).contains(&bytes.len()));
            self.put(0, 1).put(bytes.len() - 1, 2);
            // Output is written backwards: the last byte goes first.
            for byte in bytes.iter().rev() {
                self.put(*byte as usize, 8);
            }
            self
        }

        /// The whole file, for data that unpacks to `unpacked_len` bytes.
        pub(crate) fn file(&self, efficiency: [u8; 4], unpacked_len: usize) -> Vec<u8> {
            // The first bit read is the lowest unused-bit position of the
            // last stream byte, so lay the bits out from the end.
            let unused = (8 - self.bits.len() % 8) % 8;
            let total = unused + self.bits.len();
            let mut stream = vec![0u8; total / 8];
            for (index, bit) in self.bits.iter().enumerate() {
                let position = unused + index;
                let byte = stream.len() - 1 - position / 8;
                stream[byte] |= (*bit as u8) << (position % 8);
            }
            // Keep the file an even number of bytes, as the cruncher does.
            if stream.len() % 2 != 0 {
                stream.insert(0, 0);
            }
            let mut file = SIGNATURE.to_vec();
            file.extend_from_slice(&efficiency);
            file.extend_from_slice(&stream);
            file.extend_from_slice(&[(unpacked_len >> 16) as u8, (unpacked_len >> 8) as u8, unpacked_len as u8]);
            file.push(unused as u8);
            file
        }
    }

    const EFFICIENCY: [u8; 4] = [9, 10, 11, 12];

    #[test]
    fn rejects_other_data() {
        assert_eq!(unpack(b""), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"PP2"), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"PX20\x09\x09\x09\x09\0\0\0\0"), Err(LoadError::NotThisFormat));
        // Efficiency bytes out of range: some other file that starts "PP20".
        assert_eq!(unpack(b"PP20\x09\x09\x09\x10\0\0\0\0"), Err(LoadError::NotThisFormat));
    }

    #[test]
    fn literals_only() {
        let mut writer = Writer::default();
        writer.literals(b"abc");
        let file = writer.file(EFFICIENCY, 3);
        assert_eq!(unpack(&file).as_deref(), Ok(b"abc".as_slice()));
    }

    #[test]
    fn long_literal_run() {
        // Seven bytes: 1 + 3 + 3 + 0.
        let mut writer = Writer::default();
        writer.put(0, 1).put(3, 2).put(3, 2).put(0, 2);
        for byte in b"sevenup".iter().rev() {
            writer.put(*byte as usize, 8);
        }
        assert_eq!(unpack(&writer.file(EFFICIENCY, 7)).as_deref(), Ok(b"sevenup".as_slice()));
    }

    #[test]
    fn match_copies_later_bytes() {
        // "xyxyxy" backwards: literal "xy" lands at the end, then a
        // four-byte match (mode 2) at offset 1 fills the front.
        let mut writer = Writer::default();
        writer.literals(b"xy").put(2, 2).put(1, EFFICIENCY[2] as u32);
        assert_eq!(unpack(&writer.file(EFFICIENCY, 6)).as_deref(), Ok(b"xyxyxy".as_slice()));

        // Mode 3 with the short 7-bit offset and an extended length:
        // 5 + 7 + 1 = 13 bytes of the last literal.
        let mut writer = Writer::default();
        writer.literals(b"z").put(3, 2).put(0, 1).put(0, 7).put(7, 3).put(1, 3);
        assert_eq!(unpack(&writer.file(EFFICIENCY, 14)).as_deref(), Ok(b"zzzzzzzzzzzzzz".as_slice()));

        // Mode 3 with the full-width offset.
        let mut writer = Writer::default();
        writer.literals(b"pq").put(3, 2).put(1, 1).put(1, EFFICIENCY[3] as u32).put(0, 3);
        assert_eq!(unpack(&writer.file(EFFICIENCY, 7)).as_deref(), Ok(b"qpqpqpq".as_slice()));
    }

    #[test]
    fn match_outside_the_data_is_an_error() {
        // Offset 5 with only two bytes written.
        let mut writer = Writer::default();
        writer.literals(b"xy").put(2, 2).put(5, EFFICIENCY[2] as u32);
        assert_eq!(
            unpack(&writer.file(EFFICIENCY, 6)),
            Err(LoadError::Invalid("PowerPacker match reaches outside the data"))
        );
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let mut writer = Writer::default();
        writer.literals(b"abc");
        // Claims more output than the stream holds.
        assert_eq!(unpack(&writer.file(EFFICIENCY, 40)), Err(LoadError::Truncated));
        // Claims more than any stream of its size could hold.
        assert_eq!(unpack(&writer.file(EFFICIENCY, 4000)), Err(LoadError::Invalid("PowerPacker unpacked length")));
        // No trailer at all.
        assert_eq!(unpack(b"PP20\x09\x09\x09\x09\0\0"), Err(LoadError::Truncated));
        // Nothing to unpack.
        assert!(matches!(unpack(b"PP20\x09\x09\x09\x09\0\0\0\0"), Err(LoadError::Invalid(_))));
        // Every prefix of a good file fails cleanly or unpacks.
        let mut writer = Writer::default();
        writer.literals(b"xy").put(2, 2).put(1, EFFICIENCY[2] as u32);
        let file = writer.file(EFFICIENCY, 6);
        for len in 0..file.len() {
            let _ = unpack(&file[..len]);
        }
    }

    #[test]
    fn unused_bits_beyond_the_stream() {
        let mut writer = Writer::default();
        writer.literals(b"abc");
        let mut file = writer.file(EFFICIENCY, 3);
        *file.last_mut().unwrap() = 255;
        assert_eq!(unpack(&file), Err(LoadError::Truncated));
    }
}
