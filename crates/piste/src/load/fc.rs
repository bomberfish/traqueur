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
//! may end early; the reference breaks all four at the first such row, and
//! so does this. Each sound becomes an instrument carrying a
//! [`Synth`]: the frequency sequence as its first track, the volume
//! sequence as its second, translated step for step (jumps become step
//! indices; a jump into the middle of a command lands on the next one).
//!
//! Samples are numbered as libopenmpt numbers them: 1..=10 the file's
//! own, 11 on the waveforms, 91..=190 the sample packs' contents. One
//! more is added after them, a loop of silence that voices rest on (see
//! [`Synth::rest`]); instruments whose first waveform the file lacks start
//! there too.
//!
//! Pitch follows Future Composer's own period table, which the scripts
//! index. Where the original 1.4 routine has an octave of periods too
//! long for it to play (entries 72..=83), the table carries on with the
//! standard octaves instead, as other players of the format do.
//!
//! Differences from libopenmpt, all deliberate:
//!
//! - notes whose transposed number wraps to 120..=127 are written 72
//!   lower, in the table's other run of its shortest period, because a
//!   pattern has no notes above 120; they sound the same unless their
//!   sound transposes them further;
//! - a speed above 31, which ProTracker's `Fxx` would read as a tempo, is
//!   written as 31;
//! - the silent sample described above.

use std::collections::BTreeMap;

use crate::load::common::read_sample;
use crate::load::reader::{LoadError, Pcm, Reader, Result};
use crate::module::{
    Cell, ChannelSetting, EFFECT_RETUNE, EFFECT_SYNTH_PORTA, Format, Instrument, Loop, LoopKind, Module, Pattern,
    Sample, VolCmd,
};
use crate::synth::{Change, Step, Synth};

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
/// The most steps all scripts together may come to. Real files need a few
/// thousand; one built to make every sound's script span every sequence
/// asks for millions.
const MAX_STEPS: usize = 1 << 18;
/// The most silence, in frames, that samples the file lacks are filled
/// out with.
const MAX_PADDING: usize = 1 << 20;

/// ProTracker's effect numbers for a pattern break and a speed.
const EFFECT_BREAK: u8 = 13;
const EFFECT_SPEED: u8 = 15;

/// The period table of the replay routine, which a note number (after
/// transposes, modulo 128) indexes: four octaves from 1712, an octave
/// held at the shortest period, an octave below the first, then the four
/// octaves again and the shortest period to the end.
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
        table[72 + index] = OCTAVES[index];
        index += 1;
    }
    index = 0;
    while index < 12 {
        table[60 + index] = OCTAVES[index] * 2;
        index += 1;
    }
    table
};
const SHORTEST_PERIOD: u16 = 113;
const LONGEST_PERIOD: u16 = 3424;

/// The note the pattern note for entry `index` of [`PERIODS`] is played
/// as, so that ProTracker's own table gives (to within a unit) the same
/// period.
fn key_note(index: usize) -> u8 {
    (match index {
        0..=47 => index + 37,
        48..=59 => 84,
        _ => index - 35,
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
#[derive(Clone, Copy, Default)]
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
        // The level script's speed: its steps are that many ticks apart.
        let pace = if byte(0) > 0 { byte(0) } else { 255 };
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
                            steps.push(Step::Restart { track: 1, step: 0 });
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
                        if volume && pace > 1 {
                            steps.push(Step::Pace(1));
                            steps.push(Step::Wait(ticks as u16 + pace as u16 - 2));
                            steps.push(Step::Pace(pace));
                        } else if ticks != 0 {
                            steps.push(Step::Wait(ticks as u16 - 1));
                        }
                    }
                    // 1.4: start a recording from a sample pack.
                    0xE9 if !volume && self.fc14 => {
                        let (pack, recording) = pair(&mut at);
                        steps.push(Step::Restart { track: 1, step: 0 });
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
    let sequence = reader.bytes(positions * POSITION_SIZE)?;
    let voice_step = |position: usize, voice: usize| {
        let at = position * POSITION_SIZE + voice * 3;
        VoiceStep { pattern: sequence[at], transpose: sequence[at + 1] as i8, sound_transpose: sequence[at + 2] as i8 }
    };
    let patterns = reader.at(header.patterns_offset)?.bytes(header.patterns_size)?;
    let frequencies = reader.at(header.frequencies_offset)?.bytes(header.frequencies_size)?;
    let mut volumes = reader.at(header.volumes_offset)?.bytes(header.volumes_size)?.to_vec();
    // One more sound, silent, for patterns that name a sound the file
    // lacks: speed 1, frequency sequence 0, no vibrato, level 0, end.
    volumes.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0xE1]);
    let sounds = (header.volumes_size / SEQUENCE_SIZE + 1).min(255);

    let mut module = Module::new(Format::Mod);
    module.type_name = if fc14 { "fc" } else { "smod" }.to_string();
    module.format_name = if fc14 { "Future Composer 1.4" } else { "Future Composer 1.0 - 1.3" }.to_string();
    module.tracker = module.format_name.clone();
    module.channels = VOICES;
    module.channel_settings = (0..VOICES)
        .map(|voice| ChannelSetting { pan: if matches!(voice, 1 | 2) { 192 } else { 64 }, ..ChannelSetting::default() })
        .collect();
    module.initial_speed = 3;
    module.initial_tempo = 125;
    module.amiga = true;
    module.use_instruments = true;

    // One pattern for each position of the sequence.
    module.orders = (0..positions as u16).collect();
    let row_bytes = |pattern: usize, row: usize| -> Option<(u8, u8)> {
        let at = (pattern * ROWS + row) * 2;
        Some((*patterns.get(at)?, *patterns.get(at + 1)?))
    };
    let mut last_note = [0u8; VOICES];
    for position in 0..positions {
        let mut cells = vec![Cell::default(); ROWS * VOICES];
        let mut end_row = ROWS;
        for voice in 0..VOICES {
            let step = voice_step(position, voice);
            let pattern = step.pattern as usize;
            if row_bytes(pattern, 0).is_none() {
                continue;
            }
            // The note at a transposed number: entry 0 of the period
            // table is note 1. Those that wrap past 119 move to the
            // table's lower run of the same period.
            let note_for = |value: u8| {
                let index = (step.transpose as i32 + value as i32) & 0x7F;
                (if index >= 120 { index - 72 } else { index }) as u8 + 1
            };
            for row in 0..ROWS {
                let Some((note, info)) = row_bytes(pattern, row) else { break };
                let cell = &mut cells[row * VOICES + voice];
                if note == PATTERN_END {
                    end_row = end_row.min(row);
                }
                if note > 0 && note != PATTERN_END {
                    last_note[voice] = note;
                    cell.note = note_for(note);
                    let sound = (info & 0x3F) as i32 + step.sound_transpose as i32 + 1;
                    cell.instrument = if (1..=sounds as i32).contains(&sound) { sound as u8 } else { sounds as u8 };
                } else if row == 0
                    && position > 0
                    && voice_step(position - 1, voice).transpose != step.transpose
                    && last_note[voice] > 0
                {
                    // The transpose changes under a note that sounds on:
                    // the replay routine works every note's pitch out
                    // afresh each tick, so the note moves with it.
                    cell.note = note_for(last_note[voice]);
                    if info & 0xC0 != 0 {
                        (cell.vol_cmd, cell.vol) = (VolCmd::TonePorta, 9);
                    } else {
                        cell.effect = EFFECT_RETUNE;
                    }
                }
                // Portamento: on with the amount in the next row's info
                // byte (five bits and a sign; 1.0 to 1.3 slide twice as
                // fast), or off.
                if info & 0xC0 != 0 {
                    cell.effect = EFFECT_SYNTH_PORTA;
                    cell.param = 0;
                }
                if info & 0x80 != 0 {
                    let amount = row_bytes(pattern, row + 1).map_or(0, |(_, info)| info);
                    let mut slide = (amount & 0x1F) as i8;
                    if !fc14 {
                        slide *= 2;
                    }
                    if amount > 0x1F {
                        slide = -slide;
                    }
                    cell.param = slide as u8;
                }
            }
        }
        let speed = sequence[position * POSITION_SIZE + 12];
        if speed != 0 {
            song_effect(&mut cells, 0, EFFECT_SPEED, speed.min(31));
        }
        // The pattern ends on the row before the marker.
        if end_row < ROWS {
            song_effect(&mut cells, end_row.max(1) - 1, EFFECT_BREAK, 0);
        }
        module.patterns.push(Pattern { rows: ROWS, cells });
    }

    // Samples: the file's ten, some of which may be packs of ten.
    let sample_count = if fc14 { FILE_SAMPLES + WAVEFORMS } else { FILE_SAMPLES + 47 };
    let mut samples: Vec<Sample> = vec![blank_sample(); sample_count];
    let mut padding = MAX_PADDING;
    reader.seek(header.samples_offset)?;
    for (index, info) in header.samples.iter().enumerate() {
        if info.length == 0 {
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

    // Sounds: a volume sequence each, which names its frequency sequence.
    let mut translator = Translator { fc14, playable: &playable, rest, budget: MAX_STEPS };
    for sound in 0..sounds {
        let volume = volumes.get(sound * SEQUENCE_SIZE..).unwrap_or(&[]);
        let byte = |at: usize| volume.get(at).copied().unwrap_or(0);
        let first = byte(1) as usize;
        let frequency = |at: usize| frequencies.get(first * SEQUENCE_SIZE + at).copied().unwrap_or(0);

        // The waveform the note starts on is the one its frequency
        // sequence asks for first.
        let mut number = frequency(1);
        if frequency(0) == 0xE9 {
            number = (PACK_BASE as u8).wrapping_add(number.wrapping_mul(PACK_SIZE as u8)).wrapping_add(frequency(2));
        }
        let number = number as usize + 1;
        let start = if playable.get(number - 1) == Some(&true) { number as u8 } else { rest as u8 };

        let mut pitch = vec![Step::Vibrato { speed: byte(2), depth: byte(3), delay: byte(4) }];
        translator.translate(frequencies, SEQUENCE_SIZE * MAX_SEQUENCES, false, first, &mut pitch);
        let mut level = vec![Step::Pace(if byte(0) > 0 { byte(0) } else { 255 })];
        translator.translate(volume, volume.len(), true, 0, &mut level);

        module.instruments.push(Instrument {
            keymap: (0..120).map(|index| (key_note(index), start)).collect(),
            synth: Some(Synth {
                tracks: vec![pitch, level],
                periods: PERIODS.to_vec(),
                period_range: (SHORTEST_PERIOD, LONGEST_PERIOD),
                rest,
            }),
            ..Instrument::default()
        });
    }
    Ok(module)
}
