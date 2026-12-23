//! Saying in an MP4 file where its AAC sound begins.
//!
//! An AAC encoder puts some silence before the sound. A file that does not
//! say how much has Apple's players take it for 2112 samples, and drop that
//! many, song or not; and others play it all. They go by an edit list, which
//! Apple's only heed with a sample group beside it that says how far back a
//! decoder has to start.

/// Samples in each packet.
const PACKET: u32 = super::AAC_FRAME as u32;

/// The boxes from `at` to `end`: each one's kind, start and end.
fn boxes(file: &[u8], mut at: usize, end: usize) -> Option<Vec<([u8; 4], usize, usize)>> {
    let mut found = Vec::new();
    while at < end {
        let head = file.get(at..at + 8)?;
        let (size, kind) = head.split_first_chunk::<4>()?;
        let size = match u32::from_be_bytes(*size) {
            0 => end - at,
            1 => usize::try_from(u64::from_be_bytes(file.get(at + 8..at + 16)?.try_into().ok()?)).ok()?,
            size => size as usize,
        };
        let after = at.checked_add(size).filter(|&after| size >= 8 && after <= end)?;
        found.push((kind.try_into().ok()?, at, after));
        at = after;
    }
    Some(found)
}

/// The first box of a kind inside another, which starts at `parent`.
fn child(file: &[u8], parent: (usize, usize), kind: &[u8; 4]) -> Option<(usize, usize)> {
    boxes(file, parent.0 + 8, parent.1)?.into_iter().find(|found| found.0 == *kind).map(|found| (found.1, found.2))
}

fn word(file: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(file.get(at..at + 4)?.try_into().ok()?))
}

fn made(kind: &[u8; 4], words: &[u32], tail: &[u8]) -> Vec<u8> {
    let mut out = ((8 + words.len() * 4 + tail.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend(words.iter().flat_map(|word| word.to_be_bytes()));
    out.extend_from_slice(tail);
    out
}

/// Has the file's sound begin `delay` samples into it and last `frames`, both
/// at `rate`, which becomes its track's clock: some players take an edit's
/// start for samples whatever the clock. For a file with AAC-LC in it as
/// `muxide` writes them, with its index in front and times of 32 bits; `None`,
/// with the file as it was, for any other or for one that says so already.
pub fn declare_delay(file: &mut Vec<u8>, delay: u32, frames: u64, rate: u32) -> Option<()> {
    let top = boxes(file, 0, file.len())?;
    let moov = top.iter().find(|found| found.0 == *b"moov").map(|found| (found.1, found.2))?;
    if top.iter().any(|found| found.0 == *b"mdat" && found.1 < moov.0) {
        return None;
    }
    let tracks: Vec<_> = boxes(file, moov.0 + 8, moov.1)?.into_iter().filter(|found| found.0 == *b"trak").collect();
    let sound = tracks.iter().map(|found| (found.1, found.2)).find_map(|track| {
        let mdia = child(file, track, b"mdia")?;
        let hdlr = child(file, mdia, b"hdlr")?;
        (file.get(hdlr.0 + 16..hdlr.0 + 20)? == b"soun").then_some((track, mdia))
    });
    let (track, mdia) = sound?;
    let minf = child(file, mdia, b"minf")?;
    let stbl = child(file, minf, b"stbl")?;
    let (mvhd, tkhd, mdhd) = (child(file, moov, b"mvhd")?, child(file, track, b"tkhd")?, child(file, mdia, b"mdhd")?);
    if [mvhd, tkhd, mdhd].iter().any(|header| file.get(header.0 + 8) != Some(&0)) || child(file, track, b"edts").is_some() {
        return None;
    }
    let movie_scale = word(file, mvhd.0 + 20)? as u64;
    let packets = word(file, child(file, stbl, b"stsz")?.0 + 16)?;
    let length = u32::try_from((frames * movie_scale).div_ceil(rate as u64)).ok()?;

    // One edit, at the usual speed; and one group for every packet: a decoder
    // starts one packet before the one it wants.
    let edit = made(b"elst", &[0, 1, length, delay, 0x1_0000], &[]);
    let edits = made(b"edts", &[], &edit);
    let mut groups = made(b"sgpd", &[0x0100_0000, u32::from_be_bytes(*b"roll"), 2, 1], &(-1i16).to_be_bytes());
    groups.extend(made(b"sbgp", &[0, u32::from_be_bytes(*b"roll"), 1, packets, 1], &[]));
    let more = (edits.len() + groups.len()) as u32;

    // What the index says of itself, before anything moves: the lengths, the
    // boxes' sizes, and where in the file the sound is.
    let mut changes = vec![(tkhd.0 + 28, length), (mdhd.0 + 20, rate), (mdhd.0 + 24, packets.checked_mul(PACKET)?)];
    let stts = child(file, stbl, b"stts")?;
    for index in 0..word(file, stts.0 + 12)? as usize {
        changes.push((stts.0 + 20 + index * 8, PACKET));
    }
    let mut longest = length;
    for other in tracks.iter().filter(|found| found.1 != track.0) {
        longest = longest.max(word(file, child(file, (other.1, other.2), b"tkhd")?.0 + 28)?);
    }
    changes.push((mvhd.0 + 24, longest));
    for (at, added) in [(moov.0, more), (track.0, more), (mdia.0, groups.len() as u32), (minf.0, groups.len() as u32), (stbl.0, groups.len() as u32)] {
        changes.push((at, word(file, at)?.checked_add(added)?));
    }
    for found in &tracks {
        let stbl = [b"mdia", b"minf", b"stbl"].into_iter().try_fold((found.1, found.2), |inside, kind| child(file, inside, kind))?;
        let stco = child(file, stbl, b"stco")?;
        for index in 0..word(file, stco.0 + 12)? as usize {
            let at = stco.0 + 16 + index * 4;
            changes.push((at, word(file, at)?.checked_add(more)?));
        }
    }
    for (at, value) in changes {
        file.get_mut(at..at + 4)?.copy_from_slice(&value.to_be_bytes());
    }
    // (The later one first, so that the other's place stays.)
    file.splice(stbl.1..stbl.1, groups);
    file.splice(tkhd.1..tkhd.1, edits);
    Some(())
}
