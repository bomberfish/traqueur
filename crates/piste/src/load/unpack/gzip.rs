//! gzip files (RFC 1952): one DEFLATE stream with a small header and a
//! checksum, as in `.mdz`-style single-file module archives.

use super::MAX_UNPACKED;
use crate::load::inflate::{crc32, stream as inflate};
use crate::load::reader::Reader;
use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = &[0x1F, 0x8B];
const METHOD_DEFLATE: u8 = 8;
const FLAG_HEADER_CRC: u8 = 0x02;
const FLAG_EXTRA: u8 = 0x04;
const FLAG_NAME: u8 = 0x08;
const FLAG_COMMENT: u8 = 0x10;
const FLAGS_RESERVED: u8 = 0xE0;
/// DEFLATE's longest copy is 258 bytes for a little over two bits.
const MAX_RATIO: usize = 1032;

/// Unpacks the first member of a gzip file. [`LoadError::NotThisFormat`]
/// unless `data` starts with the gzip signature.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    if data.get(..2) != Some(SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    let mut file = Reader::new(data);
    file.skip(2)?;
    if file.u8()? != METHOD_DEFLATE {
        return Err(LoadError::Unsupported("gzip compression method"));
    }
    let flags = file.u8()?;
    if flags & FLAGS_RESERVED != 0 {
        return Err(LoadError::Invalid("gzip header flags"));
    }
    file.skip(6)?; // time, extra flags, system
    if flags & FLAG_EXTRA != 0 {
        let len = file.u16le()? as usize;
        file.skip(len)?;
    }
    for flag in [FLAG_NAME, FLAG_COMMENT] {
        if flags & flag != 0 {
            while file.u8()? != 0 {}
        }
    }
    if flags & FLAG_HEADER_CRC != 0 {
        file.skip(2)?;
    }

    let stream = file.bytes_lenient(usize::MAX);
    let limit = MAX_UNPACKED.min(stream.len().saturating_mul(MAX_RATIO));
    let (out, used) = inflate(stream, limit).ok_or(LoadError::Invalid("gzip data is not a DEFLATE stream"))?;
    let mut trailer = Reader::new(stream.get(used..).unwrap_or(&[]));
    let checksum = trailer.u32le()?;
    let length = trailer.u32le()?;
    if length != out.len() as u32 {
        return Err(LoadError::Invalid("gzip length"));
    }
    if checksum != crc32(&out) {
        return Err(LoadError::Invalid("gzip checksum"));
    }
    if out.is_empty() {
        return Err(LoadError::Invalid("empty gzip file"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gzip file around a stored DEFLATE block.
    fn gzip(flags: u8, optional: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x1F, 0x8B, 8, flags, 0, 0, 0, 0, 0, 3];
        out.extend_from_slice(optional);
        out.push(1);
        out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&crc32(payload).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out
    }

    #[test]
    fn rejects_other_data() {
        assert_eq!(unpack(b""), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"\x1F\x9Drest"), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(b"\x1F\x8B"), Err(LoadError::Truncated));
        assert_eq!(unpack(b"\x1F\x8B\x07\0\0\0\0\0\0\0"), Err(LoadError::Unsupported("gzip compression method")));
        assert_eq!(unpack(b"\x1F\x8B\x08\x80\0\0\0\0\0\0"), Err(LoadError::Invalid("gzip header flags")));
    }

    #[test]
    fn plain_member() {
        assert_eq!(unpack(&gzip(0, &[], b"module data")).as_deref(), Ok(b"module data".as_slice()));
        // Bytes after the member are not its business.
        let mut file = gzip(0, &[], b"module data");
        file.extend_from_slice(b"trailing junk");
        assert_eq!(unpack(&file).as_deref(), Ok(b"module data".as_slice()));
    }

    #[test]
    fn optional_header_fields() {
        let optional = [&[4u8, 0][..], b"abcd", b"song.mod\0", b"a comment\0", &[0x12, 0x34]].concat();
        let file = gzip(FLAG_EXTRA | FLAG_NAME | FLAG_COMMENT | FLAG_HEADER_CRC, &optional, b"module data");
        assert_eq!(unpack(&file).as_deref(), Ok(b"module data".as_slice()));
        // A name that never ends.
        assert_eq!(unpack(b"\x1F\x8B\x08\x08\0\0\0\0\0\0unterminated"), Err(LoadError::Truncated));
    }

    #[test]
    fn damage_is_an_error() {
        let good = gzip(0, &[], b"module data");
        let mut bad = good.clone();
        bad[17] ^= 1;
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("gzip checksum")));
        let mut bad = good.clone();
        let last = bad.len() - 4;
        bad[last] ^= 1;
        assert_eq!(unpack(&bad), Err(LoadError::Invalid("gzip length")));
        for len in 0..good.len() {
            assert!(unpack(&good[..len]).is_err(), "prefix {len}");
        }
        assert_eq!(unpack(&gzip(0, &[], b"")), Err(LoadError::Invalid("empty gzip file")));
    }
}
