//! Unwrapping packed and container files before the format loaders see
//! them: PowerPacker (`PP20`), XPK (`SQSH`), MMCMP, Unreal music packages,
//! gzip, Pack-Ice and the AC1D packer.
//!
//! Every scheme here reads untrusted data, so nothing indexes without a
//! check, every back-reference is tested against what has been produced,
//! and output is bounded by the size the container declares and by
//! [`MAX_UNPACKED`]. A stream that contradicts itself is an error, never a
//! guess.

pub mod ac1d;
pub mod gzip;
pub mod ice;
pub mod mmcmp;
pub mod pp20;
pub mod umx;
pub mod xpk;

use super::{LoadError, Result};

/// No container may unpack to more than this, whatever it declares.
pub const MAX_UNPACKED: usize = 256 << 20;

/// Unpacks `data` if it is a packed file or a container this module knows.
/// `None` when it is not one, or when it is one that cannot be unpacked.
pub fn unpack(data: &[u8]) -> Option<Vec<u8>> {
    try_unpack(data).ok()
}

/// As [`unpack`], but says why: [`LoadError::NotThisFormat`] when `data`
/// carries none of the signatures, another error when it carries one and
/// its contents are damaged or unsupported.
pub fn try_unpack(data: &[u8]) -> Result<Vec<u8>> {
    // Pack-Ice comes last: its oldest version is known only by how the file
    // ends. (AC1D's signature is short, but it checks the rest as well.)
    let schemes: [fn(&[u8]) -> Result<Vec<u8>>; 7] =
        [pp20::unpack, xpk::unpack, mmcmp::unpack, umx::unpack, gzip::unpack, ac1d::unpack, ice::unpack];
    for scheme in schemes {
        match scheme(data) {
            Err(LoadError::NotThisFormat) => continue,
            result => return result,
        }
    }
    Err(LoadError::NotThisFormat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_data_is_not_unpacked() {
        assert_eq!(unpack(b""), None);
        assert_eq!(unpack(b"IMPM plain module data"), None);
        assert_eq!(try_unpack(&[0u8; 64]), Err(LoadError::NotThisFormat));
    }

    #[test]
    fn a_damaged_container_is_an_error_not_a_miss() {
        // A PowerPacker signature with nothing behind it.
        let damaged = try_unpack(b"PP20\x09\x0A\x0B\x0C");
        assert!(matches!(damaged, Err(error) if error != LoadError::NotThisFormat));
        assert_eq!(unpack(b"PP20\x09\x0A\x0B\x0C"), None);
    }
}
