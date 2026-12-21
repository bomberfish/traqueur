//! XPK containers (`XPKF`), the Amiga's packer framework, with the `SQSH`
//! method: the one made for sampled sound and so the usual choice for
//! modules.
//!
//! The file is a 36-byte header (packed and unpacked lengths, the method's
//! name, the first 16 unpacked bytes, flags and a header checksum) and
//! then chunks. Each chunk has its own header: a type (stored, packed or
//! end), a header checksum, a checksum of its data, and its packed and
//! unpacked lengths; its data is padded to a multiple of four bytes.
//!
//! A `SQSH` chunk is a bit stream of two kinds of step: a few sample
//! deltas at a width that adapts to the signal, or a copy of earlier
//! output.

use super::MAX_UNPACKED;
use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = b"XPKF";
const HEADER_LEN: usize = 36;
const FLAG_LONG_HEADERS: u8 = 0x01;
const FLAG_PASSWORD: u8 = 0x02;
const FLAG_EXTENDED_HEADER: u8 = 0x04;

const CHUNK_RAW: u8 = 0;
const CHUNK_PACKED: u8 = 1;
const CHUNK_END: u8 = 15;

/// The delta width a three- to six-bit code selects, by the width in use
/// (row, from 2) and the code (column).
const WIDTHS: [[u8; 7]; 7] = [
    [2, 3, 4, 5, 6, 7, 8],
    [3, 2, 4, 5, 6, 7, 8],
    [4, 3, 5, 2, 6, 7, 8],
    [5, 4, 6, 2, 3, 7, 8],
    [6, 5, 7, 2, 3, 4, 8],
    [7, 6, 8, 2, 3, 4, 5],
    [8, 7, 6, 2, 3, 4, 5],
];

fn be16(bytes: &[u8], at: usize) -> Result<usize> {
    match bytes.get(at..at + 2) {
        Some(&[high, low]) => Ok((high as usize) << 8 | low as usize),
        _ => Err(LoadError::Truncated),
    }
}

fn be32(bytes: &[u8], at: usize) -> Result<usize> {
    Ok(be16(bytes, at)? << 16 | be16(bytes, at + 2)?)
}

/// Unpacks an XPK file. [`LoadError::NotThisFormat`] unless `data` starts
/// with the XPK signature.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    if data.get(..4) != Some(SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    let header = data.get(..HEADER_LEN).ok_or(LoadError::Truncated)?;
    let packed_len = be32(header, 4)?;
    let method = header.get(8..12).ok_or(LoadError::Truncated)?;
    let unpacked_len = be32(header, 12)?;
    let flags = *header.get(32).ok_or(LoadError::Truncated)?;
    if header.iter().fold(0, |sum, byte| sum ^ byte) != 0 {
        return Err(LoadError::Invalid("XPK header checksum"));
    }
    if method != b"SQSH" {
        return Err(LoadError::Unsupported("XPK packing method other than SQSH"));
    }
    if flags & FLAG_PASSWORD != 0 {
        return Err(LoadError::Unsupported("password-protected XPK file"));
    }
    if unpacked_len == 0 || unpacked_len > MAX_UNPACKED {
        return Err(LoadError::Invalid("XPK unpacked length"));
    }
    // The packed length counts everything after itself; bytes past it are
    // not part of the container.
    let data = data.get(..packed_len.saturating_add(8).min(data.len())).ok_or(LoadError::Truncated)?;

    let mut pos = HEADER_LEN;
    if flags & FLAG_EXTENDED_HEADER != 0 {
        pos = pos.saturating_add(2).saturating_add(be16(data, pos)?);
    }
    let chunk_header_len = if flags & FLAG_LONG_HEADERS != 0 { 12 } else { 8 };

    // Grown as chunks arrive: the declared length alone reserves nothing.
    let mut out: Vec<u8> = Vec::new();
    while out.len() < unpacked_len {
        let header =
            pos.checked_add(chunk_header_len).and_then(|end| data.get(pos..end)).ok_or(LoadError::Truncated)?;
        if header.iter().fold(0, |sum, byte| sum ^ byte) != 0 {
            return Err(LoadError::Invalid("XPK chunk header checksum"));
        }
        let kind = *header.first().ok_or(LoadError::Truncated)?;
        let checksum = be16(header, 2)?;
        let (chunk_packed, chunk_unpacked) = if chunk_header_len == 12 {
            (be32(header, 4)?, be32(header, 8)?)
        } else {
            (be16(header, 4)?, be16(header, 6)?)
        };
        if kind == CHUNK_END {
            break;
        }
        let start = pos + chunk_header_len;
        let body = start.checked_add(chunk_packed).and_then(|end| data.get(start..end)).ok_or(LoadError::Truncated)?;
        // The checksum covers the padding too; padding the file ends
        // before counts as zeros.
        let padded_len = chunk_packed.checked_add(3).ok_or(LoadError::Truncated)? & !3;
        let padding = data.get(start + chunk_packed..).unwrap_or(&[]);
        let padding = padding.get(..(padded_len - chunk_packed).min(padding.len())).unwrap_or(&[]);
        if chunk_checksum(body, padding) != checksum {
            return Err(LoadError::Invalid("XPK chunk checksum"));
        }
        if chunk_unpacked > unpacked_len - out.len() {
            return Err(LoadError::Invalid("XPK chunks unpack to more than the header says"));
        }
        match kind {
            CHUNK_RAW => {
                if chunk_packed != chunk_unpacked {
                    return Err(LoadError::Invalid("XPK stored chunk lengths differ"));
                }
                out.extend_from_slice(body);
            }
            CHUNK_PACKED => unsquash(body, chunk_unpacked, &mut out)?,
            _ => return Err(LoadError::Invalid("XPK chunk type")),
        }
        pos = start.checked_add(padded_len).ok_or(LoadError::Truncated)?;
    }
    if out.len() != unpacked_len {
        return Err(LoadError::Truncated);
    }
    Ok(out)
}

/// XOR of the data taken as big-endian 16-bit words.
fn chunk_checksum(body: &[u8], padding: &[u8]) -> usize {
    let (mut high, mut low) = (0u8, 0u8);
    for (index, byte) in body.iter().chain(padding).enumerate() {
        if index % 2 == 0 {
            high ^= byte;
        } else {
            low ^= byte;
        }
    }
    (high as usize) << 8 | low as usize
}

/// Bits from the first byte's top bit on.
struct Bits<'a> {
    data: &'a [u8],
    /// In bits.
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Result<bool> {
        let byte = *self.data.get(self.pos / 8).ok_or(LoadError::Truncated)?;
        let bit = byte >> (7 - self.pos % 8) & 1;
        self.pos += 1;
        Ok(bit != 0)
    }

    fn bits(&mut self, count: u32) -> Result<usize> {
        let mut value = 0usize;
        for _ in 0..count {
            value = value << 1 | self.bit()? as usize;
        }
        Ok(value)
    }

    /// A two's complement value of `count` bits (1..=8).
    fn signed(&mut self, count: u32) -> Result<i32> {
        let value = self.bits(count)? as i32;
        let sign = 1i32 << count.saturating_sub(1);
        Ok(if value & sign != 0 { value - (sign << 1) } else { value })
    }
}

/// Unpacks one `SQSH` chunk, appending exactly `want` bytes to `out`.
fn unsquash(chunk: &[u8], want: usize, out: &mut Vec<u8>) -> Result<()> {
    if want == 0 {
        return Ok(());
    }
    // Two bytes of length, the first sample as it is, then the bits.
    let first = *chunk.get(2).ok_or(LoadError::Truncated)?;
    let mut bits = Bits { data: chunk.get(3..).ok_or(LoadError::Truncated)?, pos: 0 };
    let end = out.len() + want;
    out.push(first);
    let mut sample = first;
    // How many delta steps came lately; copies count against it. Below 8
    // the stream uses a shorter code with 8-bit deltas only.
    let mut delta_steps = 0u32;
    // Rises with every multi-sample step and decays every step: high
    // means narrow deltas are doing well.
    let mut momentum = 0u32;
    let mut width = 0u8;

    while out.len() < end {
        // Either a width and count for a delta step, or a copy.
        let step = if delta_steps < 8 {
            if bits.bit()? { None } else { Some((8, 1)) }
        } else if bits.bit()? {
            // The same width again.
            Some(delta_step(width, &mut momentum))
        } else if !bits.bit()? {
            None
        } else {
            let column = if !bits.bit()? {
                1
            } else if !bits.bit()? {
                2
            } else {
                3 + bits.bits(2)?
            };
            let row = (width as usize).checked_sub(2).and_then(|row| WIDTHS.get(row));
            let new_width = row.and_then(|row| row.get(column)).ok_or(LoadError::Invalid("XPK SQSH width code"))?;
            Some(delta_step(*new_width, &mut momentum))
        };

        match step {
            Some((new_width, count)) => {
                for _ in 0..count {
                    if out.len() >= end {
                        break;
                    }
                    sample = sample.wrapping_sub(bits.signed(new_width as u32)? as u8);
                    out.push(sample);
                }
                if delta_steps != 31 {
                    delta_steps += 1;
                }
                width = new_width;
            }
            None => {
                let length = if !bits.bit()? {
                    2 + bits.bits(1)?
                } else if !bits.bit()? {
                    4 + bits.bits(1)?
                } else if !bits.bit()? {
                    6 + bits.bits(1)?
                } else if !bits.bit()? {
                    8 + bits.bits(3)?
                } else {
                    16 + bits.bits(5)?
                };
                let distance = if bits.bit()? {
                    0x101 + bits.bits(12)?
                } else if bits.bit()? {
                    0x1101 + bits.bits(14)?
                } else {
                    1 + bits.bits(8)?
                };
                delta_steps = delta_steps.saturating_sub(match length {
                    0..=2 => 0,
                    3 => 1,
                    _ => 2,
                });
                let mut from = out
                    .len()
                    .checked_sub(distance)
                    .ok_or(LoadError::Invalid("XPK SQSH copy reaches before the data"))?;
                for _ in 0..length {
                    if out.len() >= end {
                        break;
                    }
                    sample = *out.get(from).ok_or(LoadError::Invalid("XPK SQSH copy reaches before the data"))?;
                    out.push(sample);
                    from += 1;
                }
            }
        }
        momentum -= momentum >> 3;
    }
    Ok(())
}

/// The width and sample count of a delta step outside the start-up phase.
fn delta_step(width: u8, momentum: &mut u32) -> (u8, u32) {
    if width != 8 {
        *momentum += 8;
        (width, 5)
    } else if *momentum >= 20 {
        *momentum += 8;
        (8, 2)
    } else {
        (8, 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Writer {
        bytes: Vec<u8>,
        used: usize,
    }

    impl Writer {
        fn put(&mut self, value: usize, count: u32) -> &mut Writer {
            for bit in (0..count).rev() {
                if self.used % 8 == 0 {
                    self.bytes.push(0);
                }
                *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) as u8) << (7 - self.used % 8);
                self.used += 1;
            }
            self
        }
    }

    /// A chunk with correct checksums.
    fn chunk(kind: u8, body: &[u8], unpacked: usize) -> Vec<u8> {
        let mut padded = body.to_vec();
        padded.resize((body.len() + 3) & !3, 0);
        let checksum = chunk_checksum(&padded, &[]);
        let mut header = vec![kind, 0, (checksum >> 8) as u8, checksum as u8];
        header.extend_from_slice(&(body.len() as u16).to_be_bytes());
        header.extend_from_slice(&(unpacked as u16).to_be_bytes());
        header[1] = header.iter().fold(0, |sum, byte| sum ^ byte);
        header.extend_from_slice(&padded);
        header
    }

    fn file(method: &[u8; 4], unpacked: usize, chunks: &[Vec<u8>]) -> Vec<u8> {
        let body: Vec<u8> = chunks.concat();
        let mut out = SIGNATURE.to_vec();
        out.extend_from_slice(&((HEADER_LEN - 8 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(method);
        out.extend_from_slice(&(unpacked as u32).to_be_bytes());
        out.extend_from_slice(&[0; 20]);
        out[33] = out.iter().fold(0, |sum, byte| sum ^ byte);
        out.extend_from_slice(&body);
        out
    }

    /// A SQSH chunk body: length word, first byte, bits.
    fn squashed(first: u8, writer: &Writer) -> Vec<u8> {
        let mut body = vec![0, 0, first];
        body.extend_from_slice(&writer.bytes);
        body
    }

    #[test]
    fn rejects_other_data() {
        assert_eq!(unpack(b"XPK"), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"FORM\0\0\0\0"), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"XPKF\0\0"), Err(LoadError::Truncated));
        let nuke = file(b"NUKE", 4, &[chunk(CHUNK_RAW, b"abcd", 4)]);
        assert_eq!(unpack(&nuke), Err(LoadError::Unsupported("XPK packing method other than SQSH")));
    }

    #[test]
    fn stored_chunks() {
        let packed =
            file(b"SQSH", 7, &[chunk(CHUNK_RAW, b"abcde", 5), chunk(CHUNK_RAW, b"fg", 2), chunk(CHUNK_END, b"", 0)]);
        assert_eq!(unpack(&packed).as_deref(), Ok(b"abcdefg".as_slice()));
    }

    #[test]
    fn literal_deltas() {
        // Start-up phase: a 0 bit, then an 8-bit delta subtracted from
        // the running sample.
        let mut writer = Writer::default();
        writer.put(0, 1).put(0xFF, 8); // 10 - (-1) = 11
        writer.put(0, 1).put(0x02, 8); // 11 - 2 = 9
        let packed = file(b"SQSH", 3, &[chunk(CHUNK_PACKED, &squashed(10, &writer), 3)]);
        assert_eq!(unpack(&packed).as_deref(), Ok([10, 11, 9].as_slice()));
    }

    #[test]
    fn copies() {
        // Two literal steps, then a copy of length 4 at distance 2 that
        // overlaps its own output.
        let mut writer = Writer::default();
        writer.put(0, 1).put(0xFF, 8);
        writer.put(1, 1).put(0b10, 2).put(0, 1).put(0, 2).put(1, 8);
        let packed = file(b"SQSH", 6, &[chunk(CHUNK_PACKED, &squashed(1, &writer), 6)]);
        assert_eq!(unpack(&packed).as_deref(), Ok([1, 2, 1, 2, 1, 2].as_slice()));
    }

    #[test]
    fn adaptive_widths() {
        // Eight start-up steps enable the long codes; then "same width"
        // (8 bits, one sample), then a switch to 2 bits (five samples).
        let mut writer = Writer::default();
        for _ in 0..8 {
            writer.put(0, 1).put(0xFF, 8);
        }
        writer.put(1, 1).put(0xFE, 8); // +2
        // From width 8: code "0110" is column 2 of the last row: width 6.
        writer.put(0b0110, 4);
        for _ in 0..5 {
            writer.put(0b111111, 6); // +1 each
        }
        let packed = file(b"SQSH", 15, &[chunk(CHUNK_PACKED, &squashed(0, &writer), 15)]);
        assert_eq!(unpack(&packed).as_deref(), Ok([0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15].as_slice()));
    }

    #[test]
    fn copy_before_the_data_is_an_error() {
        let mut writer = Writer::default();
        // Distance 9 with one byte written.
        writer.put(1, 1).put(0b0, 1).put(0, 1).put(0, 2).put(8, 8);
        let packed = file(b"SQSH", 3, &[chunk(CHUNK_PACKED, &squashed(1, &writer), 3)]);
        assert_eq!(unpack(&packed), Err(LoadError::Invalid("XPK SQSH copy reaches before the data")));
    }

    #[test]
    fn damage_is_an_error() {
        let mut writer = Writer::default();
        writer.put(0, 1).put(0xFF, 8);
        // The bits run out before the chunk's unpacked length is reached.
        let packed = file(b"SQSH", 9, &[chunk(CHUNK_PACKED, &squashed(10, &writer), 9)]);
        assert_eq!(unpack(&packed), Err(LoadError::Truncated));

        let good = file(b"SQSH", 7, &[chunk(CHUNK_RAW, b"abcde", 5), chunk(CHUNK_RAW, b"fg", 2)]);
        assert!(unpack(&good).is_ok());
        // A flipped data byte fails the chunk checksum.
        let mut bad = good.clone();
        bad[HEADER_LEN + 9] ^= 0x10;
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("XPK chunk checksum")));
        // A flipped header byte fails the header checksum.
        let mut bad = good.clone();
        bad[15] ^= 1;
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("XPK header checksum")));
        // Chunks that hold more than the header promises.
        let long = file(b"SQSH", 3, &[chunk(CHUNK_RAW, b"abcde", 5)]);
        assert!(matches!(unpack(&long), Err(LoadError::Invalid(_))));
        // Every prefix fails cleanly; losing only the last chunk's padding
        // is no loss.
        for len in 0..good.len() - 2 {
            assert!(unpack(&good[..len]).is_err(), "prefix {len}");
        }
    }
}
