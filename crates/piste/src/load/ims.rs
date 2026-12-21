//! Images Music System modules (`.ims`), an Amiga format close to
//! ProTracker's.
//!
//! The layout is a ProTracker module's (title, 31 sample headers, order
//! list) except that where the `M.K.` signature would be there is the
//! offset of the sample data, and that pattern cells take three bytes: a
//! note number and the high bits of the sample in the first, the rest of
//! the sample and the effect in the second, the parameter in the third.
//!
//! There is no signature, so the file is recognised by its header making
//! sense, with the same checks as libopenmpt: a clean title, sample
//! headers without finetune or oversized values, an order list that stays
//! within the patterns, and a sample data offset that leaves room for a
//! whole number of patterns. A cell holding an impossible note or sample
//! number also means the file is something else.
//!
//! The song plays by ProTracker's rules. Notes are the file's number plus
//! 37, so its three octaves and the one below them come out as C-3..B-6.
//! As in libopenmpt all four channels are panned to the centre.

use crate::load::chunk::{self, Data, PadBudget};
use crate::load::fxconv::{Cmd, pattern_from};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{ChannelSetting, Format, Module, Sample};

const HEADER_SIZE: usize = 1084;
const SAMPLES: usize = 31;
const SAMPLE_HEADER_SIZE: usize = 30;
const CHANNELS: usize = 4;
const ROWS: usize = 64;
const PATTERN_SIZE: usize = ROWS * CHANNELS * 3;
const MAX_PATTERNS: usize = 128;
/// Added to a file note to get the unified note.
const NOTE_OFFSET: u8 = 37;

/// Loads an Images Music System module.
pub fn load(data: &[u8]) -> Result<Module> {
    let Some(header) = data.get(..HEADER_SIZE) else { return Err(LoadError::NotThisFormat) };
    // No control characters or high bytes in the title.
    if header[..20].iter().any(|byte| *byte != 0 && !(32..128).contains(byte)) {
        return Err(LoadError::NotThisFormat);
    }
    let sample_headers = &header[20..20 + SAMPLES * SAMPLE_HEADER_SIZE];
    let be16 = |bytes: &[u8], at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]) as u32;
    let mut any_length = false;
    for sample in sample_headers.chunks_exact(SAMPLE_HEADER_SIZE) {
        let (length, finetune, volume, loop_start) = (be16(sample, 22), sample[24], sample[25], be16(sample, 26));
        if length > 0x8000 || finetune != 0 || volume > 64 || loop_start > length * 2 {
            return Err(LoadError::NotThisFormat);
        }
        any_length |= length != 0;
    }
    let order_count = header[950] as usize;
    let restart = header[951] as usize;
    let orders = &header[952..1080];
    let sample_offset = u32::from_be_bytes([header[1080], header[1081], header[1082], header[1083]]) as usize;
    if !any_length
        || order_count == 0
        || order_count > 128
        || restart > order_count
        || sample_offset <= HEADER_SIZE
        || !(sample_offset - HEADER_SIZE).is_multiple_of(PATTERN_SIZE)
    {
        return Err(LoadError::NotThisFormat);
    }
    let pattern_count = (sample_offset - HEADER_SIZE) / PATTERN_SIZE;
    if pattern_count > MAX_PATTERNS || orders.iter().any(|order| *order as usize >= pattern_count) || data.len() < sample_offset {
        return Err(LoadError::NotThisFormat);
    }

    let mut module = Module::new(Format::Mod);
    module.type_name = "ims".to_string();
    module.format_name = "Images Music System".to_string();
    module.title = Data::new(&header[..20]).text(20);
    module.channels = CHANNELS;
    module.channel_settings = vec![ChannelSetting::default(); CHANNELS];
    module.orders = orders[..order_count].iter().map(|order| *order as u16).collect();
    module.restart = restart;

    for stored in data[HEADER_SIZE..sample_offset].chunks_exact(PATTERN_SIZE) {
        let mut cmds = vec![Cmd::default(); ROWS * CHANNELS];
        for (cmd, cell) in cmds.iter_mut().zip(stored.chunks_exact(3)) {
            match cell[0] & 0x3F {
                note @ 0..=47 => cmd.note = note + NOTE_OFFSET,
                63 => {}
                _ => return Err(LoadError::NotThisFormat),
            }
            cmd.instrument = ((cell[0] & 0xC0) >> 2) | (cell[1] >> 4);
            if cmd.instrument as usize > SAMPLES {
                return Err(LoadError::NotThisFormat);
            }
            cmd.set_mod_command(cell[1] & 0x0F, cell[2]);
        }
        module.patterns.push(pattern_from(&cmds, ROWS, Format::Mod));
    }

    let mut stored = Data::new(&data[sample_offset..]);
    let mut budget = PadBudget::new();
    for header in sample_headers.chunks_exact(SAMPLE_HEADER_SIZE) {
        let mut sample = Sample { c5_speed: 8363, global_volume: 64, ..Sample::default() };
        sample.name = Data::new(&header[..22]).text(22);
        sample.volume = header[25].min(64);
        // Lengths are in words. A length of one word is no sample.
        let length = match be16(header, 22) * 2 {
            2 => 0,
            length => length,
        };
        if length != 0 {
            sample.data = chunk::read_pcm(&mut stored, Pcm::default(), length as usize, &mut budget).0;
            let (start, end) = loop_points(length, be16(header, 26) * 2, be16(header, 28) * 2);
            sample.loop_ = chunk::sample_loop(end > start, false, start, end, sample.data.len());
        }
        module.samples.push(sample);
    }
    Ok(module)
}

/// A sample's loop from its header, as libopenmpt reads ProTracker sample
/// headers: `(0, 0)` if there is none.
fn loop_points(length: u32, mut start: u32, loop_length: u32) -> (u32, u32) {
    // A start that only fits when read as bytes was written as bytes.
    if loop_length > 2 && start + loop_length > length && start / 2 + loop_length <= length {
        start /= 2;
    }
    let end = start + loop_length;
    let start = start.min(length - 1);
    if start > end || end < 4 || end - start < 4 {
        return (0, 0);
    }
    // A tiny loop at the very start of a longer sample is most likely junk.
    if end <= 8 && start == 0 && length > end {
        return (0, 0);
    }
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind};

    /// One pattern, two samples.
    fn tiny() -> Vec<u8> {
        let mut file = vec![0u8; HEADER_SIZE];
        file[..4].copy_from_slice(b"Tune");
        let mut sample = |index: usize, name: &[u8], words: u16, volume: u8, loop_start: u16, loop_words: u16| {
            let at = 20 + index * SAMPLE_HEADER_SIZE;
            file[at..at + name.len()].copy_from_slice(name);
            file[at + 22..at + 24].copy_from_slice(&words.to_be_bytes());
            file[at + 25] = volume;
            file[at + 26..at + 28].copy_from_slice(&loop_start.to_be_bytes());
            file[at + 28..at + 30].copy_from_slice(&loop_words.to_be_bytes());
        };
        sample(0, b"Kick", 4, 64, 1, 3);
        sample(2, b"Hat", 2, 40, 0, 1);
        file[950] = 2;
        file[951] = 1;
        file[1080..1084].copy_from_slice(&((HEADER_SIZE + PATTERN_SIZE) as u32).to_be_bytes());

        let mut pattern = vec![0u8; PATTERN_SIZE];
        for cell in pattern.chunks_exact_mut(3) {
            cell[0] = 63;
        }
        // Note 24 with sample 1 and a volume slide; sample 19 with a break
        // to row 32; note 0 with sample 3.
        pattern[..3].copy_from_slice(&[24, 0x1A, 0x04]);
        pattern[3..6].copy_from_slice(&[63 | 0x40, 0x3D, 0x32]);
        pattern[12..15].copy_from_slice(&[0, 0x30, 0x00]);
        file.extend(pattern);
        file.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        file.extend_from_slice(&[0x7F, 0x80, 0x10, 0x20]);
        file
    }

    #[test]
    fn loads_a_tiny_module() {
        let module = load(&tiny()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert_eq!(module.type_name, "ims");
        assert_eq!(module.title, "Tune");
        assert_eq!(module.channels, 4);
        assert_eq!(module.orders, vec![0, 0]);
        assert_eq!(module.restart, 1);
        assert_eq!(module.channel_settings[0].pan, 128);

        assert_eq!(module.patterns.len(), 1);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (64, 256));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (61, 1, 10, 0x04));
        let cell = pattern.cells[1];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (0, 19, 13, 0x32));
        assert_eq!((pattern.cells[4].note, pattern.cells[4].instrument), (37, 3));
        assert!(pattern.cells[2].is_empty());

        assert_eq!(module.samples.len(), 31);
        let kick = &module.samples[0];
        assert_eq!(kick.name, "Kick");
        assert_eq!(kick.data.len(), 8);
        assert_eq!(kick.data[1], 0x200);
        assert_eq!(kick.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 8 });
        let hat = &module.samples[2];
        assert_eq!(hat.data, vec![0x7F00, -0x8000, 0x1000, 0x2000]);
        assert_eq!((hat.volume, hat.loop_.kind), (40, LoopKind::None));
    }

    #[test]
    fn loop_rules() {
        assert_eq!(loop_points(100, 10, 20), (10, 30));
        // A start in bytes rather than words.
        assert_eq!(loop_points(100, 120, 40), (60, 100));
        // Too short, and the tiny loop at the start.
        assert_eq!(loop_points(100, 10, 2), (0, 0));
        assert_eq!(loop_points(100, 0, 8), (0, 0));
        assert_eq!(loop_points(8, 0, 8), (0, 8));
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&vec![0u8; 3000]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&vec![0x41u8; 3000]).unwrap_err(), LoadError::NotThisFormat);
        // A ProTracker module has its signature where the offset is.
        let mut file = tiny();
        file[1080..1084].copy_from_slice(b"M.K.");
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // A finetune, an order beyond the patterns, an impossible note.
        for (at, value) in [(20 + 24, 1), (952, 1), (HEADER_SIZE, 50)] {
            let mut file = tiny();
            file[at] = value;
            assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        }
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        let file = tiny();
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
        // Short of sample data, the samples are padded with silence.
        let module = load(&file[..file.len() - 6]).unwrap();
        assert_eq!(module.samples[0].data.len(), 8);
        assert_eq!(module.samples[2].data, vec![0; 4]);
        // Short of pattern data, it is not this format.
        assert_eq!(load(&file[..HEADER_SIZE + 100]).unwrap_err(), LoadError::NotThisFormat);
    }
}
