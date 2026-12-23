//! H.264 and HEVC as encoders in browsers give them (each NAL unit behind
//! its length, the parameter sets apart in an `avcC` or `hvcC` record) made
//! into what the MP4 writer takes: a plain stream with start codes, the
//! parameter sets in front of each key frame.

const START: [u8; 4] = [0, 0, 0, 1];

/// The parameter sets of an `avcC` record, with start codes.
pub fn parameters_of_avcc(record: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 6;
    let sps = record.get(5)? & 0x1f;
    at = sets(record, at, sps as usize, &mut out)?;
    let pps = *record.get(at)?;
    sets(record, at + 1, pps as usize, &mut out)?;
    Some(out)
}

/// The parameter sets of an `hvcC` record, with start codes.
pub fn parameters_of_hvcc(record: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 23;
    for _ in 0..*record.get(22)? {
        let count = u16::from_be_bytes([*record.get(at + 1)?, *record.get(at + 2)?]);
        at = sets(record, at + 3, count as usize, &mut out)?;
    }
    Some(out)
}

/// Copies `count` units, each behind a length of two bytes, and returns
/// where they end.
fn sets(record: &[u8], mut at: usize, count: usize, out: &mut Vec<u8>) -> Option<usize> {
    for _ in 0..count {
        let length = u16::from_be_bytes([*record.get(at)?, *record.get(at + 1)?]) as usize;
        out.extend(START);
        out.extend(record.get(at + 2..at + 2 + length)?);
        at += 2 + length;
    }
    Some(at)
}

/// Appends a frame of units behind lengths of four bytes, with start codes
/// in their place. `None` if the lengths do not add up.
pub fn append(frame: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut rest = frame;
    while !rest.is_empty() {
        let (length, after) = rest.split_first_chunk::<4>()?;
        let length = u32::from_be_bytes(*length) as usize;
        out.extend(START);
        out.extend(after.get(..length)?);
        rest = &after[length..];
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_avcc_record_gives_its_parameter_sets() {
        let record = [1, 100, 0, 42, 0xff, 0xe1, 0, 3, 0x67, 1, 2, 1, 0, 2, 0x68, 9, 0xfd, 0xf8, 0xf8, 0];
        assert_eq!(parameters_of_avcc(&record).unwrap(), [0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 9]);
        assert_eq!(parameters_of_avcc(&record[..10]), None);
    }

    #[test]
    fn an_hvcc_record_gives_its_parameter_sets() {
        let mut record = vec![1; 22];
        record.extend([2, 0xa0, 0, 1, 0, 2, 0x40, 1, 0xa1, 0, 2, 0, 1, 7, 0, 1, 8]);
        assert_eq!(parameters_of_hvcc(&record).unwrap(), [0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 7, 0, 0, 0, 1, 8]);
    }

    #[test]
    fn lengths_become_start_codes() {
        let mut out = vec![7];
        append(&[0, 0, 0, 2, 5, 6, 0, 0, 0, 1, 8], &mut out).unwrap();
        assert_eq!(out, [7, 0, 0, 0, 1, 5, 6, 0, 0, 0, 1, 8]);
        assert_eq!(append(&[0, 0, 0, 9, 5], &mut out), None);
    }
}
