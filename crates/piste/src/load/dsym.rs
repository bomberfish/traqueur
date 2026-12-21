//! Digital Symphony modules (`.dsym`), from the Acorn Archimedes.
//!
//! After a 17-byte header come the lengths of the 63 samples, the title,
//! a table of the effects the song uses, the sequence (for every position,
//! a track number per channel), the tracks (64 rows of four bytes), then
//! each sample's name, loop, volume, finetune and data, and last the song
//! message. The sequence, tracks and message may be packed with 13-bit
//! LZW; sample data may be logarithmic, LZW-packed deltas, plain 8 or 16
//! bit, or "sigma-delta" packed (linear or logarithmic).
//!
//! The song plays by ProTracker's rules, as in libopenmpt, with one
//! pattern per sequence position. Cells hold a note (the file's 1 is C-4),
//! a sample, a six-bit effect and a twelve-bit parameter. The effects are
//! ProTracker's with wider parameters, extended effects as effects of
//! their own, and combinations with a volume slide whose amount is the
//! parameter's third digit; they are translated as libopenmpt does, the
//! volume slides going to the volume column.
//!
//! Sample loops are sustain loops, which "unset sample repeat" (a key-off
//! here) leaves.
//!
//! What the data model cannot hold:
//!
//! - sample offsets beyond 0x1FE00 lose their high part (libopenmpt keeps
//!   it in a volume-column command the model lacks);
//! - a speed above 31 or a tempo below 32 in a cell, which ProTracker's
//!   `Fxx` cannot say: they are stored as 31 and 32;
//! - "unset sample repeat" next to a note (libopenmpt's `Kxx`).
//!
//! libopenmpt rejects a file whose packed data ends early. Here that is
//! done for the sequence and tracks, but a sample that ends early is kept
//! as far as it goes and the samples after it are left empty.

use crate::load::chunk::Data;
use crate::load::fxconv::{Cmd, Fx, VOL_OFFSET, pattern_from};
use crate::load::reader::{LoadError, Result};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_OFF, Sample, VolCmd};

const SIGNATURE: &[u8] = b"\x02\x01\x13\x13\x14\x12\x01\x0B";
const HEADER_SIZE: usize = 17;
const SAMPLES: usize = 63;
const ROWS: usize = 64;
const TRACK_SIZE: usize = ROWS * 4;
/// Tracks are stored in blocks of this many.
const TRACKS_PER_BLOCK: usize = 2000;
/// The most that all packed samples together may unpack to, so a small
/// file cannot ask for gigabytes.
const MAX_UNPACKED_SAMPLES: usize = 16 << 20;
/// The most silence a sample cut short is padded with.
const MAX_PADDING: usize = 1 << 20;
/// `round(8363 * 2^(finetune / 96))` for finetune 0..=7 and -8..=-1.
const FINETUNE_HZ: [u32; 16] =
    [8363, 8424, 8485, 8546, 8608, 8671, 8734, 8797, 7894, 7951, 8009, 8067, 8125, 8184, 8244, 8303];

/// Text in the Archimedes' Latin-1: to the first NUL, trailing spaces off.
fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    let decoded: String = bytes[..end].iter().map(|byte| if *byte < 32 || *byte == 127 { ' ' } else { *byte as char }).collect();
    decoded.trim_end().to_string()
}

/// Bits read from the lowest bit of each byte up.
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

    /// The next `width` bits (at most 16), or `None` at the end.
    fn read(&mut self, width: u32) -> Option<u32> {
        while self.count < width {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.buffer |= (byte as u32) << self.count;
            self.count += 8;
        }
        let value = self.buffer & ((1 << width) - 1);
        self.buffer >>= width;
        self.count -= width;
        Some(value)
    }

    /// Bytes used so far, rounded up to a multiple of four: packed blocks
    /// are padded to that.
    fn used(&self) -> usize {
        (self.pos + 3) & !3
    }
}

const LZW_BITS: u32 = 13;
const LZW_NODES: usize = 1 << LZW_BITS;
const LZW_RESET: usize = 256;
const LZW_END: usize = 257;

/// Unpacks 13-bit LZW data at the cursor, which moves past it. Returns the
/// output, of at least `size` bytes unless the stream ends first, and
/// whether the stream was complete.
fn unpack_lzw(file: &mut Data, size: usize) -> (Vec<u8>, bool) {
    let mut bits = Bits::new(file.rest());
    let mut output = Vec::with_capacity(size.min(file.remaining().saturating_mul(50)));
    // Each code is the code before it plus one byte.
    let mut previous = vec![LZW_NODES as u16; LZW_NODES];
    let mut value: Vec<u8> = (0..LZW_NODES).map(|index| if index < 256 { index as u8 } else { 0 }).collect();
    previous[LZW_RESET] = 0;
    previous[LZW_END] = 0;
    let mut matched = vec![0u8; LZW_NODES];
    let (mut code_size, mut previous_code, mut next) = (9, 0usize, LZW_END);
    let mut complete = true;
    loop {
        let Some(new_code) = bits.read(code_size) else {
            complete = false;
            break;
        };
        let new_code = new_code as usize;
        if new_code == LZW_END || new_code > next || output.len() >= size {
            break;
        }
        if new_code == LZW_RESET {
            (code_size, previous_code, next) = (9, 0, LZW_END);
            continue;
        }
        // Write the code's bytes, which come out last first.
        let mut code = if new_code < next { new_code } else { previous_code };
        let mut start = LZW_NODES;
        while code < LZW_NODES && start > 0 {
            start -= 1;
            matched[start] = value[code];
            code = previous[code] as usize;
        }
        output.extend_from_slice(&matched[start..]);
        let first = matched[start.min(LZW_NODES - 1)];
        // The code being defined right now repeats its own first byte.
        if new_code == next {
            output.push(first);
        }
        if next < LZW_NODES {
            // Some files end with a full dictionary but no wider code.
            if output.len() >= size {
                continue;
            }
            value[next] = first;
            previous[next] = previous_code as u16;
            next += 1;
            if next != LZW_NODES && next == 1 << code_size {
                code_size += 1;
            }
        }
        previous_code = new_code;
    }
    file.skip(bits.used());
    (output, complete)
}

/// Unpacks "sigma-delta" sample data at the cursor, which moves past it:
/// deltas in a bit width that grows on a zero and shrinks after a run of
/// small values. Returns the output and whether the stream was complete.
fn unpack_sigma_delta(file: &mut Data, size: usize) -> (Vec<u8>, bool) {
    let max_run = file.u8().max(1);
    let mut bits = Bits::new(file.rest());
    // At best a bit per byte of output.
    let size = size.min(file.remaining().saturating_mul(8));
    let mut output = Vec::with_capacity(size);
    let complete = (|| {
        let (mut run, mut width) = (max_run, 8u32);
        let mut accumulator = bits.read(width)? as u8;
        output.push(accumulator);
        while output.len() < size {
            let value = bits.read(width)?;
            if value == 0 {
                if width >= 9 {
                    break;
                }
                width += 1;
                run = max_run;
                continue;
            }
            let delta = (value >> 1) as u8;
            accumulator = if value & 1 != 0 { accumulator.wrapping_sub(delta) } else { accumulator.wrapping_add(delta) };
            output.push(accumulator);
            // A value with its top bit set restarts the run.
            if value >> (width - 1) != 0 {
                run = max_run;
                continue;
            }
            run -= 1;
            if run == 0 {
                if width > 1 {
                    width -= 1;
                }
                run = max_run;
            }
        }
        Some(())
    })()
    .is_some();
    // What the stream did not reach is silence, as in libopenmpt.
    output.resize(size, 0);
    file.skip(bits.used());
    (output, complete)
}

/// Reads a block of `size` bytes that is either stored or LZW-packed.
fn read_block(file: &mut Data, size: usize) -> Result<Vec<u8>> {
    match file.exact(1) {
        Some([0]) => Ok(file.exact(size).ok_or(LoadError::Truncated)?.to_vec()),
        Some([1]) => match unpack_lzw(file, size) {
            (data, true) if data.len() >= size => Ok(data),
            _ => Err(LoadError::Truncated),
        },
        Some(_) => Err(LoadError::Invalid("unknown Digital Symphony packing")),
        None => Err(LoadError::Truncated),
    }
}

/// Decodes a logarithmic (µ-law) sample byte.
fn mu_law(byte: u8) -> i16 {
    if byte == 127 {
        // libopenmpt's table has -1 here, for "minus zero".
        return -1;
    }
    let inverted = !byte;
    let magnitude = (((((inverted & 0x0F) as i32) << 3) + 0x84) << ((inverted >> 4) & 7)) - 0x84;
    (if inverted & 0x80 != 0 { -magnitude } else { magnitude }) as i16
}

/// Loads a Digital Symphony module.
pub fn load(data: &[u8]) -> Result<Module> {
    let Some(header) = data.get(..HEADER_SIZE) else { return Err(LoadError::NotThisFormat) };
    let channels = header[9] as usize;
    let order_count = u16::from_le_bytes([header[10], header[11]]) as usize;
    let track_count = u16::from_le_bytes([header[12], header[13]]) as usize;
    let info_length = u32::from_le_bytes([header[14], header[15], header[16], 0]) as usize;
    if &header[..8] != SIGNATURE || header[8] > 1 || !(1..=8).contains(&channels) || order_count > 4096 || track_count > 4096 {
        return Err(LoadError::NotThisFormat);
    }
    let mut file = Data::new(&data[HEADER_SIZE..]);
    if !file.can_read(72) {
        return Err(LoadError::Truncated);
    }

    let mut module = Module::new(Format::Mod);
    module.type_name = "dsym".to_string();
    module.format_name = format!("Digital Symphony v{}", header[8]);
    module.tracker = "Digital Symphony".to_string();
    module.channels = channels;
    module.amiga_limits = true;
    module.channel_settings = (0..channels)
        .map(|channel| ChannelSetting { pan: if matches!(channel & 3, 1 | 2) { 64 } else { 192 }, ..ChannelSetting::default() })
        .collect();

    // Name lengths (the top bit marks an unused sample) and lengths.
    let mut name_lengths = [0u8; SAMPLES];
    let mut lengths = [0usize; SAMPLES];
    for (name_length, length) in name_lengths.iter_mut().zip(lengths.iter_mut()) {
        *name_length = file.u8();
        if *name_length & 0x80 == 0 {
            *length = (file.u24le() as usize) << 1;
        }
    }
    let title_length = file.u8() as usize;
    module.title = text(file.take(title_length));
    let allowed = file.exact(8).unwrap_or(&[0; 8]);

    let sequence = if order_count > 0 { read_block(&mut file, order_count * channels * 2)? } else { Vec::new() };
    let mut tracks = Vec::new();
    for first in (0..track_count).step_by(TRACKS_PER_BLOCK) {
        let block = read_block(&mut file, (track_count - first).min(TRACKS_PER_BLOCK) * TRACK_SIZE)?;
        tracks.extend_from_slice(&block);
    }

    module.orders = (0..order_count as u16).collect();
    for position in 0..order_count {
        let mut cmds = vec![Cmd::default(); ROWS * channels];
        for channel in 0..channels {
            let entry = (position * channels + channel) * 2;
            let track = u16::from_le_bytes([sequence[entry], sequence[entry + 1]]) as usize;
            if track >= track_count {
                continue;
            }
            for row in 0..ROWS {
                let at = track * TRACK_SIZE + row * 4;
                let Some(cell) = tracks.get(at..at + 4) else { break };
                read_cell(cell, allowed, &mut cmds[row * channels..(row + 1) * channels], channel, position);
            }
        }
        module.patterns.push(pattern_from(&cmds, ROWS, Format::Mod));
    }

    let mut unpack_budget = MAX_UNPACKED_SAMPLES;
    let mut intact = true;
    for index in 0..SAMPLES {
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        sample.name = text(file.take((name_lengths[index] & 0x3F) as usize));
        if name_lengths[index] & 0x80 != 0 || !intact {
            module.samples.push(sample);
            continue;
        }
        let loop_start = file.u24le() << 1;
        let loop_length = file.u24le() << 1;
        sample.volume = file.u8().min(64);
        let finetune = file.u8() & 0x0F;
        sample.c5_speed = FINETUNE_HZ[finetune as usize];
        sample.finetune = if finetune >= 8 { finetune as i8 - 16 } else { finetune as i8 };
        let length = lengths[index];
        if length > 0 {
            match read_sample(&mut file, length, &mut unpack_budget) {
                Some((frames, complete)) => {
                    sample.data = frames;
                    intact = complete;
                }
                None => intact = false,
            }
        }
        if loop_length > 2 {
            let end = (loop_start + loop_length).min(sample.data.len() as u32);
            if loop_start < end {
                sample.sustain = Loop { kind: LoopKind::Forward, start: loop_start, end };
            }
        }
        module.samples.push(sample);
    }
    if !intact {
        module.warnings.push("The sample data is damaged or cut short.".to_string());
    } else if info_length > 0
        && let Ok(info) = read_block(&mut file, info_length)
    {
        let latin: Vec<u8> = info[..info_length].to_vec();
        module.message = latin.split(|byte| *byte == b'\n').map(text).collect::<Vec<_>>().join("\n").trim_end().to_string();
    }
    Ok(module)
}

/// Reads one sample's data in whichever of the six packings it uses.
/// Returns the frames and whether the data was all there; `None` for an
/// unknown packing, after which nothing more can be read.
fn read_sample(file: &mut Data, length: usize, budget: &mut usize) -> Option<(Vec<i16>, bool)> {
    let wide = |byte: &u8| (*byte as i8 as i16) << 8;
    let delta = |bytes: &[u8]| {
        let mut level = 0u8;
        bytes
            .iter()
            .map(|byte| {
                level = level.wrapping_add(*byte);
                (level as i8 as i16) << 8
            })
            .collect::<Vec<i16>>()
    };
    let packing = file.exact(1)?[0];
    // Packed data unpacks to no more than the budget left.
    let unpacked = length.min(*budget);
    let (mut frames, complete) = match packing {
        // Logarithmic, with the bits in an order of its own.
        0 => {
            let stored = file.take(length);
            (stored.iter().map(|byte| mu_law((byte << 7) | (!byte >> 1))).collect::<Vec<i16>>(), stored.len() == length)
        }
        // LZW-packed deltas.
        1 => {
            let (mut bytes, complete) = unpack_lzw(file, unpacked);
            bytes.truncate(unpacked);
            *budget -= bytes.len();
            (delta(&bytes), complete && unpacked == length)
        }
        2 => {
            let stored = file.take(length);
            (stored.iter().map(wide).collect(), stored.len() == length)
        }
        3 => {
            let stored = file.take(length.saturating_mul(2));
            let frames = stored.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect();
            (frames, stored.len() == length.saturating_mul(2))
        }
        // Sigma-delta: unsigned linear, or logarithmic.
        4 | 5 => {
            let (bytes, complete) = unpack_sigma_delta(file, unpacked);
            *budget -= bytes.len();
            let frames = if packing == 4 {
                bytes.iter().map(|byte| wide(&(byte ^ 0x80))).collect()
            } else {
                bytes.iter().map(|byte| mu_law(if byte & 0x80 != 0 { byte ^ 0x7F } else { *byte })).collect()
            };
            (frames, complete && unpacked == length)
        }
        _ => return None,
    };
    // A sample cut short by the end of the file is padded, within reason.
    if frames.len() < length && length - frames.len() <= (*budget).min(MAX_PADDING) {
        *budget -= length - frames.len();
        frames.resize(length, 0);
    }
    Some((frames, complete))
}

/// Translates one track cell into `row[channel]`. A "line jump" also
/// writes to the row's other cells; `position` is the pattern's number.
fn read_cell(cell: &[u8], allowed: &[u8], row: &mut [Cmd], channel: usize, position: usize) {
    let note = cell[0] & 0x3F;
    let command = (cell[1] >> 6) | ((cell[2] & 0x0F) << 2);
    let param = ((cell[2] >> 4) as u16) | ((cell[3] as u16) << 4);
    let cmd = &mut row[channel];
    cmd.note = if note != 0 { note + 48 } else { 0 };
    cmd.instrument = (cell[0] >> 6) | ((cell[1] & 0x0F) << 2);
    if allowed[(command >> 3) as usize] & (1 << (command & 7)) == 0 || (command == 0 && param == 0) {
        return;
    }
    let low = param as u8;
    let high = (param >> 8) as u8;
    let saturated = param.min(255) as u8;
    cmd.param = low;
    cmd.vol_cmd = 0;
    cmd.vol = high;
    match command {
        // Arpeggio or slides, with a volume slide up (0x) or down (2x) in
        // the third digit.
        0x00 | 0x01 | 0x02 | 0x20 | 0x21 | 0x22 => {
            cmd.set_mod_command(command & 0x0F, low);
            if high != 0 {
                cmd.set_vol(if command < 0x20 { VolCmd::SlideUp } else { VolCmd::SlideDown }, high);
            }
        }
        0x03..=0x07 | 0x0C => cmd.set_mod_command(command, low),
        0x09 => {
            cmd.set_fx(Fx::Offset, (param >> 1) as u8);
            if param >= 0x200 {
                (cmd.vol_cmd, cmd.vol) = (VOL_OFFSET, high >> 1);
            }
        }
        // Volume slide, or with a third digit a fine pitch slide (up for
        // 0A, down for 2A) beside it.
        0x0A | 0x2A => {
            if param < 0xFF {
                cmd.set_mod_command(0x0A, low);
            } else {
                cmd.set_fx(Fx::ModCmdEx, (if command < 0x20 { 0x10 } else { 0x20 }) | high);
                if param & 0xF0 != 0 {
                    cmd.set_vol(VolCmd::SlideUp, (low >> 4) & 0x0F);
                } else {
                    cmd.set_vol(VolCmd::SlideDown, low & 0x0F);
                }
            }
        }
        0x0B => cmd.set_fx(Fx::PositionJump, saturated),
        0x0F => cmd.set_fx(Fx::Speed, saturated),
        // The row is not in decimal here.
        0x0D => cmd.set_fx(Fx::PatternBreak, if low > 63 { 0 } else { low }),
        // ProTracker's extended effects with a one-digit parameter.
        0x10 | 0x13 | 0x14 | 0x15 | 0x17 | 0x1F => cmd.set_fx(Fx::ModCmdEx, (command << 4) | (low & 0x0F)),
        0x16 | 0x19 | 0x1C | 0x1D | 0x1E => cmd.set_fx(Fx::ModCmdEx, (command << 4) | param.min(0x0F) as u8),
        // Fine pitch slide (up for 11 and 1A, down for 12 and 1B) with a
        // fine volume slide (up for 11 and 12, down for 1A and 1B).
        0x11 | 0x12 | 0x1A | 0x1B => {
            if low != 0 {
                cmd.set_fx(Fx::ModCmdEx, (if matches!(command, 0x11 | 0x1A) { 0x10 } else { 0x20 }) | (low & 0x0F));
                if high != 0 {
                    cmd.set_vol(if command >= 0x1A { VolCmd::FineDown } else { VolCmd::FineUp }, high);
                }
            } else {
                cmd.set_fx(Fx::ModCmdEx, (if command >= 0x1A { 0xB0 } else { 0xA0 }) | high);
            }
        }
        // The tempo is in eighths of a beat per minute.
        0x2F => {
            if param > 0 {
                cmd.set_fx(Fx::Tempo, ((param.max(4) + 4) / 8).min(255) as u8);
            } else {
                cmd.fx = Fx::None;
            }
        }
        // Line jump: to a row of this same pattern.
        0x2B => {
            cmd.fx = Fx::PatternBreak;
            for other in row.iter_mut() {
                if other.fx == Fx::None {
                    other.set_fx(Fx::PositionJump, position.min(255) as u8);
                }
            }
        }
        0x30 => {
            cmd.fx = Fx::Panning8;
            if param & 7 != 0 {
                cmd.param = [0x00, 0x00, 0x2B, 0x56, 0x80, 0xAA, 0xD4, 0xFF][(param & 7) as usize];
            } else if param >> 4 != 0x80 {
                let position = (param >> 4) as u8;
                cmd.param = if position < 0x80 { position + 0x80 } else { 0xFF - position };
            } else {
                cmd.fx = Fx::None;
            }
        }
        // Unset sample repeat.
        0x32 => {
            cmd.set_fx(Fx::None, 0);
            if cmd.note == 0 {
                cmd.note = NOTE_OFF;
            } else {
                cmd.fx = Fx::KeyOff;
            }
        }
        _ => cmd.fx = Fx::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cell(note: u8, instrument: u8, command: u8, param: u16) -> [u8; 4] {
        [
            (note & 0x3F) | (instrument << 6),
            (instrument >> 2) | (command << 6),
            (command >> 2) | ((param as u8 & 0x0F) << 4),
            (param >> 4) as u8,
        ]
    }

    /// Two channels, two positions, two tracks, two samples (one plain,
    /// one sigma-delta packed) and a message.
    fn tiny() -> Vec<u8> {
        let message = b"hello\nworld";
        let mut file = SIGNATURE.to_vec();
        file.extend_from_slice(&[1, 2, 2, 0, 2, 0, message.len() as u8, 0, 0]);
        // Sample 1: a four-letter name, 4 frames; sample 2: 6 frames; the
        // rest unused.
        file.extend_from_slice(&[4, 2, 0, 0]);
        file.extend_from_slice(&[0, 3, 0, 0]);
        file.extend_from_slice(&[0x80; 61]);
        file.extend_from_slice(b"\x04Tiny");
        file.extend_from_slice(&[0xFF; 8]);

        // The sequence: position 0 plays tracks 0 and 1, position 1 plays
        // track 1 and a track the file lacks.
        file.push(0);
        for track in [0u16, 1, 1, 9] {
            file.extend_from_slice(&track.to_le_bytes());
        }
        // The tracks, stored.
        file.push(0);
        let mut track0 = vec![0u8; TRACK_SIZE];
        track0[..4].copy_from_slice(&cell(13, 1, 0x01, 0x310));
        track0[4..8].copy_from_slice(&cell(0, 0, 0x2B, 0x004));
        track0[8..12].copy_from_slice(&cell(0, 0, 0x32, 0));
        let mut track1 = vec![0u8; TRACK_SIZE];
        track1[..4].copy_from_slice(&cell(25, 2, 0x2F, 1000));
        track1[8..12].copy_from_slice(&cell(1, 2, 0x1A, 0x203));
        file.extend(track0);
        file.extend(track1);

        // Sample 1: loop from 2 for 4, volume 48, finetune -1, 8-bit.
        file.extend_from_slice(b"Bass");
        file.extend_from_slice(&[1, 0, 0, 2, 0, 0, 48, 0x0F, 2]);
        file.extend_from_slice(&[0x10, 0x20, 0xF0, 0x80]);
        // Sample 2: no loop; sigma-delta with runs of 2: the first byte,
        // then +2 and -1 at eight bits and five more deltas.
        file.extend_from_slice(&[0, 0, 0, 0, 0, 0, 64, 0, 4]);
        file.extend_from_slice(&[2, 0x80, 0x04, 0x03, 0x02, 0x02, 0x02, 0x00, 0x00]);

        file.push(0);
        file.extend_from_slice(message);
        file
    }

    #[test]
    fn loads_a_tiny_module() {
        let module = load(&tiny()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert_eq!(module.type_name, "dsym");
        assert_eq!(module.format_name, "Digital Symphony v1");
        assert_eq!(module.title, "Tiny");
        assert_eq!(module.message, "hello\nworld");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![0, 1]);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (192, 64));

        assert_eq!(module.patterns.len(), 2);
        let first = &module.patterns[0];
        assert_eq!((first.rows, first.cells.len()), (64, 128));
        // Slide up 0x10 with a volume slide up of 3.
        let cell = first.cells[0];
        assert_eq!((cell.note, cell.instrument), (61, 1));
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::SlideUp, 3, 1, 0x10));
        // Tempo 1000/8.
        assert_eq!((first.cells[1].note, first.cells[1].effect, first.cells[1].param), (73, 15, 125));
        // The line jump breaks to row 4 and the other channel jumps to
        // this same position.
        assert_eq!((first.cells[2].effect, first.cells[2].param), (13, 4));
        assert_eq!((first.cells[3].effect, first.cells[3].param), (11, 0));
        assert_eq!(first.cells[4].note, NOTE_OFF);
        // Fine slide up 3 with a fine volume slide down of 2.
        let cell = first.cells[5];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::FineDown, 2, 14, 0x13));
        // Position 1: track 1 on channel 0, nothing on channel 1.
        assert_eq!(module.patterns[1].cells[0].note, 73);
        assert!(module.patterns[1].cells[1].is_empty());

        assert_eq!(module.samples.len(), 63);
        let bass = &module.samples[0];
        assert_eq!(bass.name, "Bass");
        assert_eq!(bass.data, vec![0x1000, 0x2000, -0x1000, -0x8000]);
        assert_eq!(bass.sustain, Loop { kind: LoopKind::Forward, start: 2, end: 4 });
        assert_eq!((bass.volume, bass.finetune, bass.c5_speed), (48, -1, 8303));
        let second = &module.samples[1];
        assert_eq!(second.data.len(), 6);
        assert_eq!(second.data[..3], [0, 0x200, 0x100]);
        assert!(module.warnings.is_empty());
    }

    #[test]
    fn lzw() {
        // Codes of nine bits: 'a', 'b', 258 ("ab"), 260 (not yet defined:
        // "aba"), end.
        let mut bits: u64 = 0;
        for (index, code) in [0x61u64, 0x62, 258, 260, 257].iter().enumerate() {
            bits |= code << (9 * index);
        }
        let stream = bits.to_le_bytes();
        let mut file = Data::new(&stream);
        let (output, complete) = unpack_lzw(&mut file, 7);
        assert!(complete);
        assert_eq!(output, b"abababa");
        // 45 bits are six bytes, padded to eight.
        assert_eq!(file.pos(), 8);
        // Cut short.
        let (output, complete) = unpack_lzw(&mut Data::new(&stream[..2]), 7);
        assert!(!complete);
        assert_eq!(output, b"a");
        // The output is bounded by the size asked for (plus one match).
        let zeros = [0u8; 4096];
        let (output, _) = unpack_lzw(&mut Data::new(&zeros), 100);
        assert!(output.len() < 100 + LZW_NODES);
    }

    #[test]
    fn logarithmic_samples() {
        assert_eq!(mu_law(0), -32124);
        assert_eq!(mu_law(0x80), 32124);
        assert_eq!(mu_law(0xFF), 0);
        assert_eq!(mu_law(0x7F), -1);
        assert_eq!(mu_law(0x8F), 16764);
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x13; 200]).unwrap_err(), LoadError::NotThisFormat);
        let mut file = tiny();
        file[9] = 9;
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        // An unknown packing of the sequence.
        let mut file = tiny();
        let sequence = HEADER_SIZE + 8 + 61 + 5 + 8;
        file[sequence] = 7;
        assert!(matches!(load(&file), Err(LoadError::Invalid(_))));
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        let file = tiny();
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
        // Cut inside the second sample: the first is whole, the second is
        // padded, and there is a warning.
        let module = load(&file[..file.len() - 20]).unwrap();
        assert_eq!(module.samples[0].data.len(), 4);
        assert_eq!(module.samples[1].data.len(), 6);
        assert_eq!(module.warnings.len(), 1);
    }
}
