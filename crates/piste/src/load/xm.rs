//! FastTracker 2 extended modules (`.xm`).
//!
//! # Notes
//!
//! The file numbers notes 1..=96 (FT2's C-0 to B-7) and uses 97 for key-off.
//! The unified numbering places them twelve higher, as libopenmpt does:
//! file note `n` becomes `n + 12`, so patterns hold 13..=108, and 97 becomes
//! [`NOTE_OFF`]. Any other value is read as "no note".
//!
//! A sample with relative note 0 and finetune 0 plays at 8363 Hz on file
//! note 49 (FT2's C-4), which is unified note 61 (C-5). `c5_speed` is
//! therefore the plain `8363 * 2^((relative_note * 128 + finetune) / 1536)`
//! with no octave correction. Unified notes 1..=12 and 109..=120 cannot
//! occur in a file and have no sample in any instrument's keymap.
//!
//! # Patterns
//!
//! Effects are stored untranslated: the file's effect number 0..=35 (shown
//! as `0-9A-Z`) and its parameter. Numbers above 35 are dropped together
//! with their parameter. The volume column is translated to [`VolCmd`];
//! panning (`0xC0..=0xCF`) becomes `nibble * 4`, so `0xC8` is the centre
//! (32) and the far right is 60. Instrument 255 is read as "none".
//!
//! # Orders
//!
//! Every order of the file is kept, so order numbers match the file. An
//! entry naming a pattern the file does not have becomes [`ORDER_SKIP`]:
//! that is how libopenmpt plays it (FT2 itself would play 64 empty rows).
//!
//! # Instruments and samples
//!
//! All samples are appended to `Module::samples` in file order and each
//! instrument's keymap holds the resulting one-based sample numbers. As in
//! libopenmpt at most 32 samples are kept per instrument, and a sample
//! header is always 40 bytes whatever the instrument's "sample header
//! size" field says (FT2 ignores that field too, and files exist where it
//! is 0 or garbage).
//!
//! Envelopes are normalised the way libopenmpt does it: at most 12 points,
//! ticks never decreasing (with the missing-high-byte repair), the first
//! point at tick 0, and "enabled" only if there is at least one point.
//! Sustain and loop points that are switched off or lie outside the points
//! present are dropped, which is what FT2's replayer amounts to.
//!
//! Not supported: versions before 1.04 (different layout) and OggMod
//! (`.oxm`) Vorbis samples, which load as empty samples with a warning.

use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{
    AutoVibrato, Cell, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_NONE,
    NOTE_OFF, NewNoteAction, ORDER_SKIP, Pattern, Sample, VolCmd,
};

const SIGNATURE: &[u8] = b"Extended Module: ";
/// Added to a file note (1..=96) to get the unified note.
const NOTE_OFFSET: u8 = 12;
const FILE_NOTE_MAX: u8 = 96;
const FILE_KEY_OFF: u8 = 97;
/// The song header's size field counts from here.
const HEADER_SIZE_OFFSET: usize = 60;
const MAX_CHANNELS: usize = 127;
/// The order table is bytes, so no more can be reached.
const MAX_PATTERNS: usize = 256;
const MAX_ROWS: usize = 256;
/// Rows of a pattern whose header says 0.
const DEFAULT_ROWS: usize = 64;
/// Pattern cells hold the instrument in a byte, with 255 meaning none.
const MAX_INSTRUMENTS: usize = 255;
/// Keymaps hold the sample number in a byte.
const MAX_SAMPLES: usize = 255;
const MAX_SAMPLES_PER_INSTRUMENT: usize = 32;
const INSTRUMENT_HEADER_SIZE: usize = 263;
const SAMPLE_HEADER_SIZE: usize = 40;
const MAX_ENVELOPE_POINTS: usize = 12;
/// Frames of silence, over the whole module, that may be appended to
/// samples whose data the file lacks. Beyond it they are shortened instead,
/// so a small file cannot ask for gigabytes.
const PAD_BUDGET: usize = 1 << 22;

const SAMPLE_LOOP: u8 = 0x01;
const SAMPLE_PING_PONG: u8 = 0x02;
const SAMPLE_16BIT: u8 = 0x10;
const SAMPLE_STEREO: u8 = 0x20;
const SAMPLE_ADPCM: u8 = 0xAD;

const ENVELOPE_ENABLED: u8 = 0x01;
const ENVELOPE_SUSTAIN: u8 = 0x02;
const ENVELOPE_LOOP: u8 = 0x04;

/// Loads an XM file.
pub fn load(data: &[u8]) -> Result<Module> {
    let mut r = Reader::new(data);
    match r.bytes(SIGNATURE.len()) {
        Ok(signature) if signature == SIGNATURE => {}
        _ => return Err(LoadError::NotThisFormat),
    }

    let mut module = Module::new(Format::Xm);
    module.title = text(r.bytes(20)?);
    r.skip(1)?; // 0x1A
    module.tracker = text(r.bytes(20)?);
    let version = r.u16le()?;
    let header_size = r.u32le()? as usize;
    let song_length = r.u16le()? as usize;
    let restart = r.u16le()? as usize;
    let channels = r.u16le()? as usize;
    let pattern_count = r.u16le()? as usize;
    let instrument_count = r.u16le()? as usize;
    let flags = r.u16le()?;
    let speed = r.u16le()?;
    let tempo = r.u16le()?;

    if version < 0x0102 {
        return Err(LoadError::Unsupported("XM version older than 1.02"));
    }
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(LoadError::Invalid("XM channel count out of range"));
    }

    module.format_name = format!("FastTracker 2 v{}.{:02x}", version >> 8, version & 0xFF);
    if version > 0x0104 {
        module.warnings.push(format!("Unknown XM version {version:#06x}, read as 1.04."));
    }
    module.use_instruments = true;
    module.channels = channels;
    module.channel_settings = vec![ChannelSetting::default(); channels];
    module.linear_slides = flags & 1 != 0;
    module.global_volume = 128;
    module.mix_volume = 48;
    // As libopenmpt: zero keeps the default, and the tempo has a range.
    if speed != 0 {
        module.initial_speed = speed as u32;
    }
    if tempo != 0 {
        module.initial_tempo = (tempo as u32).clamp(32, 1000);
    }

    // The order table normally has 256 entries; a longer header may hold more.
    let table_len = song_length.min(header_size.saturating_sub(20).max(256));
    let table = r.bytes_lenient(table_len);
    if table.len() < song_length {
        module.warnings.push("The order list is cut short.".to_string());
    }
    seek_lenient(&mut r, HEADER_SIZE_OFFSET.saturating_add(header_size));

    // Before version 1.04 the file is laid out the other way round:
    // instruments first, then the patterns, then all the sample data.
    let old_layout = version < 0x0104;
    let mut deferred = Vec::new();
    if old_layout {
        read_instruments(&mut r, instrument_count, &mut module, Some(&mut deferred))?;
    }
    read_patterns(&mut r, pattern_count, channels, version, &mut module);
    if old_layout {
        read_deferred_samples(&mut r, deferred, &mut module);
    }

    module.orders = table
        .iter()
        .map(|&pattern| if (pattern as usize) < module.patterns.len() { pattern as u16 } else { ORDER_SKIP })
        .collect();
    if song_length == 0 {
        // FT2 plays pattern 0 when the header claims an empty song.
        module.orders.push(if module.patterns.is_empty() { ORDER_SKIP } else { 0 });
    }
    if module.orders.contains(&ORDER_SKIP) {
        module.warnings.push("The order list names patterns that do not exist; they are skipped.".to_string());
    }
    module.restart = if restart < module.orders.len() { restart } else { 0 };

    if !old_layout {
        read_instruments(&mut r, instrument_count, &mut module, None)?;
    }
    read_message(&mut r, &mut module);

    Ok(module)
}

/// A fixed-width name. Trackers pad these with spaces or NULs and some
/// leave NULs in the middle, so (as FT2 and libopenmpt do) a NUL is a
/// space rather than the end.
fn text(bytes: &[u8]) -> String {
    let spaced: Vec<u8> = bytes.iter().map(|&byte| if byte == 0 { b' ' } else { byte }).collect();
    decode_text(&spaced)
}

/// Moves to `pos`, or to the end of the file if that comes first.
fn seek_lenient(r: &mut Reader, pos: usize) {
    // Cannot fail: the target is within the file.
    let _ = r.seek(pos.min(r.len()));
}

fn read_patterns(r: &mut Reader, count: usize, channels: usize, version: u16, module: &mut Module) {
    let mut long_rows = false;
    for index in 0..count {
        let start = r.pos();
        // A header that is absurd or runs off the file ends the pattern
        // list, as in libopenmpt.
        let header_len = match r.u32le() {
            Ok(len) if len >= 8 && r.remaining() >= len as usize - 4 => len as usize,
            _ => {
                module
                    .warnings
                    .push(format!("Pattern {index} is missing or damaged; {} patterns lost.", count - index));
                break;
            }
        };
        let _packing = r.u8().unwrap_or(0);
        // Version 1.02 kept the row count, less one, in a single byte.
        let rows = if version == 0x0102 { r.u8().unwrap_or(0) as usize + 1 } else { r.u16le().unwrap_or(0) as usize };
        let packed_size = r.u16le().unwrap_or(0) as usize;
        seek_lenient(r, start.saturating_add(header_len));
        let packed = r.bytes_lenient(packed_size);

        if index >= MAX_PATTERNS {
            continue;
        }
        let rows = match rows {
            0 => DEFAULT_ROWS,
            rows if rows > MAX_ROWS => {
                long_rows = true;
                MAX_ROWS
            }
            rows => rows,
        };
        let mut cells = vec![Cell::default(); rows * channels];
        unpack_cells(packed, &mut cells);
        module.patterns.push(Pattern { rows, cells });
    }
    if count > MAX_PATTERNS {
        module.warnings.push(format!("{count} patterns; only the first {MAX_PATTERNS} are kept."));
    }
    if long_rows {
        module.warnings.push(format!("Patterns longer than {MAX_ROWS} rows are cut."));
    }
}

/// Unpacks pattern data into `cells`, stopping when either runs out.
fn unpack_cells(packed: &[u8], cells: &mut [Cell]) {
    let mut r = Reader::new(packed);
    for cell in cells {
        let Ok(first) = r.u8() else { break };
        // Fields the data ends before are read as zero.
        let mut field = |present: bool| if present { r.u8().unwrap_or(0) } else { 0 };
        let (note, mask) = if first & 0x80 != 0 { (field(first & 0x01 != 0), first) } else { (first, 0xFF) };
        let instrument = field(mask & 0x02 != 0);
        let volume = field(mask & 0x04 != 0);
        let effect = field(mask & 0x08 != 0);
        let param = field(mask & 0x10 != 0);

        cell.note = match note {
            1..=FILE_NOTE_MAX => note + NOTE_OFFSET,
            FILE_KEY_OFF => NOTE_OFF,
            _ => NOTE_NONE,
        };
        cell.instrument = if instrument == 0xFF { 0 } else { instrument };
        (cell.vol_cmd, cell.vol) = volume_column(volume);
        if effect <= 35 {
            cell.effect = effect;
            cell.param = param;
        }
    }
}

/// Translates a volume column byte.
fn volume_column(byte: u8) -> (VolCmd, u8) {
    let low = byte & 0x0F;
    match byte {
        0x10..=0x50 => (VolCmd::Volume, byte - 0x10),
        0x60..=0x6F => (VolCmd::SlideDown, low),
        0x70..=0x7F => (VolCmd::SlideUp, low),
        0x80..=0x8F => (VolCmd::FineDown, low),
        0x90..=0x9F => (VolCmd::FineUp, low),
        0xA0..=0xAF => (VolCmd::VibratoSpeed, low),
        0xB0..=0xBF => (VolCmd::VibratoDepth, low),
        // FT2 does not scale this symmetrically: 0..=60, centre 32.
        0xC0..=0xCF => (VolCmd::Panning, low * 4),
        0xD0..=0xDF => (VolCmd::PanSlideLeft, low),
        0xE0..=0xEF => (VolCmd::PanSlideRight, low),
        0xF0..=0xFF => (VolCmd::TonePorta, low),
        _ => (VolCmd::None, 0),
    }
}

/// A sample header as stored.
struct SampleHeader {
    /// In bytes, as are the loop fields.
    length: u32,
    loop_start: u32,
    loop_length: u32,
    volume: u8,
    finetune: i8,
    flags: u8,
    panning: u8,
    relative_note: i8,
    reserved: u8,
    name: String,
}

impl SampleHeader {
    fn read(r: &mut Reader) -> Result<SampleHeader> {
        Ok(SampleHeader {
            length: r.u32le()?,
            loop_start: r.u32le()?,
            loop_length: r.u32le()?,
            volume: r.u8()?,
            finetune: r.i8()?,
            flags: r.u8()?,
            panning: r.u8()?,
            relative_note: r.i8()?,
            reserved: r.u8()?,
            name: text(r.bytes(22)?),
        })
    }

    fn is_adpcm(&self) -> bool {
        self.reserved == SAMPLE_ADPCM && self.flags & (SAMPLE_16BIT | SAMPLE_STEREO) == 0
    }

    /// Bytes of sample data in the file.
    fn data_len(&self) -> usize {
        let length = self.length as usize;
        if self.is_adpcm() { 16 + length.div_ceil(2) } else { length }
    }
}

/// A sample whose data comes later in the file, after the patterns.
struct Deferred {
    header: SampleHeader,
    /// Index into the module's samples.
    slot: usize,
    vibrato: AutoVibrato,
}

/// Reads the sample data an old-layout file keeps after its patterns.
fn read_deferred_samples(r: &mut Reader, deferred: Vec<Deferred>, module: &mut Module) {
    let mut pad_budget = PAD_BUDGET;
    let mut truncated = false;
    for Deferred { header, slot, vibrato } in deferred {
        let data_len = header.data_len();
        let stored = r.bytes_lenient(data_len);
        truncated |= stored.len() < data_len;
        if slot < module.samples.len() {
            let sample = convert_sample(&header, stored, vibrato, slot + 1, &mut pad_budget, &mut module.warnings);
            module.samples[slot] = sample;
        }
    }
    if truncated {
        module.warnings.push("The file is cut short; some samples are missing or incomplete.".to_string());
    }
}

fn read_instruments(
    r: &mut Reader,
    count: usize,
    module: &mut Module,
    mut deferred: Option<&mut Vec<Deferred>>,
) -> Result<()> {
    if count > MAX_INSTRUMENTS {
        module.warnings.push(format!("{count} instruments; only the first {MAX_INSTRUMENTS} are kept."));
    }
    let mut pad_budget = PAD_BUDGET;
    let mut truncated = false;
    let mut dropped_samples = false;
    let mut odd_header_size = false;

    for _ in 0..count.min(MAX_INSTRUMENTS) {
        let mut instrument =
            Instrument { new_note_action: NewNoteAction::Cut, global_volume: 128, ..Instrument::default() };
        if r.remaining() < 4 {
            // The file ends early: the remaining instruments are empty.
            truncated = true;
            module.instruments.push(instrument);
            continue;
        }

        // The header may be shorter than the full structure (what is
        // missing reads as zero) or longer (the excess is skipped).
        let start = r.pos();
        let size = match r.u32le()? as usize {
            0 => INSTRUMENT_HEADER_SIZE,
            size => size,
        };
        let mut header = [0u8; INSTRUMENT_HEADER_SIZE];
        let stored = r.at(start)?.bytes_lenient(size.min(INSTRUMENT_HEADER_SIZE));
        header[..stored.len()].copy_from_slice(stored);
        truncated |= r.remaining() < size.saturating_sub(4);
        seek_lenient(r, start.saturating_add(size));

        let mut h = Reader::new(&header);
        h.skip(4)?;
        instrument.name = text(h.bytes(22)?);
        let _kind = h.u8()?;
        let sample_count = h.u16le()? as usize;
        if sample_count == 0 {
            module.instruments.push(instrument);
            continue;
        }

        // Not used to step over the sample headers: see the module notes.
        let sample_header_size = h.u32le()? as usize;
        odd_header_size |= sample_header_size != 0 && sample_header_size != SAMPLE_HEADER_SIZE;
        let sample_map = h.bytes(96)?;
        let volume_points = h.bytes(48)?;
        let panning_points = h.bytes(48)?;
        let volume_count = h.u8()?;
        let panning_count = h.u8()?;
        let volume_sustain = h.u8()?;
        let volume_loop = (h.u8()?, h.u8()?);
        let panning_sustain = h.u8()?;
        let panning_loop = (h.u8()?, h.u8()?);
        let volume_flags = h.u8()?;
        let panning_flags = h.u8()?;
        let vibrato = AutoVibrato { waveform: h.u8()?, sweep: h.u8()?, depth: h.u8()?, rate: h.u8()? };
        let fadeout = h.u16le()?;

        instrument.volume_envelope = envelope(volume_points, volume_count, volume_flags, volume_sustain, volume_loop);
        instrument.panning_envelope =
            envelope(panning_points, panning_count, panning_flags, panning_sustain, panning_loop);
        instrument.fadeout = fadeout as u32 * 2;

        // The sample headers, then every sample's data. Samples beyond
        // what is kept are still stepped over.
        let first_sample = module.samples.len();
        let mut data_lens: Vec<usize> = Vec::new();
        let mut kept: Vec<SampleHeader> = Vec::new();
        for index in 0..sample_count {
            if r.remaining() < SAMPLE_HEADER_SIZE {
                truncated = true;
                break;
            }
            let sample = SampleHeader::read(r)?;
            data_lens.push(sample.data_len());
            if index < MAX_SAMPLES_PER_INSTRUMENT && first_sample + kept.len() < MAX_SAMPLES {
                kept.push(sample);
            } else {
                dropped_samples = true;
            }
        }
        let kept_count = kept.len();
        if let Some(deferred) = deferred.as_deref_mut() {
            // The data comes after the patterns: hold a place for it.
            // (Samples dropped for want of room are few enough to ignore:
            // their data would shift what follows, as it does in FT2.)
            for header in kept {
                deferred.push(Deferred { header, slot: module.samples.len(), vibrato });
                module.samples.push(Sample::default());
            }
        } else {
            for (index, data_len) in data_lens.into_iter().enumerate() {
                let stored = r.bytes_lenient(data_len);
                truncated |= stored.len() < data_len;
                if let Some(header) = kept.get(index) {
                    let number = module.samples.len() + 1;
                    let sample =
                        convert_sample(header, stored, vibrato, number, &mut pad_budget, &mut module.warnings);
                    module.samples.push(sample);
                }
            }
        }

        // File note `key + 1` is unified note `key + 1 + NOTE_OFFSET`.
        for (key, &sample) in sample_map.iter().enumerate() {
            if (sample as usize) < kept_count {
                let global = (first_sample + sample as usize + 1) as u8;
                if let Some(entry) = instrument.keymap.get_mut(key + NOTE_OFFSET as usize) {
                    entry.1 = global;
                }
            }
        }
        module.instruments.push(instrument);
    }

    if truncated {
        module
            .warnings
            .push("The file is cut short; some instruments or samples are missing or incomplete.".to_string());
    }
    if odd_header_size {
        module.warnings.push("Unusual sample header size ignored; sample headers are read as 40 bytes.".to_string());
    }
    if dropped_samples {
        module.warnings.push(format!(
            "Too many samples; at most {MAX_SAMPLES_PER_INSTRUMENT} per instrument and {MAX_SAMPLES} in all are kept."
        ));
    }
    Ok(())
}

/// Builds an envelope from 12 stored `(tick, value)` word pairs.
fn envelope(stored: &[u8], count: u8, flags: u8, sustain: u8, (loop_start, loop_end): (u8, u8)) -> Envelope {
    let mut r = Reader::new(stored);
    let mut points: Vec<EnvelopePoint> = Vec::new();
    for _ in 0..(count as usize).min(MAX_ENVELOPE_POINTS) {
        let (Ok(mut tick), Ok(value)) = (r.u16le(), r.u16le()) else { break };
        if let Some(previous) = points.last().map(|point| point.tick) {
            if tick < previous && tick & 0xFF00 == 0 {
                // Some programs saved only the low byte of the position.
                tick |= previous & 0xFF00;
                if tick < previous {
                    tick = tick.saturating_add(0x100);
                }
            }
            tick = tick.max(previous);
        } else {
            tick = 0;
        }
        points.push(EnvelopePoint { tick, value: value.min(64) as u8 });
    }

    let present = |index: u8| (index as usize) < points.len();
    let sustain = (flags & ENVELOPE_SUSTAIN != 0 && present(sustain)).then_some((sustain, sustain));
    let loop_ =
        (flags & ENVELOPE_LOOP != 0 && loop_start <= loop_end && present(loop_end)).then_some((loop_start, loop_end));
    Envelope {
        enabled: flags & ENVELOPE_ENABLED != 0 && !points.is_empty(),
        carry: false,
        filter: false,
        points,
        loop_,
        sustain,
    }
}

fn convert_sample(
    header: &SampleHeader,
    stored: &[u8],
    vibrato: AutoVibrato,
    number: usize,
    pad_budget: &mut usize,
    warnings: &mut Vec<String>,
) -> Sample {
    let bits16 = header.flags & SAMPLE_16BIT != 0;
    let stereo = header.flags & SAMPLE_STEREO != 0;
    // Lengths and loop points are in bytes: halve for 16 bits and for stereo.
    let shift = bits16 as u32 + stereo as u32;
    let frames = (header.length >> shift) as usize;

    let (data, right) = if header.is_adpcm() {
        decode_pcm(&unpack_adpcm(stored, frames), frames, false, false, pad_budget)
    } else if is_ogg(stored) {
        warnings.push(format!("Sample {number} is Ogg Vorbis-packed, which is not supported; it is silent."));
        (Vec::new(), Vec::new())
    } else {
        decode_pcm(stored, frames, bits16, stereo, pad_budget)
    };

    let loop_start = header.loop_start >> shift;
    let loop_end = (header.loop_start.saturating_add(header.loop_length) >> shift).min(data.len() as u32);
    let kind = if header.flags & SAMPLE_PING_PONG != 0 {
        LoopKind::PingPong
    } else if header.flags & SAMPLE_LOOP != 0 {
        LoopKind::Forward
    } else {
        LoopKind::None
    };
    let loop_ = if kind != LoopKind::None && loop_start < loop_end {
        Loop { kind, start: loop_start, end: loop_end }
    } else {
        Loop::default()
    };

    let pitch = (header.relative_note as f64 * 128.0 + header.finetune as f64) / 1536.0;
    Sample {
        name: header.name.clone(),
        filename: String::new(),
        data,
        right,
        loop_,
        sustain: Loop::default(),
        c5_speed: (8363.0 * pitch.exp2()).round() as u32,
        relative_note: header.relative_note,
        finetune: header.finetune,
        volume: header.volume.min(64),
        global_volume: 64,
        panning: Some(header.panning),
        vibrato,
    }
}

/// OggMod stores a length and then an Ogg stream where the PCM would be.
fn is_ogg(stored: &[u8]) -> bool {
    stored.get(4..10).is_some_and(|page| page[..5] == *b"OggS\0" && page[5] & !0x07 == 0)
}

/// ModPlug's 4-bit ADPCM: a table of sixteen deltas, then two of them to a
/// byte, low nibble first. Unpacked to the 8-bit deltas XM stores; as many
/// as there are, up to `frames`.
fn unpack_adpcm(stored: &[u8], frames: usize) -> Vec<u8> {
    let Some((table, packed)) = stored.split_at_checked(16) else { return Vec::new() };
    packed.iter().flat_map(|&byte| [table[(byte & 15) as usize], table[(byte >> 4) as usize]]).take(frames).collect()
}

/// Decodes delta-coded PCM of `frames` frames, of which `stored` may hold
/// only the beginning, into the left (or only) channel and the right one
/// (empty for mono). The missing tail is silence while `pad_budget` lasts;
/// after that the sample is shortened to what is there.
fn decode_pcm(
    stored: &[u8],
    frames: usize,
    bits16: bool,
    stereo: bool,
    pad_budget: &mut usize,
) -> (Vec<i16>, Vec<i16>) {
    let width = if bits16 { 2 } else { 1 };
    let mono = Pcm { bits16, delta: true, ..Pcm::default() };
    // Stereo is the whole left channel, then the whole right one.
    let left_bytes = frames.saturating_mul(width);
    let present = if stereo {
        // A frame is present once its right half is.
        stored.len().saturating_sub(left_bytes) / width
    } else {
        stored.len() / width
    }
    .min(frames);
    let padding = (frames - present).min(*pad_budget);
    *pad_budget -= padding;
    let kept = present + padding;

    if !stereo {
        mono.decode(stored, kept)
    } else {
        // Each channel is its own delta stream, the right one starting
        // where the full left channel ends.
        let left = mono.decode(stored, kept).0;
        let right = mono.decode(stored.get(left_bytes..).unwrap_or(&[]), kept).0;
        (left, right)
    }
}

/// ModPlug Tracker and OpenMPT append the song message after the last
/// sample as a `text` chunk with CR line ends.
fn read_message(r: &mut Reader, module: &mut Module) {
    let mut chunk = *r;
    if chunk.bytes(4) != Ok(b"text".as_slice()) {
        return;
    }
    let Ok(len) = chunk.u32le() else { return };
    let message = chunk.bytes_lenient(len as usize);
    let lines: Vec<String> = message.split(|&byte| byte == b'\r').map(text).collect();
    module.message = lines.join("\n").trim_end().to_string();
    *r = chunk;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::ORDER_END;

    /// A sample to put in a test file: header fields and raw data bytes.
    struct TestSample {
        name: &'static str,
        data: Vec<u8>,
        /// Overrides the length field (otherwise the data's size).
        length: Option<u32>,
        loop_start: u32,
        loop_length: u32,
        volume: u8,
        finetune: i8,
        flags: u8,
        panning: u8,
        relative_note: i8,
        reserved: u8,
    }

    impl TestSample {
        fn new(name: &'static str, flags: u8, data: &[u8]) -> TestSample {
            TestSample {
                name,
                data: data.to_vec(),
                length: None,
                loop_start: 0,
                loop_length: 0,
                volume: 64,
                finetune: 0,
                flags,
                panning: 128,
                relative_note: 0,
                reserved: 0,
            }
        }

        fn looped(mut self, start: u32, length: u32) -> TestSample {
            self.loop_start = start;
            self.loop_length = length;
            self
        }

        fn header(&self) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend(self.length.unwrap_or(self.data.len() as u32).to_le_bytes());
            out.extend(self.loop_start.to_le_bytes());
            out.extend(self.loop_length.to_le_bytes());
            out.extend([self.volume, self.finetune as u8, self.flags, self.panning, self.relative_note as u8]);
            out.push(self.reserved);
            out.extend(padded(self.name, 22));
            assert_eq!(out.len(), SAMPLE_HEADER_SIZE);
            out
        }
    }

    /// The envelope part of a test instrument.
    #[derive(Clone, Copy, Default)]
    struct TestEnvelope {
        points: &'static [(u16, u16)],
        count: u8,
        sustain: u8,
        loop_start: u8,
        loop_end: u8,
        flags: u8,
    }

    impl TestEnvelope {
        fn points(&self) -> Vec<u8> {
            let mut out: Vec<u8> = self
                .points
                .iter()
                .flat_map(|(tick, value)| [tick.to_le_bytes(), value.to_le_bytes()])
                .flatten()
                .collect();
            out.resize(48, 0);
            out
        }
    }

    fn padded(text: &str, width: usize) -> Vec<u8> {
        let mut out = text.as_bytes().to_vec();
        out.resize(width, 0);
        out
    }

    fn instrument(
        name: &str,
        map: &[u8; 96],
        volume: TestEnvelope,
        panning: TestEnvelope,
        samples: &[TestSample],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        if samples.is_empty() {
            // FT2 writes short headers for instruments without samples.
            out.extend(29u32.to_le_bytes());
            out.extend(padded(name, 22));
            out.extend([0, 0, 0]);
            return out;
        }
        out.extend((INSTRUMENT_HEADER_SIZE as u32).to_le_bytes());
        out.extend(padded(name, 22));
        out.push(0);
        out.extend((samples.len() as u16).to_le_bytes());
        out.extend((SAMPLE_HEADER_SIZE as u32).to_le_bytes());
        out.extend(map);
        out.extend(volume.points());
        out.extend(panning.points());
        out.extend([volume.count, panning.count]);
        out.extend([volume.sustain, volume.loop_start, volume.loop_end]);
        out.extend([panning.sustain, panning.loop_start, panning.loop_end]);
        out.extend([volume.flags, panning.flags]);
        out.extend([1, 2, 3, 4]); // auto-vibrato type, sweep, depth, rate
        out.extend(0x0400u16.to_le_bytes()); // fade-out
        out.resize(INSTRUMENT_HEADER_SIZE, 0);
        for sample in samples {
            out.extend(sample.header());
        }
        for sample in samples {
            out.extend(&sample.data);
        }
        out
    }

    fn pattern(rows: u16, packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(9u32.to_le_bytes());
        out.push(0);
        out.extend(rows.to_le_bytes());
        out.extend((packed.len() as u16).to_le_bytes());
        out.extend(packed);
        out
    }

    fn song(
        version: u16,
        channels: u16,
        orders: &[u8],
        restart: u16,
        patterns: &[Vec<u8>],
        instruments: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        out.extend(b"Test song\0with junk "); // 20 bytes, NUL inside
        out.push(0x1A);
        out.extend(b"FastTracker v2.00   ");
        out.extend(version.to_le_bytes());
        out.extend(276u32.to_le_bytes());
        for word in [orders.len() as u16, restart, channels, patterns.len() as u16, instruments.len() as u16, 1, 3, 150]
        {
            out.extend(word.to_le_bytes());
        }
        let mut table = orders.to_vec();
        table.resize(256, 0);
        out.extend(table);
        assert_eq!(out.len(), 336);
        for part in patterns.iter().chain(instruments) {
            out.extend(part);
        }
        out
    }

    const VOLUME_ENVELOPE: TestEnvelope = TestEnvelope {
        // The fourth point is beyond the count; the 300 is above the range.
        points: &[(0, 64), (10, 300), (20, 0), (30, 50)],
        count: 3,
        sustain: 1,
        loop_start: 0,
        loop_end: 2,
        flags: ENVELOPE_ENABLED | ENVELOPE_SUSTAIN | ENVELOPE_LOOP,
    };
    const PANNING_ENVELOPE: TestEnvelope = TestEnvelope {
        points: &[(0, 32), (8, 16)],
        count: 2,
        sustain: 5,    // not a point
        loop_start: 1, // backwards
        loop_end: 0,
        flags: ENVELOPE_ENABLED | ENVELOPE_SUSTAIN | ENVELOPE_LOOP,
    };

    /// A small song using most of the format.
    fn demo() -> Vec<u8> {
        let patterns = [
            pattern(
                2,
                &[
                    49, 1, 0x30, 0x0A, 0x12, // every field, unpacked
                    0x83, 97, 2, // note and instrument: key-off
                    0x9C, 0xC8, 36, 5,    // volume column, an effect out of range
                    0x80, // nothing
                ],
            ),
            pattern(3, &[]),
            // The data ends inside the second cell and leaves the rest empty.
            pattern(0, &[0x8B, 96, 0xFF, 0x0D, 0x98, 0x0F]),
        ];
        let mut map = [0u8; 96];
        map[48..].fill(1);
        map[95] = 2; // no such sample
        let mut eight = TestSample::new("eight", SAMPLE_PING_PONG, &[1, 1, 1, 0xFD, 0, 2]).looped(1, 4);
        eight.volume = 48;
        eight.finetune = -16;
        eight.panning = 200;
        eight.relative_note = 12;
        let sixteen =
            TestSample::new("sixteen", SAMPLE_16BIT | SAMPLE_LOOP, &[0x00, 0x01, 0x00, 0x01, 0x00, 0xFF, 0x00, 0x80])
                .looped(2, 4);
        // Stereo: left 10, 10; right 20, 18. Both loop bits mean ping-pong.
        let stereo =
            TestSample::new("stereo", SAMPLE_STEREO | SAMPLE_LOOP | SAMPLE_PING_PONG, &[10, 0, 20, 0xFE]).looped(0, 4);
        // ADPCM: deltas 0, 1, -2, 3 by the table, then the nibbles 1, 1, 2, 3.
        let mut table = [0u8; 18];
        table[..4].copy_from_slice(&[0, 1, 0xFE, 3]);
        table[16..].copy_from_slice(&[0x11, 0x32]);
        let mut adpcm = TestSample::new("adpcm", 0, &table);
        adpcm.length = Some(4);
        adpcm.reserved = SAMPLE_ADPCM;
        let mut loud = TestSample::new("after", SAMPLE_LOOP, &[5, 1, 1]).looped(1, 100);
        loud.volume = 200;
        let instruments = [
            instrument("lead", &map, VOLUME_ENVELOPE, PANNING_ENVELOPE, &[eight, sixteen]),
            instrument("empty", &[0; 96], TestEnvelope::default(), TestEnvelope::default(), &[]),
            instrument("odd", &[2; 96], TestEnvelope::default(), TestEnvelope::default(), &[stereo, adpcm, loud]),
        ];
        song(0x0104, 2, &[0, 1, 7, 2], 1, &patterns, &instruments)
    }

    /// What every loaded module must satisfy, whatever the file.
    fn check(module: &Module) {
        assert_eq!(module.format, Format::Xm);
        assert!(module.use_instruments);
        assert!((1..=MAX_CHANNELS).contains(&module.channels));
        assert_eq!(module.channel_settings.len(), module.channels);
        assert!(module.patterns.len() <= MAX_PATTERNS);
        for pattern in &module.patterns {
            assert!((1..=MAX_ROWS).contains(&pattern.rows));
            assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
            for cell in &pattern.cells {
                assert!(cell.note == NOTE_NONE || cell.note == NOTE_OFF || (13..=108).contains(&cell.note));
                assert!(cell.effect <= 35);
                assert!(cell.vol <= 64);
            }
        }
        assert!(module.orders.iter().all(|&order| order == ORDER_SKIP || (order as usize) < module.patterns.len()));
        assert!(module.restart == 0 || module.restart < module.orders.len());
        assert!(module.initial_speed >= 1 && (32..=1000).contains(&module.initial_tempo));
        assert!(module.instruments.len() <= MAX_INSTRUMENTS && module.samples.len() <= MAX_SAMPLES);
        for instrument in &module.instruments {
            assert_eq!(instrument.keymap.len(), 120);
            for (index, &(note, sample)) in instrument.keymap.iter().enumerate() {
                assert_eq!(note as usize, index + 1);
                assert!(sample as usize <= module.samples.len());
            }
            for envelope in [&instrument.volume_envelope, &instrument.panning_envelope] {
                assert!(envelope.points.len() <= MAX_ENVELOPE_POINTS);
                assert!(envelope.points.windows(2).all(|pair| pair[0].tick <= pair[1].tick));
                assert!(envelope.points.iter().all(|point| point.value <= 64));
                assert!(!envelope.enabled || !envelope.points.is_empty());
                for (first, last) in envelope.sustain.iter().chain(&envelope.loop_) {
                    assert!(first <= last && (*last as usize) < envelope.points.len());
                }
            }
        }
        for sample in &module.samples {
            assert!(sample.volume <= 64);
            assert!(sample.loop_.end as usize <= sample.data.len());
            assert_eq!(sample.loop_.is_active(), sample.loop_.kind != LoopKind::None);
        }
    }

    #[test]
    fn header_and_orders() {
        let module = load(&demo()).unwrap();
        check(&module);
        assert_eq!(module.title, "Test song with junk");
        assert_eq!(module.tracker, "FastTracker v2.00");
        assert_eq!(module.format_name, "FastTracker 2 v1.04");
        assert_eq!(module.channels, 2);
        assert!(module.linear_slides);
        assert_eq!((module.initial_speed, module.initial_tempo), (3, 150));
        assert_eq!((module.global_volume, module.mix_volume), (128, 48));
        // Order 2 names pattern 7, which the file does not have.
        assert_eq!(module.orders, vec![0, 1, ORDER_SKIP, 2]);
        assert!(!module.orders.contains(&ORDER_END));
        assert_eq!(module.restart, 1);
        assert_eq!(module.channel_settings, vec![ChannelSetting::default(); 2]);
        assert_eq!(module.warnings.len(), 1, "{:?}", module.warnings); // the order
    }

    #[test]
    fn pattern_unpacking() {
        let module = load(&demo()).unwrap();
        let rows: Vec<usize> = module.patterns.iter().map(|pattern| pattern.rows).collect();
        assert_eq!(rows, vec![2, 3, 64]);

        let cell = |pattern, row, channel| *module.cell(pattern, row, channel).unwrap();
        assert_eq!(
            cell(0, 0, 0),
            Cell { note: 61, instrument: 1, vol_cmd: VolCmd::Volume, vol: 32, effect: 10, param: 0x12 }
        );
        assert_eq!(cell(0, 0, 1), Cell { note: NOTE_OFF, instrument: 2, ..Cell::default() });
        assert_eq!(cell(0, 1, 0), Cell { vol_cmd: VolCmd::Panning, vol: 32, ..Cell::default() });
        assert!(cell(0, 1, 1).is_empty());
        assert!(module.patterns[1].cells.iter().all(Cell::is_empty));
        // File note 96 is the highest; instrument 255 is none; the
        // parameter was not stored.
        assert_eq!(cell(2, 0, 0), Cell { note: 108, effect: 13, ..Cell::default() });
        // Effect present, parameter cut off by the end of the data.
        assert_eq!(cell(2, 0, 1), Cell { effect: 15, ..Cell::default() });
        assert!(module.patterns[2].cells[2..].iter().all(Cell::is_empty));
    }

    #[test]
    fn volume_column_translation() {
        assert_eq!(volume_column(0x00), (VolCmd::None, 0));
        assert_eq!(volume_column(0x0F), (VolCmd::None, 0));
        assert_eq!(volume_column(0x10), (VolCmd::Volume, 0));
        assert_eq!(volume_column(0x50), (VolCmd::Volume, 64));
        assert_eq!(volume_column(0x51), (VolCmd::None, 0));
        assert_eq!(volume_column(0x5F), (VolCmd::None, 0));
        assert_eq!(volume_column(0x63), (VolCmd::SlideDown, 3));
        assert_eq!(volume_column(0x7F), (VolCmd::SlideUp, 15));
        assert_eq!(volume_column(0x81), (VolCmd::FineDown, 1));
        assert_eq!(volume_column(0x92), (VolCmd::FineUp, 2));
        assert_eq!(volume_column(0xA4), (VolCmd::VibratoSpeed, 4));
        assert_eq!(volume_column(0xB5), (VolCmd::VibratoDepth, 5));
        assert_eq!(volume_column(0xC0), (VolCmd::Panning, 0));
        assert_eq!(volume_column(0xCF), (VolCmd::Panning, 60));
        assert_eq!(volume_column(0xD6), (VolCmd::PanSlideLeft, 6));
        assert_eq!(volume_column(0xE7), (VolCmd::PanSlideRight, 7));
        assert_eq!(volume_column(0xF8), (VolCmd::TonePorta, 8));
    }

    #[test]
    fn instruments_and_envelopes() {
        let module = load(&demo()).unwrap();
        let names: Vec<&str> = module.instruments.iter().map(|instrument| instrument.name.as_str()).collect();
        assert_eq!(names, vec!["lead", "empty", "odd"]);

        let lead = &module.instruments[0];
        assert_eq!(lead.fadeout, 0x800);
        assert_eq!(lead.global_volume, 128);
        assert_eq!(lead.new_note_action, NewNoteAction::Cut);
        let point = |tick, value| EnvelopePoint { tick, value };
        assert!(lead.volume_envelope.enabled);
        assert_eq!(lead.volume_envelope.points, vec![point(0, 64), point(10, 64), point(20, 0)]);
        assert_eq!(lead.volume_envelope.sustain, Some((1, 1)));
        assert_eq!(lead.volume_envelope.loop_, Some((0, 2)));
        assert!(lead.panning_envelope.enabled);
        assert_eq!(lead.panning_envelope.points, vec![point(0, 32), point(8, 16)]);
        assert_eq!(lead.panning_envelope.sustain, None);
        assert_eq!(lead.panning_envelope.loop_, None);
        assert!(lead.pitch_envelope.points.is_empty() && !lead.pitch_envelope.enabled);

        // File notes 1..=48 use the first sample and 49..=95 the second;
        // they sit twelve higher in the keymap.
        for (index, &(note, sample)) in lead.keymap.iter().enumerate() {
            assert_eq!(note as usize, index + 1);
            let expected = match index + 1 {
                13..=60 => 1,
                61..=107 => 2,
                _ => 0, // outside the file's range, or mapped to a missing sample
            };
            assert_eq!(sample, expected, "note {}", index + 1);
        }

        let empty = &module.instruments[1];
        assert!(empty.keymap.iter().all(|&(_, sample)| sample == 0));
        assert!(!empty.volume_envelope.enabled && empty.volume_envelope.points.is_empty());

        // The third instrument's samples follow the first's in the list.
        let odd = &module.instruments[2];
        assert!(!odd.volume_envelope.enabled);
        assert_eq!(odd.keymap[11], (12, 0));
        assert_eq!(odd.keymap[12], (13, 5));
        assert_eq!(odd.keymap[107], (108, 5));
        assert_eq!(odd.keymap[108], (109, 0));
    }

    #[test]
    fn samples() {
        let module = load(&demo()).unwrap();
        let names: Vec<&str> = module.samples.iter().map(|sample| sample.name.as_str()).collect();
        assert_eq!(names, vec!["eight", "sixteen", "stereo", "adpcm", "after"]);

        // 8-bit deltas 1, 1, 1, -3, 0, 2.
        let eight = &module.samples[0];
        assert_eq!(eight.data, vec![0x100, 0x200, 0x300, 0, 0, 0x200]);
        assert_eq!(eight.loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 5 });
        assert_eq!((eight.volume, eight.global_volume, eight.panning), (48, 64, Some(200)));
        assert_eq!((eight.relative_note, eight.finetune), (12, -16));
        // An octave up, an eighth of a semitone down.
        assert_eq!(eight.c5_speed, (16726.0 * 2f64.powf(-16.0 / 1536.0)).round() as u32);
        assert_eq!(eight.vibrato, AutoVibrato { waveform: 1, sweep: 2, depth: 3, rate: 4 });
        assert!(!eight.sustain.is_active());

        // 16-bit deltas 256, 256, -256, -32768; loop bytes 2..6 are frames 1..3.
        let sixteen = &module.samples[1];
        assert_eq!(sixteen.data, vec![256, 512, 256, -32512]);
        assert_eq!(sixteen.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 3 });
        assert_eq!(sixteen.c5_speed, 8363);
        assert_eq!(sixteen.vibrato, eight.vibrato);

        let stereo = &module.samples[2];
        assert_eq!(stereo.data, vec![10 << 8, 10 << 8]);
        assert_eq!(stereo.right, vec![20 << 8, 18 << 8]);
        assert_eq!(stereo.loop_, Loop { kind: LoopKind::PingPong, start: 0, end: 2 });
        assert_eq!(stereo.vibrato, eight.vibrato); // the test instruments all share one

        let adpcm = &module.samples[3];
        assert_eq!(adpcm.data, vec![1 << 8, 2 << 8, 0, 3 << 8]);
        assert!(!adpcm.loop_.is_active());

        // Found after the packed sample's 18 bytes; the loop is cut to
        // the data and the volume to 64.
        let after = &module.samples[4];
        assert_eq!(after.data, vec![0x500, 0x600, 0x700]);
        assert_eq!(after.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 3 });
        assert_eq!(after.volume, 64);
    }

    #[test]
    fn song_message() {
        let mut file = demo();
        file.extend(b"text");
        file.extend(9u32.to_le_bytes());
        file.extend(b"one\rtwo\r\0");
        assert_eq!(load(&file).unwrap().message, "one\ntwo");
        assert_eq!(load(&demo()).unwrap().message, "");
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(&[]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"Extended Module").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(
            load(b"extended module: lower case signature, padded out well past the header").unwrap_err(),
            LoadError::NotThisFormat
        );
        assert_eq!(load(&[0xFF; 4096]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"Extended Module: short").unwrap_err(), LoadError::Truncated);

        let old = song(0x0101, 2, &[0], 0, &[], &[]);
        assert_eq!(old.len(), 336);
        assert_eq!(load(&old).unwrap_err(), LoadError::Unsupported("XM version older than 1.02"));
        for channels in [0, 128, 0xFFFF] {
            assert!(matches!(load(&song(0x0104, channels, &[0], 0, &[], &[])), Err(LoadError::Invalid(_))));
        }
    }

    #[test]
    fn empty_song() {
        // No orders, patterns or instruments: FT2 would play pattern 0.
        let module = load(&song(0x0104, 4, &[], 0, &[], &[])).unwrap();
        check(&module);
        assert_eq!(module.orders, vec![ORDER_SKIP]);
        assert!(module.patterns.is_empty() && module.instruments.is_empty() && module.samples.is_empty());
        let module = load(&song(0x0104, 4, &[], 5, &[pattern(1, &[])], &[])).unwrap();
        assert_eq!((module.orders.clone(), module.restart), (vec![0], 0));
    }

    #[test]
    fn truncated_at_every_length() {
        let file = demo();
        let whole = load(&file).unwrap();
        for len in 0..file.len() {
            match load(&file[..len]) {
                Ok(module) => {
                    assert!(len >= 80, "loaded from {len} bytes");
                    check(&module);
                    // What the header promises is there, if empty.
                    assert_eq!(module.instruments.len(), whole.instruments.len());
                    assert!(module.patterns.len() <= whole.patterns.len());
                    assert!(module.samples.len() <= whole.samples.len());
                    let warned =
                        module.warnings.iter().any(|warning| warning.contains("cut") || warning.contains("missing"));
                    assert!(warned, "no warning at {len} bytes: {:?}", module.warnings);
                }
                Err(LoadError::NotThisFormat) => assert!(len < SIGNATURE.len()),
                Err(error) => {
                    assert_eq!(error, LoadError::Truncated);
                    assert!((SIGNATURE.len()..80).contains(&len));
                }
            }
        }
    }

    #[test]
    fn missing_sample_data_is_silence() {
        let file = demo();
        // Drop the last sample's last two bytes.
        let module = load(&file[..file.len() - 2]).unwrap();
        check(&module);
        let after = &module.samples[4];
        assert_eq!(after.data, vec![0x500, 0, 0]);
        assert_eq!(after.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 3 });
        assert!(module.warnings.iter().any(|warning| warning.contains("cut short")));
    }

    #[test]
    fn absurd_sample_lengths_do_not_allocate() {
        // Three samples claiming 4 GiB each, with a few bytes between them.
        let mut samples = Vec::new();
        for flags in [0, SAMPLE_16BIT, SAMPLE_STEREO | SAMPLE_16BIT] {
            let mut sample = TestSample::new("huge", flags | SAMPLE_LOOP, &[]).looped(0, u32::MAX);
            sample.length = Some(u32::MAX);
            samples.push(sample);
        }
        let mut file = song(
            0x0104,
            1,
            &[0],
            0,
            &[pattern(1, &[])],
            &[instrument("huge", &[0; 96], TestEnvelope::default(), TestEnvelope::default(), &samples)],
        );
        file.extend([1, 1, 1, 1]);
        let module = load(&file).unwrap();
        check(&module);
        let lengths: Vec<usize> = module.samples.iter().map(|sample| sample.data.len()).collect();
        // The first takes its four frames and all the padding allowed.
        assert_eq!(lengths, vec![4 + PAD_BUDGET, 0, 0]);
        assert_eq!(module.samples[0].data[..5], [0x100, 0x200, 0x300, 0x400, 0]);
        assert_eq!(module.samples[0].loop_.end as usize, 4 + PAD_BUDGET);
        assert!(!module.samples[1].loop_.is_active());
    }

    #[test]
    fn counts_are_capped() {
        // A header promising far more than the file holds.
        let mut file = song(0x0104, MAX_CHANNELS as u16, &[0, 1], 0, &[], &[]);
        file[70..72].copy_from_slice(&0xFFFFu16.to_le_bytes()); // patterns
        file[72..74].copy_from_slice(&0xFFFFu16.to_le_bytes()); // instruments
        // 300 empty patterns of 256 rows, then nothing.
        for _ in 0..300 {
            file.extend(pattern(256, &[]));
        }
        let module = load(&file).unwrap();
        check(&module);
        assert_eq!(module.patterns.len(), MAX_PATTERNS);
        assert_eq!(module.instruments.len(), MAX_INSTRUMENTS);
        assert!(module.samples.is_empty());
        assert_eq!(module.orders, vec![0, 1]);
    }

    #[test]
    fn many_samples_per_instrument() {
        // 40 one-byte samples: libopenmpt keeps 32 and so do we, and the
        // next instrument's sample is still found.
        let samples: Vec<TestSample> = (0..40).map(|index| TestSample::new("s", 0, &[index])).collect();
        let mut map = [0u8; 96];
        map[0] = 31;
        map[1] = 32;
        let file = song(
            0x0104,
            1,
            &[0],
            0,
            &[pattern(1, &[])],
            &[
                instrument("many", &map, TestEnvelope::default(), TestEnvelope::default(), &samples),
                instrument(
                    "next",
                    &[0; 96],
                    TestEnvelope::default(),
                    TestEnvelope::default(),
                    &[TestSample::new("n", 0, &[0x7F])],
                ),
            ],
        );
        let module = load(&file).unwrap();
        check(&module);
        assert_eq!(module.samples.len(), 33);
        assert_eq!(module.samples[31].data, vec![31 << 8]);
        assert_eq!(module.samples[32].data, vec![0x7F00]);
        assert_eq!(module.instruments[0].keymap[12], (13, 32));
        assert_eq!(module.instruments[0].keymap[13], (14, 0));
        assert_eq!(module.instruments[1].keymap[12], (13, 33));
    }

    #[test]
    fn envelope_repairs() {
        let stored = |points: &[(u16, u16)]| -> Vec<u8> {
            let mut out: Vec<u8> =
                points.iter().flat_map(|(tick, value)| [tick.to_le_bytes(), value.to_le_bytes()]).flatten().collect();
            out.resize(48, 0);
            out
        };
        let ticks = |envelope: &Envelope| -> Vec<u16> { envelope.points.iter().map(|point| point.tick).collect() };

        // A first point off zero, a lost high byte, and a plain step back.
        let repaired = envelope(&stored(&[(5, 64), (250, 32), (4, 16), (0x300, 8), (0x200, 4)]), 5, 1, 0, (0, 0));
        assert_eq!(ticks(&repaired), vec![0, 250, 260, 0x300, 0x300]);
        // More points claimed than can exist.
        let full = envelope(&stored(&[(0, 1); 12]), 200, 7, 11, (3, 11));
        assert_eq!(full.points.len(), 12);
        assert_eq!((full.sustain, full.loop_), (Some((11, 11)), Some((3, 11))));
        // Flags without points.
        let none = envelope(&stored(&[]), 0, 7, 0, (0, 0));
        assert!(!none.enabled && none.points.is_empty() && none.sustain.is_none() && none.loop_.is_none());
        // Sustain and loop present but switched off.
        let off = envelope(&stored(&[(0, 1), (1, 2)]), 2, 1, 1, (0, 1));
        assert!(off.enabled && off.sustain.is_none() && off.loop_.is_none());
    }

    /// A small deterministic generator for the garbage tests.
    struct Noise(u64);

    impl Noise {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    #[test]
    fn garbage_never_panics() {
        let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
        // Noise alone, and noise behind a valid signature.
        for round in 0..300 {
            let len = (noise.next() % 2000) as usize;
            let mut file: Vec<u8> = (0..len).map(|_| noise.next() as u8).collect();
            assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
            file.splice(0..0, SIGNATURE.iter().copied());
            if round % 2 == 0 && file.len() > 70 {
                // Give it a version and channel count that pass.
                file[58..60].copy_from_slice(&0x0104u16.to_le_bytes());
                file[68..70].copy_from_slice(&((noise.next() % 32 + 1) as u16).to_le_bytes());
            }
            if let Ok(module) = load(&file) {
                check(&module);
            }
        }
    }

    #[test]
    fn damaged_files_never_panic() {
        let file = demo();
        let mut noise = Noise(0x0123_4567_89AB_CDEF);
        // Every byte in turn set to a few telling values.
        for at in SIGNATURE.len()..file.len() {
            for value in [0x00, 0x01, 0x7F, 0x80, 0xFF, noise.next() as u8] {
                let mut damaged = file.clone();
                damaged[at] = value;
                if let Ok(module) = load(&damaged) {
                    check(&module);
                }
            }
        }
        // Several bytes at once, and a cut.
        for _ in 0..2000 {
            let mut damaged = file.clone();
            for _ in 0..(noise.next() % 8 + 1) {
                let at = SIGNATURE.len() + (noise.next() as usize) % (file.len() - SIGNATURE.len());
                damaged[at] = noise.next() as u8;
            }
            if noise.next() % 4 == 0 {
                damaged.truncate((noise.next() as usize) % file.len());
            }
            if let Ok(module) = load(&damaged) {
                check(&module);
            }
        }
    }
}
