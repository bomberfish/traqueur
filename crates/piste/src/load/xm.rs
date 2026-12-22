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
//! entry naming a pattern the file does not have is left as it is: FT2 plays
//! 64 empty rows for it, and the songs of other trackers pass over it.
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
use crate::quirks::Quirk;
use crate::module::{
    AutoVibrato, Cell, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_NONE,
    NOTE_OFF, NewNoteAction, ORDER_SKIP, PanLaw, Pattern, Sample, VolCmd,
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
    let title = r.bytes(20)?;
    module.title = text(title);
    r.skip(1)?; // 0x1A
    let tracker = r.bytes(20)?;
    module.tracker = text(tracker);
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
    let mut origin = Origin::of_header(tracker, header_size, version, title, restart);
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
        read_instruments(&mut r, instrument_count, &mut module, Some(&mut deferred), &mut origin)?;
    }
    read_patterns(&mut r, pattern_count, channels, version, &mut module, &mut origin);
    if !old_layout {
        origin.patterns_done(flags & 0x1000 != 0);
    }
    if old_layout {
        read_deferred_samples(&mut r, deferred, &mut module);
    }

    module.orders = table.iter().map(|&pattern| pattern as u16).collect();
    if song_length == 0 {
        // FT2 plays pattern 0 when the header claims an empty song.
        module.orders.push(if module.patterns.is_empty() { ORDER_SKIP } else { 0 });
    }
    if module.orders.iter().any(|&order| order as usize >= module.patterns.len()) {
        module.warnings.push("The order list names patterns that do not exist.".to_string());
    }
    module.restart = if restart < module.orders.len() { restart } else { 0 };

    if !old_layout {
        read_instruments(&mut r, instrument_count, &mut module, None, &mut origin)?;
    }
    let chunks = read_message(&mut r, &mut module) | skip_chunks(&mut r);
    origin.instruments_done(title, chunks, tracker);
    let rest = r.bytes_lenient(r.remaining());
    origin.song_extensions(rest, rest.starts_with(b"XTPM") && instrument_count > 0);
    origin.apply(&mut module);
    if origin.has(MAY_BE_FASTTRACKER) && origin.version == 0 {
        // FastTracker 2 throws an empty pattern away as it loads the song,
        // its length too, and plays 64 rows whatever the file says.
        for pattern in &mut module.patterns {
            if pattern.rows != DEFAULT_ROWS && pattern.cells.iter().all(Cell::is_empty) {
                *pattern = Pattern { rows: DEFAULT_ROWS, cells: vec![Cell::default(); DEFAULT_ROWS * channels] };
            }
        }
    }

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

fn read_patterns(
    r: &mut Reader,
    count: usize,
    channels: usize,
    version: u16,
    module: &mut Module,
    origin: &mut Origin,
) {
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
        unpack_cells(packed, &mut cells, origin);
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
/// Notes in `origin` the packing habits of two converters.
fn unpack_cells(packed: &[u8], cells: &mut [Cell], origin: &mut Origin) {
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
        origin.note_packing(first, mask, effect, param);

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
    raw_name: [u8; 22],
}

impl SampleHeader {
    fn read(r: &mut Reader) -> Result<SampleHeader> {
        let mut header = SampleHeader {
            length: r.u32le()?,
            loop_start: r.u32le()?,
            loop_length: r.u32le()?,
            volume: r.u8()?,
            finetune: r.i8()?,
            flags: r.u8()?,
            panning: r.u8()?,
            relative_note: r.i8()?,
            reserved: r.u8()?,
            name: String::new(),
            raw_name: [0; 22],
        };
        header.raw_name.copy_from_slice(r.bytes(22)?);
        header.name = text(&header.raw_name);
        Ok(header)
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
    origin: &mut Origin,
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

        origin.instrument(&header);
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
            origin.sample(&sample);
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
    // (A loop may run backwards here: see `Envelope::loop_`.)
    let loop_ = (flags & ENVELOPE_LOOP != 0 && present(loop_start) && present(loop_end)).then_some((loop_start, loop_end));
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
        bits16: false,
        loop_,
        sustain: Loop::default(),
        c5_speed: (8363.0 * pitch.exp2()).round() as u32,
        relative_note: header.relative_note,
        finetune: header.finetune,
        volume: header.volume.min(64),
        global_volume: 64,
        panning: Some(header.panning),
        vibrato,
        adlib: None,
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

/// The program that wrote an XM file, worked out as libopenmpt does it
/// from the traces each leaves, and how loud that program mixed.
/// FastTracker writes its name in the header, and so do ModPlug Tracker
/// and others that copied it; they give themselves away in the details.
#[derive(Clone, Debug, Default)]
struct Origin {
    /// The `MAY_BE_*` and `SURE` flags below.
    flags: u16,
    /// ModPlug Tracker's or OpenMPT's version, as 0xMMmmppbb; 0 for none.
    version: u32,
    /// The header names OpenMPT.
    openmpt: bool,
    /// The header names MadTracker 2 or Skale Tracker, whose arpeggios
    /// are not FastTracker's.
    madtracker: bool,
    skale: bool,
    /// The levels the file mixes at, once settled.
    levels: Levels,
    /// The pre-amplification OpenMPT stored, and its starting global
    /// volume (0..=256).
    preamp: Option<u32>,
    global_volume: Option<u32>,
    /// The FastTracker behaviours OpenMPT was told to follow, a bit each:
    /// none unless its settings say, once there are settings at all.
    behaviours: Option<Vec<u8>>,
    /// What the instruments and samples have shown so far.
    instrument_kind: Option<u8>,
    sample_reserved: Option<u8>,
    any_reserved: u8,
    sample_header_size: Option<u32>,
    samples_seen: bool,
    /// What the patterns' packing gives away.
    packing: u16,
}

/// How loud a tracker mixes, and how it pans.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Levels {
    /// ModPlug Tracker's own: louder for fewer channels, panned linearly.
    ModPlug,
    /// OpenMPT 1.17: a voice stays whole on the side it is panned to.
    Balance,
    /// Linear panning at the plain level.
    #[default]
    Plain,
    /// FastTracker's: the square-root pan law.
    FastTracker,
}

const MAY_BE_OLD_MODPLUG: u16 = 0x01;
const MAY_BE_MODPLUG: u16 = 0x02;
const MODPLUG_PING_PONG: u16 = 0x04;
const SURE: u16 = 0x10;
const MAY_BE_FASTTRACKER: u16 = 0x20;
const CLONE: u16 = 0x80;
const MAY_BE_PLAYERPRO: u16 = 0x100;
const MAY_BE_DIGITRAKKER: u16 = 0x200;
const UNMO3: u16 = 0x400;
const IT2XM: u16 = 0x800;

/// OpenMPT's versions as it writes them: a hex digit per decimal digit.
const fn mpt_version(major: u32, minor: u32, patch: u32, build: u32) -> u32 {
    major << 24 | minor << 16 | patch << 8 | build
}

impl Origin {
    /// What the song header says.
    fn of_header(tracker: &[u8], header_size: usize, version: u16, title: &[u8], restart: usize) -> Origin {
        let mut origin = Origin::default();
        origin.flags = if tracker == b"FastTracker v2.00   " && header_size == 276 {
            if version < 0x0104 {
                MAY_BE_FASTTRACKER | SURE
            } else if let Some(first) = title.iter().position(|&byte| byte == 0) {
                // FastTracker pads its title with spaces; ModPlug and
                // PlayerPRO end it with a NUL.
                if restart != 0 {
                    CLONE | MAY_BE_MODPLUG
                } else if first == title.len() - 1 {
                    CLONE | MAY_BE_MODPLUG | MAY_BE_PLAYERPRO
                } else if title[first + 1..].iter().all(|&byte| byte == b' ') {
                    MAY_BE_PLAYERPRO | SURE
                } else {
                    CLONE | MAY_BE_MODPLUG
                }
            } else if restart != 0 {
                MAY_BE_FASTTRACKER | MAY_BE_MODPLUG
            } else {
                MAY_BE_FASTTRACKER | MAY_BE_MODPLUG | MAY_BE_PLAYERPRO
            }
        } else if tracker == b"FastTracker v 2.00  " {
            MAY_BE_OLD_MODPLUG
        } else if tracker.starts_with(b"OpenMPT ") {
            origin.openmpt = true;
            SURE
        } else if tracker == b"Fasttracker II clone" {
            MAY_BE_FASTTRACKER | SURE
        } else if tracker.starts_with(b"*Converted ") && tracker.get(14..) == Some(b"-File*".as_slice()) {
            MAY_BE_DIGITRAKKER | SURE
        } else {
            SURE
        };
        origin.madtracker = tracker.starts_with(b"MadTracker 2.0\0");
        origin.skale = tracker.starts_with(b"Skale Tracker\0") || tracker.starts_with(b"Sk@le Tracker\0");
        // MilkyTracker has panned as FastTracker does since it began
        // writing its version.
        if tracker.starts_with(b"MilkyTracker ") && tracker.get(12..) != Some(b"        ".as_slice()) {
            origin.levels = Levels::FastTracker;
        }
        origin
    }

    fn has(&self, flags: u16) -> bool {
        self.flags & flags != 0
    }

    /// One pattern cell's packing: an unused pack byte where every field
    /// is present is old UNMO3's or IT2XM's habit, and a parameter of zero
    /// written out IT2XM's.
    fn note_packing(&mut self, first: u8, mask: u8, effect: u8, param: u8) {
        if first == 0x9F && self.packing == 0 {
            self.packing = UNMO3 | IT2XM;
        }
        if (effect | param) != 0 && param == 0 && mask != 0xFF {
            if mask & 0x10 != 0 {
                self.packing = IT2XM;
            } else {
                self.packing &= !IT2XM;
            }
        }
    }

    /// The patterns are read.
    fn patterns_done(&mut self, extended_filter_range: bool) {
        if extended_filter_range && self.has(MAY_BE_MODPLUG) {
            self.flags = CLONE | MAY_BE_MODPLUG | SURE;
        }
        if self.packing != 0 && self.has(MAY_BE_MODPLUG) {
            self.flags = self.packing | SURE;
        }
    }

    /// An instrument header, as stored (at most its first 263 bytes).
    fn instrument(&mut self, header: &[u8; INSTRUMENT_HEADER_SIZE]) {
        let word = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let size = word(0);
        let kind = header[26];
        let samples = u16::from_le_bytes([header[27], header[28]]);
        let sample_header_size = word(29);
        if self.flags == MAY_BE_OLD_MODPLUG {
            // ModPlug Tracker's alpha and beta wrote headers of their own sizes.
            self.flags |= SURE;
            match size {
                245 => self.version = mpt_version(1, 0, 0, 0xA5),
                263 => self.version = mpt_version(1, 0, 0, 0xB2),
                _ => self.flags = SURE,
            }
        } else if samples == 0 {
            // Empty instruments are telling.
            if size == 263 && sample_header_size == 0 && self.has(MAY_BE_MODPLUG) {
                self.flags |= SURE;
            } else if size != 29 && self.has(MAY_BE_DIGITRAKKER) {
                self.flags &= !MAY_BE_DIGITRAKKER;
            } else if self.has(CLONE | MAY_BE_FASTTRACKER) && size != 33 {
                self.flags = 0;
            }
            if size != 33 {
                self.flags &= !MAY_BE_PLAYERPRO;
            } else if sample_header_size > SAMPLE_HEADER_SIZE as u32 && self.has(MAY_BE_PLAYERPRO) {
                // PlayerPRO writes a different nonsense size each time.
                if self.samples_seen || self.sample_header_size.is_some_and(|last| last != sample_header_size) {
                    self.flags = MAY_BE_PLAYERPRO | SURE;
                }
                self.sample_header_size = Some(sample_header_size);
            }
        }
        // FastTracker writes the same junk as every instrument's type.
        match self.instrument_kind {
            None => self.instrument_kind = Some(kind),
            Some(last) if last != kind && self.has(MAY_BE_FASTTRACKER) => {
                self.flags = (self.flags & !MAY_BE_FASTTRACKER) | CLONE;
            }
            _ => {}
        }
        if samples > 0 {
            self.samples_seen = true;
            // MIDI settings: no ModPlug Tracker, no PlayerPRO.
            if (header[241] | header[242] | header[243] | header[244] | header[247]) != 0 {
                self.flags &= !(MAY_BE_OLD_MODPLUG | MAY_BE_MODPLUG | MAY_BE_PLAYERPRO);
            }
            if size != 263 || kind != 0 {
                self.flags &= !MAY_BE_PLAYERPRO;
            }
            if !self.has(SURE) && self.has(MAY_BE_PLAYERPRO) {
                // PlayerPRO marks a loop that is off with points of 255.
                let unlooped =
                    |flags: u8, start: u8, end: u8| flags & ENVELOPE_LOOP == 0 && start == 0xFF && end == 0xFF;
                if unlooped(header[233], header[228], header[229]) || unlooped(header[234], header[231], header[232]) {
                    self.flags = (self.flags | SURE) & !MAY_BE_MODPLUG;
                }
            }
        }
    }

    /// A sample header.
    fn sample(&mut self, sample: &SampleHeader) {
        let reserved = sample.reserved;
        self.any_reserved |= reserved;
        if reserved != 0 && reserved != SAMPLE_ADPCM {
            self.flags &= !(MAY_BE_OLD_MODPLUG | MAY_BE_MODPLUG);
        }
        match self.sample_reserved {
            None => self.sample_reserved = Some(reserved),
            Some(last) if last != reserved => self.flags &= !MAY_BE_PLAYERPRO,
            _ => {}
        }
        if sample.panning != 128 || (sample.finetune & 0x0F != 0 && sample.finetune != 127) {
            self.flags &= !MAY_BE_PLAYERPRO;
        }
        // FastTracker keeps the length of the sample's name in that byte.
        if self.has(MAY_BE_FASTTRACKER | CLONE)
            && self.has(MAY_BE_MODPLUG | MAY_BE_PLAYERPRO)
            && !self.has(SURE)
            && (reserved > 22 || sample.raw_name[reserved as usize..].iter().any(|&byte| byte != b' '))
        {
            self.flags = (self.flags & !MAY_BE_FASTTRACKER) | CLONE | SURE;
        }
        if sample.flags & 3 == 3 && self.has(MAY_BE_MODPLUG) {
            self.flags |= MODPLUG_PING_PONG;
        }
    }

    /// Everything up to the samples' end is read; `title` is the song's,
    /// `chunks` whether ModPlug's chunks (a message, MIDI macros, names,
    /// plugins) follow, and `tracker` the header's name for the program.
    fn instruments_done(&mut self, title: &[u8], chunks: bool, tracker: &[u8]) {
        if self.any_reserved == 0 && self.has(MAY_BE_MODPLUG) && title.contains(&0) {
            self.flags |= SURE;
        }
        if chunks {
            self.flags = (self.flags | SURE) & !MAY_BE_PLAYERPRO;
        }
        if self.has(SURE) && !self.has(UNMO3 | IT2XM) {
            if self.has(MODPLUG_PING_PONG) {
                self.version = mpt_version(1, 0x11, 0, 0);
            } else if self.has(MAY_BE_MODPLUG) {
                self.version = mpt_version(1, 0x16, 0, 0);
            }
        }
        if self.openmpt {
            self.version = parse_mpt_version(tracker.get(8..).unwrap_or(&[]));
            self.levels =
                if self.version < mpt_version(1, 0x22, 7, 0x19) { Levels::Plain } else { Levels::FastTracker };
        }
        if self.version != 0 && !self.openmpt {
            self.levels = Levels::ModPlug;
        }
        if self.has(MAY_BE_FASTTRACKER) {
            self.levels = Levels::FastTracker;
        }
    }

    /// ModPlug Tracker made the file, and it plays by its rules.
    fn modplug(&self) -> bool {
        self.version != 0 && !self.openmpt
    }

    /// OpenMPT's own settings for the song, stored as `code size value`
    /// fields after the marker `STPM`: its mixing levels, pre-amp and
    /// starting global volume, and the version that last saved it.
    fn song_extensions(&mut self, rest: &[u8], openmpt_made: bool) {
        let mut openmpt_made = openmpt_made;
        if let Some(start) = rest.windows(4).position(|window| window == b"STPM") {
            openmpt_made = true;
            self.behaviours = Some(Vec::new());
            let mut r = Reader::new(&rest[start + 4..]);
            while let (Ok(code), Ok(size)) = (r.u32le(), r.u16le()) {
                if code & 0x8080_8080 != 0 || code & 0x6060_6060 == 0 {
                    break;
                }
                let Ok(field) = r.bytes(size as usize) else { break };
                let mut value = [0u8; 4];
                value[..field.len().min(4)].copy_from_slice(&field[..field.len().min(4)]);
                let value = u32::from_le_bytes(value);
                match &code.to_be_bytes() {
                    b"PMM." => {
                        self.levels = match value {
                            3 => Levels::Balance,
                            4 => Levels::Plain,
                            5 => Levels::FastTracker,
                            _ => Levels::ModPlug,
                        }
                    }
                    b"SPA." => self.preamp = Some(value),
                    b"DGV." => self.global_volume = Some(value),
                    b"LSWV" if value != 0 => self.version = value,
                    b"MSF." => self.behaviours = Some(field.to_vec()),
                    _ => {}
                }
            }
        }
        if openmpt_made && self.version < mpt_version(1, 0x17, 0, 0) {
            self.version = mpt_version(1, 0x17, 0, 0);
        }
        // OpenMPT panned as FastTracker in its compatible levels for a
        // while before they became levels of their own.
        let interim = mpt_version(1, 0x22, 7, 0x19)..mpt_version(1, 0x23, 1, 4);
        if interim.contains(&self.version) && self.levels == Levels::Plain {
            self.levels = Levels::FastTracker;
        }
    }

    /// Whether OpenMPT plays the file with one of FastTracker's ways: bit
    /// `bit` of its list of behaviours, which versions before 1.26 did not
    /// store and which `learned` says when OpenMPT took up (before 1.26,
    /// counted only in its compatible mode, or after, counted always).
    fn openmpt_follows(&self, bit: usize, learned: (Option<u32>, Option<u32>)) -> bool {
        let stored = |bit: usize| match &self.behaviours {
            Some(bytes) => bytes.get(bit / 8).is_some_and(|byte| byte >> (bit % 8) & 1 != 0),
            None => true,
        };
        let version = self.version;
        // (Its compatible mode came in with 1.17.02.46.)
        let compatible =
            stored(0) && (version >= mpt_version(1, 0x17, 2, 0x46) || version == mpt_version(1, 0x17, 0, 0));
        // A file saved to be played as FastTracker plays it gets all of
        // FastTracker's ways, the ones OpenMPT had yet to learn included:
        // that is what its author asked for.
        if compatible {
            return true;
        }
        stored(bit) && !learned.1.is_some_and(|since| version < since)
    }

    /// Sets the module's levels, quirks and the name of its tracker.
    fn apply(&self, module: &mut Module) {
        if self.madtracker || self.skale {
            module.quirks.unset(Quirk::ArpeggioCountsDown);
        }
        if self.version != 0 && !self.modplug() {
            // OpenMPT plays its own files as the version that saved them
            // did, without the FastTracker quirks it had yet to learn.
            let before = |version| (Some(version), None);
            let after = |version| (None, Some(version));
            let learned = [
                (Quirk::ArpeggioCountsDown, 51, before(mpt_version(1, 0x17, 3, 2))),
                (Quirk::ArpeggioTableOverrun, 51, before(mpt_version(1, 0x17, 3, 2))),
                (Quirk::RetriggerFirstTick, 52, before(mpt_version(1, 0x17, 3, 2))),
                (Quirk::DelayedNoteRetriggers, 59, before(mpt_version(1, 0x18, 0, 0))),
                (Quirk::EnvelopePositionNeedsSustain, 60, before(mpt_version(1, 0x18, 0, 0))),
                (Quirk::PanSlideZero, 62, before(mpt_version(1, 0x18, 1, 0))),
                (Quirk::LoopRestartsNextPattern, 63, before(mpt_version(1, 0x18, 2, 1))),
                (Quirk::FrequencyWraps, 73, before(mpt_version(1, 0x22, 3, 1))),
                (Quirk::FinetuneEighths, 76, before(mpt_version(1, 0x22, 7, 0x19))),
                (Quirk::KeyOffFades, 85, after(mpt_version(1, 0x27, 0, 0x27))),
                (Quirk::TremoloRampFollowsVibrato, 88, after(mpt_version(1, 0x27, 0, 0x37))),
                (Quirk::PanEnvelopeSticks, 92, after(mpt_version(1, 0x28, 0, 9))),
                (Quirk::GlideArrivesFromBelow, 111, after(mpt_version(1, 0x30, 0, 0x40))),
            ];
            for (quirk, bit, since) in learned {
                if !self.openmpt_follows(bit, since) {
                    module.quirks.unset(quirk);
                }
            }
        }
        if self.modplug() {
            module.quirks = super::modplug_quirks(Format::Xm);
            module.quirks.unset(Quirk::ModPlugLevels);
        }
        if self.levels == Levels::ModPlug {
            module.quirks.set(Quirk::ModPlugLevels);
        }
        module.pan_law = match self.levels {
            Levels::Balance => PanLaw::Balance,
            Levels::FastTracker => PanLaw::EqualPower,
            Levels::ModPlug | Levels::Plain => PanLaw::Linear,
        };
        if let Some(preamp) = self.preamp {
            module.mix_volume = preamp.min(128) as u8;
        }
        if let Some(volume) = self.global_volume {
            module.global_volume = (volume.min(256) / 2) as u8;
        }
        let signature = module.tracker.clone();
        if self.version >= mpt_version(1, 0x17, 0, 0) {
            module.tracker = format!(
                "OpenMPT {:x}.{:02x}.{:02x}.{:02x}",
                self.version >> 24,
                self.version >> 16 & 0xFF,
                self.version >> 8 & 0xFF,
                self.version & 0xFF
            );
        } else if self.modplug() && self.levels == Levels::ModPlug {
            // (The name brings ModPlug's quirks, its levels among them.)
            module.tracker = match self.version {
                0x0100_00A5 => "ModPlug Tracker 1.0 alpha",
                0x0100_00B2 => "ModPlug Tracker 1.0 beta",
                0x0111_0000 => "ModPlug Tracker 1.0 - 1.11",
                _ => "ModPlug Tracker 1.0 - 1.16",
            }
            .to_string();
        }
        // (OpenMPT's later files name it themselves, with the version.)
        if signature.starts_with("FastTracker") && module.tracker != signature {
            module.signature = Some(signature);
        }
    }
}

/// An OpenMPT version as text, "1.22.07.19", to 0xMMmmppbb.
fn parse_mpt_version(text: &[u8]) -> u32 {
    let mut version = 0u32;
    let mut parts = 0;
    for part in text.split(|&byte| byte == b'.').take(4) {
        let digits = part.iter().take_while(|byte| byte.is_ascii_hexdigit()).count();
        let value = part[..digits].iter().fold(0, |sum, &digit| sum << 4 | (digit as char).to_digit(16).unwrap_or(0));
        version = version << 8 | (value & 0xFF);
        parts += 1;
        if digits != part.len() {
            break;
        }
    }
    version << (8 * (4 - parts))
}

/// ModPlug Tracker and OpenMPT append the song message after the last
/// sample as a `text` chunk with CR line ends. Returns whether there is one.
fn read_message(r: &mut Reader, module: &mut Module) -> bool {
    let mut chunk = *r;
    if chunk.bytes(4) != Ok(b"text".as_slice()) {
        return false;
    }
    let Ok(len) = chunk.u32le() else { return false };
    let message = chunk.bytes_lenient(len as usize);
    let lines: Vec<String> = message.split(|&byte| byte == b'\r').map(text).collect();
    module.message = lines.join("\n").trim_end().to_string();
    *r = chunk;
    true
}

/// Steps over the chunks ModPlug Tracker writes after the message: MIDI
/// macros, pattern and channel names, then its plugins. Returns whether
/// there were any.
fn skip_chunks(r: &mut Reader) -> bool {
    let mut found = false;
    for tag in [b"MIDI", b"PNAM", b"CNAM"] {
        let mut chunk = *r;
        if chunk.bytes(4) == Ok(tag.as_slice()) {
            if let Ok(len) = chunk.u32le() {
                chunk.bytes_lenient(len as usize);
                *r = chunk;
                found = true;
            }
        }
    }
    // Then plugins and their routing (`FXnn`, `CHFX`), or whatever else,
    // up to OpenMPT's extensions.
    while r.remaining() >= 9 {
        let mut chunk = *r;
        let (Ok(tag), Ok(len)) = (chunk.bytes(4), chunk.u32le()) else { break };
        let ours = [b"IMPI", b"IMPS", b"XTPM", b"STPM"].iter().any(|stop| tag == stop.as_slice());
        if ours || chunk.bytes(len as usize).is_err() {
            break;
        }
        *r = chunk;
        found = true;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::ORDER_END;
    use crate::quirks::Quirks;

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
        assert!(module.orders.iter().all(|&order| order == ORDER_SKIP || order < 256));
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
                    assert!((*first.max(last) as usize) < envelope.points.len());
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
        assert_eq!(module.orders, vec![0, 1, 7, 2]);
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
        assert_eq!(lead.panning_envelope.loop_, Some((1, 0)));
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

    /// A one-instrument song with the given title and tracker name, its
    /// sample's reserved byte as given, and `tail` after the samples.
    fn signed(title: &[u8; 20], tracker: &[u8; 20], restart: u16, reserved: u8, tail: &[u8]) -> Vec<u8> {
        // (FastTracker pads names with spaces.)
        let mut sample = TestSample::new("named                 ", 0, &[1, 2]);
        sample.reserved = reserved;
        let instruments = [instrument("one", &[0; 96], TestEnvelope::default(), TestEnvelope::default(), &[sample])];
        let mut file = song(0x0104, 2, &[0], restart, &[pattern(1, &[0x80, 0x80])], &instruments);
        file[17..37].copy_from_slice(title);
        file[38..58].copy_from_slice(tracker);
        file.extend(tail);
        file
    }

    /// Measured in FastTracker 2.04 and 2.09, with patterns of 8 and 100
    /// rows stored empty in full and with a size of 0.
    #[test]
    fn fasttracker_plays_an_empty_pattern_as_64_rows() {
        let rows = |title: &[u8; 20], cells: &[u8]| {
            let mut file = song(0x0104, 2, &[0], 0, &[pattern(8, cells)], &[]);
            file[17..37].copy_from_slice(title);
            file[38..58].copy_from_slice(b"FastTracker v2.00   ");
            load(&file).unwrap().patterns[0].rows
        };
        let title = b"plain title         ";
        assert_eq!(rows(title, &[]), 64);
        assert_eq!(rows(title, &[0x80; 16]), 64);
        // One with a note keeps its length, and so does another tracker's.
        assert_eq!(rows(title, &[0x81, 49]), 8);
        assert_eq!(rows(b"plain\0title         ", &[]), 8);
    }

    #[test]
    fn the_tracker_decides_the_levels() {
        let fasttracker = b"FastTracker v2.00   ";
        // FastTracker: a title padded with spaces, the name's length kept
        // in the sample's reserved byte. Its own pan law and quirks.
        let module = load(&signed(b"plain title         ", fasttracker, 0, 5, &[])).unwrap();
        assert_eq!(module.pan_law, PanLaw::EqualPower);
        assert_eq!(module.signature, None);
        assert_eq!(module.tracker, "FastTracker v2.00");
        assert_eq!(module.quirks, Quirks::of(Format::Xm));

        // ModPlug Tracker: the same header, but a title ended with a NUL
        // and a message after the samples. ModPlug's levels and quirks.
        let mut message = b"text".to_vec();
        message.extend(2u32.to_le_bytes());
        message.extend(b"hi");
        let module = load(&signed(b"plain\0title         ", fasttracker, 1, 0, &message)).unwrap();
        assert_eq!(module.tracker, "ModPlug Tracker 1.0 - 1.16");
        assert_eq!(module.signature.as_deref(), Some("FastTracker v2.00"));
        assert_eq!(module.pan_law, PanLaw::Linear);
        assert!(module.quirks.has(Quirk::ModPlugLevels));
        assert!(!module.quirks.has(Quirk::DelayedNoteRetriggers));
        assert_eq!(module.message, "hi");

        // Anything else mixes at the plain level, panned linearly.
        let module = load(&signed(b"plain title         ", b"MadTracker 2.0\0\0\0\0\0\0", 0, 5, &[])).unwrap();
        assert_eq!(module.pan_law, PanLaw::Linear);
        assert!(!module.quirks.has(Quirk::ModPlugLevels));
        // ...and MadTracker's arpeggio is not FastTracker's.
        assert!(!module.quirks.has(Quirk::ArpeggioCountsDown));
        // MilkyTracker pans as FastTracker once it gives its version.
        let module = load(&signed(b"plain title         ", b"MilkyTracker 1.04.00", 0, 5, &[])).unwrap();
        assert_eq!(module.pan_law, PanLaw::EqualPower);
    }

    #[test]
    fn openmpt_settings_after_the_song() {
        // OpenMPT 1.17's levels, a pre-amp of 128 and half the global
        // volume, as `STPM` fields; the codes are stored back to front.
        let mut tail = b"STPM".to_vec();
        for (code, value) in [(b".MMP", &[3u8][..]), (b".APS", &[128, 0, 0, 0]), (b".VGD", &[128, 0, 0, 0])] {
            tail.extend(code);
            tail.extend((value.len() as u16).to_le_bytes());
            tail.extend(value);
        }
        let module = load(&signed(b"plain title         ", b"FastTracker v2.00   ", 0, 5, &tail)).unwrap();
        assert_eq!(module.pan_law, PanLaw::Balance);
        assert_eq!((module.mix_volume, module.global_volume), (128, 64));
        assert_eq!(module.tracker, "OpenMPT 1.17.00.00");
        // A version in the header: compatible levels until 1.22.07.19,
        // FastTracker's after.
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.20.00.39  ", 0, 0, &[])).unwrap();
        assert_eq!((module.pan_law, module.tracker.as_str()), (PanLaw::Linear, "OpenMPT 1.20.00.39"));
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.24.00.16  ", 0, 0, &[])).unwrap();
        assert_eq!(module.pan_law, PanLaw::EqualPower);
    }

    #[test]
    fn openmpt_files_saved_for_fasttracker_play_as_fasttracker_does() {
        // OpenMPT 1.20 had yet to learn FastTracker's coarse finetune or
        // wrapping pitch, but a file it saved in its compatible mode was
        // meant to play as FastTracker plays it, and does.
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.20.00.39  ", 0, 0, &[])).unwrap();
        let learned_late = [Quirk::FinetuneEighths, Quirk::FrequencyWraps, Quirk::PanEnvelopeSticks, Quirk::GlideArrivesFromBelow];
        for quirk in [Quirk::ArpeggioCountsDown, Quirk::DelayedNoteRetriggers, Quirk::LoopRestartsNextPattern].into_iter().chain(learned_late) {
            assert!(module.quirks.has(quirk), "{quirk:?}");
        }
        // Later versions store the list, a bit for each: here only the
        // compatible mode and FastTracker's finetune (bit 76).
        let mut tail = b"STPM".to_vec();
        let mut bits = [0u8; 17];
        bits[0] = 1;
        bits[76 / 8] |= 1 << (76 % 8);
        for (code, value) in [(b"VWSL", &0x0131_0600u32.to_le_bytes()[..]), (b".FSM", &bits[..])] {
            tail.extend(code);
            tail.extend((value.len() as u16).to_le_bytes());
            tail.extend(value);
        }
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.31.06.00  ", 0, 0, &tail)).unwrap();
        assert!(module.quirks.has(Quirk::FinetuneEighths) && module.quirks.has(Quirk::PanEnvelopeSticks));
        // Without the compatible mode, only the ways the list names.
        bits[0] = 0;
        let mut tail = b"STPM".to_vec();
        for (code, value) in [(b"VWSL", &0x0131_0600u32.to_le_bytes()[..]), (b".FSM", &bits[..])] {
            tail.extend(code);
            tail.extend((value.len() as u16).to_le_bytes());
            tail.extend(value);
        }
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.31.06.00  ", 0, 0, &tail)).unwrap();
        assert!(module.quirks.has(Quirk::FinetuneEighths));
        assert!(!module.quirks.has(Quirk::ArpeggioCountsDown) && !module.quirks.has(Quirk::PanEnvelopeSticks));
        // Settings without the list: none of FastTracker's ways.
        let mut tail = b"STPM".to_vec();
        tail.extend(b"VWSL\x04\x00");
        tail.extend(0x0120_0079u32.to_le_bytes());
        let module = load(&signed(b"plain title         ", b"OpenMPT 1.20.00.79  ", 0, 0, &tail)).unwrap();
        assert!(!module.quirks.has(Quirk::ArpeggioCountsDown) && !module.quirks.has(Quirk::DelayedNoteRetriggers));
        // FastTracker's own files keep every quirk.
        let module = load(&signed(b"plain title         ", b"FastTracker v2.00   ", 0, 5, &[])).unwrap();
        assert_eq!(module.quirks, Quirks::of(Format::Xm));
    }

    #[test]
    fn modplug_adpcm_samples() {
        // Sixteen deltas, then two nibbles to the byte, low first; an odd
        // length leaves the last nibble out.
        let mut packed = vec![0u8; 16];
        packed[1] = 10;
        packed[15] = (-4i8) as u8;
        packed.extend([0x1F, 0x01]);
        assert_eq!(unpack_adpcm(&packed, 3), vec![0xFC, 10, 10]);
        assert!(unpack_adpcm(&packed[..10], 3).is_empty());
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
