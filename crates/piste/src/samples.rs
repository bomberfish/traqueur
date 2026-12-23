//! A module's samples as WAV files, loops and tuning included.
//!
//! These want the module as it was loaded, from [`load`](crate::load::load):
//! a [`Song`](crate::Song) lays its samples out for playing and lets go of
//! what they do not play.

use crate::module::{Format, Loop, LoopKind, Module, Sample};

/// A sample as a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampleFile {
    /// Its number in the module and its name there, fit for any file system.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The rate at which the sample is at pitch when played as middle C.
fn rate(module: &Module, sample: &Sample) -> u32 {
    if module.format == Format::Xm {
        let semitones = sample.relative_note as f64 + sample.finetune as f64 / 128.0;
        return (8363.0 * 2f64.powf(semitones / 12.0)).round() as u32;
    }
    if sample.c5_speed == 0 { 8363 } else { sample.c5_speed }
}

fn file_name(number: usize, sample: &Sample) -> String {
    let clean = |name: &str| -> String {
        let kept: String = name
            .chars()
            .map(|letter| if letter.is_control() || r#"/\:*?"<>|"#.contains(letter) { ' ' } else { letter })
            .take(60)
            .collect();
        kept.split_whitespace().collect::<Vec<_>>().join(" ").trim_matches('.').trim().to_string()
    };
    let name = [&sample.name, &sample.filename].into_iter().map(|name| clean(name)).find(|name| !name.is_empty());
    // (Some are named after the file they came from.)
    let name = name.map(|name| match name.len().checked_sub(4).and_then(|at| name.split_at_checked(at)) {
        Some((stem, end)) if end.eq_ignore_ascii_case(".wav") => stem.trim_end().to_string(),
        _ => name,
    });
    match name {
        Some(name) => format!("{number:02} {name}.wav"),
        None => format!("{number:02}.wav"),
    }
}

/// A sample as a WAV file: in 8 bits if that holds it exactly, else in 16.
fn wav(sample: &Sample, rate: u32) -> Vec<u8> {
    let stereo = !sample.right.is_empty() && sample.right.len() == sample.data.len();
    let narrow = sample.data.iter().chain(&sample.right).all(|value| value & 0xFF == 0);
    let (channels, width) = (1 + stereo as u16, if narrow { 1u16 } else { 2 });
    let mut frames = Vec::with_capacity(sample.data.len() * (channels * width) as usize);
    let mut put = |value: i16| {
        if narrow {
            frames.push(((value >> 8) as i8 as u8) ^ 0x80);
        } else {
            frames.extend_from_slice(&value.to_le_bytes());
        }
    };
    for (index, left) in sample.data.iter().enumerate() {
        put(*left);
        if stereo {
            put(sample.right[index]);
        }
    }

    let mut out = b"RIFF\0\0\0\0WAVE".to_vec();
    let mut chunk = |kind: &[u8; 4], content: &[u8]| {
        out.extend_from_slice(kind);
        out.extend_from_slice(&(content.len() as u32).to_le_bytes());
        out.extend_from_slice(content);
        if content.len() % 2 == 1 {
            out.push(0);
        }
    };
    let block = channels * width;
    let mut format = Vec::new();
    format.extend_from_slice(&1u16.to_le_bytes());
    format.extend_from_slice(&channels.to_le_bytes());
    format.extend_from_slice(&rate.to_le_bytes());
    format.extend_from_slice(&(rate.saturating_mul(block as u32)).to_le_bytes());
    format.extend_from_slice(&block.to_le_bytes());
    format.extend_from_slice(&(width * 8).to_le_bytes());
    chunk(b"fmt ", &format);
    chunk(b"data", &frames);

    // Samplers go by the first loop: the one that holds the note comes first.
    let length = sample.data.len() as u32;
    let fits = |loop_: &&Loop| loop_.is_active() && loop_.end <= length;
    let loops: Vec<&Loop> = [&sample.sustain, &sample.loop_].into_iter().filter(fits).collect();
    if !loops.is_empty() {
        // Maker, product, nanoseconds a frame, middle C, its fraction, two of
        // SMPTE's, how many loops, and nothing after them.
        let mut content: Vec<u8> = [0, 0, 1_000_000_000 / rate.max(1), 60, 0, 0, 0, loops.len() as u32, 0]
            .iter()
            .flat_map(|value: &u32| value.to_le_bytes())
            .collect();
        for (index, loop_) in loops.iter().enumerate() {
            let kind = (loop_.kind == LoopKind::PingPong) as u32;
            // (The end is the last frame played.)
            for value in [index as u32, kind, loop_.start, loop_.end - 1, 0, 0] {
                content.extend_from_slice(&value.to_le_bytes());
            }
        }
        chunk(b"smpl", &content);
    }
    let name = sample.name.trim();
    if !name.is_empty() {
        let mut text = name.as_bytes().to_vec();
        text.push(0);
        let mut content = b"INFOINAM".to_vec();
        content.extend_from_slice(&(text.len() as u32).to_le_bytes());
        content.extend_from_slice(&text);
        if text.len() % 2 == 1 {
            content.push(0);
        }
        chunk(b"LIST", &content);
    }
    let size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&size.to_le_bytes());
    out
}

/// Every sample with sound in it, as a WAV file. (An AdLib instrument has
/// none: it is settings for a chip.)
pub fn export(module: &Module) -> Vec<SampleFile> {
    let with_sound = module.samples.iter().enumerate().filter(|(_, sample)| !sample.data.is_empty());
    with_sound
        .map(|(index, sample)| SampleFile { name: file_name(index + 1, sample), bytes: wav(sample, rate(module, sample)) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file's chunks.
    fn chunks(file: &[u8]) -> Vec<(&[u8], &[u8])> {
        assert_eq!((&file[..4], &file[8..12]), (&b"RIFF"[..], &b"WAVE"[..]));
        assert_eq!(u32::from_le_bytes(file[4..8].try_into().unwrap()) as usize, file.len() - 8);
        let (mut at, mut found) = (12, Vec::new());
        while at < file.len() {
            let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            found.push((&file[at..at + 4], &file[at + 8..at + 8 + size]));
            at += 8 + size + size % 2;
        }
        assert_eq!(at, file.len());
        found
    }

    fn module(sample: Sample) -> Module {
        let mut module = Module::new(Format::It);
        module.samples = vec![Sample::default(), sample];
        module
    }

    #[test]
    fn eight_bit_samples_stay_so_and_keep_their_loop() {
        let sample = Sample {
            name: "a/b: drum?.WAV".into(),
            data: vec![0x100, -0x100, 0x7F00],
            loop_: Loop { kind: LoopKind::PingPong, start: 1, end: 3 },
            c5_speed: 22050,
            ..Sample::default()
        };
        let files = export(&module(sample));
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "02 a b drum.wav");
        let chunks = chunks(&files[0].bytes);
        assert_eq!(chunks[0].1, [1, 0, 1, 0, 0x22, 0x56, 0, 0, 0x22, 0x56, 0, 0, 1, 0, 8, 0]);
        assert_eq!(chunks[1], (&b"data"[..], &[129, 127, 255][..]));
        assert_eq!(chunks[2].0, b"smpl");
        assert_eq!(chunks[2].1[36..52], [0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(&chunks[3].1[..8], b"INFOINAM");
    }

    #[test]
    fn stereo_and_sixteen_bits_are_kept() {
        let sample = Sample { data: vec![1, 2], right: vec![3, -1], c5_speed: 8363, ..Sample::default() };
        let files = export(&module(sample));
        assert_eq!(files[0].name, "02.wav");
        let chunks = chunks(&files[0].bytes);
        assert_eq!((chunks[0].1[2], chunks[0].1[14]), (2, 16));
        assert_eq!(chunks[1].1, [1, 0, 3, 0, 2, 0, 255, 255]);
        assert_eq!(chunks.len(), 2);
    }

    #[test]
    fn fasttracker_s_tuning_becomes_the_rate() {
        let mut module = module(Sample { data: vec![0], relative_note: 12, ..Sample::default() });
        module.format = Format::Xm;
        assert_eq!(rate(&module, &module.samples[1]), 16726);
    }
}
