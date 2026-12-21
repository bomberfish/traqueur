//! Inflate: decompression of DEFLATE streams (RFC 1951) and their zlib
//! wrapping (RFC 1950), for module formats that are compressed containers.
//!
//! The decoder never produces more than the caller's limit, however much
//! the stream would expand to, and never fails outright: what was
//! decompressed before an error or the end of the input is returned, with
//! [`Inflated::complete`] telling whether the stream ended properly.

/// The result of decompression.
pub(crate) struct Inflated {
    pub data: Vec<u8>,
    /// The stream was valid to its end, fitted the limit and, for zlib,
    /// matched its checksum.
    pub complete: bool,
}

/// Decompresses a zlib stream, producing at most `limit` bytes. Returns
/// `None` if `input` does not start with a zlib header for DEFLATE.
pub(crate) fn zlib(input: &[u8], limit: usize) -> Option<Inflated> {
    let (cmf, flags) = (*input.first()?, *input.get(1)?);
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || !(cmf as u16 * 256 + flags as u16).is_multiple_of(31) || flags & 0x20 != 0 {
        return None;
    }
    let mut bits = Bits::new(&input[2..]);
    let mut out = Vec::new();
    let mut complete = inflate(&mut bits, &mut out, limit).is_some();
    if complete {
        // The Adler-32 of the output follows, at the next byte boundary.
        let trailer = bits.rest();
        complete = trailer.len() >= 4 && u32::from_be_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]) == adler32(&out);
    }
    Some(Inflated { data: out, complete })
}

/// Decompresses a bare DEFLATE stream that must be whole and fit in
/// `limit` bytes. Returns the output and how much of `input` it took.
pub(crate) fn stream(input: &[u8], limit: usize) -> Option<(Vec<u8>, usize)> {
    let mut bits = Bits::new(input);
    let mut out = Vec::new();
    inflate(&mut bits, &mut out, limit)?;
    let used = input.len() - bits.rest().len();
    Some((out, used))
}

/// Decompresses a bare DEFLATE stream, producing at most `limit` bytes.
#[cfg(test)]
pub(crate) fn raw(input: &[u8], limit: usize) -> Inflated {
    let mut out = Vec::new();
    let complete = inflate(&mut Bits::new(input), &mut out, limit).is_some();
    Inflated { data: out, complete }
}

/// The CRC-32 (as in zlib and PNG) of `data`.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut index = 0;
        while index < 256 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 8 {
                value = if value & 1 != 0 { 0xEDB8_8320 ^ (value >> 1) } else { value >> 1 };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    !data.iter().fold(!0u32, |crc, byte| TABLE[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8))
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is the most that cannot overflow before the reduction.
    for block in data.chunks(5552) {
        for byte in block {
            a += *byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

/// The input as a stream of bits, lowest bit of each byte first.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    buffer: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, pos: 0, buffer: 0, count: 0 }
    }

    /// The next `need` bits (at most 16), or `None` at the end of input.
    fn take(&mut self, need: u32) -> Option<u32> {
        while self.count < need {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buffer |= (byte as u32) << self.count;
            self.count += 8;
        }
        let value = self.buffer & ((1u32 << need) - 1);
        self.buffer >>= need;
        self.count -= need;
        Some(value)
    }

    /// Drops the bits up to the next byte boundary and returns the bytes
    /// from there on.
    fn rest(&mut self) -> &'a [u8] {
        self.buffer = 0;
        self.count = 0;
        &self.data[self.pos.min(self.data.len())..]
    }

    fn skip_bytes(&mut self, count: usize) {
        self.pos = self.pos.saturating_add(count).min(self.data.len());
    }
}

const MAX_BITS: usize = 15;
const MAX_LITERAL_CODES: usize = 286;
const MAX_DISTANCE_CODES: usize = 30;

/// A canonical Huffman code: how many codes there are of each length, and
/// the symbols in order of their codes.
struct Huffman {
    count: [u16; MAX_BITS + 1],
    symbol: Vec<u16>,
}

impl Huffman {
    /// Builds the code from each symbol's code length (0 for unused).
    /// Also returns how many codes of the longest length are left unused:
    /// zero for a complete code, negative for an impossible one.
    fn new(lengths: &[u8]) -> (Huffman, i32) {
        let mut count = [0u16; MAX_BITS + 1];
        for length in lengths {
            count[*length as usize & MAX_BITS] += 1;
        }
        let mut left: i32 = 1;
        for length in 1..=MAX_BITS {
            left = (left << 1) - count[length] as i32;
            if left < 0 {
                break;
            }
        }
        let mut offsets = [0u16; MAX_BITS + 2];
        for length in 1..=MAX_BITS {
            offsets[length + 1] = offsets[length] + count[length];
        }
        let mut symbol = vec![0u16; lengths.len()];
        for (index, length) in lengths.iter().enumerate() {
            let length = *length as usize & MAX_BITS;
            if length != 0 {
                symbol[offsets[length] as usize] = index as u16;
                offsets[length] += 1;
            }
        }
        (Huffman { count, symbol }, left)
    }

    /// Reads one symbol. `None` at the end of input or for a code that is
    /// not in the table.
    fn decode(&self, bits: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for length in 1..=MAX_BITS {
            code |= bits.take(1)? as i32;
            let count = self.count[length] as i32;
            if code - count < first {
                return self.symbol.get((index + (code - first)) as usize).copied();
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        None
    }
}

/// Decompresses blocks until the final one ends. `None` if the stream is
/// invalid, ends early or would exceed `limit`; `out` holds what was
/// produced until then.
fn inflate(bits: &mut Bits, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    loop {
        let last = bits.take(1)? != 0;
        match bits.take(2)? {
            0 => stored(bits, out, limit)?,
            1 => {
                let mut lengths = [8u8; 288];
                lengths[144..256].fill(9);
                lengths[256..280].fill(7);
                let (literals, _) = Huffman::new(&lengths);
                let (distances, _) = Huffman::new(&[5u8; MAX_DISTANCE_CODES]);
                codes(bits, out, limit, &literals, &distances)?;
            }
            2 => dynamic(bits, out, limit)?,
            _ => return None,
        }
        if last {
            return Some(());
        }
    }
}

/// A block of bytes stored as they are.
fn stored(bits: &mut Bits, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    let data = bits.rest();
    let header = data.get(..4)?;
    let length = u16::from_le_bytes([header[0], header[1]]);
    if length != !u16::from_le_bytes([header[2], header[3]]) {
        return None;
    }
    let length = length as usize;
    let available = &data[4..];
    let room = limit - out.len().min(limit);
    let copied = length.min(available.len()).min(room);
    out.extend_from_slice(&available[..copied]);
    bits.skip_bytes(4 + copied);
    if copied < length { None } else { Some(()) }
}

/// A block with code lengths of its own, themselves Huffman-coded.
fn dynamic(bits: &mut Bits, out: &mut Vec<u8>, limit: usize) -> Option<()> {
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let literal_count = bits.take(5)? as usize + 257;
    let distance_count = bits.take(5)? as usize + 1;
    let length_count = bits.take(4)? as usize + 4;
    if literal_count > MAX_LITERAL_CODES || distance_count > MAX_DISTANCE_CODES {
        return None;
    }

    let mut lengths = [0u8; MAX_LITERAL_CODES + MAX_DISTANCE_CODES];
    for position in ORDER.iter().take(length_count) {
        lengths[*position] = bits.take(3)? as u8;
    }
    let (length_code, left) = Huffman::new(&lengths[..19]);
    if left != 0 {
        return None;
    }

    let total = literal_count + distance_count;
    let mut index = 0;
    while index < total {
        let symbol = length_code.decode(bits)?;
        if symbol < 16 {
            lengths[index] = symbol as u8;
            index += 1;
            continue;
        }
        let (value, repeat) = match symbol {
            16 => {
                let previous = *lengths.get(index.checked_sub(1)?)?;
                (previous, 3 + bits.take(2)? as usize)
            }
            17 => (0, 3 + bits.take(3)? as usize),
            _ => (0, 11 + bits.take(7)? as usize),
        };
        if index + repeat > total {
            return None;
        }
        lengths[index..index + repeat].fill(value);
        index += repeat;
    }
    // Without an end-of-block code the block could never end.
    if lengths[256] == 0 {
        return None;
    }

    // An incomplete code is allowed only if it has a single code.
    let (literals, left) = Huffman::new(&lengths[..literal_count]);
    if left < 0 || (left > 0 && literal_count - literals.count[0] as usize != 1) {
        return None;
    }
    let (distances, left) = Huffman::new(&lengths[literal_count..total]);
    if left < 0 || (left > 0 && distance_count - distances.count[0] as usize != 1) {
        return None;
    }
    codes(bits, out, limit, &literals, &distances)
}

/// Decodes literals and length/distance pairs until the end-of-block code.
fn codes(bits: &mut Bits, out: &mut Vec<u8>, limit: usize, literals: &Huffman, distances: &Huffman) -> Option<()> {
    const LENGTH_BASE: [u16; 29] =
        [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    const LENGTH_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    const DISTANCE_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193,
        12289, 16385, 24577,
    ];
    const DISTANCE_EXTRA: [u8; 30] =
        [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
    loop {
        let symbol = literals.decode(bits)? as usize;
        match symbol {
            0..=255 => {
                if out.len() >= limit {
                    return None;
                }
                out.push(symbol as u8);
            }
            256 => return Some(()),
            _ => {
                let entry = symbol - 257;
                let length = *LENGTH_BASE.get(entry)? as usize + bits.take(LENGTH_EXTRA[entry] as u32)? as usize;
                let entry = distances.decode(bits)? as usize;
                let distance = *DISTANCE_BASE.get(entry)? as usize + bits.take(DISTANCE_EXTRA[entry] as u32)? as usize;
                let start = out.len().checked_sub(distance)?;
                // The copy may overlap what it writes.
                for offset in 0..length {
                    if out.len() >= limit {
                        return None;
                    }
                    out.push(out[start + offset]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORED: [u8; 16] = [0x78, 0x01, 0x01, 0x05, 0x00, 0xFA, 0xFF, 0x70, 0x69, 0x73, 0x74, 0x65, 0x06, 0x7F, 0x02, 0x26];
    /// "abcabcabcabcabcabc-abcabc" with the fixed codes.
    const FIXED: [u8; 16] = [0x78, 0xDA, 0x4B, 0x4C, 0x4A, 0x4E, 0x44, 0x45, 0xBA, 0x10, 0x0A, 0x00, 0x7B, 0x00, 0x09, 0x5E];
    /// "DDDCCFBBBADADDCFCBBBDAADDFCCBB" with codes of its own.
    const DYNAMIC: [u8; 32] = [
        0x78, 0xDA, 0x0D, 0xC6, 0xB1, 0x11, 0x00, 0x00, 0x00, 0x01, 0xB1, 0xD9, 0xF0, 0x67, 0xFF, 0x91, 0x48, 0x15, 0x20, 0xA9,
        0x6D, 0xA1, 0xB7, 0x79, 0xD1, 0xDB, 0xBC, 0x03, 0x7A, 0x1F, 0x07, 0xDD,
    ];
    /// 110 times "a", as a bare stream: one literal and a long overlapping copy.
    const RUN: [u8; 6] = [0x4B, 0x4C, 0xA4, 0x27, 0x00, 0x00];

    #[test]
    fn checksums() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn stored_block() {
        let result = zlib(&STORED, 100).unwrap();
        assert!(result.complete);
        assert_eq!(result.data, b"piste");
    }

    #[test]
    fn fixed_codes() {
        let result = zlib(&FIXED, 100).unwrap();
        assert!(result.complete);
        assert_eq!(result.data, b"abcabcabcabcabcabc-abcabc");
    }

    #[test]
    fn dynamic_codes() {
        let result = zlib(&DYNAMIC, 100).unwrap();
        assert!(result.complete);
        assert_eq!(result.data, b"DDDCCFBBBADADDCFCBBBDAADDFCCBB");
    }

    #[test]
    fn overlapping_copy() {
        let result = raw(&RUN, 1000);
        assert!(result.complete);
        assert_eq!(result.data, vec![b'a'; 110]);
    }

    #[test]
    fn output_is_limited() {
        let result = raw(&RUN, 10);
        assert!(!result.complete);
        assert_eq!(result.data, vec![b'a'; 10]);
        let result = zlib(&STORED, 3).unwrap();
        assert!(!result.complete);
        assert_eq!(result.data, b"pis");
        assert!(zlib(&FIXED, 0).unwrap().data.is_empty());
    }

    #[test]
    fn damaged_streams_give_what_they_can() {
        // Cut short at every length.
        for stream in [&STORED[..], &FIXED[..], &DYNAMIC[..]] {
            let whole = zlib(stream, 100).unwrap().data;
            for length in 2..stream.len() {
                let result = zlib(&stream[..length], 100).unwrap();
                assert!(!result.complete);
                assert!(whole.starts_with(&result.data));
            }
        }
        // A wrong checksum.
        let mut stream = FIXED;
        stream[15] ^= 1;
        let result = zlib(&stream, 100).unwrap();
        assert!(!result.complete);
        assert_eq!(result.data.len(), 25);
        // Every single-bit error is survived.
        for bit in 0..DYNAMIC.len() * 8 {
            let mut stream = DYNAMIC;
            stream[bit / 8] ^= 1 << (bit % 8);
            if let Some(result) = zlib(&stream, 64) {
                assert!(result.data.len() <= 64);
            }
        }
        // A distance reaching before the start of the output.
        assert!(!raw(&[0x03, 0x02, 0x00], 100).complete);
        // A reserved block type.
        assert!(!raw(&[0x07], 100).complete);
    }

    #[test]
    fn not_zlib() {
        assert!(zlib(b"", 10).is_none());
        assert!(zlib(b"RIFF", 10).is_none());
        // A preset dictionary is not supported.
        assert!(zlib(&[0x78, 0xBB, 0x00], 10).is_none());
    }
}
