//! ProTracker songs squeezed by Slammer's AC1D packer, for intros and games.
//!
//! The file is the song's length, its restart position, the bytes `AC 1D`,
//! where the samples are, and their 31 headers of eight bytes, as ProTracker
//! has them but for the names. From 256 on it says where each pattern is, one
//! after another, and where the last of them ends; at 768 is the order list.
//! A pattern is three lengths, for finding its second to fourth channel, and
//! then the four channels, one after the other. In a channel a byte with its
//! top bit set is so many empty rows. Any other begins a row: a note in six
//! bits (63 for none) under the instrument's fifth, then its other four over
//! the effect's number, then its parameter. Effect 7 stands for none, and has
//! no parameter.

use crate::load::amiga::{AMIGA_NOTES, FIRST_NOTE, PERIODS};
use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = &[0xAC, 0x1D];
const HEADERS: usize = 8;
const SAMPLES: usize = 31;
const ADDRESSES: usize = 0x100;
const ORDERS: usize = 0x300;
/// Where the first pattern can be.
const PATTERNS: usize = 0x380;
const PATTERN_BYTES: usize = 1024;
/// What the lowest note, C-1, is written as.
const LOWEST: usize = 12;
const NO_NOTE: usize = 63;
const NO_EFFECT: u8 = 7;

fn word(data: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?) as usize)
}

fn long(data: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Whether it can be one: the signature is short, so all else has to be in
/// range. Gives the samples' place and length, and how many patterns there are.
fn checked(data: &[u8]) -> Option<(usize, usize, usize)> {
    if data.get(2..4)? != SIGNATURE || !(1..=127).contains(data.first()?) {
        return None;
    }
    let start = long(data, 4)?;
    let mut length = 0;
    for header in data.get(HEADERS..HEADERS + SAMPLES * 8)?.chunks_exact(8) {
        length += word(header, 0)? * 2;
        if header[2] > 15 || header[3] > 64 {
            return None;
        }
    }
    let last = *data.get(ORDERS..PATTERNS)?.iter().max()? as usize;
    let first = long(data, ADDRESSES)?;
    (first >= PATTERNS && start > first && start < data.len() && length > 0 && last < 128).then_some((start, length, last + 1))
}

/// Unpacks a channel into every fourth cell of a pattern. One cut short has
/// what there is of it.
fn channel(packed: &mut impl Iterator<Item = u8>, cells: &mut [[u8; 4]]) -> Option<()> {
    let mut row = 0;
    while row < 64 {
        let first = packed.next()?;
        if first & 0x80 != 0 {
            row += (first & 0x7F) as usize;
            continue;
        }
        let second = packed.next()?;
        let cell = &mut cells[row * 4];
        let note = (first & 0x3F) as usize;
        if note != NO_NOTE {
            // (Notes past B-3 are no notes in ProTracker.)
            let note = (note + *AMIGA_NOTES.start() as usize).checked_sub(LOWEST).filter(|&note| AMIGA_NOTES.contains(&(note as u8)));
            let period = note.map_or(0, |note| PERIODS[note - FIRST_NOTE]);
            [cell[0], cell[1]] = period.to_be_bytes();
        }
        cell[0] |= (first & 0x40) >> 2;
        cell[2] = second & 0xF0;
        if second & 0x0F != NO_EFFECT {
            cell[2] = second;
            cell[3] = packed.next()?;
        }
        row += 1;
    }
    Some(())
}

/// Unpacks the song to the MOD it was. [`LoadError::NotThisFormat`] unless
/// everything in its header makes sense.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    let (start, length, patterns) = checked(data).ok_or(LoadError::NotThisFormat)?;
    let mut out = vec![0; 20];
    for header in data[HEADERS..HEADERS + SAMPLES * 8].chunks_exact(8) {
        out.extend_from_slice(&[0; 22]);
        out.extend_from_slice(header);
    }
    out.extend_from_slice(&data[..2]);
    out.extend_from_slice(&data[ORDERS..PATTERNS]);
    out.extend_from_slice(b"M.K.");
    for pattern in 0..patterns {
        let mut cells = [[0u8; 4]; PATTERN_BYTES / 4];
        // (Its lengths are not needed to read it from end to end.)
        let at = long(data, ADDRESSES + pattern * 4).filter(|&at| at >= PATTERNS);
        if let Some(packed) = at.and_then(|at| data.get(at + 12..)) {
            let mut packed = packed.iter().copied();
            for track in 0..4 {
                if channel(&mut packed, &mut cells[track..]).is_none() {
                    break;
                }
            }
        }
        out.extend_from_slice(cells.as_flattened());
    }
    let samples = &data[start..];
    out.extend_from_slice(&samples[..length.min(samples.len())]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A song of one order with this for its first channel, and nothing on the
    /// others.
    fn packed(first: &[u8]) -> Vec<u8> {
        let mut file = vec![0; PATTERNS];
        file[..4].copy_from_slice(&[1, 127, 0xAC, 0x1D]);
        file[HEADERS..HEADERS + 8].copy_from_slice(&[0, 2, 15, 64, 0, 0, 0, 1]);
        file[ADDRESSES..ADDRESSES + 4].copy_from_slice(&(PATTERNS as u32).to_be_bytes());
        file.extend([0; 12]);
        file.extend_from_slice(first);
        file.extend([0x80 + 64; 3]);
        let end = file.len() as u32;
        file[ADDRESSES + 4..ADDRESSES + 8].copy_from_slice(&end.to_be_bytes());
        file[4..8].copy_from_slice(&end.to_be_bytes());
        file.extend([1, 2, 3, 4]);
        file
    }

    #[test]
    fn a_song_comes_out_as_protracker_had_it() {
        // C-2 with instrument 17 and C20; three empty rows; instrument 2 by
        // itself; no note, F06; and the rest empty.
        let song = unpack(&packed(&[0x40 + 24, 0x1C, 0x20, 0x83, 0x3F, 0x27, 0x3F, 0x0F, 0x06, 0x80 + 58])).unwrap();
        assert_eq!(song.len(), 1084 + 1024 + 4);
        assert_eq!((&song[42..50], &song[950..953], &song[1080..1084]), (&[0, 2, 15, 64, 0, 0, 0, 1][..], &[1, 127, 0][..], &b"M.K."[..]));
        let cell = |row: usize| &song[1084 + row * 16..1088 + row * 16];
        assert_eq!(cell(0), [0x10 | 1, 0xAC, 0x1C, 0x20]);
        assert_eq!((cell(3), cell(4), cell(5)), (&[0; 4][..], &[0, 0, 0x20, 0][..], &[0, 0, 0x0F, 6][..]));
        assert!(song[1084 + 6 * 16..1084 + 1024].iter().all(|byte| *byte == 0));
        assert_eq!(song[1084 + 1024..], [1, 2, 3, 4]);
        assert_eq!(crate::load::load(&packed(&[0xC0])).unwrap().samples.len(), 31);
    }

    #[test]
    fn damage_does_no_harm() {
        // Patterns that end early or are nowhere are as empty as they are.
        let whole = packed(&[0x40 + 24, 0x1C, 0x20, 0x80 + 63]);
        for cut in 0..whole.len() {
            let _ = unpack(&whole[..cut]);
        }
        let mut lost = whole.clone();
        lost[ADDRESSES + 4..ADDRESSES + 8].copy_from_slice(&[0xFF; 4]);
        lost[ORDERS] = 1;
        assert!(unpack(&lost).unwrap()[1084 + 1024..1084 + 2048].iter().all(|byte| *byte == 0));
        // An impossible volume, tuning or order makes it another file.
        for (at, value) in [(HEADERS + 3, 65), (HEADERS + 2, 16), (ORDERS + 9, 128), (0, 0), (2, 0xAD)] {
            let mut other = whole.clone();
            other[at] = value;
            assert_eq!(unpack(&other), Err(LoadError::NotThisFormat));
        }
    }
}
