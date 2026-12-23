//! Future Composer modules: versions 1.0 to 1.3 (signature `SMOD`) and
//! 1.4 (`FC14`), usually named `.fc`, `.fc13`, `.fc14` or `.smod`.
//!
//! Future Composer is an Amiga tracker built on Jochen Hippel's replay
//! routine, and its sounds are programs rather than recordings. A file
//! holds:
//!
//! - a header of sizes and offsets, with the lengths and loops of ten
//!   samples;
//! - the sequence: for each position, a pattern number, a note transpose
//!   and a sound transpose for each of the four voices, and a speed;
//! - the patterns: 32 rows of two bytes, a note and an "info" byte (the
//!   sound number, and two bits that switch a portamento on or off);
//! - the frequency sequences, 64 bytes each: per tick, a waveform to
//!   change to, a transpose or a fixed note, a vibrato, a pitch bend;
//! - the volume sequences, 64 bytes each, one per sound: which frequency
//!   sequence the sound uses, its vibrato, then a level per step, with
//!   sustains, loops and slides;
//! - the samples, each either one recording or (1.4) a pack of ten
//!   marked `SSMP`;
//! - the waveforms: 1.4 files bring up to 80 of their own, older files
//!   use the 47 built into the tracker.
//!
//! As in libopenmpt the song plays by ProTracker's rules, at three ticks a
//! row, with one pattern made for each position of the sequence: the four
//! voices' patterns side by side, transposes applied. A voice's pattern
//! may end early from 1.4 on (the older routine has no mark for that, and
//! plays the byte as a note), and only that voice moves on. The rows and
//! positions shown are the first voice's; the other voices' cells are laid
//! in at the row they are heard. Where later passes over the sequence differ
//! from the first, they are written out and the song loops among them.
//! Two things have no ProTracker effect and get numbers of
//! their own: the portamento a pattern's info bytes switch on and off
//! ([`EFFECT_SYNTH_PORTA`]), and the change of pitch when the transpose
//! changes under a note still sounding, which the replay routine brings
//! about by working every pitch out afresh on each tick
//! ([`EFFECT_RETUNE`]; with a portamento running, a fast glide in the
//! volume column instead).
//!
//! Each sound becomes an instrument carrying a [`Synth`]: the frequency
//! sequence as its first track, the volume sequence as its second,
//! translated command for command. Jumps become step numbers (one into
//! the middle of a command lands on the next); a frequency script takes
//! in every sequence it can jump to.
//!
//! Samples are numbered as libopenmpt numbers them: 1..=10 the file's
//! own, 11 on the waveforms, 91..=190 the sample packs' contents. One
//! more is added after them, a loop of silence that voices rest on (see
//! [`Synth::rest`]); instruments whose first waveform the file lacks start
//! there too.
//!
//! Pitch follows Future Composer's own period table, which the scripts
//! index. The rules are those of the original 68000 replay routines (1.3
//! and 1.4), checked against them tick by tick (see `ACCURACY.md`), which
//! differ from libopenmpt's: among them the table's entries past the
//! first 72, and what a level script's holds and loops do. A sequence number
//! past its table is an empty sequence, as it was in the tracker, where the
//! routines play whatever the file holds there.
//!
//! Two things are left out of or added to what the routines do:
//!
//! - a pattern has no notes above 120, but a transposed note number may
//!   wrap round to 120..=127 (a note below the table's first, which the
//!   sound then transposes back up into it). Such a note is written 84
//!   lower, where the table has the same period, and plays a copy of its
//!   sound, added after the others, whose transposes are 84 more. (A
//!   note whose transpose changes while it sounds keeps the sound it
//!   began with, and may then be off);
//! - a speed above 31, which ProTracker's `Fxx` would read as a tempo, is
//!   written as 31;
//! - the silent sample described above.

use std::collections::BTreeMap;

use crate::load::common::read_sample;
use crate::load::reader::{LoadError, Pcm, Reader, Result};
use crate::module::{
    Cell, ChannelSetting, EFFECT_RETUNE, EFFECT_SYNTH_PORTA, Format, Instrument, Loop, LoopKind, Module, ORDER_END,
    Pattern, Sample, VolCmd,
};
use crate::synth::{Change, Replay, Step, Synth};

const HEADER_SIZE: usize = 100;
/// Bytes of one position in the sequence.
const POSITION_SIZE: usize = 13;
const VOICES: usize = 4;
const ROWS: usize = 32;
/// Bytes in a frequency or volume sequence.
const SEQUENCE_SIZE: usize = 64;
/// The most sequences of either kind: they are numbered by a byte.
const MAX_SEQUENCES: usize = 256;
/// No part of a file lies beyond this (the tracker had 100,000 bytes for
/// samples).
const MAX_OFFSET: u32 = 0x8_0000;
/// The note value that ends a pattern early.
const PATTERN_END: u8 = 0x49;
/// Waveform lengths in a 1.4 file's header.
const WAVEFORMS: usize = 80;
/// Samples a file can hold itself, and recordings in a sample pack.
const FILE_SAMPLES: usize = 10;
const PACK_SIZE: usize = 10;
/// The first sample number of the packs' contents, less one.
const PACK_BASE: usize = 90;
/// Note numbers from here up do not fit a pattern, and are written this
/// much lower.
const WRAPPED_NOTES: i32 = 120;
const WRAP_SHIFT: i32 = 84;
/// The most steps all scripts together may come to. Real files need a few
/// thousand; one built to make every sound's script span every sequence
/// asks for millions.
const MAX_STEPS: usize = 1 << 18;
/// The most times over the sequence is followed, looking for where it
/// repeats, and the most positions that may come to.
const MAX_PASSES: usize = 8;
const MAX_ORDERS: usize = 4096;
/// The most silence, in frames, that samples the file lacks are filled
/// out with.
const MAX_PADDING: usize = 1 << 20;

/// ProTracker's effect number for a speed.
const EFFECT_SPEED: u8 = 15;

/// The period table of the replay routine, which a note number (after
/// transposes, modulo 128) indexes: four octaves from 1712, an octave
/// held at the shortest period, an octave below the first, an octave two
/// below (too long for the routine to play), then the four octaves again
/// for as far as the numbers go.
const PERIODS: [u16; 128] = {
    const OCTAVES: [u16; 48] = [
        1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 906, 856, 808, 762, 720, 678, 640, 604,
        570, 538, 508, 480, 453, 428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, 214, 202, 190, 180,
        170, 160, 151, 143, 135, 127, 120, 113,
    ];
    let mut table = [113u16; 128];
    let mut index = 0;
    while index < 48 {
        table[index] = OCTAVES[index];
        index += 1;
    }
    index = 0;
    while index < 12 {
        table[60 + index] = OCTAVES[index] * 2;
        table[72 + index] = OCTAVES[index] * 4;
        index += 1;
    }
    index = 84;
    while index < 128 {
        table[index] = OCTAVES[index - 84];
        index += 1;
    }
    table
};
const SHORTEST_PERIOD: u16 = 113;
/// The longest each routine lets a period be.
const LONGEST_PERIOD_13: u16 = 1712;
const LONGEST_PERIOD: u16 = 3424;

/// The note the pattern note for entry `index` of [`PERIODS`] is played
/// as. For most entries ProTracker's own table then gives (to within a
/// unit) the same period; the script's table has the last word anyway.
fn key_note(index: usize) -> u8 {
    (match index {
        0..=47 => index + 37,
        48..=59 => 84,
        60..=83 => index - 35,
        _ => index - 47,
    }) as u8
}

/// A sample's entry in the header or in a sample pack.
#[derive(Clone, Copy, Default)]
struct SampleInfo {
    /// In words.
    length: u16,
    /// In bytes.
    loop_start: u16,
    /// In words; 1 or less for no loop.
    loop_length: u16,
}

impl SampleInfo {
    fn parse(bytes: &[u8]) -> SampleInfo {
        let word = |at: usize| u16::from_be_bytes([bytes[at], bytes[at + 1]]);
        SampleInfo { length: word(0), loop_start: word(2), loop_length: word(4) }
    }

    /// Reads the sample's data at the reader and moves on to the next
    /// sample's. Version 1.4 keeps a silent word after each sample.
    fn read(&self, reader: &mut Reader, fc14: bool, padding: &mut usize) -> Sample {
        let mut length = self.length as usize * 2;
        if fc14 && length != 0 {
            length += 2;
        }
        let next = reader.pos().saturating_add(length).min(reader.len());
        let start = self.loop_start as usize;
        let end = start + self.loop_length as usize * 2;
        let looped = self.loop_length > 1;
        // A loop may run on into the sample stored next.
        if looped && end > length {
            length = end;
        }
        let (data, _) = read_sample(reader, Pcm::default(), length, padding);
        // Never fails: `next` lies within the file.
        let _ = reader.seek(next);
        Sample {
            data,
            loop_: if looped {
                Loop { kind: LoopKind::Forward, start: start as u32, end: end as u32 }
            } else {
                Loop::default()
            },
            ..blank_sample()
        }
    }
}

fn blank_sample() -> Sample {
    Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() }
}

struct Header {
    fc14: bool,
    sequence_size: usize,
    patterns_offset: usize,
    patterns_size: usize,
    frequencies_offset: usize,
    frequencies_size: usize,
    volumes_offset: usize,
    volumes_size: usize,
    samples_offset: usize,
    /// Version 1.4 only.
    waveforms_offset: usize,
    samples: [SampleInfo; FILE_SAMPLES],
}

impl Header {
    /// Reads and checks the header, as libopenmpt does: anything amiss
    /// and this is not a Future Composer file.
    fn parse(data: &[u8]) -> Result<Header> {
        let header = data.get(..HEADER_SIZE).ok_or(LoadError::NotThisFormat)?;
        let fc14 = match &header[..4] {
            b"SMOD" => false,
            b"FC14" => true,
            _ => return Err(LoadError::NotThisFormat),
        };
        let long = |at: usize| u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let patterns_offset = long(8);
        // A known broken file says its sequence has no size, though the
        // sequence is there: it runs up to the patterns.
        let mut sequence_size = long(4);
        let after_header = if fc14 { HEADER_SIZE + WAVEFORMS } else { HEADER_SIZE } as u32;
        if sequence_size == 0 && patterns_offset > after_header {
            sequence_size = patterns_offset - after_header;
        }
        let (patterns_size, frequencies_size, volumes_size) = (long(12), long(20), long(28));
        let (frequencies_offset, volumes_offset, samples_offset, waveforms_offset) =
            (long(16), long(24), long(32), long(36));
        let whole_sequences =
            |size: u32| size != 0 && size % SEQUENCE_SIZE as u32 == 0 && size <= (SEQUENCE_SIZE * MAX_SEQUENCES) as u32;
        // (Some files have a stray byte after the sequence.)
        let valid = sequence_size % POSITION_SIZE as u32 <= 1
            && (POSITION_SIZE as u32..=256 * POSITION_SIZE as u32).contains(&sequence_size)
            && whole_sequences(patterns_size)
            && whole_sequences(frequencies_size)
            && whole_sequences(volumes_size)
            && [patterns_offset, frequencies_offset, volumes_offset, samples_offset, waveforms_offset]
                .iter()
                .all(|offset| *offset <= MAX_OFFSET);
        if !valid {
            return Err(LoadError::NotThisFormat);
        }
        let mut samples = [SampleInfo::default(); FILE_SAMPLES];
        for (index, sample) in samples.iter_mut().enumerate() {
            *sample = SampleInfo::parse(&header[40 + index * 6..46 + index * 6]);
        }
        Ok(Header {
            fc14,
            sequence_size: sequence_size as usize,
            patterns_offset: patterns_offset as usize,
            patterns_size: patterns_size as usize,
            frequencies_offset: frequencies_offset as usize,
            frequencies_size: frequencies_size as usize,
            volumes_offset: volumes_offset as usize,
            volumes_size: volumes_size as usize,
            samples_offset: samples_offset as usize,
            waveforms_offset: waveforms_offset as usize,
            samples,
        })
    }
}

/// One voice's part of a position in the sequence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct VoiceStep {
    pattern: u8,
    transpose: i8,
    sound_transpose: i8,
}

/// The 47 waveforms built into Future Composer 1.0 to 1.3, which its
/// files number 10 on. Most follow a rule; they are made here by those
/// rules.
fn built_in_waves() -> Vec<Vec<i8>> {
    let mut waves: Vec<Vec<i8>> = Vec::with_capacity(47);
    let byte = |value: i32| value as u8 as i8;

    // 0..=15: a triangle from -64 up to 0 and back, then a ramp down from
    // 63; wave by wave the ramp's start is replaced with the triangle
    // carried on below -64 and back up.
    for wave in 0..16 {
        let mut data = Vec::with_capacity(32);
        for index in 0..16i32 {
            data.push(byte(match index {
                0 | 1 => 0xC0,
                2..=8 => 0xC0 + 8 * index,
                _ => 0x100 - 8 * (index - 8),
            }));
        }
        for index in 0..16i32 {
            let low = if index <= 8 { 0xC0 - 8 * index } else { 0x80 + 8 * (index - 8) };
            data.push(byte(if index < wave { low } else { low + 0x7F }));
        }
        waves.push(data);
    }
    // 16..=31: pulses, low for 16 to 31 of their 32 bytes. The last two
    // are a shade lower.
    for width in 16..32 {
        let low = if width < 30 { -127 } else { -128 };
        waves.push((0..32).map(|index| if index < width { low } else { 127 }).collect());
    }
    // 32..=39: short pulses, low for 8 down to 2 of their 16 bytes (the
    // last repeats the one before).
    for wave in 0..8 {
        let width = (8 - wave).max(2);
        waves.push((0..16).map(|index| if index < width { -128 } else { 127 }).collect());
    }
    // 40 and 41: sawtooths over 32 and 16 bytes, their second byte held
    // and the long one's last a little high.
    let long_saw: Vec<i8> = (0..32i32)
        .map(|index| match index {
            0 | 1 => -128,
            31 => 127,
            _ => byte(0x80 + 8 * index),
        })
        .collect();
    let short_saw: Vec<i8> = (0..16i32).map(|index| if index < 2 { -128 } else { byte(0x80 + 16 * index) }).collect();
    waves.push(long_saw.clone());
    waves.push(short_saw.clone());
    // 42 and 43: two drawn waves that follow no rule.
    const DRAWN: [[u8; 32]; 2] = [
        [
            0x45, 0x45, 0x79, 0x7D, 0x7A, 0x77, 0x70, 0x66, 0x61, 0x58, 0x53, 0x4D, 0x2C, 0x20, 0x18, 0x12, 0x04,
            0xDB, 0xD3, 0xCD, 0xC6, 0xBC, 0xB5, 0xAE, 0xA8, 0xA3, 0x9D, 0x99, 0x93, 0x8E, 0x8B, 0x8A,
        ],
        [
            0x45, 0x45, 0x79, 0x7D, 0x7A, 0x77, 0x70, 0x66, 0x5B, 0x4B, 0x43, 0x37, 0x2C, 0x20, 0x18, 0x12, 0x04,
            0xF8, 0xE8, 0xDB, 0xCF, 0xC6, 0xBE, 0xB0, 0xA8, 0xA4, 0x9E, 0x9A, 0x95, 0x94, 0x8D, 0x83,
        ],
    ];
    for drawn in DRAWN {
        waves.push(drawn.iter().map(|value| *value as i8).collect());
    }
    // 44 and 45: the same coarse triangle.
    const TRIANGLE: [i8; 16] = [0, 0, 64, 96, 127, 96, 64, 32, 0, -32, -64, -96, -128, -96, -64, -32];
    waves.push(TRIANGLE.to_vec());
    waves.push(TRIANGLE.to_vec());
    // 46: both sawtooths, one after the other.
    waves.push([long_saw, short_saw].concat());
    waves
}

/// A waveform as a sample: all of it one loop.
fn wave_sample(bytes: &[i8]) -> Sample {
    Sample {
        data: bytes.iter().map(|value| (*value as i16) << 8).collect(),
        loop_: Loop { kind: LoopKind::Forward, start: 0, end: bytes.len() as u32 },
        ..blank_sample()
    }
}

/// Translates sequences into the steps of a script.
struct Translator<'a> {
    fc14: bool,
    /// Sample numbers the song has (the silent one not among them), and
    /// for each whether it holds anything.
    playable: &'a [bool],
    /// The silent sample's number.
    rest: u16,
    /// Steps still allowed, over all scripts.
    budget: usize,
}

impl Translator<'_> {
    /// A change to the sample numbered `number` in the file's terms. A
    /// number the song lacks does nothing, as in the replay routine's
    /// reference port; an empty sample is silence.
    fn wave(&self, number: u8, when: Change) -> Step {
        let sample = match self.playable.get((number as usize).wrapping_sub(1)) {
            Some(true) => number as u16,
            Some(false) => self.rest,
            None => 0,
        };
        Step::Wave { sample, when }
    }

    /// A pitch byte: a transpose, or with the top bit a fixed note.
    fn pitch(value: u8) -> Step {
        if value < 0x80 { Step::Transpose(value as i8) } else { Step::Note(value & 0x7F) }
    }

    /// Translates the script that starts at sequence `first` of `data`
    /// (which holds every sequence of its kind, one after another) and
    /// appends its steps to `steps`. A frequency script takes in every
    /// sequence it can jump to; `padded` is how long `data` counts as
    /// being, the part past its real end reading as zeros.
    ///
    /// Jumps name bytes; once all is translated they are pointed at the
    /// step made from that byte, or from the next byte that made one.
    fn translate(&mut self, data: &[u8], padded: usize, volume: bool, first: usize, steps: &mut Vec<Step>) {
        let byte = |at: usize| data.get(at).copied().unwrap_or(0);
        let mut step_at: BTreeMap<usize, usize> = BTreeMap::new();
        let mut jumps: Vec<usize> = Vec::new();
        let mut waiting = vec![first];
        let mut seen = [false; MAX_SEQUENCES];
        if let Some(slot) = seen.get_mut(first) {
            *slot = true;
        }

        'sequences: while let Some(sequence) = waiting.pop() {
            let start = sequence * SEQUENCE_SIZE;
            let mut at = start + if volume { 5 } else { 0 };
            // The furthest byte a loop command of this sequence can name.
            // (A level sequence's loop counts from its fifth byte and
            // wraps: it can reach 260 bytes on.)
            let furthest = start + if volume { 260 } else { 63 };
            let mut furthest_jump = 0;
            let mut pitch_next = false;
            while at < padded {
                if self.budget == 0 {
                    steps.push(Step::End);
                    break 'sequences;
                }
                if at >= data.len() {
                    // Past the real data all is zero: a pitch of zero on
                    // every tick to the end, which one step says as well.
                    for position in at..=furthest {
                        step_at.insert(position, steps.len());
                    }
                    steps.push(Step::Transpose(0));
                    steps.push(Step::End);
                    self.budget = self.budget.saturating_sub(2);
                    break;
                }
                let position = at;
                if position <= furthest {
                    step_at.insert(position, steps.len());
                }
                let before = steps.len();
                let command = byte(at);
                at += 1;
                // Two bytes after a command, if both are there.
                let pair = |at: &mut usize| {
                    if *at + 2 <= padded {
                        *at += 2;
                        (byte(*at - 2), byte(*at - 1))
                    } else {
                        (0, 0)
                    }
                };
                let one = |at: &mut usize| {
                    if *at < padded {
                        *at += 1;
                        byte(*at - 1)
                    } else {
                        0
                    }
                };
                let level = Step::Volume((command & 0x7F).min(64));

                if pitch_next {
                    // The byte after a waveform, vibrato or bend command
                    // is a pitch whatever its value.
                    steps.push(Self::pitch(command));
                    pitch_next = false;
                    self.budget = self.budget.saturating_sub(steps.len() - before);
                    continue;
                }
                match command {
                    // Loop to a byte of this sequence.
                    0xE0 => {
                        let mut target = (one(&mut at) & 0x3F) as usize;
                        if volume && target < 5 {
                            target += 256;
                        }
                        target += start;
                        // The byte a frequency loop lands on is never
                        // taken for a loop or an end, but for a pitch.
                        if !volume && target < padded && matches!(byte(target), 0xE0 | 0xE1) {
                            steps.push(Self::pitch(byte(target)));
                            target += 1;
                            if target < padded && byte(target - 1) == 0xE0 {
                                steps.push(Self::pitch(byte(target)));
                                target += 1;
                            }
                        }
                        furthest_jump = furthest_jump.max(target);
                        jumps.push(steps.len());
                        steps.push(Step::Jump(target.min(u16::MAX as usize) as u16));
                    }
                    0xE1 => steps.push(Step::End),
                    // Start a waveform (which starts the level script
                    // over), or change to one when the present one ends.
                    0xE2 | 0xE4 if !volume => {
                        if command == 0xE2 {
                            steps.push(Step::Restart { track: 1, step: 1 });
                        }
                        let when = if command == 0xE4 { Change::AtWaveEnd } else { Change::Now };
                        steps.push(self.wave(one(&mut at).wrapping_add(1), when));
                    }
                    0xE3 if !volume => {
                        let (speed, depth) = pair(&mut at);
                        steps.push(Step::Vibrato { speed, depth, delay: 0 });
                    }
                    // Carry on in another frequency sequence.
                    0xE7 if !volume => {
                        let sequence = one(&mut at) as usize;
                        jumps.push(steps.len());
                        steps.push(Step::Jump((sequence * SEQUENCE_SIZE) as u16));
                        if !seen[sequence] {
                            seen[sequence] = true;
                            waiting.push(sequence);
                        }
                    }
                    // Sustain: hold for so many ticks. A level script
                    // counts them in ticks even when its steps are
                    // further apart.
                    0xE8 => {
                        let ticks = one(&mut at);
                        if volume {
                            // 1.4 counts from the next tick; the older
                            // routine counts this one too.
                            if self.fc14 {
                                steps.push(Step::Sustain(ticks));
                            } else if ticks != 0 {
                                steps.push(Step::Sustain(ticks - 1));
                            }
                        } else if ticks != 0 {
                            steps.push(Step::Wait(ticks as u16 - 1));
                        }
                    }
                    // 1.4: start a recording from a sample pack.
                    0xE9 if !volume && self.fc14 => {
                        let (pack, recording) = pair(&mut at);
                        steps.push(Step::Restart { track: 1, step: 1 });
                        let number = recording
                            .wrapping_add(1)
                            .wrapping_add(pack.wrapping_mul(PACK_SIZE as u8).wrapping_add(PACK_BASE as u8));
                        steps.push(self.wave(number, Change::Now));
                    }
                    // 1.4: slide the level, or bend the pitch.
                    0xEA if self.fc14 => {
                        let (step, ticks) = pair(&mut at);
                        let step = step as i8;
                        steps.push(if volume { Step::VolumeSlide { step, ticks } } else { Step::Bend { step, ticks } });
                    }
                    // Anything else is a level, or a pitch.
                    _ if volume => steps.push(level),
                    _ => steps.push(Self::pitch(command)),
                }
                if !volume {
                    pitch_next = matches!(command, 0xE2..=0xE4) || (self.fc14 && matches!(command, 0xE9 | 0xEA));
                }
                self.budget = self.budget.saturating_sub(steps.len() - before);
                // A sequence that does not end in a loop, an end or a
                // jump runs on into the next. One that does is done,
                // unless a loop before it leads beyond.
                let ends = matches!(command, 0xE0 | 0xE1) || (command == 0xE7 && !volume);
                if ends && (furthest_jump <= position || position >= furthest) {
                    break;
                }
            }
        }

        for index in jumps {
            if let Some(Step::Jump(target)) = steps.get_mut(index) {
                *target = match step_at.range(*target as usize..).next() {
                    Some((_, step)) => (*step).min(u16::MAX as usize) as u16,
                    // Nowhere: the track stops.
                    None => u16::MAX,
                };
            }
        }
    }
}

/// Where one voice of the replay routine has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Voice {
    position: usize,
    /// The row of its pattern that comes next.
    row: usize,
    /// Its share of the position it is at.
    step: VoiceStep,
    last_note: u8,
}

/// One row as the routine plays it: what each voice reads, the speed it
/// sets, and the speed in force.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    cells: [Cell; VOICES],
    speed: Option<u8>,
    in_force: u8,
}

/// The rows the first voice spends at one position.
#[derive(Debug, Default, PartialEq)]
struct Stretch {
    rows: Vec<Row>,
}

/// The replay routine's way through the sequence. Each voice keeps its own
/// place: from 1.4 a pattern may end early, and each voice that reaches such
/// an end moves on by itself, leaving the others where they are.
struct Routine<'a> {
    data: &'a [u8],
    fc14: bool,
    sequence_at: usize,
    positions: usize,
    patterns: &'a [u8],
    /// Sounds, not counting the copies for wrapped notes.
    sounds: usize,
    /// The sounds played by notes written lower than they are, each of
    /// which gets a copy that makes up for it.
    shifted_sounds: Vec<u8>,
    voices: [Voice; VOICES],
    /// Moves of any voice to its next position, counted round four.
    moves: u8,
    speed: u8,
}

impl Routine<'_> {
    fn byte(&self, pattern: u8, row: usize, column: usize) -> Option<u8> {
        self.patterns.get((pattern as usize * ROWS + row) * 2 + column).copied()
    }

    /// Whether a voice goes to its next position before reading a row.
    /// (Only 1.4 has the marker; to the older versions it is a note.)
    fn ended(&self, voice: usize) -> bool {
        let Voice { row, step, .. } = self.voices[voice];
        row >= ROWS || self.fc14 && self.byte(step.pattern, row, 0) == Some(PATTERN_END)
    }

    fn step_at(&self, position: usize, voice: usize) -> VoiceStep {
        let at = self.sequence_at + position * POSITION_SIZE + voice * 3;
        let byte = |offset: usize| self.data.get(at + offset).copied().unwrap_or(0);
        VoiceStep { pattern: byte(0), transpose: byte(1) as i8, sound_transpose: byte(2) as i8 }
    }

    /// Plays the song over until it starts a pass as it has started one
    /// before. Returns each pass, a stretch per position, and which of them
    /// follows the last.
    fn play_through(&mut self) -> (Vec<Vec<Stretch>>, usize) {
        let mut passes = vec![Vec::new()];
        if self.positions == 0 {
            return (passes, 0);
        }
        let most = (MAX_ORDERS / self.positions).clamp(1, MAX_PASSES);
        let mut starts = Vec::new();
        let mut stretch = Stretch::default();
        loop {
            if !stretch.rows.is_empty() && self.ended(0) {
                let pass = passes.last_mut().expect("there is always a pass");
                pass.push(std::mem::take(&mut stretch));
                if self.voices[0].position + 1 == self.positions {
                    let start = (self.voices, self.moves, self.speed);
                    if let Some(before) = starts.iter().position(|state| *state == start) {
                        return (passes, before + 1);
                    }
                    if passes.len() >= most {
                        let last = passes.len() - 1;
                        return (passes, last);
                    }
                    starts.push(start);
                    passes.push(Vec::new());
                }
            }
            stretch.rows.push(self.row());
        }
    }

    fn row(&mut self) -> Row {
        let mut row = Row { cells: [Cell::default(); VOICES], speed: None, in_force: 0 };
        for index in 0..VOICES {
            let mut moved_from = None;
            if self.ended(index) {
                let voice = self.voices[index];
                let position = (voice.position + 1) % self.positions;
                moved_from = Some(voice.step.transpose);
                self.voices[index] = Voice { position, row: 0, step: self.step_at(position, index), ..voice };
                // A speed is taken on the fifth move and every fourth after
                // it, from wherever the moving voice's share of the
                // sequence puts the speed's byte.
                self.moves += 1;
                if self.moves == 5 {
                    self.moves = 1;
                    let at = self.sequence_at + position * POSITION_SIZE + index * 3 + 12;
                    let speed = self.data.get(at).copied().unwrap_or(0);
                    if speed != 0 {
                        self.speed = speed.min(31);
                        row.speed = Some(self.speed);
                    }
                }
            }
            row.cells[index] = self.cell(index, moved_from);
        }
        row.in_force = self.speed;
        row
    }

    /// Reads a voice's row, which it has just moved to from a position with
    /// the transpose `moved_from`.
    fn cell(&mut self, index: usize, moved_from: Option<i8>) -> Cell {
        let Voice { row, step, last_note, .. } = self.voices[index];
        self.voices[index].row += 1;
        let mut cell = Cell::default();
        // (Patterns too are saved up to the last one in use: one past them
        // was empty.)
        let [note, info] = [0, 1].map(|column| self.byte(step.pattern, row, column).unwrap_or(0));
        // The note at a transposed number: entry 0 of the period table is
        // note 1. Those that wrap past 119 move to the table's lower run of
        // the same period; the second value says so.
        let note_for = |value: u8| {
            let index = (step.transpose as i32 + value as i32) & 0x7F;
            let wrapped = index >= WRAPPED_NOTES;
            ((if wrapped { index - WRAP_SHIFT } else { index }) as u8 + 1, wrapped)
        };
        if note & 0x7F != 0 {
            self.voices[index].last_note = note;
            let wrapped;
            (cell.note, wrapped) = note_for(note);
            cell.instrument = sound_number(info, step.sound_transpose) as u8 + 1;
            if wrapped {
                let copy = self.shifted_sounds.iter().position(|sound| *sound == cell.instrument).or_else(|| {
                    (self.sounds + self.shifted_sounds.len() < 255).then(|| {
                        self.shifted_sounds.push(cell.instrument);
                        self.shifted_sounds.len() - 1
                    })
                });
                if let Some(copy) = copy {
                    cell.instrument = (self.sounds + copy + 1) as u8;
                }
            }
        } else if moved_from.is_some_and(|before| before != step.transpose) && last_note > 0 {
            // The transpose changes under a note that sounds on: the replay
            // routine works every note's pitch out afresh each tick, so the
            // note moves with it.
            cell.note = note_for(last_note).0;
            if info & 0xC0 != 0 {
                (cell.vol_cmd, cell.vol) = (VolCmd::TonePorta, 9);
            } else {
                cell.effect = EFFECT_RETUNE;
            }
        }
        // Portamento: on with the amount in the next row's info byte (five
        // bits and a sign), or off.
        if info & 0xC0 != 0 {
            cell.effect = EFFECT_SYNTH_PORTA;
            cell.param = 0;
        }
        if info & 0x80 != 0 {
            let amount = self.byte(step.pattern, row + 1, 1).unwrap_or(0);
            let mut slide = (amount & 0x1F) as i8;
            if amount > 0x1F {
                slide = -slide;
            }
            cell.param = slide as u8;
        }
        cell
    }
}

/// The number of the sound a note's info byte and a position's sound
/// transpose name.
fn sound_number(info: u8, transpose: i8) -> usize {
    (info & 0x3F).wrapping_add(transpose as u8).min(254) as usize
}

/// Puts an effect that concerns the whole song on `row`, in the first
/// voice with no effect, or failing that on a later row; a row that has
/// the effect already needs no other.
fn song_effect(cells: &mut [Cell], row: usize, effect: u8, param: u8) {
    for cells in cells.chunks_exact_mut(VOICES).skip(row) {
        if cells.iter().any(|cell| cell.effect == effect) {
            return;
        }
        if let Some(cell) = cells.iter_mut().find(|cell| cell.effect == 0 && cell.param == 0) {
            (cell.effect, cell.param) = (effect, param);
            return;
        }
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let header = Header::parse(data)?;
    let fc14 = header.fc14;
    let mut reader = Reader::new(data);
    reader.seek(HEADER_SIZE)?;
    let wave_lengths = if fc14 { reader.bytes(WAVEFORMS)? } else { &[] };

    // The sequence.
    let positions = header.sequence_size / POSITION_SIZE;
    let sequence_at = reader.pos();
    let sequence = reader.bytes(positions * POSITION_SIZE)?;
    let voice_step = |position: usize, voice: usize| {
        let at = position * POSITION_SIZE + voice * 3;
        VoiceStep { pattern: sequence[at], transpose: sequence[at + 1] as i8, sound_transpose: sequence[at + 2] as i8 }
    };
    let patterns = reader.at(header.patterns_offset)?.bytes(header.patterns_size)?;
    // Future Composer saves its sequences up to the last one in use, so a
    // number past a table names one that was empty when the song was
    // written: all zeros, which changes a note's pitch and leaves its
    // waveform and level as they were. (The replay routines, which have
    // only the file, play whatever comes after the table.)
    let frequencies = reader.at(header.frequencies_offset)?.bytes(header.frequencies_size)?;
    let volumes = reader.at(header.volumes_offset)?.bytes(header.volumes_size)?;
    // The sounds: those of the table, and any the patterns name past it.
    let mut sounds = (header.volumes_size / SEQUENCE_SIZE + 1).min(255);
    for position in 0..positions {
        for voice in 0..VOICES {
            let step = voice_step(position, voice);
            let at = step.pattern as usize * ROWS * 2;
            for row in patterns.get(at..).unwrap_or(&[]).chunks_exact(2).take(ROWS) {
                if row[0] & 0x7F != 0 && !(fc14 && row[0] == PATTERN_END) {
                    sounds = sounds.max(sound_number(row[1], step.sound_transpose) + 1);
                }
            }
        }
    }

    let mut module = Module::new(Format::Mod);
    module.type_name = if fc14 { "fc" } else { "smod" }.to_string();
    module.format_name = if fc14 { "Future Composer 1.4" } else { "Future Composer 1.0 - 1.3" }.to_string();
    module.tracker = module.format_name.clone();
    module.channels = VOICES;
    module.channel_settings = (0..VOICES)
        .map(|voice| ChannelSetting { pan: if matches!(voice, 1 | 2) { 192 } else { 64 }, ..ChannelSetting::default() })
        .collect();
    // The first position's speed, or 3. (The routine's lead-in is a tick
    // short of it, which settles which ticks are every other one.)
    module.initial_speed = match sequence.get(12) {
        Some(0) | None => 3,
        Some(speed) => (*speed).min(31) as u32,
    };
    module.initial_tempo = 125;
    module.amiga = true;
    module.use_instruments = true;

    let mut routine = Routine {
        data,
        fc14,
        sequence_at,
        positions,
        patterns,
        sounds,
        shifted_sounds: Vec::new(),
        voices: std::array::from_fn(|voice| {
            let step = if positions > 0 { voice_step(0, voice) } else { VoiceStep::default() };
            Voice { position: 0, row: 0, step, last_note: 0 }
        }),
        moves: 0,
        speed: module.initial_speed as u8,
    };
    let (mut passes, again) = routine.play_through();
    // The first position's speed is in force from the start, and is shown
    // there too.
    if let Some(row) = passes[0].first_mut().and_then(|stretch| stretch.rows.first_mut())
        && let Some(&speed) = sequence.get(12).filter(|speed| **speed != 0)
    {
        row.speed = Some(speed.min(31));
    }
    // Where the song goes round again just as it began, the file's own
    // positions are all there is to show. Where it does not, an end marker
    // closes the first pass, which is the song's length, and the passes
    // that differ follow for it to loop within.
    let same = |pass: &[Stretch]| {
        pass.iter().zip(&passes[0]).all(|(a, b)| {
            a.rows.iter().map(|row| (row.cells, row.in_force)).eq(b.rows.iter().map(|row| (row.cells, row.in_force)))
        })
    };
    let shown = if passes[1..].iter().all(|pass| same(pass)) { 1 } else { passes.len() };
    module.restart = if shown > 1 { passes[..again].iter().map(Vec::len).sum() } else { 0 };
    if module.restart > 0 {
        // (The marker is an order of its own.)
        module.restart += 1;
    }
    for (pass, stretches) in passes[..shown].iter().enumerate() {
        if pass == 1 {
            module.orders.push(ORDER_END);
        }
        for (position, stretch) in stretches.iter().enumerate() {
            if pass > 0 && *stretch == passes[0][position] {
                module.orders.push(position as u16);
                continue;
            }
            let mut cells: Vec<Cell> = stretch.rows.iter().flat_map(|row| row.cells).collect();
            for (at, row) in stretch.rows.iter().enumerate() {
                if let Some(speed) = row.speed {
                    song_effect(&mut cells, at, EFFECT_SPEED, speed);
                }
            }
            module.orders.push(module.patterns.len() as u16);
            module.patterns.push(Pattern { rows: stretch.rows.len(), cells });
        }
    }
    let shifted_sounds = routine.shifted_sounds;

    // Samples: the file's ten, some of which may be packs of ten.
    let sample_count = if fc14 { FILE_SAMPLES + WAVEFORMS } else { FILE_SAMPLES + 47 };
    let mut samples: Vec<Sample> = vec![blank_sample(); sample_count];
    let mut padding = MAX_PADDING;
    reader.seek(header.samples_offset)?;
    for (index, info) in header.samples.iter().enumerate() {
        if info.length == 0 {
            // 1.4's routine puts two bytes after every slot, though the
            // tracker saved them only after those that hold something:
            // the samples past an empty slot are read that much late. (A
            // pack is still found by its mark.)
            if fc14 && !reader.at(reader.pos()).is_ok_and(|mut peek| peek.bytes(4).is_ok_and(|magic| magic == b"SSMP")) {
                reader.skip(2.min(reader.len().saturating_sub(reader.pos())))?;
            }
            continue;
        }
        let is_pack = fc14 && reader.at(reader.pos()).is_ok_and(|mut peek| peek.bytes(4).is_ok_and(|magic| magic == b"SSMP"));
        if is_pack {
            reader.skip(4)?;
            samples.resize(PACK_BASE + FILE_SAMPLES * PACK_SIZE, blank_sample());
            let headers = reader.bytes_lenient(PACK_SIZE * 16);
            for recording in 0..PACK_SIZE {
                let info = headers
                    .get(recording * 16 + 4..recording * 16 + 10)
                    .map_or(SampleInfo::default(), SampleInfo::parse);
                samples[PACK_BASE + index * PACK_SIZE + recording] = info.read(&mut reader, true, &mut padding);
            }
        } else {
            samples[index] = info.read(&mut reader, fc14, &mut padding);
        }
    }

    // Waveforms: the file's own, or the tracker's.
    if fc14 {
        reader.seek(header.waveforms_offset)?;
        for (index, length) in wave_lengths.iter().enumerate() {
            let bytes = reader.bytes_lenient(*length as usize * 2);
            let mut sample = wave_sample(&[]);
            // A waveform cut off by the end of the file is silent to its
            // full length.
            sample.data = Pcm::default().decode(bytes, *length as usize * 2).0;
            sample.loop_.end = sample.data.len() as u32;
            samples[FILE_SAMPLES + index] = sample;
        }
    } else {
        for (index, wave) in built_in_waves().iter().enumerate() {
            samples[FILE_SAMPLES + index] = wave_sample(wave);
        }
    }
    let playable: Vec<bool> = samples.iter().map(|sample| !sample.data.is_empty()).collect();
    // The silence voices rest on.
    let rest = samples.len() as u16 + 1;
    samples.push(Sample { name: "(silence)".to_string(), data: vec![0; 2], ..wave_sample(&[0, 0]) });
    module.samples = samples;

    // 1.0 to 1.3 stop their table at entry 83. The entries after it are
    // read from what follows in the routine: its list of samples, five
    // words each: the address it starts at, then the length, the loop's
    // start and the loop's length. The address depends on where the file
    // was loaded. Its high word is small enough in the Amiga's chip
    // memory to play as 0 does; its low word lies past the longest period
    // for all but 1 load address in 40, so it is taken to.
    let mut periods = PERIODS.to_vec();
    if !fc14 {
        for (entry, period) in periods.iter_mut().enumerate().skip(84) {
            let word = entry - 84;
            *period = header.samples.get(word / 5).map_or(0, |info| match word % 5 {
                1 => LONGEST_PERIOD_13,
                2 => info.length,
                3 => info.loop_start,
                4 => info.loop_length,
                _ => 0,
            });
        }
    }

    // Sounds: a volume sequence each, which names its frequency sequence.
    let mut translator = Translator { fc14, playable: &playable, rest, budget: MAX_STEPS };
    for sound in 0..sounds {
        let volume = volumes.get(sound * SEQUENCE_SIZE..).filter(|rest| !rest.is_empty()).unwrap_or(&[0; SEQUENCE_SIZE]);
        // (A script may find no end; a few thousand steps outlast any note.)
        let volume = &volume[..volume.len().min(SEQUENCE_SIZE * 16)];
        let byte = |at: usize| volume.get(at).copied().unwrap_or(0);
        let first = byte(1) as usize;
        let frequency = |at: usize| frequencies.get(first * SEQUENCE_SIZE + at).copied().unwrap_or(0);

        // The waveform the note starts on is the one its frequency
        // sequence starts first. A sequence that begins with no such
        // command leaves the channel silent (see `Replay`); 0xE4 only
        // names the wave a sounding channel goes on to.
        let number = match frequency(0) {
            0xE2 => Some(frequency(1)),
            0xE9 if fc14 => Some(
                (PACK_BASE as u8).wrapping_add(frequency(1).wrapping_mul(PACK_SIZE as u8)).wrapping_add(frequency(2)),
            ),
            _ => None,
        };
        let number = number.map(|number| number as usize + 1);
        let start = match number {
            Some(number) if playable.get(number - 1) == Some(&true) => number as u8,
            _ => rest as u8,
        };

        let mut pitch = vec![Step::Vibrato { speed: byte(2), depth: byte(3), delay: byte(4) }];
        translator.translate(frequencies, SEQUENCE_SIZE * MAX_SEQUENCES, false, first, &mut pitch);
        let mut level = vec![Step::Pace(if byte(0) > 0 { byte(0) } else { 255 })];
        translator.translate(volume, volume.len(), true, 0, &mut level);

        module.instruments.push(Instrument {
            keymap: (0..120).map(|index| (key_note(index), start)).collect(),
            synth: Some(Synth {
                tracks: vec![pitch, level],
                periods: periods.clone(),
                period_range: (SHORTEST_PERIOD, if fc14 { LONGEST_PERIOD } else { LONGEST_PERIOD_13 }),
                rest,
                replay: Replay::FutureComposer,
            }),
            ..Instrument::default()
        });
    }
    // The copies for notes written lower than they are. (A file made to
    // need more steps than are allowed goes without.)
    for sound in shifted_sounds {
        let mut copy = module.instruments[sound as usize - 1].clone();
        let steps = copy.synth.iter_mut().flat_map(|synth| synth.tracks.iter_mut()).flatten();
        let mut count = 0;
        for step in steps {
            if let Step::Transpose(entries) = step {
                *entries = ((*entries as i32 + WRAP_SHIFT) & 0x7F) as i8;
            }
            count += 1;
        }
        if count > translator.budget {
            copy.synth = module.instruments[sounds - 1].synth.clone();
        } else {
            translator.budget -= count;
        }
        module.instruments.push(copy);
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The parts of a small file, put together by [`Parts::build`].
    #[derive(Default)]
    struct Parts {
        fc14: bool,
        /// Per position: a (pattern, transpose, sound transpose) for each
        /// voice, and the speed.
        sequence: Vec<([(u8, i8, i8); 4], u8)>,
        /// Per pattern: (row, note, info) for the rows that hold something.
        patterns: Vec<Vec<(usize, u8, u8)>>,
        frequencies: Vec<Vec<u8>>,
        volumes: Vec<Vec<u8>>,
        /// Data, loop start in bytes, loop length in words.
        samples: Vec<(Vec<u8>, u16, u16)>,
        /// Version 1.4's own waveforms.
        waves: Vec<Vec<u8>>,
    }

    impl Parts {
        fn build(&self) -> Vec<u8> {
            let padded = |bytes: &[u8]| {
                let mut sequence = bytes.to_vec();
                sequence.resize(SEQUENCE_SIZE, 0);
                sequence
            };
            let mut sequence = Vec::new();
            for (voices, speed) in &self.sequence {
                for (pattern, transpose, sound) in voices {
                    sequence.extend_from_slice(&[*pattern, *transpose as u8, *sound as u8]);
                }
                sequence.push(*speed);
            }
            let mut patterns = Vec::new();
            for pattern in &self.patterns {
                let mut bytes = vec![0u8; ROWS * 2];
                for (row, note, info) in pattern {
                    bytes[row * 2] = *note;
                    bytes[row * 2 + 1] = *info;
                }
                patterns.extend(bytes);
            }
            let frequencies: Vec<u8> = self.frequencies.iter().flat_map(|bytes| padded(bytes)).collect();
            let volumes: Vec<u8> = self.volumes.iter().flat_map(|bytes| padded(bytes)).collect();
            let mut samples = Vec::new();
            for (data, _, _) in &self.samples {
                samples.extend_from_slice(data);
                // 1.4 keeps a silent word after each sample (a pack
                // brings its own).
                if self.fc14 && !data.starts_with(b"SSMP") && !data.is_empty() {
                    samples.extend_from_slice(&[0, 0]);
                }
            }
            let waves: Vec<u8> = self.waves.concat();

            let start = HEADER_SIZE + if self.fc14 { WAVEFORMS } else { 0 };
            let patterns_at = start + sequence.len();
            let frequencies_at = patterns_at + patterns.len();
            let volumes_at = frequencies_at + frequencies.len();
            let samples_at = volumes_at + volumes.len();
            let waves_at = samples_at + samples.len();
            let mut file = if self.fc14 { b"FC14".to_vec() } else { b"SMOD".to_vec() };
            for value in [
                sequence.len(),
                patterns_at,
                patterns.len(),
                frequencies_at,
                frequencies.len(),
                volumes_at,
                volumes.len(),
                samples_at,
                waves_at,
            ] {
                file.extend_from_slice(&(value as u32).to_be_bytes());
            }
            for index in 0..FILE_SAMPLES {
                let (length, start, repeat) = match self.samples.get(index) {
                    // (A pack's length only has to be something.)
                    Some((data, start, repeat)) => ((data.len() / 2) as u16, *start, *repeat),
                    None => (0, 0, 1),
                };
                for value in [length, start, repeat] {
                    file.extend_from_slice(&value.to_be_bytes());
                }
            }
            assert_eq!(file.len(), HEADER_SIZE);
            if self.fc14 {
                let mut lengths: Vec<u8> = self.waves.iter().map(|wave| (wave.len() / 2) as u8).collect();
                lengths.resize(WAVEFORMS, 0);
                file.extend(lengths);
            }
            for part in [sequence, patterns, frequencies, volumes, samples, waves] {
                file.extend(part);
            }
            file
        }
    }

    /// Two positions, two patterns, two sounds.
    fn tiny(fc14: bool) -> Parts {
        Parts {
            fc14,
            sequence: vec![
                ([(0, 0, 0), (1, 12, 1), (1, 0, 0), (9, 0, 0)], 6),
                ([(1, 2, 0), (1, 12, 1), (1, 0, 0), (1, 0, 0)], 0),
            ],
            patterns: vec![
                // A note; a note with portamento, whose amount (5, down)
                // is in the next row's info byte; the end after row 4.
                vec![(0, 0x0D, 0x00), (2, 0x18, 0x81), (3, 0, 0x25), (5, PATTERN_END, 0)],
                // A note that switches portamento off.
                vec![(1, 0x01, 0x40)],
            ],
            frequencies: vec![
                // Start waveform 10 (sample 11), pitch 0, up an octave,
                // loop to the octave.
                vec![0xE2, 0x0A, 0x00, 0x0C, 0xE0, 0x03],
                // Change to waveform 11 at the wave's end, entry 5 of the
                // table, hold three ticks, carry on in sequence 0.
                vec![0xE4, 0x0B, 0x85, 0xE8, 0x03, 0xE7, 0x00],
            ],
            volumes: vec![
                // Speed 1, frequency sequence 0, vibrato 1/2 after 3
                // ticks; full, three quarters, hold four ticks, half,
                // loop to the start.
                vec![1, 0, 1, 2, 3, 0x40, 0x30, 0xE8, 0x04, 0x20, 0xE0, 0x05],
                // Speed 2, frequency sequence 1; full, hold two ticks,
                // end.
                vec![2, 1, 0, 0, 0, 0x40, 0xE8, 0x02, 0xE1],
            ],
            samples: vec![(vec![1, 2, 3, 4, 5, 6, 7, 8], 0, 1), (vec![0x10, 0x20, 0x30, 0x40], 0, 2)],
            waves: if fc14 { vec![vec![0x7F, 0x7F, 0x80, 0x80]] } else { Vec::new() },
        }
    }

    fn cell(module: &Module, pattern: usize, row: usize, voice: usize) -> Cell {
        *module.cell(pattern, row, voice).unwrap()
    }

    fn tracks(module: &Module, instrument: usize) -> &[Vec<Step>] {
        &module.instruments[instrument].synth.as_ref().unwrap().tracks
    }

    #[test]
    fn an_old_file_loads() {
        let module = load(&tiny(false).build()).unwrap();
        assert_eq!((module.format, module.type_name.as_str()), (Format::Mod, "smod"));
        assert_eq!(module.format_name, "Future Composer 1.0 - 1.3");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (4, 6, 125));
        assert!(module.amiga && module.use_instruments);
        assert_eq!(module.orders, [0, 1]);
        assert_eq!(module.patterns.len(), 2);
        assert!(module.patterns.iter().all(|pattern| pattern.rows == ROWS));
        // Two sounds, and an empty one past the table.
        assert_eq!(module.instruments.len(), 3);
        // Ten samples, the 47 waveforms, the rest.
        assert_eq!(module.samples.len(), 58);
        assert_eq!(module.samples[0].data, [256, 512, 768, 1024, 1280, 1536, 1792, 2048]);
        assert!(!module.samples[0].loop_.is_active());
        assert_eq!(module.samples[1].loop_, Loop { kind: LoopKind::Forward, start: 0, end: 4 });
        assert!(module.samples[2].data.is_empty());
        assert_eq!(module.samples[10].data.len(), 32);
        assert_eq!(module.samples[56].data.len(), 48);
        assert!(module.samples[10..57].iter().all(|sample| sample.loop_.is_active()));
        assert_eq!(module.samples[57].data, [0, 0]);

        // Position 0: voice 0 plays pattern 0 as written, with the speed
        // beside its first note and the break on the row before the end.
        assert_eq!(cell(&module, 0, 0, 0), Cell { note: 14, instrument: 1, effect: EFFECT_SPEED, param: 6, ..Cell::default() });
        // Portamento down by 5.
        let slide = cell(&module, 0, 2, 0);
        assert_eq!((slide.note, slide.instrument, slide.effect, slide.param as i8), (25, 2, EFFECT_SYNTH_PORTA, -5));
        // (Before 1.4 there is no mark for a pattern's end.)
        assert!(cell(&module, 0, 4, 0).effect == 0);
        // Voice 1 plays pattern 1 an octave up with the next sound.
        assert_eq!(cell(&module, 0, 1, 1), Cell { note: 14, instrument: 2, effect: EFFECT_SYNTH_PORTA, ..Cell::default() });
        assert_eq!(cell(&module, 0, 1, 2), Cell { note: 2, instrument: 1, effect: EFFECT_SYNTH_PORTA, ..Cell::default() });
        // Voice 3 names a pattern the file lacks.
        assert!((0..ROWS).all(|row| cell(&module, 0, row, 3).is_empty()));
        // Position 1: voice 0's transpose changes under its last note (the
        // byte that ends a pattern from 1.4 on), which moves with it.
        assert_eq!(cell(&module, 1, 0, 0), Cell { note: PATTERN_END + 2 + 1, effect: EFFECT_RETUNE, ..Cell::default() });
        assert!(cell(&module, 1, 0, 1).is_empty());
    }

    #[test]
    fn sequences_become_scripts() {
        let module = load(&tiny(false).build()).unwrap();
        let synth = module.instruments[0].synth.as_ref().unwrap();
        assert_eq!(synth.periods.len(), 128);
        assert_eq!((synth.periods[0], synth.periods[11], synth.periods[47], synth.periods[59]), (1712, 906, 113, 113));
        assert_eq!((synth.periods[60], synth.periods[72]), (3424, 6848));
        assert_eq!((synth.period_range, synth.rest), ((113, 1712), 58));
        // Every note of the sound starts on its first waveform.
        assert!(module.instruments[0].keymap.iter().all(|(_, sample)| *sample == 11));
        assert_eq!(module.instruments[0].keymap[0].0, 37);
        assert_eq!(module.instruments[0].keymap[60].0, 25);

        assert_eq!(
            tracks(&module, 0)[0],
            [
                Step::Vibrato { speed: 1, depth: 2, delay: 3 },
                Step::Restart { track: 1, step: 1 },
                Step::Wave { sample: 11, when: Change::Now },
                Step::Transpose(0),
                Step::Transpose(12),
                Step::Jump(4),
            ]
        );
        assert_eq!(
            tracks(&module, 0)[1],
            [Step::Pace(1), Step::Volume(64), Step::Volume(48), Step::Sustain(3), Step::Volume(32), Step::Jump(1)]
        );
        // The second sound's frequency sequence carries on in the first.
        assert_eq!(
            tracks(&module, 1)[0],
            [
                Step::Vibrato { speed: 0, depth: 0, delay: 0 },
                Step::Wave { sample: 12, when: Change::AtWaveEnd },
                Step::Note(5),
                Step::Wait(2),
                Step::Jump(5),
                Step::Restart { track: 1, step: 1 },
                Step::Wave { sample: 11, when: Change::Now },
                Step::Transpose(0),
                Step::Transpose(12),
                Step::Jump(8),
            ]
        );
        // A level script two ticks a step still holds for ticks: before
        // 1.4, one fewer than it says.
        assert_eq!(tracks(&module, 1)[1], [Step::Pace(2), Step::Volume(64), Step::Sustain(1), Step::End]);
        // A sound past the table was an empty one in the tracker.
        // Its first level takes 255 ticks to come.
        assert_eq!(tracks(&module, 2)[1][..3], [Step::Pace(255), Step::Volume(0), Step::Volume(0)]);
    }

    #[test]
    fn a_new_file_brings_its_own_waveforms() {
        let mut parts = tiny(true);
        // Start recording 1 of pack 0, bend the pitch, end; slide the
        // level.
        parts.frequencies[1] = vec![0xE9, 0x00, 0x01, 0x00, 0xEA, 0x02, 0x05, 0x07, 0xE1];
        parts.volumes[1] = vec![1, 1, 0, 0, 0, 0xEA, 0xFE, 0x03, 0x10, 0xE1];
        // The first sample is a pack: its second recording has four bytes.
        let mut pack = b"SSMP".to_vec();
        let mut headers = vec![0u8; PACK_SIZE * 16];
        headers[16 + 4..16 + 10].copy_from_slice(&[0, 2, 0, 0, 0, 1]);
        pack.extend(headers);
        pack.extend_from_slice(&[9, 8, 7, 6, 0, 0]);
        parts.samples[0] = (pack, 0, 1);
        let module = load(&parts.build()).unwrap();

        assert_eq!((module.type_name.as_str(), module.format_name.as_str()), ("fc", "Future Composer 1.4"));
        // Ten samples, eighty waveforms, a hundred recordings, the rest.
        assert_eq!(module.samples.len(), 191);
        assert!(module.samples[0].data.is_empty());
        assert_eq!(module.samples[91].data, [9 << 8, 8 << 8, 7 << 8, 6 << 8, 0, 0]);
        // The plain sample after the pack, with its silent word.
        assert_eq!(module.samples[1].data, [0x1000, 0x2000, 0x3000, 0x4000, 0, 0]);
        assert_eq!(module.samples[10].data, [0x7F00, 0x7F00, -0x8000, -0x8000]);
        assert!(module.samples[10].loop_.is_active());
        assert!(module.samples[11].data.is_empty());
        assert_eq!(cell(&module, 0, 2, 0).param as i8, -5);
        // 1.4 ends a pattern early: the first voice moves on after five
        // rows.
        assert_eq!(module.patterns[0].rows, 5);

        // The note starts on the recording; the byte after a bend is a
        // pitch.
        assert!(module.instruments[1].keymap.iter().all(|(_, sample)| *sample == 92));
        assert_eq!(
            tracks(&module, 1)[0],
            [
                Step::Vibrato { speed: 0, depth: 0, delay: 0 },
                Step::Restart { track: 1, step: 1 },
                Step::Wave { sample: 92, when: Change::Now },
                Step::Transpose(0),
                Step::Bend { step: 2, ticks: 5 },
                Step::Transpose(7),
                Step::End,
            ]
        );
        assert_eq!(
            tracks(&module, 1)[1],
            [Step::Pace(1), Step::VolumeSlide { step: -2, ticks: 3 }, Step::Volume(16), Step::End]
        );
        // Waveform 11 of the first sound's sequence is empty here: silence.
        assert_eq!(tracks(&module, 0)[0][2], Step::Wave { sample: 11, when: Change::Now });
        parts.frequencies[0][1] = 0x0B;
        let module = load(&parts.build()).unwrap();
        assert_eq!(tracks(&module, 0)[0][2], Step::Wave { sample: 191, when: Change::Now });
        assert!(module.instruments[0].keymap.iter().all(|(_, sample)| *sample == 191));
    }

    #[test]
    fn odd_sequences_translate_as_the_original_reads_them() {
        let mut parts = tiny(false);
        // The byte after a vibrato is a pitch, and so are commands the
        // old versions lack. A loop that lands on a loop command takes it
        // and the byte after it for pitches, and goes on from the next.
        parts.frequencies[0] = vec![0xE3, 0x04, 0x05, 0xE9, 0xEA, 0xE0, 0x05];
        // A level loop to before the first level wraps 256 bytes on.
        parts.volumes[0] = vec![1, 0, 0, 0, 0, 0x7F, 0xE2, 0xE0, 0x02];
        parts.volumes[1] = vec![1, 0, 0, 0, 0, 0x10, 0xE1];
        let module = load(&parts.build()).unwrap();
        let pitch = &tracks(&module, 0)[0];
        assert_eq!(
            pitch[..7],
            [
                Step::Vibrato { speed: 0, depth: 0, delay: 0 },
                Step::Vibrato { speed: 4, depth: 5, delay: 0 },
                Step::Note(0x69),
                Step::Note(0x6A),
                Step::Note(0x60),
                Step::Transpose(5),
                Step::Jump(7),
            ]
        );
        // The loop led past itself, so the sequence is not over: it runs
        // on through its zeros into the next, to that one's jump back.
        assert_eq!(pitch.len(), 7 + 57 + 4);
        assert!(pitch[7..64].iter().all(|step| *step == Step::Transpose(0)));
        assert_eq!(pitch[64..], [Step::Wave { sample: 12, when: Change::AtWaveEnd }, Step::Note(5), Step::Wait(2), Step::Jump(1)]);
        // Levels above 64 are 64; waveform commands mean nothing to a
        // level script; byte 258 lies in the fifth sequence on, which
        // this file lacks, so the loop leads nowhere.
        let level = &tracks(&module, 0)[1];
        assert_eq!(level[..4], [Step::Pace(1), Step::Volume(64), Step::Volume(64), Step::Jump(u16::MAX)]);
    }

    #[test]
    fn each_voice_ends_its_own_pattern() {
        let mut parts = tiny(true);
        // Voice 0 plays a pattern of three rows, the others whole ones; all
        // of them a note on their first row.
        parts.patterns = vec![vec![(0, 0x0D, 0x00), (3, PATTERN_END, 0)], vec![(0, 0x01, 0x00)]];
        parts.sequence = vec![
            ([(0, 0, 0), (1, 0, 0), (1, 0, 0), (1, 0, 0)], 6),
            ([(0, 0, 0), (1, 2, 0), (1, 0, 0), (1, 0, 0)], 7),
        ];
        let module = load(&parts.build()).unwrap();
        // The view follows the first voice. The others are still in their
        // first pattern when it comes to its second.
        assert_eq!(module.patterns[module.orders[0] as usize].rows, 3);
        assert_eq!(module.patterns[module.orders[1] as usize].rows, 3);
        assert!((0..3).all(|row| (1..VOICES).all(|voice| cell(&module, 1, row, voice).is_empty())));
        // The first pass is two positions; round again, the others are
        // somewhere else, so more orders follow and the song loops in them.
        assert_eq!(module.orders[2], ORDER_END);
        assert!(module.restart != 2 && module.restart < module.orders.len());
    }

    #[test]
    fn a_song_that_repeats_exactly_keeps_to_its_positions() {
        let mut parts = tiny(true);
        parts.patterns = vec![vec![(0, 0x0D, 0x00)]];
        parts.sequence = vec![([(0, 0, 0); 4], 6); 3];
        let module = load(&parts.build()).unwrap();
        assert_eq!((module.orders.len(), module.restart), (3, 0));
    }

    #[test]
    fn a_pattern_past_the_table_is_an_empty_one() {
        let mut parts = tiny(true);
        parts.patterns = vec![vec![(0, 0x0D, 0x00)]];
        // The first voice's second position names a pattern that was never
        // saved, two semitones up: the note held over moves with it.
        parts.sequence = vec![([(0, 0, 0); 4], 6), ([(5, 2, 0), (0, 0, 0), (0, 0, 0), (0, 0, 0)], 6)];
        let module = load(&parts.build()).unwrap();
        let held = cell(&module, module.orders[1] as usize, 0, 0);
        assert_eq!((held.note, held.instrument, held.effect), (0x0D + 3, 0, EFFECT_RETUNE));
    }

    #[test]
    fn notes_that_wrap_get_a_shifted_copy_of_their_sound() {
        let mut parts = tiny(false);
        // Two below the table's first entry.
        parts.sequence[0].0[0] = (0, -15, 0);
        let module = load(&parts.build()).unwrap();
        // 0x0D - 15 = -2, which wraps to 126: written 84 lower, with a
        // fourth instrument made for it.
        assert_eq!(module.instruments.len(), 4);
        let note = cell(&module, 0, 0, 0);
        assert_eq!((note.note, note.instrument), (126 - 84 + 1, 4));
        assert_eq!(tracks(&module, 3)[0][3..5], [Step::Transpose(84), Step::Transpose(96)]);
        assert_eq!(tracks(&module, 3)[1], tracks(&module, 0)[1]);
        // The note that does not wrap keeps the sound itself.
        assert_eq!(cell(&module, 0, 2, 0).instrument, 2);
    }

    #[test]
    fn the_built_in_waveforms() {
        let waves = built_in_waves();
        assert_eq!(waves.len(), 47);
        assert_eq!(waves.iter().map(Vec::len).sum::<usize>(), 1344);
        let bytes = |wave: usize| waves[wave].iter().map(|value| *value as u8).collect::<Vec<u8>>();
        assert_eq!(bytes(0)[..18], [0xC0, 0xC0, 0xD0, 0xD8, 0xE0, 0xE8, 0xF0, 0xF8, 0, 0xF8, 0xF0, 0xE8, 0xE0, 0xD8, 0xD0, 0xC8, 0x3F, 0x37]);
        assert_eq!(bytes(15)[16..], [0xC0, 0xB8, 0xB0, 0xA8, 0xA0, 0x98, 0x90, 0x88, 0x80, 0x88, 0x90, 0x98, 0xA0, 0xA8, 0xB0, 0x37]);
        // Pulses: 16 low of 32, 29 low of 32, 31 low of 32, 8 low of 16.
        assert_eq!(bytes(16).iter().filter(|value| **value == 0x81).count(), 16);
        assert_eq!(bytes(29).iter().filter(|value| **value == 0x81).count(), 29);
        assert_eq!(bytes(31).iter().filter(|value| **value == 0x80).count(), 31);
        assert_eq!(bytes(32), [[0x80; 8], [0x7F; 8]].concat());
        assert_eq!(bytes(39), bytes(38));
        assert_eq!(bytes(41), [0x80, 0x80, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0, 0, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70]);
        assert_eq!(bytes(46), [bytes(40), bytes(41)].concat());
    }

    #[test]
    fn other_files_are_not_taken_for_one() {
        assert_eq!(load(b"").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        // The signature alone is not enough: the header must make sense.
        let mut file = tiny(false).build();
        file[12..16].copy_from_slice(&65u32.to_be_bytes());
        assert_eq!(load(&file).err(), Some(LoadError::NotThisFormat));
        let mut file = tiny(true).build();
        file[32..36].copy_from_slice(&0x0010_0000u32.to_be_bytes());
        assert_eq!(load(&file).err(), Some(LoadError::NotThisFormat));
    }

    #[test]
    fn a_sequence_of_no_size_runs_up_to_the_patterns() {
        let mut file = tiny(false).build();
        file[4..8].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(load(&file).unwrap().orders, [0, 1]);
    }

    #[test]
    fn truncated_and_damaged_files_do_not_panic() {
        for fc14 in [false, true] {
            let file = tiny(fc14).build();
            for length in 0..file.len() {
                let _ = load(&file[..length]);
            }
            // The parts up to the volume sequences must all be there.
            assert_eq!(load(&file[..300]).err(), Some(LoadError::Truncated));
            // Samples and waveforms may be cut short.
            assert!(load(&file[..file.len() - 3]).is_ok());
            let mut state = 0x2545_F491u32;
            for _ in 0..3000 {
                let mut damaged = file.clone();
                for _ in 0..4 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let at = (state >> 8) as usize % damaged.len();
                    damaged[at] = (state >> 24) as u8;
                }
                let _ = load(&damaged);
            }
        }
    }
}
