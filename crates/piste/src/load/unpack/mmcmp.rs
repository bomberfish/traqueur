//! MMCMP ("ziRCONia"), a packer for PC modules that knew the module
//! formats: it packed pattern and header data bytewise and sample data as
//! 8- or 16-bit values, optionally as deltas.
//!
//! The file is a header, a table of block offsets, and blocks. A block
//! has a header (sizes, checksum, flags, the Huffman-like coder's starting
//! width), a list of sub-blocks (where in the unpacked file its output
//! goes) and its data. The coder writes each value in a number of bits
//! that it changes on the fly: the highest codes at each width are escapes
//! that select another width.

use super::MAX_UNPACKED;
use crate::load::reader::Reader;
use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = b"ziRCONia";
const HEADER_LEN: usize = 24;

const FLAG_PACKED: u16 = 0x0001;
const FLAG_DELTA: u16 = 0x0002;
const FLAG_16BIT: u16 = 0x0004;
const FLAG_ABSOLUTE: u16 = 0x0200;
const FLAG_BIG_ENDIAN: u16 = 0x0400;

/// At each width (index: bits less one), the first code that is an escape.
const ESCAPES_8: [u32; 8] = [0x01, 0x03, 0x07, 0x0F, 0x1E, 0x3C, 0x78, 0xF8];
/// And how many more bits an escape reads to name the new width.
const EXTRA_8: [u32; 8] = [3, 3, 3, 3, 2, 1, 0, 0];
const ESCAPES_16: [u32; 16] =
    [0x01, 0x03, 0x07, 0x0F, 0x1E, 0x3C, 0x78, 0xF0, 0x1F0, 0x3F0, 0x7F0, 0xFF0, 0x1FF0, 0x3FF0, 0x7FF0, 0xFFF0];
const EXTRA_16: [u32; 16] = [4, 4, 4, 4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// No coded value takes less than a bit, so 16-bit data cannot shrink by
/// more than this factor; a file claiming more is not believed.
const MAX_RATIO: usize = 16;

/// Bits from each byte's lowest bit on; a value's first bit is its lowest.
struct Bits<'a> {
    data: &'a [u8],
    /// In bits.
    pos: usize,
}

impl Bits<'_> {
    fn bits(&mut self, count: u32) -> Result<u32> {
        let mut value = 0u32;
        for index in 0..count {
            let byte = *self.data.get(self.pos / 8).ok_or(LoadError::Truncated)?;
            value |= ((byte >> (self.pos % 8) & 1) as u32) << index;
            self.pos += 1;
        }
        Ok(value)
    }
}

/// Where a block's output goes: its sub-blocks in turn.
struct Output<'a> {
    out: &'a mut Vec<u8>,
    limit: usize,
    /// `(position, size)` of every sub-block.
    areas: Vec<(usize, usize)>,
    area: usize,
    /// Bytes written into the current area.
    filled: usize,
    checksum: u32,
}

impl Output<'_> {
    /// Makes the current area exist, or says there is none left.
    fn open(&mut self) -> Result<bool> {
        let Some(&(position, size)) = self.areas.get(self.area) else { return Ok(false) };
        let end = position.checked_add(size).filter(|end| *end <= self.limit && size > 0);
        let end = end.ok_or(LoadError::Invalid("MMCMP sub-block outside the unpacked file"))?;
        if self.out.len() < end {
            self.out.resize(end, 0);
        }
        Ok(true)
    }

    fn done(&self) -> bool {
        self.area >= self.areas.len()
    }

    /// Writes one byte; the caller has checked there is an open area.
    fn push(&mut self, byte: u8) -> Result<()> {
        let &(position, size) = self.areas.get(self.area).ok_or(LoadError::Invalid("MMCMP block overrun"))?;
        *self.out.get_mut(position + self.filled).ok_or(LoadError::Invalid("MMCMP block overrun"))? = byte;
        self.checksum = (self.checksum ^ byte as u32).rotate_left(1);
        self.filled += 1;
        if self.filled >= size {
            self.area += 1;
            self.filled = 0;
            self.open()?;
        }
        Ok(())
    }
}

/// Unpacks an MMCMP file. [`LoadError::NotThisFormat`] unless `data`
/// starts with a valid MMCMP header.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    if data.get(..SIGNATURE.len()) != Some(SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    let mut file = Reader::new(data);
    file.skip(SIGNATURE.len())?;
    let header_size = file.u16le()?;
    let _version = file.u16le()?;
    let block_count = file.u16le()? as usize;
    let unpacked_len = file.u32le()? as usize;
    let block_table = file.u32le()? as usize;
    if header_size != 14 {
        return Err(LoadError::NotThisFormat);
    }
    if block_count == 0 || unpacked_len == 0 || block_table < HEADER_LEN {
        return Err(LoadError::Invalid("MMCMP header"));
    }
    if unpacked_len > MAX_UNPACKED || unpacked_len / MAX_RATIO > data.len() {
        return Err(LoadError::Invalid("MMCMP unpacked length"));
    }

    let mut out: Vec<u8> = Vec::new();
    // Bytes the blocks may still write. Each byte of the file belongs to
    // one block; the table could name one block again and again.
    let mut budget = unpacked_len.saturating_mul(2);
    // The 8-bit coder's value table; a block that brings fewer entries
    // keeps the rest from the block before.
    let mut table = [0u8; 256];
    for block in 0..block_count {
        let offset = file.at(block_table.saturating_add(4 * block))?.u32le()? as usize;
        let mut header = file.at(offset)?;
        let _unpacked_size = header.u32le()?;
        let packed_size = header.u32le()? as usize;
        let checksum = header.u32le()?;
        let area_count = header.u16le()? as usize;
        let flags = header.u16le()?;
        let table_entries = header.u16le()? as usize;
        let start_bits = header.u16le()? as u32;
        let mut areas = Vec::with_capacity(area_count);
        for _ in 0..area_count {
            areas.push((header.u32le()? as usize, header.u32le()? as usize));
        }
        let block_len = areas.iter().fold(0usize, |sum, (_, size)| sum.saturating_add(*size));
        budget = budget.checked_sub(block_len).ok_or(LoadError::Invalid("MMCMP blocks overlap"))?;
        let mut body = header;
        let mut output = Output { out: &mut out, limit: unpacked_len, areas, area: 0, filled: 0, checksum: 0 };
        if !output.open()? {
            continue;
        }

        if flags & FLAG_PACKED == 0 {
            // Stored: the sub-blocks' bytes one after another.
            while !output.done() {
                output.push(body.u8()?)?;
            }
        } else if flags & FLAG_16BIT != 0 {
            if start_bits > 15 {
                return Err(LoadError::Invalid("MMCMP starting width"));
            }
            body.skip(table_entries)?;
            let coded =
                body.bytes(packed_size.checked_sub(table_entries).ok_or(LoadError::Invalid("MMCMP block sizes"))?)?;
            let mut bits = Bits { data: coded, pos: 0 };
            let mut width = start_bits;
            let mut previous = 0u32;
            while !output.done() {
                let code = bits.bits(width + 1)?;
                let escape = ESCAPES_16.get(width as usize).copied().unwrap_or(u32::MAX);
                let value = if code >= escape {
                    let extra = EXTRA_16.get(width as usize).copied().unwrap_or(0);
                    let new_width = bits.bits(extra)? + ((code - escape) << extra);
                    if new_width != width {
                        width = new_width & 0x0F;
                        continue;
                    }
                    // The width it already has: the values too big for it.
                    match bits.bits(4)? {
                        0x0F => {
                            if bits.bits(1)? != 0 {
                                break;
                            }
                            0xFFFF
                        }
                        low => 0xFFF0 + low,
                    }
                } else {
                    code
                };
                // The sign is the lowest bit.
                let mut value = if value & 1 != 0 { ((value + 1) >> 1).wrapping_neg() } else { value >> 1 };
                if flags & FLAG_DELTA != 0 {
                    value = value.wrapping_add(previous);
                    previous = value;
                } else if flags & FLAG_ABSOLUTE == 0 {
                    value ^= 0x8000;
                }
                let (low, high) = (value as u8, (value >> 8) as u8);
                let (first, second) = if flags & FLAG_BIG_ENDIAN != 0 { (high, low) } else { (low, high) };
                output.push(first)?;
                // Of an odd number of bytes, the last is half a value.
                if !output.done() {
                    output.push(second)?;
                }
            }
        } else {
            if start_bits > 7 {
                return Err(LoadError::Invalid("MMCMP starting width"));
            }
            let entries = body.bytes(table_entries)?;
            let slots = table.get_mut(..table_entries).ok_or(LoadError::Invalid("MMCMP value table"))?;
            slots.copy_from_slice(entries);
            let coded =
                body.bytes(packed_size.checked_sub(table_entries).ok_or(LoadError::Invalid("MMCMP block sizes"))?)?;
            let mut bits = Bits { data: coded, pos: 0 };
            let mut width = start_bits;
            let mut previous = 0u8;
            while !output.done() {
                let code = bits.bits(width + 1)?;
                let escape = ESCAPES_8.get(width as usize).copied().unwrap_or(u32::MAX);
                let index = if code >= escape {
                    let extra = EXTRA_8.get(width as usize).copied().unwrap_or(0);
                    let new_width = bits.bits(extra)? + ((code - escape) << extra);
                    if new_width != width {
                        width = new_width & 0x07;
                        continue;
                    }
                    match bits.bits(3)? {
                        7 => {
                            if bits.bits(1)? != 0 {
                                break;
                            }
                            0xFF
                        }
                        low => 0xF8 + low,
                    }
                } else {
                    code
                };
                let mut value = *table.get(index as usize).ok_or(LoadError::Invalid("MMCMP value table"))?;
                if flags & FLAG_DELTA != 0 {
                    value = value.wrapping_add(previous);
                    previous = value;
                }
                output.push(value)?;
            }
        }

        if !output.done() {
            return Err(LoadError::Invalid("MMCMP block ends before its sub-blocks are full"));
        }
        if output.checksum != checksum {
            return Err(LoadError::Invalid("MMCMP block checksum"));
        }
    }
    if out.is_empty() {
        return Err(LoadError::Invalid("MMCMP file with no data"));
    }
    Ok(out)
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
        /// `count` bits of `value`, lowest first.
        fn put(&mut self, value: u32, count: u32) -> &mut Writer {
            for bit in 0..count {
                if self.used % 8 == 0 {
                    self.bytes.push(0);
                }
                *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) as u8) << (self.used % 8);
                self.used += 1;
            }
            self
        }
    }

    fn checksum(unpacked: &[u8]) -> u32 {
        unpacked.iter().fold(0u32, |sum, byte| (sum ^ *byte as u32).rotate_left(1))
    }

    struct Block<'a> {
        flags: u16,
        start_bits: u16,
        table: &'a [u8],
        coded: &'a [u8],
        /// `(position, size)` of each sub-block.
        areas: &'a [(u32, u32)],
        /// What the block unpacks to, for the checksum.
        unpacked: &'a [u8],
    }

    fn file(unpacked_len: u32, blocks: &[Block]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        out.extend_from_slice(&14u16.to_le_bytes());
        out.extend_from_slice(&0x1340u16.to_le_bytes());
        out.extend_from_slice(&(blocks.len() as u16).to_le_bytes());
        out.extend_from_slice(&unpacked_len.to_le_bytes());
        out.extend_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        let table_at = out.len();
        out.resize(table_at + 4 * blocks.len(), 0);
        for (index, block) in blocks.iter().enumerate() {
            let offset = out.len() as u32;
            out[table_at + 4 * index..table_at + 4 * index + 4].copy_from_slice(&offset.to_le_bytes());
            out.extend_from_slice(&(block.unpacked.len() as u32).to_le_bytes());
            out.extend_from_slice(&((block.table.len() + block.coded.len()) as u32).to_le_bytes());
            out.extend_from_slice(&checksum(block.unpacked).to_le_bytes());
            out.extend_from_slice(&(block.areas.len() as u16).to_le_bytes());
            out.extend_from_slice(&block.flags.to_le_bytes());
            out.extend_from_slice(&(block.table.len() as u16).to_le_bytes());
            out.extend_from_slice(&block.start_bits.to_le_bytes());
            for (position, size) in block.areas {
                out.extend_from_slice(&position.to_le_bytes());
                out.extend_from_slice(&size.to_le_bytes());
            }
            out.extend_from_slice(block.table);
            out.extend_from_slice(block.coded);
        }
        out
    }

    fn stored<'a>(data: &'a [u8], areas: &'a [(u32, u32)]) -> Block<'a> {
        Block { flags: 0, start_bits: 0, table: &[], coded: data, areas, unpacked: data }
    }

    #[test]
    fn rejects_other_data() {
        assert_eq!(unpack(b"ziRCONi"), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"Extended Module: "), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"ziRCONia\x0e\0"), Err(LoadError::Truncated));
        // Another header size is another format.
        let mut other = file(4, &[stored(b"abcd", &[(0, 4)])]);
        other[8] = 15;
        assert_eq!(unpack(&other), Err(LoadError::NotThisFormat));
    }

    #[test]
    fn stored_blocks_fill_their_sub_blocks() {
        // Two blocks; the first one's data goes to two places.
        let packed = file(10, &[stored(b"abcdEF", &[(0, 4), (8, 2)]), stored(b"wxyz", &[(4, 4)])]);
        assert_eq!(unpack(&packed).as_deref(), Ok(b"abcdwxyzEF".as_slice()));
    }

    #[test]
    fn packed_bytes() {
        // Width 8 (start_bits 7): codes below 0xF8 index the table.
        let table: Vec<u8> = (0..=255u8).map(|value| value.wrapping_add(100)).collect();
        let mut writer = Writer::default();
        writer.put(1, 8).put(2, 8).put(0xF7, 8);
        // 0xFA switches to width 3; there, 0 to 6 are values and 7 escapes.
        writer.put(0xFA, 8).put(5, 3).put(0, 3);
        // An escape naming the width in use introduces the top values:
        // 0xF8 + 2, then 0xFF.
        writer.put(7, 3).put(2, 3).put(2, 3);
        writer.put(7, 3).put(2, 3).put(7, 3).put(0, 1);
        let unpacked = [101, 102, 91, 105, 100, 94, 99];
        let block = Block {
            flags: FLAG_PACKED,
            start_bits: 7,
            table: &table,
            coded: &writer.bytes,
            areas: &[(0, 7)],
            unpacked: &unpacked,
        };
        assert_eq!(unpack(&file(7, &[block])).as_deref(), Ok(unpacked.as_slice()));
    }

    #[test]
    fn packed_byte_deltas_and_the_shared_table() {
        // The second block brings no table: the first one's stays.
        let table = [0u8, 1, 0xFF, 10];
        let mut first = Writer::default();
        first.put(3, 8).put(1, 8).put(2, 8).put(0, 8);
        let mut second = Writer::default();
        second.put(3, 8).put(3, 8);
        let blocks = [
            Block {
                flags: FLAG_PACKED | FLAG_DELTA,
                start_bits: 7,
                table: &table,
                coded: &first.bytes,
                areas: &[(0, 4)],
                unpacked: &[10, 11, 10, 10],
            },
            Block {
                flags: FLAG_PACKED,
                start_bits: 7,
                table: &[],
                coded: &second.bytes,
                areas: &[(4, 2)],
                unpacked: &[10, 10],
            },
        ];
        assert_eq!(unpack(&file(6, &blocks)).as_deref(), Ok([10, 11, 10, 10, 10, 10].as_slice()));
    }

    #[test]
    fn packed_words() {
        // Width 16 (start_bits 15). The sign is the lowest bit of a code.
        let mut writer = Writer::default();
        writer.put(2 << 1, 16).put((3 << 1) - 1, 16).put(0x100 << 1, 16);
        // Unsigned 16-bit, the default: the top bit is flipped.
        let unsigned = [0x02, 0x80, 0xFD, 0x7F, 0x00, 0x81];
        let block = Block {
            flags: FLAG_PACKED | FLAG_16BIT,
            start_bits: 15,
            table: &[],
            coded: &writer.bytes,
            areas: &[(0, 6)],
            unpacked: &unsigned,
        };
        assert_eq!(unpack(&file(6, &[block])).as_deref(), Ok(unsigned.as_slice()));
        // Signed, big-endian.
        let signed = [0x00, 0x02, 0xFF, 0xFD, 0x01, 0x00];
        let flags = FLAG_PACKED | FLAG_16BIT | FLAG_ABSOLUTE | FLAG_BIG_ENDIAN;
        let block =
            Block { flags, start_bits: 15, table: &[], coded: &writer.bytes, areas: &[(0, 6)], unpacked: &signed };
        assert_eq!(unpack(&file(6, &[block])).as_deref(), Ok(signed.as_slice()));
        // Deltas: 2, 2 - 3, -1 + 256.
        let deltas = [0x02, 0x00, 0xFF, 0xFF, 0xFF, 0x00];
        let flags = FLAG_PACKED | FLAG_16BIT | FLAG_DELTA;
        let block =
            Block { flags, start_bits: 15, table: &[], coded: &writer.bytes, areas: &[(0, 6)], unpacked: &deltas };
        assert_eq!(unpack(&file(6, &[block])).as_deref(), Ok(deltas.as_slice()));

        // A width change: 0xFFF0 + 3 at width 16 selects width 4, where
        // codes below 0x0F are values.
        let mut writer = Writer::default();
        writer.put(0xFFF3, 16).put(4 << 1, 4).put((2 << 1) - 1, 4);
        let narrow = [0x04, 0x00, 0xFE, 0xFF];
        let flags = FLAG_PACKED | FLAG_16BIT | FLAG_ABSOLUTE;
        let block =
            Block { flags, start_bits: 15, table: &[], coded: &writer.bytes, areas: &[(0, 4)], unpacked: &narrow };
        assert_eq!(unpack(&file(4, &[block])).as_deref(), Ok(narrow.as_slice()));
    }

    #[test]
    fn an_odd_number_of_bytes_packed_as_words() {
        let mut writer = Writer::default();
        writer.put(0x102 << 1, 16).put(0x304 << 1, 16);
        let unpacked = [0x02, 0x01, 0x04];
        let flags = FLAG_PACKED | FLAG_16BIT | FLAG_ABSOLUTE;
        let block =
            Block { flags, start_bits: 15, table: &[], coded: &writer.bytes, areas: &[(0, 3)], unpacked: &unpacked };
        assert_eq!(unpack(&file(3, &[block])).as_deref(), Ok(unpacked.as_slice()));
    }

    #[test]
    fn damage_is_an_error() {
        let good = file(10, &[stored(b"abcdEF", &[(0, 4), (8, 2)]), stored(b"wxyz", &[(4, 4)])]);
        assert!(unpack(&good).is_ok());
        // A changed data byte fails the block's checksum.
        let mut bad = good.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x40;
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("MMCMP block checksum")));
        // A sub-block past the end of the unpacked file.
        let outside = file(6, &[stored(b"abcdEF", &[(0, 4), (8, 2)])]);
        assert_eq!(unpack(&outside), Err(LoadError::Invalid("MMCMP sub-block outside the unpacked file")));
        // An unpacked size no packer could reach from so little data.
        let mut huge = good.clone();
        huge[14..18].copy_from_slice(&0x0800_0000u32.to_le_bytes());
        assert_eq!(unpack(&huge), Err(LoadError::Invalid("MMCMP unpacked length")));
        // Every prefix fails cleanly.
        for len in 0..good.len() {
            assert!(unpack(&good[..len]).is_err(), "prefix {len}");
        }
    }

    #[test]
    fn a_block_named_over_and_over_is_an_error() {
        let good = file(4, &[stored(b"abcd", &[(0, 4)])]);
        // Make room for more table entries, all naming the one block.
        let mut bad = good[..HEADER_LEN].to_vec();
        let block = &good[HEADER_LEN + 4..];
        let entries = 3u16;
        bad[12..14].copy_from_slice(&entries.to_le_bytes());
        for _ in 0..entries {
            bad.extend_from_slice(&((HEADER_LEN + 4 * entries as usize) as u32).to_le_bytes());
        }
        bad.extend_from_slice(block);
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("MMCMP blocks overlap")));
    }

    #[test]
    fn packed_data_that_ends_early_is_an_error() {
        let table: Vec<u8> = (0..=255u8).collect();
        let mut writer = Writer::default();
        writer.put(1, 8).put(2, 8);
        // Two values coded, three promised.
        let block = Block {
            flags: FLAG_PACKED,
            start_bits: 7,
            table: &table,
            coded: &writer.bytes,
            areas: &[(0, 3)],
            unpacked: &[1, 2, 0],
        };
        assert_eq!(unpack(&file(3, &[block])), Err(LoadError::Truncated));
        // The stream's own end marker before the block is full.
        let mut writer = Writer::default();
        writer.put(1, 8).put(0xFF, 8).put(7, 3).put(1, 1);
        let block = Block {
            flags: FLAG_PACKED,
            start_bits: 7,
            table: &table,
            coded: &writer.bytes,
            areas: &[(0, 3)],
            unpacked: &[1, 0, 0],
        };
        assert_eq!(
            unpack(&file(3, &[block])),
            Err(LoadError::Invalid("MMCMP block ends before its sub-blocks are full"))
        );
        // A starting width the coder does not have.
        let block = Block {
            flags: FLAG_PACKED,
            start_bits: 8,
            table: &table,
            coded: &writer.bytes,
            areas: &[(0, 3)],
            unpacked: &[1, 0, 0],
        };
        assert_eq!(unpack(&file(3, &[block])), Err(LoadError::Invalid("MMCMP starting width")));
    }
}
