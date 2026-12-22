//! Impulse Tracker (`.it`) loader.
//!
//! Layout, from ITTECH.TXT: a 0xC0-byte header, the order list, then three
//! tables of absolute file offsets (instruments, samples, patterns). Every
//! block is found through those offsets, so the optional data some trackers
//! put in between (edit history, MIDI macros, OpenMPT's extension chunks)
//! never has to be understood, only stepped over.
//!
//! Nothing here trusts the file: every read is bounds-checked, counts and
//! lengths are capped, and data the file promises but does not have is read
//! as silence or as empty patterns.
//!
//! Effects are stored untranslated (1..=26 for `A..Z`). Where libopenmpt
//! and Impulse Tracker disagree about a detail the choice is noted at the
//! code concerned.

use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{
    Cell, ChannelSetting, DuplicateAction, DuplicateCheck, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind,
    Macros, Module, NOTE_CUT, NOTE_FADE, NOTE_OFF, NewNoteAction, ORDER_END, ORDER_SKIP, Pattern, Sample, VolCmd,
};

const INSTRUMENT_SIZE: usize = 554;
const SAMPLE_HEADER_SIZE: usize = 80;

/// The channel variable in pattern data is 7 bits wide and one-based, so
/// 127 channels can be addressed. Impulse Tracker itself uses 64; OpenMPT
/// saves more.
const MAX_CHANNELS: usize = 127;
/// libopenmpt's channel limit, which only a ModPlug channel name chunk
/// can reach.
const MAX_NAMED_CHANNELS: usize = 192;
/// Order entries are bytes and 254 and 255 are markers.
const MAX_PATTERNS: usize = 254;
/// libopenmpt's limit; Impulse Tracker's own is 200.
const MAX_ROWS: usize = 4096;
/// libopenmpt refuses files that claim more.
const MAX_SAMPLES: usize = 3999;
const MAX_INSTRUMENTS: usize = 255;
/// Cells in all patterns together (48 MiB). Enough for 200 patterns of 200
/// rows on every channel; patterns past it are loaded empty.
const MAX_TOTAL_CELLS: usize = 8 << 20;
/// Frames in one sample.
const MAX_SAMPLE_FRAMES: usize = 1 << 28;

// Header flags.
const FLAG_STEREO: u16 = 0x01;
const FLAG_INSTRUMENTS: u16 = 0x04;
const FLAG_LINEAR_SLIDES: u16 = 0x08;
const FLAG_OLD_EFFECTS: u16 = 0x10;
const FLAG_COMPATIBLE_GXX: u16 = 0x20;
const FLAG_EMBEDDED_MIDI: u16 = 0x80;
// Header "special" bits.
const SPECIAL_MESSAGE: u16 = 0x01;
const SPECIAL_HISTORY: u16 = 0x02;
const SPECIAL_HIGHLIGHTS: u16 = 0x04;
const SPECIAL_MIDI: u16 = 0x08;

// Sample flags.
const SAMPLE_HAS_DATA: u8 = 0x01;
const SAMPLE_16BIT: u8 = 0x02;
const SAMPLE_STEREO: u8 = 0x04;
const SAMPLE_COMPRESSED: u8 = 0x08;
const SAMPLE_LOOP: u8 = 0x10;
const SAMPLE_SUSTAIN: u8 = 0x20;
const SAMPLE_PINGPONG: u8 = 0x40;
const SAMPLE_PINGPONG_SUSTAIN: u8 = 0x80;
// Sample "convert" flags.
const CVT_SIGNED: u8 = 0x01;
const CVT_BIG_ENDIAN: u8 = 0x02;
const CVT_DELTA: u8 = 0x04;
/// What the MODPlugin put here for its ADPCM-packed 8-bit samples.
const CVT_ADPCM: u8 = 0xFF;

struct Header {
    title: String,
    rows_per_beat: u8,
    rows_per_measure: u8,
    order_count: usize,
    instrument_count: usize,
    sample_count: usize,
    pattern_count: usize,
    /// "Created with tracker" version.
    cwtv: u16,
    /// "Compatible with tracker" version: the file format's own version.
    cmwt: u16,
    flags: u16,
    special: u16,
    global_volume: u8,
    mix_volume: u8,
    speed: u8,
    tempo: u8,
    separation: u8,
    pitch_wheel_depth: u8,
    message_length: usize,
    message_offset: usize,
    reserved: u32,
    channel_pan: [u8; 64],
    channel_volume: [u8; 64],
}

fn read_header(file: &mut Reader) -> Result<Header> {
    file.skip(4)?;
    let title = padded_text(file.bytes(26)?);
    let rows_per_beat = file.u8()?;
    let rows_per_measure = file.u8()?;
    let order_count = file.u16le()? as usize;
    let instrument_count = file.u16le()? as usize;
    let sample_count = file.u16le()? as usize;
    let pattern_count = file.u16le()? as usize;
    let cwtv = file.u16le()?;
    let cmwt = file.u16le()?;
    let flags = file.u16le()?;
    let special = file.u16le()?;
    let global_volume = file.u8()?;
    let mix_volume = file.u8()?;
    let speed = file.u8()?;
    let tempo = file.u8()?;
    let separation = file.u8()?;
    let pitch_wheel_depth = file.u8()?;
    let message_length = file.u16le()? as usize;
    let message_offset = file.u32le()? as usize;
    let reserved = file.u32le()?;
    let mut channel_pan = [0u8; 64];
    channel_pan.copy_from_slice(file.bytes(64)?);
    let mut channel_volume = [0u8; 64];
    channel_volume.copy_from_slice(file.bytes(64)?);
    Ok(Header {
        title,
        rows_per_beat,
        rows_per_measure,
        order_count,
        instrument_count,
        sample_count,
        pattern_count,
        cwtv,
        cmwt,
        flags,
        special,
        global_volume,
        mix_volume,
        speed,
        tempo,
        separation,
        pitch_wheel_depth,
        message_length,
        message_offset,
        reserved,
        channel_pan,
        channel_volume,
    })
}

/// Loads an Impulse Tracker module.
pub fn load(data: &[u8]) -> Result<Module> {
    if data.get(..4) != Some(b"IMPM".as_slice()) {
        return Err(LoadError::NotThisFormat);
    }
    let mut file = Reader::new(data);
    let header = read_header(&mut file)?;
    if header.instrument_count > MAX_INSTRUMENTS {
        return Err(LoadError::Invalid("too many instruments"));
    }
    if header.sample_count > MAX_SAMPLES {
        return Err(LoadError::Invalid("too many samples"));
    }

    let raw_orders = file.bytes(header.order_count)?;
    let instrument_offsets = read_offsets(&mut file, header.instrument_count)?;
    let sample_offsets = read_offsets(&mut file, header.sample_count)?;
    let pattern_offsets = read_offsets(&mut file, header.pattern_count)?;

    // The first block the tables point at: whatever sits between here and
    // there is optional header data.
    let mut first_block = instrument_offsets
        .iter()
        .chain(&sample_offsets)
        .chain(&pattern_offsets)
        .copied()
        .filter(|offset| *offset > 0)
        .min()
        .unwrap_or(usize::MAX);
    if header.special & SPECIAL_MESSAGE != 0 {
        first_block = first_block.min(header.message_offset);
    }
    let extras = read_extras(file, &header, first_block);
    let origin = identify_tracker(&header, &extras, raw_orders, &instrument_offsets, &sample_offsets, &pattern_offsets);

    let mut module = Module::new(Format::It);
    module.format_name = format!("Impulse Tracker {}.{:02x}", header.cmwt >> 8, header.cmwt & 0xFF);
    module.title = header.title.clone();
    module.use_instruments = header.flags & FLAG_INSTRUMENTS != 0;
    module.linear_slides = header.flags & FLAG_LINEAR_SLIDES != 0;
    module.old_effects = header.flags & FLAG_OLD_EFFECTS != 0;
    module.compatible_gxx = header.flags & FLAG_COMPATIBLE_GXX != 0;
    module.global_volume = header.global_volume.min(128);
    module.mix_volume = header.mix_volume.min(128);
    module.pan_separation = header.separation.min(128);
    if header.speed != 0 {
        module.initial_speed = header.speed as u32;
    }
    // Impulse Tracker's tempo range starts at 31, and libopenmpt raises
    // anything lower to it. This also keeps a zero out of the player.
    module.initial_tempo = header.tempo.max(31) as u32;
    if header.rows_per_beat != 0 {
        module.rows_per_beat = header.rows_per_beat;
    }
    if header.rows_per_measure != 0 {
        module.rows_per_measure = header.rows_per_measure;
    }

    // Orders. Like libopenmpt, the end markers that pad the list are
    // dropped; one inside the list stays.
    module.orders = raw_orders
        .iter()
        .map(|order| match *order {
            255 => ORDER_END,
            254 => ORDER_SKIP,
            pattern => pattern as u16,
        })
        .collect();
    while module.orders.last() == Some(&ORDER_END) {
        module.orders.pop();
    }

    if header.special & SPECIAL_MESSAGE != 0
        && header.message_length > 0
        && let Ok(mut reader) = file.at(header.message_offset)
    {
        module.message = decode_message(reader.bytes_lenient(header.message_length));
    }

    if module.use_instruments {
        for offset in &instrument_offsets {
            module.instruments.push(read_instrument(&file, *offset, header.cmwt));
        }
    }

    // Decoded sample data is capped by what the file could hold at best:
    // the packed formats need a bit per frame at the very least. The slack
    // lets a file cut short keep the lengths of the samples it lost.
    let mut frame_budget = data.len().saturating_mul(8).saturating_add(1 << 20);
    let mut any_adpcm = false;
    let mut narrow = Vec::new();
    for (index, offset) in sample_offsets.iter().enumerate() {
        let loaded = read_sample(&file, *offset, &header, &origin, &mut frame_budget);
        if let Some(warning) = loaded.warning {
            module.warnings.push(format!("sample {}: {}", index + 1, warning));
        }
        any_adpcm |= loaded.adpcm;
        narrow.push(loaded.narrow);
        module.samples.push(loaded.sample);
    }

    // Patterns: one pass to count the channels, which the file does not
    // state, then one to unpack.
    let pattern_count = header.pattern_count.min(MAX_PATTERNS);
    if header.pattern_count > MAX_PATTERNS {
        module.warnings.push(format!("only {} of {} patterns loaded", MAX_PATTERNS, header.pattern_count));
    }
    let packed: Vec<Option<(usize, &[u8])>> =
        pattern_offsets.iter().take(pattern_count).map(|offset| locate_pattern(&file, *offset)).collect();

    // A pattern that is there but claims no rows, or too many, does not
    // exist as far as playing goes: the orders that name it are passed
    // over, like the `+++` marker.
    for order in &mut module.orders {
        let absent = pattern_offsets
            .get(*order as usize)
            .filter(|_| (*order as usize) < pattern_count)
            .is_some_and(|offset| pattern_is_absent(&file, *offset));
        if absent {
            *order = ORDER_SKIP;
        }
    }

    // The channel count is libopenmpt's: one more than the highest channel
    // that any stored pattern gives a note, instrument, volume or effect
    // (repeating the previous value does not count), at least 1, and at
    // least the number of channels named in a ModPlug `CNAM` chunk. The
    // header's channel table plays no part.
    let mut channels = extras.named_channels.clamp(1, MAX_NAMED_CHANNELS);
    for (rows, bytes) in packed.iter().flatten() {
        unpack_pattern(bytes, *rows, false, |_, channel, mask, _| {
            if mask & 0x0F != 0 {
                channels = channels.max(channel + 1);
            }
        });
    }
    module.channels = channels;

    let stereo = header.flags & FLAG_STEREO != 0;
    for channel in 0..channels {
        let mut setting = ChannelSetting::default();
        // The header has settings for 64 channels. 0xFF is what ModPlug
        // wrote for channels it did not use: not a valid setting, so like
        // libopenmpt leave those at the default.
        let stored = header.channel_pan.get(channel).zip(header.channel_volume.get(channel));
        if let Some((&pan, &volume)) = stored.filter(|(pan, _)| **pan != 0xFF) {
            setting.volume = volume.min(64);
            setting.muted = pan & 0x80 != 0;
            let position = pan & 0x7F;
            if stereo {
                if position <= 64 {
                    setting.pan = (position as u32 * 4).min(255) as u8;
                }
                setting.surround = position == 100;
            }
        }
        module.channel_settings.push(setting);
    }

    let early_schism = (0x1000..=0x1050).contains(&header.cwtv);
    let mut total_cells = 0usize;
    let mut skipped = 0usize;
    for entry in &packed {
        let (rows, bytes) = match entry {
            Some((rows, bytes)) if total_cells.saturating_add(rows.saturating_mul(channels)) <= MAX_TOTAL_CELLS => {
                (*rows, *bytes)
            }
            Some(_) => {
                skipped += 1;
                (64, &[][..])
            }
            None => (64, &[][..]),
        };
        let mut cells = vec![Cell::default(); rows * channels];
        total_cells = total_cells.saturating_add(cells.len());
        unpack_pattern(bytes, rows, origin.vibrato_speed_quirk, |row, channel, mask, values| {
            if channel >= channels {
                return;
            }
            let Some(cell) = cells.get_mut(row * channels + channel) else { return };
            if mask & 0x11 != 0 {
                cell.note = values.note;
            }
            if mask & 0x22 != 0 {
                cell.instrument = values.instrument;
            }
            if mask & 0x44 != 0 {
                cell.vol_cmd = values.vol_cmd;
                cell.vol = values.vol;
            }
            if mask & 0x88 != 0 {
                cell.effect = values.effect;
                cell.param = values.param;
                // Schism Tracker up to 0.50 took a global volume above the
                // maximum for the maximum; Impulse Tracker ignores it.
                if early_schism && cell.effect == 22 && cell.param > 0x80 {
                    cell.param = 0x80;
                }
            }
        });
        module.patterns.push(Pattern { rows, cells });
    }
    if skipped > 0 {
        module.warnings.push(format!("{skipped} oversized patterns left empty"));
    }

    module.macros = extras.macros.filter(|macros| *macros != Macros::default());
    // (Schism Tracker came to Impulse Tracker's ways one release at a
    // time, but always meant to play as Impulse Tracker does: its files
    // play that way, whichever release saved them.)
    // OpenMPT's own kind of IT file says how it wants to be played in an
    // extension block. One without the block is from before there was
    // anything to say: it plays by ModPlug Tracker's rules.
    if origin.modplug_made && !data.windows(4).any(|tag| tag == b"STPM") {
        module.quirks = super::modplug_quirks(Format::It);
    }
    module.tracker = origin.tracker;
    if module.tracker == "ChibiTracker" {
        // Its `Gxx` has a memory of its own whatever the file's flag says,
        // and changes instrument as in the compatible mode.
        module.compatible_gxx = true;
    }
    if matches!(module.tracker.as_str(), "Impulse Tracker 2.13" | "Impulse Tracker 2.14") && !module.old_effects {
        module.quirks.set(crate::quirks::Quirk::EnvelopesSkipTicks);
    }
    if module.tracker.starts_with("Impulse Tracker") {
        use crate::quirks::Quirk;
        for (versions, quirk) in [
            (0..=0x0103, Quirk::SharedLoop),
            (0..=0x01FF, Quirk::BreakBeatsLoop),
            (0..=0x0206, Quirk::NoTempoSlides),
            (0x0208..=0x0208, Quirk::OldEffectsPartMemories),
            (0..=0x0207, Quirk::NoteOffHoldsGlide),
            (0..=0x0208, Quirk::ImpulseTracker208),
            (0..=0x0209, Quirk::ImpulseTracker209),
            (0..=0x0211, Quirk::ImpulseTracker211),
            (0x0212..=0x0212, Quirk::InstrumentPansFirst),
            (0..=0x0215, Quirk::ImpulseTracker214),
            (0x0216..=0x0216, Quirk::OffsetNeedsNote),
        ] {
            if versions.contains(&header.cwtv) {
                module.quirks.set(quirk);
            }
        }
    }
    if crate::player::heard_with_mmx(&module) {
        // Impulse Tracker's Sound Blaster 16 MMX driver widens samples of eight bits by
        // writing them into both bytes, so that a sample turned upside down
        // cancels the original.
        for (sample, _) in module.samples.iter_mut().zip(narrow).filter(|(_, narrow)| *narrow) {
            for value in sample.data.iter_mut().chain(&mut sample.right) {
                *value |= (*value >> 8) & 0xFF;
            }
        }
    }
    if any_adpcm {
        module.tracker.push_str(" (ADPCM packed)");
    }
    Ok(module)
}

fn read_offsets(file: &mut Reader, count: usize) -> Result<Vec<usize>> {
    let mut reader = Reader::new(file.bytes(count.saturating_mul(4))?);
    let mut offsets = Vec::with_capacity(count);
    while let Ok(offset) = reader.u32le() {
        offsets.push(offset as usize);
    }
    Ok(offsets)
}

/// A name field: padded with spaces or NULs, and some trackers leave NULs
/// in the middle, which Impulse Tracker shows as spaces.
fn padded_text(bytes: &[u8]) -> String {
    let spaced: Vec<u8> = bytes.iter().map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
    decode_text(&spaced)
}

/// The song message: lines end in CR (Impulse Tracker), LF (ChibiTracker)
/// or both.
fn decode_message(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    let bytes = bytes.get(..end).unwrap_or(bytes);
    let mut lines = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let line_end = rest.iter().position(|byte| *byte == b'\r' || *byte == b'\n').unwrap_or(rest.len());
        lines.push(decode_text(rest.get(..line_end).unwrap_or(rest)));
        let mut next = line_end + 1;
        if rest.get(line_end) == Some(&b'\r') && rest.get(line_end + 1) == Some(&b'\n') {
            next += 1;
        }
        rest = rest.get(next..).unwrap_or(&[]);
    }
    lines.join("\n").trim_end().to_string()
}

// ---------------------------------------------------------------------
// Optional header data and tracker identification
// ---------------------------------------------------------------------

/// What can sit between the offset tables and the first block.
#[derive(Default)]
struct Extras {
    /// Impulse Tracker's edit history is there and has entries.
    has_history: bool,
    /// ModPlug's pattern or channel name chunks are there.
    modplug_chunks: bool,
    /// Channels named by ModPlug's `CNAM` chunk.
    named_channels: usize,
    /// The MIDI macros, when the file embeds them.
    macros: Option<Macros>,
}

fn read_extras(mut file: Reader, header: &Header, first_block: usize) -> Extras {
    let mut extras = Extras::default();

    // Edit history: a count and 8 bytes per entry. Old Schism Tracker sets
    // the flag without writing anything, so the block only counts if it
    // ends before the first real one.
    if header.special & SPECIAL_HISTORY != 0 {
        let mut probe = file;
        if let Ok(count) = probe.u16le() {
            let size = count as usize * 8;
            if probe.remaining() >= size && probe.pos().saturating_add(size) <= first_block {
                extras.has_history = count > 0;
                let _ = probe.skip(size);
                file = probe;
            }
        }
    }

    // MIDI macros: 9 global, 16 parametered and 128 fixed, 32 bytes each.
    if header.flags & FLAG_EMBEDDED_MIDI != 0 || header.special & SPECIAL_MIDI != 0 {
        const MIDI_CONFIG_SIZE: usize = (9 + 16 + 128) * 32;
        if let Ok(config) = file.bytes(MIDI_CONFIG_SIZE) {
            // Each is 32 bytes of text, ended by a NUL. The first nine are
            // for MIDI output alone.
            let text = |index: usize| {
                let raw = &config[index * 32..(index + 1) * 32];
                let end = raw.iter().position(|byte| *byte == 0).unwrap_or(raw.len());
                raw[..end].iter().map(|byte| *byte as char).collect::<String>()
            };
            extras.macros =
                Some(Macros { parametric: (9..25).map(text).collect(), fixed: (25..153).map(text).collect() });
        }
    }

    for magic in [b"PNAM", b"CNAM"] {
        let mut probe = file;
        if probe.bytes(4).ok() != Some(magic.as_slice()) {
            continue;
        }
        let Ok(size) = probe.u32le() else { continue };
        let chunk = probe.bytes_lenient(size as usize);
        extras.modplug_chunks = true;
        if magic == b"CNAM" {
            // 20 bytes per channel name.
            extras.named_channels = chunk.len() / 20;
        }
        file = probe;
    }
    extras
}

/// Who wrote the file, and the two things that changes about reading it.
struct Origin {
    tracker: String,
    /// The "sample has data" flag can be trusted. Old ModPlug versions and
    /// some converters leave it clear on samples that do have data, while
    /// Impulse Tracker can leave a stale length on a deleted sample.
    trust_data_flag: bool,
    /// ModPlug Tracker and OpenMPT up to 1.17.02.54 saved the volume
    /// column's vibrato *speed* where Impulse Tracker has vibrato depth.
    vibrato_speed_quirk: bool,
    /// ModPlug Tracker or OpenMPT wrote the file as its own kind of IT,
    /// not as one meant for Impulse Tracker.
    modplug_made: bool,
}

/// Follows libopenmpt's identification, without the cases that need the
/// extension chunks (BeRoTracker's plugins, UNMO3, OpenMPT's own version
/// record).
fn identify_tracker(
    header: &Header,
    extras: &Extras,
    raw_orders: &[u8],
    instrument_offsets: &[usize],
    sample_offsets: &[usize],
    pattern_offsets: &[usize],
) -> Origin {
    let (cwtv, cmwt, reserved) = (header.cwtv, header.cmwt, header.reserved);
    let reserved_is = |tag: &[u8; 4]| reserved.to_le_bytes() == *tag;
    let no_highlights = header.rows_per_beat == 0 && header.rows_per_measure == 0;

    // The OpenMPT (or ModPlug Tracker) version as 0xMMmmppbb; 0 if the file
    // is not known to come from either.
    let mut mpt_version = 0u32;
    let mut modplug_made = false;
    let mut tracker = String::new();

    if cwtv & 0xF000 == 0x5000 {
        mpt_version = ((cwtv & 0x0FFF) as u32) << 16;
        if reserved_is(b"OMPT") {
            modplug_made = true;
        } else if mpt_version >= 0x0129_0000 {
            mpt_version |= reserved & 0xFFFF;
        }
    } else if cmwt == 0x888 || cwtv == 0x888 {
        modplug_made = true;
        mpt_version = 0x0117_0000;
    } else if cwtv == 0x0214 && cmwt == 0x0202 && reserved == 0 {
        modplug_made = true;
        mpt_version = 0x0109_0000;
        tracker = "ModPlug Tracker b3.2 - 1.09".into();
    } else if cwtv == 0x0300
        && cmwt == 0x0300
        && reserved == 0
        && header.order_count == 256
        && header.separation == 128
        && header.pitch_wheel_depth == 0
    {
        modplug_made = true;
        mpt_version = 0x0117_0220;
    }

    if cwtv == 0x0217 && cmwt == 0x0200 && reserved == 0 {
        // ModPlug Tracker ends the order list with a marker and writes 0xFF
        // as the panning of unused channels; OpenMPT 1.17's compatibility
        // export does neither.
        if extras.modplug_chunks || raw_orders.last() == Some(&0xFF) || header.channel_pan.contains(&0xFF) {
            mpt_version = 0x0116_0000;
            tracker = "ModPlug Tracker 1.09 - 1.16".into();
        } else {
            mpt_version = 0x0117_0000;
            tracker = "OpenMPT 1.17 (compatibility export)".into();
        }
        modplug_made = true;
    }

    let trust_data_flag = !modplug_made && (0x0100..=0x0217).contains(&cwtv) && (cwtv < 0x0207 || reserved != 0);
    let vibrato_speed_quirk = mpt_version != 0 && mpt_version <= 0x0117_0254;

    if mpt_version != 0 && tracker.is_empty() {
        tracker = if mpt_version & 0xFFFF == 0 {
            format!("OpenMPT {:X}.{:02X}", mpt_version >> 24, (mpt_version >> 16) & 0xFF)
        } else {
            format!(
                "OpenMPT {:X}.{:02X}.{:02X}.{:02X}",
                mpt_version >> 24,
                (mpt_version >> 16) & 0xFF,
                (mpt_version >> 8) & 0xFF,
                mpt_version & 0xFF
            )
        };
        let compatibility_export = if mpt_version == 0x0117_0000 {
            !extras.modplug_chunks
        } else {
            cwtv & 0xF000 == 0x5000 && !reserved_is(b"OMPT")
        };
        if compatibility_export {
            tracker.push_str(" (compatibility export)");
        }
    } else if tracker.is_empty() {
        tracker = match cwtv >> 12 {
            0 => {
                if cwtv == 0x0214
                    && cmwt == 0x0200
                    && header.flags == 9
                    && header.special == 0
                    && no_highlights
                    && header.instrument_count == 0
                    && header.pattern_count + 1 == header.order_count
                    && header.global_volume == 128
                    && header.mix_volume == 100
                    && header.speed == 1
                    && header.separation == 128
                    && header.pitch_wheel_depth == 0
                    && header.message_length == 0
                    && header.message_offset == 0
                    && reserved == 0
                {
                    "OpenSPC conversion".into()
                } else if cwtv == 0x0202
                    && cmwt == 0x0200
                    && no_highlights
                    && reserved == 0
                    && matches!((pattern_offsets.first(), sample_offsets.first()),
                        (Some(pattern), Some(sample)) if *pattern != 0 && pattern < sample)
                {
                    "ModPlug Tracker 1.0 pre-alpha / alpha".into()
                } else if cwtv == 0x0214 && cmwt == 0x0200 && no_highlights && reserved == 0 {
                    if header.special & (SPECIAL_HIGHLIGHTS | SPECIAL_HISTORY) == 0 {
                        "ModPlug Tracker 1.0a5".into()
                    } else if matches!(instrument_offsets, [first, second, ..] if second.wrapping_sub(*first) == 557) {
                        "ModPlug Tracker 1.0b2".into()
                    } else {
                        "ModPlug Tracker 1.0 alpha / beta".into()
                    }
                } else if cwtv == 0x0214 && cmwt == 0x0214 && reserved_is(b"CHBI") {
                    "ChibiTracker".into()
                } else if cwtv == 0 {
                    "Unknown".into()
                } else if (0x0208..=0x0214).contains(&cwtv) && reserved == 0 && !extras.has_history {
                    // From 2.07 on Impulse Tracker always writes its edit
                    // history, so this is something claiming to be it.
                    "Unknown".into()
                } else if cmwt < 0x0300 {
                    impulse_tracker_version(cwtv, cmwt)
                } else {
                    "Unknown".into()
                }
            }
            1 => schism_tracker_version(cwtv, reserved),
            4 => format!("pyIT {}.{:02x}", (cwtv & 0x0F00) >> 8, cwtv & 0xFF),
            6 => "BeRoTracker".into(),
            7 if cwtv == 0x7FFF && cmwt == 0x0215 => "munch.py".into(),
            7 => format!("ITMCK {}.{}.{}", (cwtv >> 8) & 0x0F, (cwtv >> 4) & 0x0F, cwtv & 0x0F),
            0xD if cwtv == 0xDAEB => "spc2it".into(),
            0xD if cwtv == 0xD1CE => "itwriter".into(),
            0xE if cwtv == 0xEFFF => "rosetracker".into(),
            _ => "Unknown".into(),
        };
    }

    Origin { tracker, trust_data_flag, vibrato_speed_quirk, modplug_made }
}

fn impulse_tracker_version(cwtv: u16, cmwt: u16) -> String {
    let cwtv = cwtv & 0x0FFF;
    if cmwt > 0x0214 {
        "Impulse Tracker 2.15".into()
    } else {
        // The 2.14 patches did not get version numbers of their own.
        match cwtv {
            0x0215 => "Impulse Tracker 2.14p1-2".into(),
            0x0216 => "Impulse Tracker 2.14p3".into(),
            0x0217 => "Impulse Tracker 2.14p4-5".into(),
            _ => format!("Impulse Tracker {}.{:02x}", cwtv >> 8, cwtv & 0xFF),
        }
    }
}

/// Schism Tracker counts days from 2009-10-31 in the low 12 bits; 0xFFF
/// means the count is in the reserved field instead. Versions up to 0.50
/// count as day 0.
fn schism_day(cwtv: u16, reserved: u32) -> i64 {
    let cwtv = (cwtv & 0x0FFF) as i64;
    if cwtv <= 0x050 {
        0
    } else if cwtv < 0xFFF {
        cwtv - 0x050
    } else {
        reserved as i64
    }
}

fn schism_tracker_version(cwtv: u16, reserved: u32) -> String {
    let day = schism_day(cwtv, reserved);
    let cwtv = (cwtv & 0x0FFF) as i64;
    if cwtv <= 0x050 {
        return format!("Schism Tracker 0.{cwtv:02x}");
    }
    // Days from 0000-03-01 to 2009-10-31, and the usual inverse.
    const EPOCH: i64 = 734_016;
    let date = EPOCH + day;
    let day_of_year = |year: i64| date - (365 * year + year / 4 - year / 100 + year / 400);
    let mut year = (10_000 * date + 14_780) / 3_652_425;
    let mut day = day_of_year(year);
    if day < 0 {
        year -= 1;
        day = day_of_year(year);
    }
    let month = (100 * day + 52) / 3060;
    format!(
        "Schism Tracker {:04}-{:02}-{:02}",
        year + (month + 2) / 12,
        (month + 2) % 12 + 1,
        day - (month * 306 + 5) / 10 + 1
    )
}

// ---------------------------------------------------------------------
// Instruments
// ---------------------------------------------------------------------

/// The instrument at `offset`, or a default one if it is missing, cut
/// short, or not an instrument.
fn read_instrument(file: &Reader, offset: usize, cmwt: u16) -> Instrument {
    let parsed = (|| -> Result<Instrument> {
        if offset == 0 {
            return Err(LoadError::Truncated);
        }
        let mut reader = Reader::new(file.at(offset)?.bytes(INSTRUMENT_SIZE)?);
        if reader.bytes(4)? != b"IMPI" {
            return Err(LoadError::Invalid("not an instrument"));
        }
        if cmwt < 0x200 { read_old_instrument(&mut reader) } else { read_new_instrument(&mut reader) }
    })();
    parsed.unwrap_or_default()
}

fn new_note_action(value: u8) -> NewNoteAction {
    match value {
        1 => NewNoteAction::Continue,
        2 => NewNoteAction::Off,
        3 => NewNoteAction::Fade,
        _ => NewNoteAction::Cut,
    }
}

fn duplicate_check(value: u8) -> DuplicateCheck {
    match value {
        1 => DuplicateCheck::Note,
        2 => DuplicateCheck::Sample,
        3 => DuplicateCheck::Instrument,
        _ => DuplicateCheck::Off,
    }
}

/// The 120 pairs of (note to play, sample) that follow the header.
fn read_keymap(reader: &mut Reader) -> Result<Vec<(u8, u8)>> {
    let mut keymap = Vec::with_capacity(120);
    for key in 0..120u8 {
        let note = reader.u8()?;
        let sample = reader.u8()?;
        // A note out of range maps the key to itself, as libopenmpt does.
        keymap.push((if note < 120 { note + 1 } else { key + 1 }, sample));
    }
    Ok(keymap)
}

/// The instrument format since Impulse Tracker 2.0. The reader is just
/// past the `IMPI` tag.
fn read_new_instrument(reader: &mut Reader) -> Result<Instrument> {
    let mut instrument = Instrument { filename: reader.string(12)?, ..Instrument::default() };
    reader.skip(1)?;
    instrument.new_note_action = new_note_action(reader.u8()?);
    instrument.duplicate_check = duplicate_check(reader.u8()?);
    instrument.duplicate_action = match reader.u8()? {
        1 => DuplicateAction::Off,
        2 => DuplicateAction::Fade,
        _ => DuplicateAction::Cut,
    };
    // The file's unit is 1/1024 of full volume per tick.
    instrument.fadeout = reader.u16le()? as u32 * 64;
    instrument.pitch_pan_separation = reader.i8()?;
    instrument.pitch_pan_centre = reader.u8()?;
    instrument.global_volume = reader.u8()?.min(128);
    let default_pan = reader.u8()?;
    if default_pan & 0x80 == 0 {
        // Above 64 is not a panning; libopenmpt reads it as the centre.
        instrument.default_pan = Some(if default_pan <= 64 { (default_pan as u32 * 4).min(255) as u8 } else { 128 });
    }
    instrument.volume_swing = reader.u8()?;
    instrument.pan_swing = reader.u8()?;
    reader.skip(4)?; // tracker version, sample count, unused
    instrument.name = padded_text(reader.bytes(26)?);
    let cutoff = reader.u8()?;
    let resonance = reader.u8()?;
    instrument.cutoff = (cutoff & 0x80 != 0).then_some(cutoff & 0x7F);
    instrument.resonance = (resonance & 0x80 != 0).then_some(resonance & 0x7F);
    reader.skip(4)?; // MIDI channel, program, bank
    instrument.keymap = read_keymap(reader)?;
    instrument.volume_envelope = read_envelope(reader, 0)?;
    instrument.panning_envelope = read_envelope(reader, 32)?;
    instrument.pitch_envelope = read_envelope(reader, 32)?;
    Ok(instrument)
}

/// One 82-byte envelope of the new instrument format. `centre` is added to
/// the stored values: panning and pitch are stored as -32..=32.
fn read_envelope(reader: &mut Reader, centre: i16) -> Result<Envelope> {
    let flags = reader.u8()?;
    let count = reader.u8()?.min(25) as usize;
    let loop_start = reader.u8()?;
    let loop_end = reader.u8()?;
    let sustain_start = reader.u8()?;
    let sustain_end = reader.u8()?;
    let mut points: Vec<EnvelopePoint> = Vec::with_capacity(count);
    for index in 0..25 {
        let value = reader.i8()?;
        let mut tick = reader.u16le()?;
        if index >= count {
            continue;
        }
        let previous = points.last().map_or(0, |point| point.tick);
        if index > 0 && tick < previous {
            // MPT 1.07 could lose the high byte of a position (NoGap.it);
            // libopenmpt restores it. Failing that, never go backwards.
            if tick & 0xFF00 == 0 {
                tick |= previous & 0xFF00;
                if tick < previous {
                    tick = tick.saturating_add(0x100);
                }
            }
            tick = tick.max(previous);
        }
        points.push(EnvelopePoint { tick, value: (value as i16 + centre).clamp(0, 64) as u8 });
    }
    // An envelope starts at tick 0 wherever its first point claims to be;
    // the points after it were judged against that claim.
    if let Some(first) = points.first_mut() {
        first.tick = 0;
    }
    reader.skip(1)?;

    let mut envelope = Envelope {
        // An envelope without points has nothing to apply.
        enabled: flags & 0x01 != 0 && !points.is_empty(),
        carry: flags & 0x08 != 0,
        filter: flags & 0x80 != 0,
        points,
        loop_: None,
        sustain: None,
    };
    if let Some(last) = envelope.points.len().checked_sub(1) {
        // Impulse Tracker loops back when the envelope passes the loop's
        // end; one ending beyond the last point is never passed, and the
        // envelope plays out as if it had no loop.
        let span = |start: u8, end: u8| ((end as usize) <= last).then(|| (start.min(end), end));
        if flags & 0x02 != 0 {
            envelope.loop_ = span(loop_start, loop_end);
        }
        if flags & 0x04 != 0 {
            envelope.sustain = span(sustain_start, sustain_end);
        }
    }
    Ok(envelope)
}

/// The Impulse Tracker 1.x instrument format: a volume envelope only, with
/// byte-sized positions. The reader is just past the `IMPI` tag.
fn read_old_instrument(reader: &mut Reader) -> Result<Instrument> {
    let mut instrument = Instrument { filename: reader.string(12)?, ..Instrument::default() };
    reader.skip(1)?;
    let flags = reader.u8()?;
    let loop_start = reader.u8()?;
    let loop_end = reader.u8()?;
    let sustain_start = reader.u8()?;
    let sustain_end = reader.u8()?;
    reader.skip(2)?;
    // Twice as coarse as the new format's: 1/512 of full volume per tick.
    instrument.fadeout = reader.u16le()? as u32 * 128;
    instrument.new_note_action = new_note_action(reader.u8()?);
    // "Duplicate note check" is just on or off here.
    instrument.duplicate_check = duplicate_check(reader.u8()?);
    reader.skip(4)?; // tracker version, sample count, unused
    instrument.name = padded_text(reader.bytes(26)?);
    reader.skip(6)?;
    instrument.keymap = read_keymap(reader)?;
    // 200 bytes of the envelope already worked out tick by tick, then the
    // points it came from: (tick, value) pairs, ended by tick 0xFF.
    reader.skip(200)?;
    let mut points: Vec<EnvelopePoint> = Vec::with_capacity(25);
    for _ in 0..25 {
        let tick = reader.u8()?;
        let value = reader.u8()?;
        if tick == 0xFF {
            break;
        }
        let previous = points.last().map_or(0, |point| point.tick);
        let tick = if points.is_empty() { 0 } else { (tick as u16).max(previous) };
        points.push(EnvelopePoint { tick, value: value.min(64) });
    }
    let span = |start: u8, end: u8| ((start.max(end) as usize) < points.len()).then_some((start.min(end), end));
    let loop_ = if flags & 0x02 != 0 { span(loop_start, loop_end) } else { None };
    let sustain = if flags & 0x04 != 0 { span(sustain_start, sustain_end) } else { None };
    instrument.volume_envelope = Envelope {
        enabled: flags & 0x01 != 0 && !points.is_empty(),
        carry: false,
        filter: false,
        points,
        loop_,
        sustain,
    };
    Ok(instrument)
}

// ---------------------------------------------------------------------
// Samples
// ---------------------------------------------------------------------

struct LoadedSample {
    sample: Sample,
    warning: Option<&'static str>,
    adpcm: bool,
    /// Stored in eight bits.
    narrow: bool,
}

struct SampleHeader {
    filename: String,
    global_volume: u8,
    flags: u8,
    volume: u8,
    name: String,
    convert: u8,
    default_pan: u8,
    length: u32,
    loop_start: u32,
    loop_end: u32,
    c5_speed: u32,
    sustain_start: u32,
    sustain_end: u32,
    pointer: u32,
    vibrato_speed: u8,
    vibrato_depth: u8,
    vibrato_rate: u8,
    vibrato_waveform: u8,
}

fn read_sample_header(file: &Reader, offset: usize) -> Result<SampleHeader> {
    let mut reader = Reader::new(file.at(offset)?.bytes(SAMPLE_HEADER_SIZE)?);
    // The `IMPS` tag is not checked: Impulse Tracker does not either, and
    // some converters leave it out of empty slots.
    reader.skip(4)?;
    let filename = reader.string(12)?;
    reader.skip(1)?;
    Ok(SampleHeader {
        filename,
        global_volume: reader.u8()?,
        flags: reader.u8()?,
        volume: reader.u8()?,
        name: padded_text(reader.bytes(26)?),
        convert: reader.u8()?,
        default_pan: reader.u8()?,
        length: reader.u32le()?,
        loop_start: reader.u32le()?,
        loop_end: reader.u32le()?,
        c5_speed: reader.u32le()?,
        sustain_start: reader.u32le()?,
        sustain_end: reader.u32le()?,
        pointer: reader.u32le()?,
        vibrato_speed: reader.u8()?,
        vibrato_depth: reader.u8()?,
        vibrato_rate: reader.u8()?,
        vibrato_waveform: reader.u8()?,
    })
}

/// A loop over `start..end` of a sample `length` frames long, or none if
/// that is not a range.
fn sample_loop(enabled: bool, ping_pong: bool, start: u32, end: u32, length: usize) -> Loop {
    let end = end.min(length.min(u32::MAX as usize) as u32);
    if !enabled || start >= end {
        return Loop::default();
    }
    Loop { kind: if ping_pong { LoopKind::PingPong } else { LoopKind::Forward }, start, end }
}

/// The sample whose header is at `offset`; an empty sample if there is no
/// header. `frame_budget` is what is left of the decoded values the whole
/// file may produce.
fn read_sample(file: &Reader, offset: usize, song: &Header, origin: &Origin, frame_budget: &mut usize) -> LoadedSample {
    let mut loaded = LoadedSample {
        sample: Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() },
        warning: None,
        adpcm: false,
        narrow: false,
    };
    if offset == 0 {
        return loaded;
    }
    let Ok(header) = read_sample_header(file, offset) else {
        loaded.warning = Some("header missing");
        return loaded;
    };
    let sample = &mut loaded.sample;
    sample.name = header.name;
    sample.filename = header.filename;
    sample.volume = header.volume.min(64);
    sample.global_volume = header.global_volume.min(64);
    if header.default_pan & 0x80 != 0 {
        sample.panning = Some(((header.default_pan & 0x7F) as u32 * 4).min(255) as u8);
    }
    // A sample cannot play at 0 Hz; these are libopenmpt's substitutes.
    sample.c5_speed = match header.c5_speed {
        0 => 8363,
        speed => speed.max(256),
    };
    sample.vibrato.rate = header.vibrato_speed;
    sample.vibrato.depth = header.vibrato_depth & 0x7F;
    sample.vibrato.sweep = header.vibrato_rate;
    sample.vibrato.waveform = header.vibrato_waveform;

    let flags = header.flags;
    let has_data = flags & SAMPLE_HAS_DATA != 0 || !origin.trust_data_flag;
    let length = if has_data { header.length as usize } else { 0 };
    let bits16 = flags & SAMPLE_16BIT != 0;
    loaded.narrow = !bits16;
    // Impulse Tracker before 2.14 had no stereo samples but could leave the
    // flag set on ones it imported.
    let stereo = flags & SAMPLE_STEREO != 0 && song.cwtv >= 0x0214;
    // The budget counts values, and a stereo frame is two of them.
    let channels = if stereo { 2 } else { 1 };
    let frames = length.min(MAX_SAMPLE_FRAMES).min(*frame_budget / channels);
    if frames < length {
        loaded.warning = Some("longer than the file allows, shortened");
    }
    *frame_budget -= frames * channels;

    if frames > 0 {
        match file.at(header.pointer as usize) {
            Err(_) => {
                sample.data = vec![0; frames];
                loaded.warning = Some("data missing");
            }
            Ok(mut reader) => {
                if flags & SAMPLE_COMPRESSED != 0 {
                    // The "delta" bit is how IT 2.15 marks its variant.
                    let it215 = header.convert & CVT_DELTA != 0;
                    let (left, mut complete) = compression::decompress(&mut reader, frames, bits16, it215);
                    sample.data = left;
                    if stereo {
                        // The right channel follows as blocks of its own.
                        let (right, right_complete) = compression::decompress(&mut reader, frames, bits16, it215);
                        sample.right = right;
                        complete &= right_complete;
                    }
                    if !complete {
                        loaded.warning = Some("packed data damaged or cut short");
                    }
                } else if !bits16 && header.convert == CVT_ADPCM {
                    // The MODPlugin's packing: a table of sixteen steps,
                    // then half a byte a frame, low half first, each
                    // naming the step to take from the frame before.
                    let table = reader.bytes_lenient(16);
                    let packed = reader.bytes_lenient(frames.div_ceil(2));
                    let (data, complete) =
                        crate::load::reader::modplug_adpcm(if stereo { &[] } else { table }, packed, frames);
                    if !complete {
                        loaded.warning = Some("ADPCM data cut short");
                    }
                    sample.data = data;
                    loaded.adpcm = true;
                } else {
                    let pcm = Pcm {
                        bits16,
                        unsigned: header.convert & CVT_SIGNED == 0,
                        delta: header.convert & CVT_DELTA != 0,
                        big_endian: header.convert & CVT_BIG_ENDIAN != 0,
                        // Left block, then right block.
                        stereo: stereo.then_some(false),
                    };
                    let wanted = pcm.byte_len(frames);
                    let bytes = reader.bytes_lenient(wanted);
                    if bytes.len() < wanted {
                        loaded.warning = Some("data cut short");
                    }
                    (sample.data, sample.right) = pcm.decode(bytes, frames);
                }
            }
        }
        if stereo {
            // Whatever went wrong above, both channels are the same length.
            sample.right.resize(frames, 0);
        }
    }

    sample.loop_ =
        sample_loop(flags & SAMPLE_LOOP != 0, flags & SAMPLE_PINGPONG != 0, header.loop_start, header.loop_end, frames);
    sample.sustain = sample_loop(
        flags & SAMPLE_SUSTAIN != 0,
        flags & SAMPLE_PINGPONG_SUSTAIN != 0,
        header.sustain_start,
        header.sustain_end,
        frames,
    );
    loaded
}

/// IT 2.14 / 2.15 sample compression.
///
/// A packed sample is a run of blocks, each a 16-bit byte count followed by
/// a little-endian bit stream that decodes to 0x8000 bytes of sample
/// (0x8000 8-bit or 0x4000 16-bit values). The stream holds differences
/// between successive values in fields whose width changes as it goes:
/// some field values are reserved to announce a new width. IT 2.15 stores
/// the differences of the differences.
mod compression {
    use crate::load::reader::Reader;

    /// Little-endian bit fields from one block.
    struct Bits<'a> {
        data: &'a [u8],
        next: usize,
        hold: u64,
        held: u32,
    }

    impl Bits<'_> {
        /// The next `count` bits (at most 32), or `None` once the block
        /// runs out.
        fn read(&mut self, count: u32) -> Option<u32> {
            while self.held < count {
                let byte = *self.data.get(self.next)?;
                self.next += 1;
                self.hold |= (byte as u64) << self.held;
                self.held += 8;
            }
            let value = (self.hold & ((1u64 << count) - 1)) as u32;
            self.hold >>= count;
            self.held -= count;
            Some(value)
        }
    }

    /// Decodes one channel of `frames` frames from the blocks at `reader`,
    /// leaving it after the last block used. The result always has `frames`
    /// frames; the flag is false if any of them are silence standing in for
    /// data that was missing or damaged.
    pub fn decompress(reader: &mut Reader, frames: usize, bits16: bool, it215: bool) -> (Vec<i16>, bool) {
        let block_frames = if bits16 { 0x4000 } else { 0x8000 };
        let mut out: Vec<i16> = Vec::new();
        let mut complete = true;
        // Empty blocks are not something a packer writes. libopenmpt steps
        // over them; so does this, but not through a whole file of zeros.
        let mut empty_blocks = 0;
        while out.len() < frames {
            let Ok(size) = reader.u16le() else { break };
            if size == 0 {
                empty_blocks += 1;
                if empty_blocks > 64 {
                    break;
                }
                continue;
            }
            let block = reader.bytes_lenient(size as usize);
            let end = out.len() + (frames - out.len()).min(block_frames);
            decode_block(block, end, bits16, it215, &mut out);
            if out.len() < end {
                // A damaged block: keep the ones after it in their place.
                complete = false;
                out.resize(end, 0);
            }
        }
        if out.len() < frames {
            complete = false;
            out.resize(frames, 0);
        }
        (out, complete)
    }

    /// A new width is sent as its rank among the widths other than the
    /// current one.
    fn other_width(width: u32, rank: u32) -> u32 {
        if rank + 1 >= width { rank + 2 } else { rank + 1 }
    }

    /// Appends one block's values to `out` until it is `end` long or the
    /// block proves damaged.
    fn decode_block(block: &[u8], end: usize, bits16: bool, it215: bool, out: &mut Vec<i16>) {
        let mut bits = Bits { data: block, next: 0, hold: 0, held: 0 };
        // The widest field carries a whole value plus a flag bit.
        let full_width: u32 = if bits16 { 17 } else { 9 };
        let mut width = full_width;
        // Running sums of the differences. Wider than the sample, which
        // does no harm: only the low bits are kept at the end.
        let mut first: i32 = 0;
        let mut second: i32 = 0;
        while out.len() < end {
            if width == 0 || width > full_width {
                return;
            }
            let Some(field) = bits.read(width) else { return };
            let top_bit = 1u32 << (width - 1);
            if width <= 6 {
                // Narrow fields: the most negative value is the marker,
                // and the new width follows in a field of its own.
                if field == top_bit {
                    let Some(rank) = bits.read(if bits16 { 4 } else { 3 }) else { return };
                    width = other_width(width, rank);
                    continue;
                }
            } else if width < full_width {
                // Medium fields: a band of values around the middle of the
                // range, one per other width.
                let band = if bits16 { 8 } else { 4 };
                if field >= top_bit - band && field < top_bit + band {
                    width = other_width(width, field - (top_bit - band));
                    continue;
                }
            } else if field & top_bit != 0 {
                // Full width: the flag bit set means the rest is a width.
                width = (field & !top_bit) + 1;
                continue;
            }
            // Sign-extend the field. (At full width the flag bit is clear
            // and the value's own sign bit falls to the truncation below.)
            let delta = if field & top_bit != 0 { field as i32 - ((top_bit as i32) << 1) } else { field as i32 };
            first = first.wrapping_add(delta);
            second = second.wrapping_add(first);
            let value = if it215 { second } else { first };
            out.push(if bits16 { value as i16 } else { ((value as i8) as i16) << 8 });
        }
    }
}

// ---------------------------------------------------------------------
// Patterns
// ---------------------------------------------------------------------

/// The row count and packed data of the pattern at `offset`, or `None`
/// for a pattern that is not stored (an empty one of 64 rows).
fn locate_pattern<'a>(file: &Reader<'a>, offset: usize) -> Option<(usize, &'a [u8])> {
    if offset == 0 {
        return None;
    }
    let mut reader = file.at(offset).ok()?;
    let packed_length = reader.u16le().ok()? as usize;
    let rows = reader.u16le().ok()? as usize;
    reader.skip(4).ok()?;
    if !(1..=MAX_ROWS).contains(&rows) {
        return None;
    }
    Some((rows, reader.bytes_lenient(packed_length)))
}

/// Whether the pattern at `offset` is stored with a row count no pattern
/// can have (or is cut off before it says). Unlike a pattern with no
/// offset, or one past the end of the file, such a pattern is not an empty
/// one: it is not there at all.
fn pattern_is_absent(file: &Reader, offset: usize) -> bool {
    if offset == 0 {
        return false;
    }
    let Ok(mut reader) = file.at(offset) else { return false };
    let _ = reader.u16le();
    let rows = reader.u16le().unwrap_or(0) as usize;
    reader.skip(4).is_err() || !(1..=MAX_ROWS).contains(&rows)
}

/// A volume column byte as a command and its value.
fn volume_column(byte: u8, vibrato_speed_quirk: bool) -> (VolCmd, u8) {
    match byte {
        0..=64 => (VolCmd::Volume, byte),
        65..=74 => (VolCmd::FineUp, byte - 65),
        75..=84 => (VolCmd::FineDown, byte - 75),
        85..=94 => (VolCmd::SlideUp, byte - 85),
        95..=104 => (VolCmd::SlideDown, byte - 95),
        105..=114 => (VolCmd::PortaDown, byte - 105),
        115..=124 => (VolCmd::PortaUp, byte - 115),
        128..=192 => (VolCmd::Panning, byte - 128),
        193..=202 => (VolCmd::TonePorta, byte - 193),
        // See `Origin::vibrato_speed_quirk`. A zero stays a depth, as in
        // libopenmpt.
        204..=212 if vibrato_speed_quirk => (VolCmd::VibratoSpeed, byte - 203),
        203..=212 => (VolCmd::VibratoDepth, byte - 203),
        _ => (VolCmd::None, 0),
    }
}

/// Walks a pattern's packed data. For every entry `visit` gets the row,
/// the zero-based channel, the entry's mask and a cell holding the fields
/// the mask selects: bits 0..=3 mean note, instrument, volume column and
/// effect are stored in the entry, bits 4..=7 that they repeat the last
/// ones stored for the channel.
///
/// Each entry starts with a channel byte; 0 ends the row. Its top bit says
/// a new mask follows, otherwise the channel's previous mask applies.
/// The channel is the low seven bits less one, as in libopenmpt, where
/// Impulse Tracker takes `(byte - 1) & 63`: the same for channels 1..=64,
/// and what OpenMPT writes for those above.
fn unpack_pattern(data: &[u8], rows: usize, vibrato_speed_quirk: bool, mut visit: impl FnMut(usize, usize, u8, Cell)) {
    let mut reader = Reader::new(data);
    let mut masks = [0u8; MAX_CHANNELS];
    let mut memory = [Cell::default(); MAX_CHANNELS];
    let mut row = 0;
    // Data that stops inside an entry ends the pattern there.
    while row < rows {
        let Ok(channel_byte) = reader.u8() else { return };
        if channel_byte == 0 {
            row += 1;
            continue;
        }
        let channel = ((channel_byte & 0x7F) as usize).saturating_sub(1);
        let (Some(mask), Some(last)) = (masks.get_mut(channel), memory.get_mut(channel)) else { return };
        if channel_byte & 0x80 != 0 {
            let Ok(new_mask) = reader.u8() else { return };
            *mask = new_mask;
        }
        let mask = *mask;

        if mask & 0x01 != 0 {
            let Ok(note) = reader.u8() else { return };
            // Impulse Tracker's reading. libopenmpt differs on two points:
            // 120..=127 are notes above B-9 there, and 253 is no note.
            last.note = match note {
                0..=119 => note + 1,
                255 => NOTE_OFF,
                254 => NOTE_CUT,
                _ => NOTE_FADE,
            };
        }
        if mask & 0x02 != 0 {
            let Ok(instrument) = reader.u8() else { return };
            last.instrument = instrument;
        }
        if mask & 0x04 != 0 {
            let Ok(volume) = reader.u8() else { return };
            (last.vol_cmd, last.vol) = volume_column(volume, vibrato_speed_quirk);
        }
        if mask & 0x08 != 0 {
            let Ok(effect) = reader.u8() else { return };
            let Ok(param) = reader.u8() else { return };
            // Stored even when the effect is not one: a parameter alone
            // must still replace the remembered effect.
            // 28 is OpenMPT's `\xx`, a `Zxx` that slides.
            last.effect = if (1..=26).contains(&effect) || effect == 28 { effect } else { 0 };
            last.param = param;
        }
        visit(row, channel, mask, *last);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quirks::Quirk;
    use crate::module::NOTE_NONE;

    const HEADER_SIZE: usize = 0xC0;

    // -- A minimal file writer ---------------------------------------

    #[derive(Default)]
    struct TestFile {
        flags: u16,
        special: u16,
        cwtv: u16,
        cmwt: u16,
        orders: Vec<u8>,
        channel_pan: Vec<u8>,
        /// Goes between the offset tables and the first block.
        extra: Vec<u8>,
        instruments: Vec<Vec<u8>>,
        /// 80-byte headers, and the data their pointer is to address.
        samples: Vec<(Vec<u8>, Vec<u8>)>,
        /// Row count and packed data; `None` for an offset of 0.
        patterns: Vec<Option<(u16, Vec<u8>)>>,
        message: Vec<u8>,
    }

    impl TestFile {
        fn new() -> TestFile {
            TestFile { flags: FLAG_STEREO, cwtv: 0x0214, cmwt: 0x0214, orders: vec![0, 255], ..TestFile::default() }
        }

        fn build(&self) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"IMPM");
            let mut name = b"test song".to_vec();
            name.resize(26, 0);
            out.extend_from_slice(&name);
            out.extend_from_slice(&[4, 16]);
            for value in [self.orders.len(), self.instruments.len(), self.samples.len(), self.patterns.len()] {
                out.extend_from_slice(&(value as u16).to_le_bytes());
            }
            for value in [self.cwtv, self.cmwt, self.flags, self.special] {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&[128, 48, 6, 125, 128, 0]);
            out.extend_from_slice(&(self.message.len() as u16).to_le_bytes());
            let message_offset_at = out.len();
            out.extend_from_slice(&[0; 8]);
            let mut pan = self.channel_pan.clone();
            pan.resize(64, 32);
            out.extend_from_slice(&pan);
            out.extend_from_slice(&[64; 64]);
            assert_eq!(out.len(), HEADER_SIZE);
            out.extend_from_slice(&self.orders);

            let tables_at = out.len();
            let entries = self.instruments.len() + self.samples.len() + self.patterns.len();
            out.resize(tables_at + entries * 4, 0);
            let mut entry = tables_at;
            let mut point = |out: &mut Vec<u8>, to: usize| {
                out[entry..entry + 4].copy_from_slice(&(to as u32).to_le_bytes());
                entry += 4;
            };

            out.extend_from_slice(&self.extra);
            if !self.message.is_empty() {
                let at = out.len() as u32;
                out[message_offset_at..message_offset_at + 4].copy_from_slice(&at.to_le_bytes());
                out.extend_from_slice(&self.message);
            }
            for instrument in &self.instruments {
                let at = out.len();
                point(&mut out, at);
                out.extend_from_slice(instrument);
            }
            for (header, data) in &self.samples {
                assert_eq!(header.len(), SAMPLE_HEADER_SIZE);
                let at = out.len();
                point(&mut out, at);
                out.extend_from_slice(header);
                let pointer = (out.len() as u32).to_le_bytes();
                out[at + 0x48..at + 0x4C].copy_from_slice(&pointer);
                out.extend_from_slice(data);
            }
            for pattern in &self.patterns {
                match pattern {
                    None => point(&mut out, 0),
                    Some((rows, packed)) => {
                        let at = out.len();
                        point(&mut out, at);
                        out.extend_from_slice(&(packed.len() as u16).to_le_bytes());
                        out.extend_from_slice(&rows.to_le_bytes());
                        out.extend_from_slice(&[0; 4]);
                        out.extend_from_slice(packed);
                    }
                }
            }
            out
        }
    }

    fn sample_header(flags: u8, convert: u8, length: u32) -> Vec<u8> {
        let mut out = b"IMPS".to_vec();
        out.extend_from_slice(b"FILE.RAW\0\0\0\0\0");
        out.extend_from_slice(&[48, flags, 40]);
        let mut name = b"a sample".to_vec();
        name.resize(26, 0);
        out.extend_from_slice(&name);
        out.extend_from_slice(&[convert, 0x80 | 16]);
        for value in [length, 2, 6, 22050, 1, 4, 0] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&[5, 6, 7, 2]);
        out
    }

    fn new_instrument() -> Vec<u8> {
        let mut out = b"IMPI".to_vec();
        out.extend_from_slice(b"INST.ITI\0\0\0\0\0");
        out.extend_from_slice(&[2, 3, 1]); // NNA off, DCT instrument, DCA off
        out.extend_from_slice(&100u16.to_le_bytes());
        out.extend_from_slice(&[0xF0, 48, 100, 16, 9, 8]); // PPS -16, PPC, GbV, DfP, RV, RP
        out.extend_from_slice(&[0; 4]);
        let mut name = b"lead\0with gap".to_vec();
        name.resize(26, 0);
        out.extend_from_slice(&name);
        out.extend_from_slice(&[0x80 | 100, 20, 0, 0, 0, 0]); // cutoff set, resonance not
        for key in 0..120u8 {
            out.extend_from_slice(&[if key == 3 { 200 } else { 119 - key }, key % 5]);
        }
        // Volume: on, loop and sustain, three points.
        let envelope = |flags: u8, points: &[(i8, u16)], loops: [u8; 4]| {
            let mut out = vec![flags, points.len() as u8];
            out.extend_from_slice(&loops);
            for index in 0..25 {
                let (value, tick) = points.get(index).copied().unwrap_or((0, 0));
                out.push(value as u8);
                out.extend_from_slice(&tick.to_le_bytes());
            }
            out.push(0);
            out
        };
        out.extend(envelope(0x07, &[(64, 0), (32, 10), (0, 40)], [0, 1, 1, 9]));
        out.extend(envelope(0x09, &[(-32, 0), (32, 20)], [0, 0, 0, 0]));
        out.extend(envelope(0x81, &[(0, 5), (-8, 300), (8, 44)], [0, 0, 0, 0]));
        out.extend_from_slice(&[0; 4]);
        assert_eq!(out.len(), INSTRUMENT_SIZE);
        out
    }

    fn old_instrument() -> Vec<u8> {
        let mut out = b"IMPI".to_vec();
        out.extend_from_slice(b"OLD.ITI\0\0\0\0\0\0");
        out.extend_from_slice(&[0x03, 0, 1, 7, 8, 0, 0]); // on + loop; loop 0..1; sustain out of range
        out.extend_from_slice(&64u16.to_le_bytes());
        out.extend_from_slice(&[3, 1]); // NNA fade, DNC on
        out.extend_from_slice(&[0; 4]);
        let mut name = b"old one".to_vec();
        name.resize(26, 0);
        out.extend_from_slice(&name);
        out.extend_from_slice(&[0; 6]);
        for key in 0..120u8 {
            out.extend_from_slice(&[key, 1]);
        }
        out.extend_from_slice(&[0; 200]);
        let mut nodes = vec![0, 64, 16, 20, 0xFF, 0];
        nodes.resize(50, 0);
        out.extend_from_slice(&nodes);
        assert_eq!(out.len(), INSTRUMENT_SIZE);
        out
    }

    // -- A minimal packer --------------------------------------------

    /// Packs `values` (already as wide as the sample) the way IT 2.14 or
    /// 2.15 does, except that each block switches to `width` after its
    /// first two values and stays there.
    fn pack(values: &[i32], bits16: bool, it215: bool, width: u32) -> Vec<u8> {
        let (full_width, block_frames, value_bits) = if bits16 { (17, 0x4000, 16) } else { (9, 0x8000, 8) };
        let wrap = |value: i32| -> i32 { if bits16 { value as i16 as i32 } else { value as i8 as i32 } };
        let mut out = Vec::new();
        for block in values.chunks(block_frames) {
            let mut bits: Vec<bool> = Vec::new();
            let mut put = |value: u32, count: u32| {
                for bit in 0..count {
                    bits.push(value >> bit & 1 != 0);
                }
            };
            let (mut previous, mut previous_delta) = (0i32, 0i32);
            for (index, value) in block.iter().enumerate() {
                // A block starts from nothing, so its first two differences
                // can be anything: they stay at full width.
                if index == 2 && width != full_width {
                    put(1 << (full_width - 1) | (width - 1), full_width);
                }
                let mut delta = wrap(value - previous);
                previous = *value;
                if it215 {
                    let first = delta;
                    delta = wrap(delta - previous_delta);
                    previous_delta = first;
                }
                if width == full_width || index < 2 {
                    put(delta as u32 & ((1 << value_bits) - 1), full_width);
                    continue;
                }
                let top_bit = 1u32 << (width - 1);
                let field = delta as u32 & ((top_bit << 1) - 1);
                let sign_extended =
                    if field & top_bit != 0 { field as i32 - ((top_bit as i32) << 1) } else { field as i32 };
                assert_eq!(sign_extended, delta, "difference does not fit {width} bits");
                if width <= 6 {
                    assert_ne!(field, top_bit, "difference is the width marker");
                } else {
                    let band = if bits16 { 8 } else { 4 };
                    assert!(field < top_bit - band || field >= top_bit + band, "difference is a width marker");
                }
                put(field, width);
            }
            let bytes: Vec<u8> = bits
                .chunks(8)
                .map(|byte| byte.iter().enumerate().fold(0, |acc, (i, bit)| acc | (*bit as u8) << i))
                .collect();
            out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&bytes);
        }
        out
    }

    /// A deterministic wave whose successive differences (and their
    /// differences) stay within `step`.
    fn wave(count: usize, step: i32, limit: i32) -> Vec<i32> {
        let mut state = 0x1234_5678u32;
        let (mut value, mut slope) = (0i32, 0i32);
        (0..count)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let nudge = (state >> 16) as i32 % 3 - 1;
                slope = (slope + nudge).clamp(-step, step);
                if value + slope > limit || value + slope < -limit {
                    slope = -slope;
                }
                value += slope;
                value
            })
            .collect()
    }

    fn unpack(packed: &[u8], frames: usize, bits16: bool, it215: bool) -> (Vec<i16>, bool, usize) {
        let mut reader = Reader::new(packed);
        let (data, complete) = compression::decompress(&mut reader, frames, bits16, it215);
        (data, complete, reader.pos())
    }

    // -- Tests -------------------------------------------------------

    #[test]
    fn rejects_other_formats() {
        assert_eq!(load(b"").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"IMP").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"Extended Module: something else entirely").err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(b"IMPM").err(), Some(LoadError::Truncated));
    }

    #[test]
    fn header_orders_and_channels() {
        let mut file = TestFile::new();
        file.flags = FLAG_STEREO | FLAG_LINEAR_SLIDES | FLAG_COMPATIBLE_GXX;
        file.special = SPECIAL_MESSAGE;
        file.orders = vec![0, 254, 1, 255, 0, 255, 255];
        file.channel_pan = vec![0, 64, 0x80 | 16, 100, 0xFF];
        file.message = b"first line\rsecond\r\n\rlast  \r\0junk".to_vec();
        // Channel 5 (index 4) is the highest with data.
        file.patterns = vec![Some((2, vec![0x85, 0x01, 60, 0, 0])), None];
        let module = load(&file.build()).unwrap();

        assert_eq!(module.format, Format::It);
        assert_eq!(module.format_name, "Impulse Tracker 2.14");
        assert_eq!(module.title, "test song");
        assert_eq!(module.message, "first line\nsecond\n\nlast");
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 1, ORDER_END, 0]);
        assert!(module.linear_slides && module.compatible_gxx && !module.old_effects && !module.use_instruments);
        assert_eq!((module.initial_speed, module.initial_tempo), (6, 125));
        assert_eq!((module.global_volume, module.mix_volume, module.pan_separation), (128, 48, 128));
        assert_eq!((module.rows_per_beat, module.rows_per_measure), (4, 16));

        assert_eq!(module.channels, 5);
        assert_eq!(module.channel_settings.len(), 5);
        let settings = &module.channel_settings;
        assert_eq!((settings[0].pan, settings[1].pan), (0, 255));
        assert_eq!((settings[2].pan, settings[2].muted), (64, true));
        assert_eq!((settings[3].pan, settings[3].surround, settings[3].muted), (128, true, false));
        assert_eq!(settings[4], ChannelSetting::default());

        assert_eq!(module.patterns.len(), 2);
        assert_eq!((module.patterns[0].rows, module.patterns[0].cells.len()), (2, 10));
        assert_eq!((module.patterns[1].rows, module.patterns[1].cells.len()), (64, 320));
        assert_eq!(module.cell(0, 0, 4).unwrap().note, 61);
        assert!(module.patterns[1].cells.iter().all(Cell::is_empty));

        // Without the stereo flag every channel sits in the centre.
        file.flags = 0;
        let mono = load(&file.build()).unwrap();
        assert!(mono.channel_settings.iter().all(|setting| setting.pan == 128 && !setting.surround));
        assert!(mono.channel_settings[2].muted);
    }

    #[test]
    fn pattern_unpacking_with_mask_reuse() {
        #[rustfmt::skip]
        let packed = vec![
            // Row 0: channel 1 with everything; channel 3 with a note off.
            0x81, 0x0F, 48, 7, 40, 10, 0x21,
            0x83, 0x01, 255,
            0,
            // Row 1: channel 1 reuses its mask with new values; channel 3
            // reuses its mask (note only).
            0x01, 119, 8, 128 + 32, 27, 0x55,
            0x03, 254,
            0,
            // Row 2: channel 1 repeats note and instrument, new volume.
            0x81, 0x34, 203 + 4,
            // Channel 2 repeats an effect it never had: nothing.
            0x82, 0x80,
            0,
            // Row 3: channel 1 repeats everything; channel 3 fades.
            0x81, 0xF0,
            0x83, 0x01, 200,
            0,
            // Row 4: channel 1's mask is still "repeat everything".
            0x01,
            0,
            // Row 5: cut off in the middle of an entry.
            0x81, 0x03, 50,
        ];
        let mut file = TestFile::new();
        file.patterns = vec![Some((8, packed))];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.channels, 3);
        assert_eq!(module.patterns[0].cells.len(), 24);
        let cell = |row, channel| *module.cell(0, row, channel).unwrap();

        let full = Cell { note: 49, instrument: 7, vol_cmd: VolCmd::Volume, vol: 40, effect: 10, param: 0x21 };
        assert_eq!(cell(0, 0), full);
        assert_eq!(cell(0, 2), Cell { note: NOTE_OFF, ..Cell::default() });
        // Effect 27 is not a letter: no effect, but the parameter stays.
        let second = Cell { note: 120, instrument: 8, vol_cmd: VolCmd::Panning, vol: 32, effect: 0, param: 0x55 };
        assert_eq!(cell(1, 0), second);
        assert_eq!(cell(1, 2), Cell { note: NOTE_CUT, ..Cell::default() });
        let third = Cell { note: 120, instrument: 8, vol_cmd: VolCmd::VibratoDepth, vol: 4, ..Cell::default() };
        assert_eq!(cell(2, 0), third);
        assert!(cell(2, 1).is_empty());
        let repeated = Cell { param: 0x55, ..third };
        assert_eq!(cell(3, 0), repeated);
        assert_eq!(cell(3, 2), Cell { note: NOTE_FADE, ..Cell::default() });
        assert_eq!(cell(4, 0), repeated);
        assert_eq!(cell(4, 2).note, NOTE_NONE);
        // The entry that was cut short is dropped, and so is the rest.
        assert!((5..8).all(|row| (0..3).all(|channel| cell(row, channel).is_empty())));
    }

    #[test]
    fn channels_above_64_and_repeat_only_entries() {
        // Channel 70 has a note; channel 100 only ever repeats.
        let packed = vec![0x80 | 70, 0x01, 12, 0x80 | 100, 0x10, 0];
        let mut file = TestFile::new();
        file.patterns = vec![Some((1, packed))];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.channels, 70);
        assert_eq!(module.channel_settings.len(), 70);
        assert_eq!(module.channel_settings[69], ChannelSetting::default());
        assert_eq!(module.cell(0, 0, 69).unwrap().note, 13);
    }

    #[test]
    fn optional_header_data() {
        // Edit history (two entries), MIDI macros, then ModPlug's pattern
        // and channel names: twelve channels named, three used.
        let mut file = TestFile::new();
        file.special = SPECIAL_HISTORY | SPECIAL_MIDI;
        file.extra = vec![2, 0];
        file.extra.extend_from_slice(&[0; 16]);
        file.extra.extend_from_slice(&[0; 4896]);
        file.extra.extend_from_slice(b"PNAM\x20\0\0\0");
        file.extra.extend_from_slice(&[b'p'; 32]);
        file.extra.extend_from_slice(b"CNAM\xF0\0\0\0");
        file.extra.extend_from_slice(&[b'c'; 240]);
        file.patterns = vec![Some((1, vec![0x83, 0x01, 60, 0]))];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.channels, 12);
        assert_eq!(module.channel_settings.len(), 12);
        assert_eq!(module.patterns[0].cells.len(), 12);
        // With its edit history present this is Impulse Tracker's work.
        assert_eq!(module.tracker, "Impulse Tracker 2.14");
        use crate::quirks::Quirk;
        assert!(module.quirks.has(Quirk::EnvelopesSkipTicks));
        // Each release's ways go by the version it leaves.
        let stamp = file.cwtv;
        for (cwtv, early, third) in [(0x0212, true, false), (0x0215, true, false), (0x0216, false, true), (0x0217, false, false)] {
            file.cwtv = cwtv;
            let quirks = load(&file.build()).unwrap().quirks;
            assert_eq!((quirks.has(Quirk::ImpulseTracker214), quirks.has(Quirk::OffsetNeedsNote)), (early, third), "{cwtv:x}");
        }
        file.cwtv = stamp;

        // Without the names the patterns decide.
        file.extra.truncate(2 + 16 + 4896);
        assert_eq!(load(&file.build()).unwrap().channels, 3);

        // The history flag alone, as old Schism Tracker sets it: what
        // follows is not history and nothing goes wrong.
        file.special = SPECIAL_HISTORY;
        file.extra = Vec::new();
        file.instruments = vec![new_instrument()];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.channels, 3);
        assert_eq!(module.tracker, "Unknown");
    }

    #[test]
    fn volume_column_ranges() {
        let expected = [
            (0, VolCmd::Volume, 0),
            (64, VolCmd::Volume, 64),
            (65, VolCmd::FineUp, 0),
            (74, VolCmd::FineUp, 9),
            (75, VolCmd::FineDown, 0),
            (84, VolCmd::FineDown, 9),
            (85, VolCmd::SlideUp, 0),
            (94, VolCmd::SlideUp, 9),
            (95, VolCmd::SlideDown, 0),
            (104, VolCmd::SlideDown, 9),
            (105, VolCmd::PortaDown, 0),
            (114, VolCmd::PortaDown, 9),
            (115, VolCmd::PortaUp, 0),
            (124, VolCmd::PortaUp, 9),
            (125, VolCmd::None, 0),
            (127, VolCmd::None, 0),
            (128, VolCmd::Panning, 0),
            (192, VolCmd::Panning, 64),
            (193, VolCmd::TonePorta, 0),
            (202, VolCmd::TonePorta, 9),
            (203, VolCmd::VibratoDepth, 0),
            (212, VolCmd::VibratoDepth, 9),
            (213, VolCmd::None, 0),
            (255, VolCmd::None, 0),
        ];
        for (byte, command, value) in expected {
            assert_eq!(volume_column(byte, false), (command, value), "byte {byte}");
        }
        assert_eq!(volume_column(203, true), (VolCmd::VibratoDepth, 0));
        assert_eq!(volume_column(207, true), (VolCmd::VibratoSpeed, 4));
    }

    #[test]
    fn it214_8bit_round_trip() {
        // More than two blocks, the last one partial.
        let values = wave(0x8000 * 2 + 1234, 3, 120);
        let expected: Vec<i16> = values.iter().map(|value| (*value as i16) << 8).collect();
        for width in [9, 8, 7, 5, 4] {
            let packed = pack(&values, false, false, width);
            let (data, complete, used) = unpack(&packed, values.len(), false, false);
            assert!(complete, "width {width}");
            assert_eq!(used, packed.len(), "width {width}");
            assert_eq!(data, expected, "width {width}");
        }
        // Full-scale jumps only fit the widest fields.
        let harsh: Vec<i32> = (0..1000).map(|i| if i % 3 == 0 { 127 } else { -128 + (i % 7) }).collect();
        let packed = pack(&harsh, false, false, 9);
        let (data, complete, _) = unpack(&packed, harsh.len(), false, false);
        assert!(complete);
        assert_eq!(data, harsh.iter().map(|value| (*value as i16) << 8).collect::<Vec<_>>());
    }

    #[test]
    fn it215_8bit_round_trip() {
        let values = wave(0x8000 + 77, 2, 100);
        let expected: Vec<i16> = values.iter().map(|value| (*value as i16) << 8).collect();
        for width in [9, 7, 4] {
            let packed = pack(&values, false, true, width);
            let (data, complete, used) = unpack(&packed, values.len(), false, true);
            assert!(complete && used == packed.len(), "width {width}");
            assert_eq!(data, expected, "width {width}");
            // Read as plain IT 2.14 the same stream gives something else.
            assert_ne!(unpack(&packed, values.len(), false, false).0, expected);
        }
    }

    #[test]
    fn it214_16bit_round_trip() {
        let values = wave(0x4000 * 2 + 999, 900, 30_000);
        let expected: Vec<i16> = values.iter().map(|value| *value as i16).collect();
        for width in [17, 16, 12, 11] {
            let packed = pack(&values, true, false, width);
            let (data, complete, used) = unpack(&packed, values.len(), true, false);
            assert!(complete && used == packed.len(), "width {width}");
            assert_eq!(data, expected, "width {width}");
        }
        let small = wave(5000, 12, 30_000);
        let expected: Vec<i16> = small.iter().map(|value| *value as i16).collect();
        for width in [6, 5] {
            let packed = pack(&small, true, false, width);
            assert_eq!(unpack(&packed, small.len(), true, false).0, expected, "width {width}");
        }
        let harsh: Vec<i32> = (0..3000).map(|i| if i % 2 == 0 { 32767 - i } else { -32768 + i * 3 }).collect();
        let packed = pack(&harsh, true, false, 17);
        assert_eq!(unpack(&packed, harsh.len(), true, false).0, harsh.iter().map(|v| *v as i16).collect::<Vec<_>>());
    }

    #[test]
    fn it215_16bit_round_trip() {
        let values = wave(0x4000 + 321, 700, 30_000);
        let expected: Vec<i16> = values.iter().map(|value| *value as i16).collect();
        for width in [17, 13] {
            let packed = pack(&values, true, true, width);
            let (data, complete, used) = unpack(&packed, values.len(), true, true);
            assert!(complete && used == packed.len(), "width {width}");
            assert_eq!(data, expected, "width {width}");
        }
    }

    #[test]
    fn width_changes_within_a_block() {
        // Hand-assembled 8-bit stream: 9 bits -> 4 bits -> 7 bits -> 9 bits.
        let mut bits: Vec<bool> = Vec::new();
        let mut put = |value: u32, count: u32| {
            for bit in 0..count {
                bits.push(value >> bit & 1 != 0);
            }
        };
        put(100, 9); // +100
        put(0x100 | 3, 9); // to width 4
        put(0b0011, 4); // +3
        put(0b1101, 4); // -3
        put(0b1000, 4); // marker...
        put(5, 3); // ...rank 5 among the others: width 7
        put(0x7F & (-20i32 as u32), 7); // -20
        put(64 - 4 + 7, 7); // rank 7: width 9
        put(0xFF & (-90i32 as u32), 9); // -90
        let bytes: Vec<u8> = bits
            .chunks(8)
            .map(|byte| byte.iter().enumerate().fold(0, |acc, (i, bit)| acc | (*bit as u8) << i))
            .collect();
        let mut packed = (bytes.len() as u16).to_le_bytes().to_vec();
        packed.extend_from_slice(&bytes);
        let (data, complete, _) = unpack(&packed, 5, false, false);
        assert!(complete);
        assert_eq!(data, [100, 103, 100, 80, -10].map(|value: i16| value << 8));
    }

    #[test]
    fn damaged_packed_data_is_padded() {
        let values = wave(0x8000 + 500, 3, 120);
        let expected: Vec<i16> = values.iter().map(|value| (*value as i16) << 8).collect();
        let packed = pack(&values, false, false, 7);
        let first_block = u16::from_le_bytes([packed[0], packed[1]]) as usize + 2;

        // Cut short inside the second block.
        let (data, complete, _) = unpack(&packed[..first_block + 100], values.len(), false, false);
        assert!(!complete);
        assert_eq!(data.len(), values.len());
        assert_eq!(data[..0x8000], expected[..0x8000]);
        assert!(data[0x8000 + 200..].iter().all(|value| *value == 0));

        // A first block that claims fewer bytes than it needs: it is
        // padded, and the second block still lands in its place.
        let mut short = packed.clone();
        short.drain(first_block - 1000..first_block);
        short[..2].copy_from_slice(&((first_block - 2 - 1000) as u16).to_le_bytes());
        let (data, complete, used) = unpack(&short, values.len(), false, false);
        assert!(!complete);
        assert_eq!(used, short.len());
        assert_eq!(data[0x8000..], expected[0x8000..]);
        assert_eq!(data[..1000], expected[..1000]);

        // An impossible width ends the block.
        let mut bad = vec![3, 0, 0xFF, 0xFF, 0xFF];
        bad.extend_from_slice(&[0; 16]);
        let (data, complete, _) = unpack(&bad, 10, false, false);
        assert!(!complete);
        assert_eq!(data, vec![0; 10]);

        // Nothing at all.
        assert_eq!(unpack(&[], 4, true, true), (vec![0; 4], false, 0));
        // Empty blocks are stepped over.
        let mut padded = vec![0, 0, 0, 0];
        padded.extend_from_slice(&pack(&[1, 2, 3], false, false, 9));
        assert_eq!(unpack(&padded, 3, false, false).0, vec![256, 512, 768]);
    }

    #[test]
    fn samples() {
        let values = wave(300, 3, 120);
        let right: Vec<i32> = values.iter().map(|value| -value / 2).collect();
        let mut stereo_packed = pack(&values, false, true, 7);
        stereo_packed.extend_from_slice(&pack(&right, false, true, 7));

        let mut file = TestFile::new();
        let loops = SAMPLE_LOOP | SAMPLE_SUSTAIN | SAMPLE_PINGPONG_SUSTAIN;
        file.samples = vec![
            // 1: packed 8-bit, IT 2.14.
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | loops, CVT_SIGNED, 300),
                pack(&values, false, false, 7),
            ),
            // 2: packed 8-bit stereo, IT 2.15.
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | SAMPLE_STEREO, CVT_SIGNED | CVT_DELTA, 300),
                stereo_packed,
            ),
            // 3: unsigned 8-bit.
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_PINGPONG | SAMPLE_LOOP, 0, 8),
                vec![0x80, 0x90, 0x70, 0xFF, 0, 1, 2, 3],
            ),
            // 4: signed 16-bit stereo, left block then right block.
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_16BIT | SAMPLE_STEREO, CVT_SIGNED, 2),
                vec![0x00, 0x10, 0x00, 0x20, 0x00, 0x30, 0x00, 0x40],
            ),
            // 5: no data flag, but a stale length.
            (sample_header(SAMPLE_LOOP, CVT_SIGNED, 100), vec![1; 100]),
            // 6: data cut short by the end of the file.
            (sample_header(SAMPLE_HAS_DATA | SAMPLE_LOOP, CVT_SIGNED, 8), vec![1, 2, 3]),
        ];
        // An edit timer in "reserved" marks this as Impulse Tracker's own
        // work, so the data flag is believed.
        let mut bytes = file.build();
        bytes[0x3C] = 1;
        let module = load(&bytes).unwrap();
        assert_eq!(module.samples.len(), 6);

        let widened = |value: i16| value << 8;
        let first = &module.samples[0];
        assert_eq!((first.name.as_str(), first.filename.as_str()), ("a sample", "FILE.RAW"));
        assert_eq!((first.volume, first.global_volume, first.panning), (40, 48, Some(64)));
        assert_eq!(first.c5_speed, 22050);
        assert_eq!(first.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!(first.sustain, Loop { kind: LoopKind::PingPong, start: 1, end: 4 });
        let vibrato = first.vibrato;
        assert_eq!((vibrato.rate, vibrato.depth, vibrato.sweep, vibrato.waveform), (5, 6, 7, 2));
        assert_eq!(first.data, values.iter().map(|value| widened(*value as i16)).collect::<Vec<_>>());

        // Stereo: both channels, each as long as the other.
        assert_eq!(module.samples[1].data, first.data);
        assert_eq!(module.samples[1].right, right.iter().map(|value| widened(*value as i16)).collect::<Vec<_>>());
        assert!(first.right.is_empty());
        assert!(!module.samples[1].loop_.is_active() && !module.samples[1].sustain.is_active());

        assert_eq!(module.samples[2].data, [0, 0x10, -0x10, 0x7F, -0x80, -0x7F, -0x7E, -0x7D].map(widened));
        assert_eq!(module.samples[2].loop_, Loop { kind: LoopKind::PingPong, start: 2, end: 6 });
        assert_eq!(module.samples[3].data, vec![0x1000, 0x2000]);
        assert_eq!(module.samples[3].right, vec![0x3000, 0x4000]);
        // Loops are discarded where the sample is too short for them.
        assert_eq!(module.samples[3].loop_, Loop::default());

        assert!(module.samples[4].data.is_empty());
        assert!(!module.samples[4].loop_.is_active());

        assert_eq!(module.samples[5].data, [1, 2, 3, 0, 0, 0, 0, 0].map(widened));
        assert_eq!(module.samples[5].loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert!(module.warnings.iter().any(|warning| warning.starts_with("sample 6")));

        // The same file without the edit timer could be from something
        // that never sets the data flag: the data is read.
        let module = load(&file.build()).unwrap();
        assert_eq!(module.samples[4].data, vec![256; 100]);
    }

    #[test]
    fn packed_stereo_round_trip() {
        // Long enough for each channel to need more than one block.
        let frames = 0x4000 + 700;
        let left = wave(frames, 700, 30_000);
        let right: Vec<i32> = wave(frames, 500, 20_000).iter().map(|value| -value).collect();
        let as_data = |values: &[i32]| values.iter().map(|value| *value as i16).collect::<Vec<_>>();
        let flags = SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | SAMPLE_16BIT | SAMPLE_STEREO | SAMPLE_LOOP;
        for it215 in [false, true] {
            let convert = if it215 { CVT_SIGNED | CVT_DELTA } else { CVT_SIGNED };
            let mut packed = pack(&left, true, it215, 13);
            let left_size = packed.len();
            packed.extend_from_slice(&pack(&right, true, it215, 13));
            let mut file = TestFile::new();
            file.samples = vec![(sample_header(flags, convert, frames as u32), packed.clone())];
            let module = load(&file.build()).unwrap();
            let sample = &module.samples[0];
            assert_eq!(sample.data, as_data(&left), "IT 2.15: {it215}");
            assert_eq!(sample.right, as_data(&right), "IT 2.15: {it215}");
            // Loop points count frames, whatever the channel count.
            assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
            assert!(module.warnings.is_empty());

            // The right channel's stream cut short: silence makes up the
            // difference, and both channels stay the same length.
            packed.truncate(left_size + 300);
            file.samples = vec![(sample_header(flags, convert, frames as u32), packed)];
            let module = load(&file.build()).unwrap();
            let sample = &module.samples[0];
            assert_eq!(sample.data, as_data(&left));
            assert_eq!(sample.right.len(), frames);
            assert_eq!(sample.right[..100], as_data(&right)[..100]);
            assert!(sample.right[0x4000..].iter().all(|value| *value == 0));
            assert_eq!(module.warnings.len(), 1);
        }

        // Before 2.14 Impulse Tracker had no stereo samples, only a stale
        // flag: the same header is then a mono sample.
        let mut file = TestFile::new();
        file.cwtv = 0x0212;
        file.samples = vec![(sample_header(flags, CVT_SIGNED, frames as u32), pack(&left, true, false, 13))];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.samples[0].data, as_data(&left));
        assert!(module.samples[0].right.is_empty());
    }

    #[test]
    fn absurd_sample_lengths_are_capped() {
        let mut file = TestFile::new();
        file.samples = vec![
            (sample_header(SAMPLE_HAS_DATA, CVT_SIGNED, u32::MAX), vec![1, 2, 3, 4]),
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | SAMPLE_16BIT | SAMPLE_STEREO, CVT_SIGNED, u32::MAX),
                vec![9; 40],
            ),
            (sample_header(SAMPLE_HAS_DATA | SAMPLE_16BIT | SAMPLE_STEREO, CVT_SIGNED, 0xFFFF_FFF0), vec![]),
        ];
        let bytes = file.build();
        let module = load(&bytes).unwrap();
        let total: usize = module.samples.iter().map(|sample| sample.data.len() + sample.right.len()).sum();
        assert!(total <= bytes.len() * 8 + (1 << 20));
        assert_eq!(module.samples[0].data[..4], [256, 512, 768, 1024]);
        assert!(!module.warnings.is_empty());
    }

    #[test]
    fn new_format_instruments() {
        let mut file = TestFile::new();
        file.flags |= FLAG_INSTRUMENTS;
        file.instruments = vec![new_instrument(), b"IMPIshort".to_vec()];
        let module = load(&file.build()).unwrap();
        assert!(module.use_instruments);
        assert_eq!(module.instruments.len(), 2);
        let instrument = &module.instruments[0];
        assert_eq!((instrument.name.as_str(), instrument.filename.as_str()), ("lead with gap", "INST.ITI"));
        assert_eq!(instrument.new_note_action, NewNoteAction::Off);
        assert_eq!(instrument.duplicate_check, DuplicateCheck::Instrument);
        assert_eq!(instrument.duplicate_action, DuplicateAction::Off);
        assert_eq!(instrument.fadeout, 6400);
        assert_eq!((instrument.pitch_pan_separation, instrument.pitch_pan_centre), (-16, 48));
        assert_eq!((instrument.global_volume, instrument.default_pan), (100, Some(64)));
        assert_eq!((instrument.volume_swing, instrument.pan_swing), (9, 8));
        assert_eq!((instrument.cutoff, instrument.resonance), (Some(100), None));
        assert_eq!(instrument.keymap.len(), 120);
        assert_eq!(instrument.keymap[0], (120, 0));
        assert_eq!(instrument.keymap[3], (4, 3)); // out of range: the key itself
        assert_eq!(instrument.keymap[119], (1, 4));

        let volume = &instrument.volume_envelope;
        assert!(volume.enabled && !volume.carry && !volume.filter);
        let point = |tick, value| EnvelopePoint { tick, value };
        assert_eq!(volume.points, vec![point(0, 64), point(10, 32), point(40, 0)]);
        assert_eq!(volume.loop_, Some((0, 1)));
        assert_eq!(volume.sustain, None); // ends at 9, past the last point: never passed
        let panning = &instrument.panning_envelope;
        assert!(panning.enabled && panning.carry);
        assert_eq!(panning.points, vec![point(0, 0), point(20, 64)]);
        assert_eq!((panning.loop_, panning.sustain), (None, None));
        let pitch = &instrument.pitch_envelope;
        assert!(pitch.enabled && pitch.filter);
        // The first point is moved to tick 0 and positions never go back.
        assert_eq!(pitch.points, vec![point(0, 32), point(300, 24), point(300, 40)]);

        // The one that is cut short is a default instrument.
        assert_eq!(module.instruments[1].name, "");
        assert_eq!(module.instruments[1].keymap, Instrument::default().keymap);

        // In sample mode instruments are not loaded at all.
        file.flags &= !FLAG_INSTRUMENTS;
        let module = load(&file.build()).unwrap();
        assert!(!module.use_instruments && module.instruments.is_empty());
    }

    #[test]
    fn old_format_instruments() {
        let mut file = TestFile::new();
        file.flags |= FLAG_INSTRUMENTS;
        file.cmwt = 0x0100;
        file.cwtv = 0x0102;
        file.instruments = vec![old_instrument()];
        let module = load(&file.build()).unwrap();
        assert_eq!(module.format_name, "Impulse Tracker 1.00");
        let instrument = &module.instruments[0];
        assert_eq!((instrument.name.as_str(), instrument.filename.as_str()), ("old one", "OLD.ITI"));
        assert_eq!(instrument.fadeout, 64 * 128);
        assert_eq!(instrument.new_note_action, NewNoteAction::Fade);
        assert_eq!(instrument.duplicate_check, DuplicateCheck::Note);
        assert_eq!(instrument.duplicate_action, DuplicateAction::Cut);
        assert_eq!((instrument.global_volume, instrument.default_pan), (128, None));
        assert_eq!(instrument.keymap[0], (1, 1));
        assert_eq!(instrument.keymap[119], (120, 1));
        let volume = &instrument.volume_envelope;
        assert!(volume.enabled);
        assert_eq!(volume.points, vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 16, value: 20 }]);
        assert_eq!(volume.loop_, Some((0, 1)));
        assert_eq!(volume.sustain, None);
        assert!(!instrument.panning_envelope.enabled && !instrument.pitch_envelope.enabled);
    }

    #[test]
    fn tracker_names() {
        assert_eq!(impulse_tracker_version(0x0214, 0x0214), "Impulse Tracker 2.14");
        assert_eq!(impulse_tracker_version(0x0216, 0x0214), "Impulse Tracker 2.14p3");
        assert_eq!(impulse_tracker_version(0x0217, 0x0215), "Impulse Tracker 2.15");
        assert_eq!(impulse_tracker_version(0x0106, 0x0100), "Impulse Tracker 1.06");
        assert_eq!(schism_tracker_version(0x1050, 0), "Schism Tracker 0.50");
        assert_eq!(schism_tracker_version(0x1051, 0), "Schism Tracker 2009-11-01");
        assert_eq!(schism_tracker_version(0x136C, 0), "Schism Tracker 2012-01-05");
        assert_eq!(schism_tracker_version(0x1FFF, 0x1500), "Schism Tracker 2024-07-20");

        let named = |cwtv: u16, cmwt: u16, reserved: &[u8; 4]| {
            let mut file = TestFile::new();
            (file.cwtv, file.cmwt) = (cwtv, cmwt);
            let mut bytes = file.build();
            bytes[0x3C..0x40].copy_from_slice(reserved);
            load(&bytes).unwrap().tracker
        };
        assert_eq!(named(0x0214, 0x0214, &[1, 0, 0, 0]), "Impulse Tracker 2.14");
        // No edit history and no edit timer: not really Impulse Tracker.
        assert_eq!(named(0x0214, 0x0214, &[0; 4]), "Unknown");
        assert_eq!(named(0x0217, 0x0200, &[0; 4]), "ModPlug Tracker 1.09 - 1.16");
        assert_eq!(named(0x5131, 0x0214, b"OMPT"), "OpenMPT 1.31");
        assert_eq!(named(0x5131, 0x0214, &[0x02, 0x05, 0, 0]), "OpenMPT 1.31.05.02 (compatibility export)");
        assert_eq!(named(0x7123, 0x0214, &[0; 4]), "ITMCK 1.2.3");
        assert_eq!(named(0x9000, 0x0214, &[0; 4]), "Unknown");
    }

    #[test]
    fn embedded_macros_are_kept_when_they_differ_from_the_defaults() {
        let config = |parametric_1: &[u8]| {
            let mut config = vec![0u8; 153 * 32];
            config[9 * 32..9 * 32 + 7].copy_from_slice(b"F0F000z");
            config[10 * 32..10 * 32 + parametric_1.len()].copy_from_slice(parametric_1);
            for step in 0..16 {
                let text = format!("F0F001{:02X}", step * 8);
                config[(25 + step) * 32..(25 + step) * 32 + 8].copy_from_slice(text.as_bytes());
            }
            config
        };
        let mut file = TestFile::new();
        file.special = SPECIAL_MIDI;
        // Impulse Tracker's own set: nothing to remember.
        file.extra = config(b"");
        assert_eq!(load(&file.build()).unwrap().macros, None);
        // A second macro for the resonance.
        file.extra = config(b"F0F001z");
        let macros = load(&file.build()).unwrap().macros.unwrap();
        assert_eq!(macros.parametric[1], "F0F001z");
        assert_eq!((macros.parametric.len(), macros.fixed.len()), (16, 128));
        assert_eq!(macros.fixed[15], "F0F00178");
    }

    #[test]
    fn modplug_adpcm_samples_unpack() {
        // Steps of 0, 1, 2, -3 and so on; each half byte picks one.
        let mut data: Vec<u8> = (0..16).map(|step| if step == 3 { 0xFD } else { step }).collect();
        data.extend_from_slice(&[0x21, 0x13, 0x02]);
        let mut file = TestFile::new();
        file.samples.push((sample_header(SAMPLE_HAS_DATA, CVT_ADPCM, 5), data));
        let module = load(&file.build()).unwrap();
        let frames: Vec<i16> = module.samples[0].data.iter().map(|frame| frame >> 8).collect();
        assert_eq!(frames, [1, 3, 0, 1, 3]);
        assert!(module.tracker.ends_with("(ADPCM packed)"));
    }

    #[test]
    fn quirks_follow_the_tracker_and_its_version() {
        let quirks = |cwtv: u16, reserved: &[u8; 4], tail: &[u8]| {
            let mut file = TestFile::new();
            file.cwtv = cwtv;
            let mut bytes = file.build();
            bytes[0x3C..0x40].copy_from_slice(reserved);
            bytes.extend_from_slice(tail);
            load(&bytes).unwrap().quirks
        };
        // Impulse Tracker itself.
        let impulse = quirks(0x0214, &[1, 0, 0, 0], b"");
        assert!(impulse.has(Quirk::FirstNoteMemory) && !impulse.has(Quirk::ModPlugPeriods));
        // The day counts are those of the releases named beside them.
        assert_eq!(schism_tracker_version(0x1050 + 1916, 0), "Schism Tracker 2015-01-29");
        assert_eq!(schism_tracker_version(0x1FFF, 4201), "Schism Tracker 2021-05-02");
        assert_eq!(schism_tracker_version(0x1FFF, 4877), "Schism Tracker 2023-03-09");
        assert_eq!(schism_tracker_version(0x1FFF, 5101), "Schism Tracker 2023-10-19");
        assert_eq!(schism_tracker_version(0x1FFF, 5307), "Schism Tracker 2024-05-12");
        // Early Schism Tracker still had ModPlug's periods and none of
        // Impulse Tracker's oddities, but its files were meant to play as
        // Impulse Tracker plays them, and do.
        let early = quirks(0x1050, &[0; 4], b"");
        assert!(!early.has(Quirk::ModPlugPeriods) && early.has(Quirk::FirstNoteMemory));
        assert!(early.has(Quirk::WholeHertz));
        let late = quirks(0x1FFF, &6000u32.to_le_bytes(), b"");
        assert!(!late.has(Quirk::ModPlugPeriods) && late.has(Quirk::EmptyKeySwallowsCell));
        // OpenMPT's own kind of IT plays as ModPlug did unless it carries
        // the block that says otherwise.
        let bare = quirks(0x5129, b"OMPT", b"");
        assert!(bare.has(Quirk::ModPlugLevels) && bare.has(Quirk::ModPlugPingPong));
        let told = quirks(0x5129, b"OMPT", b"STPM");
        assert!(!told.has(Quirk::ModPlugLevels) && told.has(Quirk::FirstNoteMemory));
    }

    /// A file with one of everything, for the damage tests.
    fn rich_file() -> Vec<u8> {
        let values = wave(600, 3, 120);
        let wide = wave(600, 500, 30_000);
        let mut file = TestFile::new();
        file.flags |= FLAG_INSTRUMENTS;
        file.special = SPECIAL_MESSAGE;
        file.message = b"hello\rworld".to_vec();
        file.orders = vec![0, 1, 254, 2, 255];
        file.instruments = vec![new_instrument(), new_instrument()];
        file.samples = vec![
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | SAMPLE_LOOP, CVT_SIGNED, 600),
                pack(&values, false, false, 7),
            ),
            (
                sample_header(SAMPLE_HAS_DATA | SAMPLE_COMPRESSED | SAMPLE_16BIT, CVT_SIGNED | CVT_DELTA, 600),
                pack(&wide, true, true, 14),
            ),
            (sample_header(SAMPLE_HAS_DATA | SAMPLE_16BIT, CVT_SIGNED, 4), vec![1, 2, 3, 4, 5, 6, 7, 8]),
        ];
        file.patterns = vec![
            Some((4, vec![0x81, 0x0F, 48, 1, 40, 10, 0x21, 0, 0x01, 50, 2, 64, 1, 2, 0, 0x82, 0xF3, 60, 3, 0, 0])),
            None,
            Some((200, vec![0x90, 0x01, 255, 0])),
        ];
        file.build()
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        let bytes = rich_file();
        let whole = load(&bytes).unwrap();
        assert_eq!((whole.channels, whole.patterns.len(), whole.samples.len(), whole.instruments.len()), (16, 3, 3, 2));
        let tables_end = HEADER_SIZE + 5 + 8 * 4;
        let sample_header_end = |index: usize| {
            let at = HEADER_SIZE + 5 + (2 + index) * 4;
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize + SAMPLE_HEADER_SIZE
        };
        for length in 0..bytes.len() {
            match load(&bytes[..length]) {
                Ok(module) => {
                    assert!(length >= tables_end, "length {length}");
                    // Everything the tables promise is there, if empty.
                    assert_eq!(module.patterns.len(), 3);
                    assert_eq!(module.samples.len(), 3);
                    assert_eq!(module.instruments.len(), 2);
                    assert_eq!(module.channel_settings.len(), module.channels);
                    for pattern in &module.patterns {
                        assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
                    }
                    // Sample lengths survive the loss of their data.
                    for (index, frames) in [600, 600, 4].into_iter().enumerate() {
                        let expected = if length >= sample_header_end(index) { frames } else { 0 };
                        assert_eq!(module.samples[index].data.len(), expected, "length {length}");
                    }
                }
                Err(error) => {
                    assert!(length < tables_end, "length {length}: {error}");
                    assert!(matches!(error, LoadError::NotThisFormat | LoadError::Truncated));
                }
            }
        }
    }

    #[test]
    fn garbage_never_panics() {
        let mut state = 0x9E37_79B9u32;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let check = |module: &Module| {
            assert!(module.channels >= 1);
            assert_eq!(module.channel_settings.len(), module.channels);
            for pattern in &module.patterns {
                assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
            }
            for sample in &module.samples {
                assert!(sample.right.is_empty() || sample.right.len() == sample.data.len());
                for range in [sample.loop_, sample.sustain] {
                    assert!(!range.is_active() || range.end as usize <= sample.data.len());
                }
            }
            for instrument in &module.instruments {
                assert_eq!(instrument.keymap.len(), 120);
                for envelope in [&instrument.volume_envelope, &instrument.panning_envelope, &instrument.pitch_envelope]
                {
                    assert!(!envelope.enabled || !envelope.points.is_empty());
                    for (start, end) in [envelope.loop_, envelope.sustain].into_iter().flatten() {
                        assert!(start <= end && (end as usize) < envelope.points.len());
                    }
                }
            }
        };

        // Pure noise behind the tag, with small counts so that the tables
        // fit and the loader gets past them.
        for _ in 0..300 {
            let mut bytes: Vec<u8> = (0..4096).map(|_| random() as u8).collect();
            bytes[..4].copy_from_slice(b"IMPM");
            for at in [0x21, 0x23, 0x25, 0x27] {
                bytes[at] = 0;
            }
            if let Ok(module) = load(&bytes) {
                check(&module);
            }
        }
        // Noise with whatever counts it happens to claim.
        for _ in 0..100 {
            let mut bytes: Vec<u8> = (0..700).map(|_| random() as u8).collect();
            bytes[..4].copy_from_slice(b"IMPM");
            if let Ok(module) = load(&bytes) {
                check(&module);
            }
        }
        // A real file with a few bytes changed at a time.
        let good = rich_file();
        for _ in 0..3000 {
            let mut bytes = good.clone();
            for _ in 0..1 + random() % 6 {
                let at = random() as usize % bytes.len();
                bytes[at] = random() as u8;
            }
            if let Ok(module) = load(&bytes) {
                check(&module);
            }
        }
    }
}
