//! ProTracker-family `.mod` files: the 31-sample format with a signature
//! at offset 1080 and the older 15-sample Soundtracker format without one.
//!
//! Cells keep the file's own effect number (0..=15) and parameter; the one
//! exception is 15-sample Soundtracker files, whose effects mean different
//! things from one Soundtracker version to the next and are rewritten into
//! their ProTracker equivalents (see [`load_soundtracker`]).
//!
//! The heuristics for odd files (hidden patterns, loop starts stored in
//! bytes, Mod's Grave eight-channel files signed `M.K.`) follow libopenmpt,
//! so that both produce the same patterns, orders and sample shapes.

use crate::load::reader::{LoadError, Pcm, Reader, Result};
use crate::quirks::Quirk;
use crate::module::{
    Cell, ChannelSetting, Format, Instrument, Loop, LoopKind, Module, ORDER_END, ORDER_SKIP, Pattern, Sample,
};

/// Finetune-0 periods for C-2 to B-8 in the unified note numbering: the
/// ProTracker table (third to fifth row) extended by two octaves below
/// and above.
pub(super) const PERIODS: [u16; 84] = [
    3424, 3232, 3048, 2880, 2712, 2560, 2416, 2280, 2152, 2032, 1920, 1812, //
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907, //
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, //
    428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, //
    214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113, //
    107, 101, 95, 90, 85, 80, 75, 71, 67, 63, 60, 56, //
    53, 50, 47, 45, 42, 40, 37, 35, 33, 31, 30, 28,
];

/// The note of the first entry of [`PERIODS`].
pub(super) const FIRST_NOTE: usize = 25;
/// Notes a real Amiga can play: periods 856 to 113.
pub(super) const AMIGA_NOTES: core::ops::RangeInclusive<u8> = 49..=84;

/// `round(8363 * 2^(finetune / 96))`, indexed by the finetune nibble
/// (0..=7, then -8..=-1).
const FINETUNE_HZ: [u32; 16] =
    [8363, 8424, 8485, 8546, 8608, 8670, 8733, 8797, 7894, 7951, 8008, 8066, 8125, 8184, 8243, 8303];

const ROWS: usize = 64;
/// Bytes in one four-channel pattern.
const PATTERN_BYTES: usize = ROWS * 4 * 4;

pub fn load(data: &[u8]) -> Result<Module> {
    match load_signed(data) {
        Err(LoadError::NotThisFormat) => load_soundtracker(data),
        result => result,
    }
}

/// The note whose period is nearest to `period`; 0 for no note.
fn period_to_note(period: u16) -> u8 {
    if period == 0 || period == 0xFFF {
        return 0;
    }
    let below = PERIODS.iter().position(|entry| period >= *entry).unwrap_or(PERIODS.len());
    let index = match (below.checked_sub(1).and_then(|i| PERIODS.get(i)), PERIODS.get(below)) {
        // Between two entries: the higher note wins a tie.
        (Some(longer), Some(shorter)) if longer - period < period - shorter => below - 1,
        (Some(_), None) => below - 1,
        _ => below,
    };
    (index + FIRST_NOTE) as u8
}

/// The signatures FastTracker 2 gives the MODs it saves, but for `M.K.`,
/// which it shares with everyone.
fn fasttracker_signature(magic: &[u8; 4]) -> bool {
    match magic {
        [b'2' | b'6' | b'8', b'C', b'H', b'N'] => true,
        [b'1'..=b'3', ones, b'C', b'H'] => ones.is_ascii_digit() && ones % 2 == 0,
        _ => false,
    }
}

/// A pattern entry as FastTracker 2 reads it. A period between two notes is
/// the higher one, and slides of nothing are dropped.
fn decode_fasttracker_cell(raw: [u8; 4]) -> Cell {
    let [b0, b1, b2, b3] = raw;
    let period = (b0 as u16 & 0x0F) << 8 | b1 as u16;
    let note = if period == 0 {
        0
    } else {
        // Its table is this one with an octave more below, and 906 for 907.
        const LOWEST: [u16; 12] = [6848, 6464, 6096, 5760, 5424, 5120, 4832, 4560, 4304, 4064, 3840, 3624];
        let mut table = LOWEST.iter().chain(&PERIODS).map(|&entry| if entry == 907 { 906 } else { entry });
        table.position(|entry| period >= entry).map_or(0, |index| index as u8 + FIRST_NOTE as u8 - 12)
    };
    let (effect, param) = match (b2 & 0x0F, b3) {
        (1 | 2 | 10, 0) => (0, 0),
        (5, 0) => (3, 0),
        (6, 0) => (4, 0),
        (12, volume) => (12, volume.min(64)),
        other => other,
    };
    Cell { note, instrument: (b2 >> 4) | (b0 & 0xF0), effect, param, ..Cell::default() }
}

/// Makes a MOD of FastTracker 2's into the song it makes of it: every
/// sample an instrument, on Amiga periods. The channels stay on the sides
/// MODs have them on.
fn into_fasttracker(module: Module) -> Module {
    let mut song = Module::new(Format::Xm);
    song.instruments = (1..).zip(&module.samples).map(|(number, sample)| Instrument {
        name: sample.name.clone(),
        keymap: (1..=120).map(|note| (note, if sample.data.is_empty() { 0 } else { number })).collect(),
        ..Instrument::default()
    }).collect();
    song.samples = module.samples.into_iter().map(|sample| Sample { finetune: sample.finetune * 16, ..sample }).collect();
    song.use_instruments = true;
    Module {
        type_name: module.type_name,
        format_name: module.format_name,
        tracker: module.tracker,
        title: module.title,
        channels: module.channels,
        channel_settings: module.channel_settings,
        orders: module.orders,
        restart: module.restart,
        patterns: module.patterns,
        global_volume: module.global_volume,
        mix_volume: module.mix_volume,
        pan_law: module.pan_law,
        warnings: module.warnings,
        ..song
    }
}

/// One four-byte pattern entry, effect untranslated.
fn decode_cell(raw: [u8; 4]) -> Cell {
    let [b0, b1, b2, b3] = raw;
    Cell {
        note: period_to_note((b0 as u16 & 0x0F) << 8 | b1 as u16),
        instrument: (b2 >> 4) | (b0 & 0x10),
        effect: b2 & 0x0F,
        param: b3,
        ..Cell::default()
    }
}

/// Text in the Amiga's character set (Latin-1). Fields are space padded,
/// so a NUL does not end them.
fn text(bytes: &[u8]) -> String {
    let text: String = bytes
        .iter()
        .map(|byte| match *byte {
            0..=31 | 127..=159 => ' ',
            byte => char::from(byte),
        })
        .collect();
    text.trim_end().to_string()
}

/// What the four bytes at offset 1080 say about the file.
struct Signature {
    channels: usize,
    tracker: &'static str,
    pattern_offset: usize,
    startrekker: bool,
}

fn classify(magic: &[u8; 4]) -> Option<Signature> {
    let plain = |channels: usize, tracker| Some(Signature { channels, tracker, pattern_offset: 1084, startrekker: false });
    let digit = |byte: &u8| (*byte - b'0') as usize;
    match magic {
        b"M.K." | b"M!K!" | b"PATT" | b"NSMS" | b"LARD" => plain(4, "ProTracker or compatible"),
        b"N.T." => plain(4, "NoiseTracker"),
        b"M&K!" | b"FEST" => plain(4, "His Master's NoiseTracker"),
        b"OKTA" | b"OCTA" => plain(8, "Oktalyzer"),
        b"CD81" | b"CD61" => plain(digit(&magic[2]), "Octalyser (Atari)"),
        b"WARD" => plain(8, "FastTracker or compatible"),
        // Four bytes of padding follow the signature.
        [b'F', b'A', b'0', n @ b'4'..=b'8'] => {
            Some(Signature { channels: digit(n), tracker: "Digital Tracker", pattern_offset: 1088, startrekker: false })
        }
        [b'F', b'L', b'T', n @ (b'4' | b'8')] | [b'E', b'X', b'O', n @ (b'4' | b'8')] => {
            Some(Signature { channels: digit(n), tracker: "Startrekker", pattern_offset: 1084, startrekker: true })
        }
        [n @ b'1'..=b'9', b'C', b'H', b'N'] => plain(digit(n), "FastTracker or compatible"),
        [tens @ b'1'..=b'9', ones @ b'0'..=b'9', b'C', b'H' | b'N'] => {
            let channels = digit(tens) * 10 + digit(ones);
            if channels > 32 {
                return None;
            }
            plain(channels, "FastTracker or compatible")
        }
        [b'T', b'D', b'Z', n @ b'1'..=b'9'] => plain(digit(n), "TakeTracker"),
        _ => None,
    }
}

/// A 30-byte sample header as stored.
struct Header<'a> {
    name: &'a [u8],
    /// In words, as are the loop start and length.
    length: u16,
    finetune: u8,
    volume: u8,
    loop_start: u16,
    loop_length: u16,
}

/// A sample's extent and loop in bytes.
#[derive(Clone, Copy, Default)]
struct Shape {
    length: u32,
    loop_start: u32,
    loop_end: u32,
    looped: bool,
}

impl Shape {
    /// Keeps the loop inside the sample, dropping it if nothing is left.
    fn sanitize(&mut self) {
        self.loop_end = self.loop_end.min(self.length);
        if self.loop_start >= self.loop_end {
            self.loop_start = 0;
            self.loop_end = 0;
            self.looped = false;
        }
    }

    fn loop_(&self) -> Loop {
        if self.looped && self.loop_end > self.loop_start {
            Loop { kind: LoopKind::Forward, start: self.loop_start, end: self.loop_end }
        } else {
            Loop::default()
        }
    }
}

impl<'a> Header<'a> {
    fn read(reader: &mut Reader<'a>) -> Result<Header<'a>> {
        Ok(Header {
            name: reader.bytes(22)?,
            length: reader.u16be()?,
            finetune: reader.u8()?,
            volume: reader.u8()?,
            loop_start: reader.u16be()?,
            loop_length: reader.u16be()?,
        })
    }

    /// How many of the header's fields cannot be right; random data
    /// scores high.
    fn invalid_score(&self) -> u32 {
        (self.volume > 64) as u32 + (self.finetune > 15) as u32 + (self.loop_start as u32 > self.length as u32 * 2) as u32
    }

    fn shape(&self, four_channels: bool) -> Shape {
        let mut length = self.length as u32 * 2;
        let mut start = self.loop_start as u32 * 2;
        let loop_length = self.loop_length as u32 * 2;
        // A loop start that only fits when read as bytes is one: the
        // Soundtracker convention, which some later files still follow.
        if loop_length > 2 && start + loop_length > length && start / 2 + loop_length <= length {
            start /= 2;
        }
        // One word is the placeholder trackers write for "no sample".
        if length == 2 {
            length = 0;
        }
        let mut shape = Shape { length, ..Shape::default() };
        if length != 0 {
            shape.loop_start = start.min(length - 1);
            shape.loop_end = start + loop_length;
            if shape.loop_start > shape.loop_end || shape.loop_end < 4 || shape.loop_end - shape.loop_start < 4 {
                shape.loop_start = 0;
                shape.loop_end = 0;
            }
            // A tiny loop at the very start of a longer sample is most
            // likely a mistake in four-channel files.
            if shape.loop_end <= 8 && shape.loop_start == 0 && length > shape.loop_end && four_channels {
                shape.loop_end = 0;
            }
            shape.looped = shape.loop_end > shape.loop_start;
        }
        shape
    }

    fn finetune(&self) -> i8 {
        let nibble = (self.finetune & 0x0F) as i8;
        if nibble >= 8 { nibble - 16 } else { nibble }
    }

    fn sample(&self, shape: Shape, data: Vec<i16>, finetune: i8) -> Sample {
        Sample {
            name: text(self.name),
            data,
            loop_: shape.loop_(),
            c5_speed: FINETUNE_HZ[(finetune & 0x0F) as usize],
            finetune,
            volume: self.volume.min(64),
            global_volume: 64,
            ..Sample::default()
        }
    }
}

/// Whether the 1024 bytes at `offset` look like a four-channel pattern:
/// at most `threshold` malformed bytes.
fn pattern_is_plausible(file: &Reader, offset: usize, threshold: u32, extended: bool) -> bool {
    match file.at(offset).and_then(|mut reader| reader.bytes(PATTERN_BYTES)) {
        Ok(bytes) => malformed_bytes(bytes, extended) <= threshold,
        Err(_) => false,
    }
}

/// Counts bytes that a real pattern would not contain. `extended` allows
/// the 31-sample format's fifth instrument bit and any period.
fn malformed_bytes(pattern: &[u8], extended: bool) -> u32 {
    let mask = if extended { 0xE0 } else { 0xF0 };
    let mut malformed = 0;
    for raw in pattern.as_chunks::<4>().0 {
        if raw[0] & mask != 0 {
            malformed += 1;
        }
        if !extended {
            let period = (raw[0] as u16 & 0x0F) << 8 | raw[1] as u16;
            // Periods are allowed to be off by one, as some files' are.
            let known = PERIODS[24..60].iter().any(|entry| entry.abs_diff(period) <= 1);
            if period != 0 && period != 0xFFF && !known {
                malformed += 2;
            }
        }
    }
    malformed
}

/// What [`count_patterns`] needs to know about the file.
struct Layout {
    song_length: usize,
    channels: usize,
    pattern_offset: usize,
    /// All samples' bytes, as the loader will read them.
    total_sample_len: usize,
    /// The same counted as Mod's Grave does; 0 if the file cannot be one.
    wow_sample_len: usize,
    /// Always check patterns only referenced past the song's end.
    validate_hidden: bool,
}

struct PatternCount {
    patterns: usize,
    /// Orders 0xFE and 0xFF are skip and end markers, as in S3M.
    markers: bool,
    /// An eight-channel Mod's Grave file signed `M.K.`.
    wow: bool,
}

/// Works out how many patterns the file holds from the whole 128-entry
/// order table, with checks against the file size for the files that
/// reference patterns they do not contain (or contain ones they do not
/// reference).
fn count_patterns(file: &Reader, order_table: &[u8], layout: Layout) -> PatternCount {
    let Layout { song_length, mut channels, pattern_offset, total_sample_len, wow_sample_len, validate_hidden } = layout;
    let mut patterns = 0;
    // Those met within the song's stated length.
    let mut official = 0;
    // Including pattern numbers above 127, which no tracker should write.
    let mut illegal = 0;
    for (order, pattern) in order_table.iter().enumerate() {
        let pattern = *pattern as usize;
        if pattern < 128 && patterns <= pattern {
            patterns = pattern + 1;
            if order < song_length {
                official = patterns;
            }
        }
        illegal = illegal.max(pattern + 1);
    }

    let size_without_patterns = total_sample_len + pattern_offset;
    // MOD files cannot have an odd size, but some have a stray byte.
    let file_size = file.len() & !1;
    let mut wow = false;
    if wow_sample_len != 0 && wow_sample_len + pattern_offset + patterns * 8 * 256 == file_size {
        if pattern_is_plausible(file, pattern_offset + patterns * 4 * 256, 16, true) {
            wow = true;
            channels = 8;
        }
    } else if patterns != official
        && (validate_hidden || size_without_patterns + official * channels * 256 == file_size)
    {
        // Patterns only referenced past the end of the song: keep them
        // unless what is there does not look like a pattern.
        if !pattern_is_plausible(file, pattern_offset + official * channels * 256, 64, true) {
            patterns = official;
        }
    }

    let mut markers = false;
    if illegal > patterns && size_without_patterns + illegal * channels * 256 == file_size {
        // The file really is that long.
        patterns = illegal;
    } else if illegal >= 0xFF {
        markers = true;
    }
    PatternCount { patterns, markers, wow }
}

fn channel_settings(channels: usize) -> Vec<ChannelSetting> {
    // The Amiga's hard-wired left, right, right, left.
    (0..channels)
        .map(|channel| ChannelSetting { pan: if matches!(channel % 4, 1 | 2) { 192 } else { 64 }, ..ChannelSetting::default() })
        .collect()
}

fn seek_lenient(reader: &mut Reader, pos: usize) {
    // Cannot fail: the position is within the file.
    let _ = reader.seek(pos.min(reader.len()));
}

/// The 31-sample format.
fn load_signed(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    let magic = file.at(1080).and_then(|mut reader| reader.bytes(4)).map_err(|_| LoadError::NotThisFormat)?;
    let magic = [magic[0], magic[1], magic[2], magic[3]];
    let signature = classify(&magic).ok_or(LoadError::NotThisFormat)?;

    let mut reader = file;
    let title = text(reader.bytes(20)?);
    let mut headers = Vec::with_capacity(31);
    for _ in 0..31 {
        headers.push(Header::read(&mut reader)?);
    }
    // Too much nonsense in the sample headers: something else that
    // happens to have the signature.
    if headers.iter().map(Header::invalid_score).sum::<u32>() > 40 {
        return Err(LoadError::NotThisFormat);
    }
    let song_length = reader.u8()? as usize;
    let restart_byte = reader.u8()?;
    let order_table = reader.bytes(128)?;

    let is_mk = &magic == b"M.K.";
    let fasttracker = fasttracker_signature(&magic);
    let mut shapes: Vec<Shape> = headers.iter().map(|header| header.shape(signature.channels == 4)).collect();
    let total_sample_len: usize = shapes.iter().map(|shape| shape.length as usize).sum();
    // A loop length of zero freezes ProTracker, so such a file was not
    // made for the Amiga.
    let has_zero_loop_length = headers.iter().any(|header| header.length != 0 && header.loop_length == 0);
    // ProTracker gives empty slots volume 0; PC trackers give them 64.
    let has_empty_sample_with_volume = headers.iter().any(|header| header.length == 0 && header.volume == 64);

    // Mod's Grave files are converted from 669, which has neither
    // finetune nor volume nor a restart position.
    let maybe_wow = is_mk
        && restart_byte == 0
        && headers.iter().all(|header| header.finetune == 0 && (header.length == 0 || header.volume == 64));
    let wow_sample_len = if maybe_wow { headers.iter().map(|header| header.length as usize * 2).sum() } else { 0 };

    let mut song_length = song_length.min(128);
    if song_length == 0 {
        song_length = 128;
        while song_length > 1 && order_table.get(song_length - 1) == Some(&0) {
            song_length -= 1;
        }
    }

    let count = count_patterns(
        &file,
        order_table,
        Layout {
            song_length,
            channels: signature.channels,
            pattern_offset: signature.pattern_offset,
            total_sample_len,
            wow_sample_len,
            validate_hidden: false,
        },
    );
    let channels = if count.wow { 8 } else { signature.channels };
    // Startrekker stores an eight-channel pattern as two four-channel
    // ones and numbers them in twos.
    let flt8 = signature.startrekker && channels == 8;

    let mut orders: Vec<u16> = order_table
        .iter()
        .take(song_length)
        .map(|entry| match *entry {
            0xFE if count.markers => ORDER_SKIP,
            0xFF if count.markers => ORDER_END,
            entry if flt8 => entry as u16 / 2,
            entry => entry as u16,
        })
        .collect();
    while orders.last() == Some(&ORDER_END) {
        orders.pop();
    }
    if orders.is_empty() {
        return Err(LoadError::Invalid("the order list is empty"));
    }

    // Trackers without a restart position leave 127 here, or 120: the
    // byte was Soundtracker's tempo.
    let mut restart = restart_byte as usize;
    if restart >= song_length || restart >= orders.len() || restart == 0x7F || (restart == 0x78 && channels == 4) {
        restart = 0;
    }

    // Patterns.
    let read_channels = if flt8 { 4 } else { channels };
    let file_patterns = if flt8 { count.patterns + 1 } else { count.patterns };
    let pattern_count = if flt8 { file_patterns.div_ceil(2) } else { file_patterns };
    let mut patterns: Vec<Pattern> =
        (0..pattern_count).map(|_| Pattern { rows: ROWS, cells: vec![Cell::default(); ROWS * channels] }).collect();
    let mut only_amiga_notes = true;
    // Notes below ProTracker's range still play on the Amiga, from the
    // period in the file; only those above it cannot.
    let mut amiga_playable = true;
    // For telling files timed by the screen's refresh, where every Fxx is
    // a speed: they hold slow "tempos", and never a speed and a tempo on
    // one row.
    let mut slow_tempos = false;
    // What NoiseTracker does not have.
    let mut beyond_noisetracker = false;
    let mut surely_cia = false;
    let (mut speed_on_row, mut tempo_on_row) = (false, false);
    seek_lenient(&mut reader, signature.pattern_offset);
    for file_pattern in 0..file_patterns {
        let bytes = reader.bytes_lenient(ROWS * read_channels * 4);
        let (target, first_channel) = if flt8 { (file_pattern / 2, file_pattern % 2 * 4) } else { (file_pattern, 0) };
        let Some(pattern) = patterns.get_mut(target) else { continue };
        for (index, raw) in bytes.as_chunks::<4>().0.iter().enumerate() {
            let mut cell = if fasttracker { decode_fasttracker_cell(*raw) } else { decode_cell(*raw) };
            // His Master's NoiseTracker's 7xy is its mega arpeggio.
            if cell.effect == 7 && matches!(&magic, b"M&K!" | b"FEST") {
                cell.effect = crate::module::EFFECT_MEGA_ARPEGGIO;
            }
            if cell.note != 0 && !AMIGA_NOTES.contains(&cell.note) {
                only_amiga_notes = false;
                amiga_playable &= cell.note < *AMIGA_NOTES.start();
            }
            let (row, channel) = (index / read_channels, index % read_channels + first_channel);
            if index % read_channels == 0 {
                (speed_on_row, tempo_on_row) = (false, false);
            }
            beyond_noisetracker |= match cell.effect {
                7..=9 => true,
                0x0D => cell.param != 0,
                0x0E => cell.param > 1,
                0x0F => cell.param > 0x1F,
                _ => false,
            };
            if cell.effect == 15 && cell.param >= 32 {
                tempo_on_row = true;
                slow_tempos |= cell.param < 100;
            } else if cell.effect == 15 && cell.param != 0 {
                speed_on_row = true;
            }
            surely_cia |= speed_on_row && tempo_on_row;
            if let Some(slot) = pattern.cells.get_mut(row * channels + channel) {
                *slot = cell;
            }
        }
    }

    // Samples follow the patterns, back to back.
    let mut warnings = Vec::new();
    let mut samples = Vec::with_capacity(31);
    seek_lenient(&mut reader, signature.pattern_offset + file_patterns * read_channels * ROWS * 4);
    for (header, shape) in headers.iter().zip(shapes.iter_mut()) {
        let mut sample_data = Vec::new();
        // A one-word placeholder plays as nothing but still takes its
        // word in the file.
        if shape.length == 0 && header.length == 1 {
            let next = reader.pos() + 2;
            seek_lenient(&mut reader, next);
        }
        if shape.length != 0 {
            let length = shape.length as usize;
            let mut peek = reader;
            let packed = peek.bytes(5).is_ok_and(|magic| magic == b"ADPCM");
            if packed {
                // ModPlug's 4-bit packing: a 16-byte table, then a nibble
                // per sample.
                let next = reader.pos() + 5 + 16 + length.div_ceil(2);
                let magic_end = reader.pos() + 5;
                seek_lenient(&mut reader, magic_end);
                let table = reader.bytes_lenient(16);
                let packed = reader.bytes_lenient(length.div_ceil(2));
                let (data, complete) = crate::load::reader::modplug_adpcm(table, packed, length);
                sample_data = data;
                if !complete && warnings.is_empty() {
                    warnings.push("An ADPCM-packed sample is cut short.".to_string());
                }
                seek_lenient(&mut reader, next);
            } else {
                let next = reader.pos() + length;
                // ProTracker plays a loop that runs past the end of its
                // sample into whatever follows in memory, which is the
                // next sample.
                if is_mk && only_amiga_notes && !has_empty_sample_with_volume {
                    shape.length = shape.length.max(shape.loop_end);
                }
                let length = shape.length as usize;
                sample_data = Pcm::default().decode(reader.bytes_lenient(length), length).0;
                seek_lenient(&mut reader, next);
            }
        }
        shape.sanitize();
        // His Master's NoiseTracker keeps finetune its own way: eight times
        // the byte, the other way round.
        let finetune = if matches!(&magic, b"M&K!" | b"FEST") {
            let fine = (-(((header.finetune as i32) << 3) as u8 as i8 as i32)) as i8 as i32;
            (fine >> 4) as i8
        } else {
            header.finetune()
        };
        samples.push(header.sample(*shape, sample_data, finetune));
    }

    let mut module = Module::new(Format::Mod);
    let shown: String = magic.iter().map(|byte| if (32..127).contains(byte) { *byte as char } else { ' ' }).collect();
    module.format_name = format!("ProTracker MOD ({shown})");
    module.tracker = if count.wow {
        "Mod's Grave"
    } else if is_mk && restart_byte == 0x7F && !only_amiga_notes {
        "Scream Tracker"
    } else if is_mk
        && restart_byte != 0
        && (restart_byte as usize) < song_length
        && only_amiga_notes
        && !has_zero_loop_length
        && !beyond_noisetracker
        && headers.iter().all(|header| header.finetune == 0)
    {
        // ProTracker always leaves 127 for the restart position, which
        // NoiseTracker brought in.
        "NoiseTracker"
    } else {
        signature.tracker
    }
    .to_string();
    module.title = title;
    module.channels = channels;
    module.orders = orders;
    module.restart = restart;
    module.patterns = patterns;
    module.samples = samples;
    module.channel_settings = channel_settings(channels);
    module.initial_speed = 6;
    module.initial_tempo = 125;
    module.global_volume = 128;
    // MOD files carry no mixing level: fewer channels play louder.
    module.mix_volume = (256 / module.channels.max(1)).clamp(32, 128) as u8;
    module.amiga_limits = channels == 4
        && matches!(&magic, b"M.K." | b"M!K!" | b"M&K!" | b"N.T." | b"FLT4")
        && only_amiga_notes
        && !has_zero_loop_length;
    // ProTracker's own habits are kept for files that look like its own:
    // its signature, notes within the Amiga's range, every loop at least
    // a word long.
    let protracker = matches!(&magic, b"M.K." | b"M!K!" | b"PATT") && only_amiga_notes && !has_zero_loop_length;
    // Files with a channel count in their signature came from PC trackers.
    let generic = magic.ends_with(b"CHN") || magic.ends_with(b"CH") || magic.ends_with(b"CN") || magic.starts_with(b"TDZ");
    // Any four-channel Amiga MOD, played in ProTracker, gets ProTracker's
    // ways, a new tempo a tick late among them: the player, not the file,
    // decides.
    let amiga_timer = channels == 4 && only_amiga_notes && !generic;
    if !protracker {
        if !amiga_timer {
            module.quirks.unset(Quirk::TempoOnSecondTick);
        }
        // (ProTracker's other habits too.)
        if !amiga_timer {
            module.quirks.unset(Quirk::SampleSwap);
            module.quirks.unset(Quirk::StackedOffset);
            module.quirks.unset(Quirk::ArpeggioWraparound);
        }
    }
    module.amiga = amiga_playable && !generic;
    module.warnings = warnings;
    let long_samples = module.samples.iter().any(|sample| sample.data.len() > 65535);
    if matches!(&magic, b"M.K." | b"M!K!") && slow_tempos && !surely_cia && !long_samples {
        module.quirks.set(Quirk::VblankSuspect);
    }
    if matches!(&magic, b"M&K!" | b"FEST") {
        mupp_instruments(data, signature.pattern_offset, &mut module);
    }
    Ok(if fasttracker { into_fasttracker(module) } else { module })
}

/// His Master's NoiseTracker's "Mupp" instruments: a sample header that
/// starts with `Mupp` describes a synthetic sound instead, 28 waveforms of
/// 32 frames kept in a pattern's place, played one a tick to a script of
/// 64 waveform and level steps with a loop.
fn mupp_instruments(data: &[u8], pattern_offset: usize, module: &mut Module) {
    use crate::module::{Instrument, NewNoteAction};
    use crate::synth::{Change, Step, Synth};
    const WAVES: usize = 28;
    const WAVE_FRAMES: usize = 32;
    let mut mupps = Vec::new();
    for slot in 0..31 {
        let header = 20 + slot * 30;
        let Some(fields) = data.get(header..header + 7) else { break };
        if &fields[..4] == b"Mupp" {
            mupps.push((slot, fields[4] as usize, fields[5] as usize, fields[6] as usize));
        }
    }
    if mupps.is_empty() {
        return;
    }
    // Every slot becomes an instrument, playing its own sample unless it
    // is a Mupp sound.
    module.use_instruments = true;
    module.instruments = (0..module.samples.len().min(31))
        .map(|slot| {
            let mut instrument = Instrument {
                name: module.samples[slot].name.clone(),
                new_note_action: NewNoteAction::Cut,
                global_volume: 128,
                ..Instrument::default()
            };
            for (key, entry) in instrument.keymap.iter_mut().enumerate() {
                *entry = (key as u8 + 1, slot as u8 + 1);
            }
            instrument
        })
        .collect();
    for (slot, pattern, loop_start, loop_end) in mupps {
        if slot >= module.instruments.len() || module.samples.len() + WAVES > 255 {
            continue;
        }
        let base = pattern_offset + 1024 * pattern;
        let first = module.samples.len() + 1;
        let (finetune, volume) = (module.samples[slot].finetune, module.samples[slot].volume);
        for wave in 0..WAVES {
            let start = base + wave * WAVE_FRAMES;
            let bytes = data.get(start..(start + WAVE_FRAMES).min(data.len())).unwrap_or(&[]);
            let mut frames: Vec<i16> = bytes.iter().map(|&byte| (byte as i8 as i16) << 8).collect();
            frames.resize(WAVE_FRAMES, 0);
            module.samples.push(Sample {
                name: format!("{} wave {wave}", module.samples[slot].name.trim()),
                data: frames,
                loop_: Loop { kind: LoopKind::Forward, start: 0, end: WAVE_FRAMES as u32 },
                c5_speed: module.samples[slot].c5_speed,
                finetune,
                volume,
                global_volume: 64,
                ..Sample::default()
            });
        }
        let table = base + WAVES * WAVE_FRAMES;
        let waveforms = data.get(table..table + 64).unwrap_or(&[]);
        let levels = data.get(table + 64..table + 128).unwrap_or(&[]);
        let mut steps = Vec::new();
        for index in 0..waveforms.len().min(levels.len()) {
            let wave = (waveforms[index] as usize).min(WAVES - 1);
            steps.push(Step::Wave { sample: (first + wave) as u16, when: Change::Now });
            steps.push(Step::Volume((levels[index] & 0x7F).min(64)));
            if index == loop_end && loop_start <= loop_end {
                steps.push(Step::Jump((loop_start * 2) as u16));
                break;
            }
        }
        let instrument = &mut module.instruments[slot];
        for entry in instrument.keymap.iter_mut() {
            entry.1 = first as u8;
        }
        instrument.synth = Some(Synth { tracks: vec![steps], ..Synth::default() });
    }
    // Mupp sounds take up new waves without a new note, as ProTracker's
    // sample swap does.
    module.quirks.set(Quirk::SampleSwap);
}

/// Soundtracker versions, by the features a file needs, in the order the
/// detection below ranks them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Soundtracker {
    /// Ultimate Soundtracker 1.0-1.21.
    Ust1_00,
    /// Ultimate Soundtracker 1.8-2.0.
    Ust1_80,
    /// SoundTracker 2.0 (The Exterminator), D.O.C. SoundTracker II.
    St2_00Exterminator,
    /// Defjam Soundtracker III, Alpha Flight / D.O.C. SoundTracker IV, VI.
    StIII,
    /// D.O.C. SoundTracker IX.
    StIX,
    /// Master Soundtracker 1.0.
    Mst1_00,
    /// SoundTracker 2.0, 2.1, 2.2.
    St2_00,
}

impl Soundtracker {
    fn name(self) -> &'static str {
        match self {
            Soundtracker::Ust1_00 => "Ultimate Soundtracker 1.0-1.21",
            Soundtracker::Ust1_80 => "Ultimate Soundtracker 1.8-2.0",
            Soundtracker::St2_00Exterminator => "SoundTracker 2.0 / D.O.C. SoundTracker II",
            Soundtracker::StIII => "Defjam Soundtracker III / Alpha Flight SoundTracker IV / D.O.C. SoundTracker IV / VI",
            Soundtracker::StIX => "D.O.C. SoundTracker IX",
            Soundtracker::Mst1_00 => "Master Soundtracker 1.0",
            Soundtracker::St2_00 => "SoundTracker 2.0 / 2.1 / 2.2",
        }
    }
}

/// Beats per minute from Soundtracker's tempo, by the timer value it derives:
/// (709379 * 125 / 50) / ((240 - tempo) * 122), fraction and all.
fn soundtracker_tempo(tempo: u8) -> f64 {
    709_379.0 * 125.0 / 50.0 / ((240 - tempo as u32) * 122) as f64
}

/// Bytes that should not appear in a name: control and non-ASCII ones.
fn invalid_chars(name: &[u8]) -> u32 {
    name.iter().filter(|byte| **byte != 0 && !(32..128).contains(*byte)).count() as u32
}

/// `Some(true)` for a clean NUL-terminated name, `Some(false)` for an
/// empty one, `None` for anything else.
fn clean_name(name: &[u8]) -> Option<bool> {
    let end = name.iter().position(|byte| *byte == 0)?;
    let (text, padding) = name.split_at(end);
    if invalid_chars(text) != 0 || padding.iter().any(|byte| *byte != 0) {
        return None;
    }
    Some(!text.is_empty())
}

/// A 15-sample file as ProTracker would have saved it: 16 empty samples more,
/// and its signature.
fn with_31_samples(data: &[u8]) -> Vec<u8> {
    let (samples, rest) = data.split_at(20 + 15 * 30);
    let (orders, rest) = rest.split_at(130);
    let mut empty = [0; 30];
    empty[29] = 1;
    [samples, &empty.repeat(16), orders, b"M.K.", rest].concat()
}

/// The 15-sample Soundtracker format. It has no signature, so the file is
/// only accepted if its headers and patterns are all plausible.
///
/// Effects here are rewritten into ProTracker's: Soundtracker versions
/// disagree about what the numbers mean (1 is an arpeggio in Ultimate
/// Soundtracker, D a volume slide before SoundTracker 2.0) and nothing in
/// the module says which version to play by.
fn load_soundtracker(data: &[u8]) -> Result<Module> {
    const HEADER_BYTES: usize = 20 + 15 * 30 + 130;
    let file = Reader::new(data);
    let mut reader = file;
    let not_this = |_| LoadError::NotThisFormat;
    let title_bytes = reader.bytes(20).map_err(not_this)?;
    let mut headers = Vec::with_capacity(15);
    for _ in 0..15 {
        headers.push(Header::read(&mut reader).map_err(not_this)?);
    }
    let song_length = reader.u8().map_err(not_this)? as usize;
    // Where later formats keep the restart position.
    let mut tempo_byte = reader.u8().map_err(not_this)?;
    let order_table = reader.bytes(128).map_err(not_this)?;

    // Names should be printable ASCII, but plenty of real files have some
    // garbage in them: reject only when there is a lot of it.
    let invalid_in_title = invalid_chars(title_bytes);
    let mut invalid = invalid_in_title;
    let (mut total_words, mut all_volumes, mut clean_names, mut dirty_names) = (0u32, 0u8, 0, false);
    for header in &headers {
        invalid += invalid_chars(header.name);
        if header.finetune != 0 {
            invalid += 16;
        }
        match clean_name(header.name) {
            Some(true) => clean_names += 1,
            Some(false) => {}
            None => dirty_names = true,
        }
        if invalid > 48 || header.volume > 64 || header.length > 37000 {
            return Err(LoadError::NotThisFormat);
        }
        total_words += header.length as u32;
        all_volumes |= header.volume;
    }
    let max_pattern = order_table.iter().copied().max().unwrap_or(0);
    if (invalid_in_title > 5 && (clean_names < 4 || dirty_names))
        // No samples, or only silent ones: some other sparse file.
        || total_words == 0
        || all_volumes == 0
        // Soundtracker's tempo goes up to 220.
        || song_length > 128
        || tempo_byte > 220
        || max_pattern > 63
        || (tempo_byte == 0 && song_length == 0 && max_pattern == 0)
        || !pattern_is_plausible(&file, HEADER_BYTES, 16, false)
    {
        return Err(LoadError::NotThisFormat);
    }

    let mut version = Soundtracker::Ust1_00;
    // Ultimate Soundtracker 1.8 and D.O.C. SoundTracker IX always write
    // sample names with the disk's name in them. (libopenmpt says so too,
    // but has the test the wrong way round.)
    let mut named = headers.iter().map(|header| header.name).filter(|name| name[0] != 0).peekable();
    let disk_names = named.peek().is_some()
        && named.all(|name| (name.starts_with(b"st-") || name.starts_with(b"ST-")) && name.get(5) == Some(&b':'));
    let mut shapes = Vec::with_capacity(15);
    for header in &headers {
        let mut shape = header.shape(true);
        // The loop start is always in bytes here.
        if header.loop_length > 1 {
            shape.loop_start = header.loop_start as u32;
            shape.loop_end = header.loop_start as u32 + header.loop_length as u32 * 2;
            shape.sanitize();
        }
        // Ultimate Soundtracker stops at 9999 bytes.
        if header.length > 4999 || header.loop_start > 9999 {
            version = version.max(Soundtracker::Mst1_00);
        }
        shapes.push(shape);
    }
    let total_sample_len: usize = shapes.iter().map(|shape| shape.length as usize).sum();

    let count = count_patterns(
        &file,
        order_table,
        Layout {
            song_length,
            channels: 4,
            pattern_offset: HEADER_BYTES,
            total_sample_len,
            wow_sample_len: 0,
            validate_hidden: true,
        },
    );
    let pattern_count = count.patterns;
    // Most likely a file that starts with a lot of zeros.
    if tempo_byte == 0 && song_length == 0 && pattern_count <= 1 {
        return Err(LoadError::NotThisFormat);
    }
    // The file may be cut short, but not by much.
    let required = pattern_count * PATTERN_BYTES + total_sample_len;
    if file.len().saturating_sub(HEADER_BYTES) < required.saturating_sub(65536) {
        return Err(LoadError::NotThisFormat);
    }
    let orders: Vec<u16> = order_table
        .iter()
        .take(song_length)
        .map(|entry| match *entry {
            0xFE if count.markers => ORDER_SKIP,
            0xFF if count.markers => ORDER_END,
            entry => entry as u16,
        })
        .collect();
    if orders.is_empty() {
        return Err(LoadError::NotThisFormat);
    }

    // 120 is the fixed tempo of the versions that have none; one known
    // song has a stray value that must be ignored.
    // And 127 is no tempo but the restart position ProTracker writes, unless
    // the names are of the trackers that do have tempos.
    let restart_filler = tempo_byte == 0x7F && !disk_names;
    if tempo_byte == 0 || restart_filler || title_bytes.starts_with(b"jjk55\0") {
        tempo_byte = 0x78;
    }
    let mut initial_tempo = 125.0;
    if tempo_byte != 0x78 {
        initial_tempo = soundtracker_tempo(tempo_byte);
        version = if version > Soundtracker::Ust1_80 {
            version.max(if disk_names { Soundtracker::StIX } else { Soundtracker::Mst1_00 })
        } else {
            version.max(if disk_names { Soundtracker::Ust1_80 } else { Soundtracker::St2_00Exterminator })
        };
    }

    // A first pass over the patterns, to tell the Soundtracker version
    // from the effects used and to reject files full of garbage.
    let pattern_at = |index: usize| -> [u8; PATTERN_BYTES] {
        let mut pattern = [0; PATTERN_BYTES];
        let bytes = file
            .at((HEADER_BYTES + index * PATTERN_BYTES).min(file.len()))
            .map(|mut reader| reader.bytes_lenient(PATTERN_BYTES))
            .unwrap_or_default();
        for (to, from) in pattern.iter_mut().zip(bytes) {
            *to = *from;
        }
        pattern
    };
    let (mut illegal_bytes, mut total_breaks) = (0u32, 0u32);
    // Volume slides, and what only as slides of their own accord make sense.
    let (mut slides, mut auto_slides) = (0u32, 0u32);
    // Arpeggios by the later versions' number, and anything by Ultimate
    // Soundtracker's.
    let (mut zeros, mut ones) = (0u32, 0u32);
    // NoiseTracker's vibratos, and volume slides up and down by its number.
    let (mut vibratos, mut slides_up, mut slides_down, mut modulations) = (0u32, 0u32, 0u32, 0u32);
    for index in 0..pattern_count {
        let pattern = pattern_at(index);
        // Unused patterns may be garbage without harm.
        if orders.contains(&(index as u16)) {
            illegal_bytes += malformed_bytes(&pattern, false);
            if illegal_bytes > 512.max(pattern_count as u32 * 128) {
                return Err(LoadError::NotThisFormat);
            }
        }
        let (mut breaks, mut empty_run) = (0u32, 0u32);
        for (index, raw) in pattern.as_chunks::<4>().0.iter().enumerate() {
            let (effect, param) = (raw[2] & 0x0F, raw[3]);
            // A long stretch of nothing after a Dxx: it was a pattern
            // break, not a volume slide.
            if empty_run != 0 && *raw == [0, 0, 0, 0] {
                empty_run += 1;
                if empty_run > 32 {
                    version = Soundtracker::St2_00;
                }
            } else {
                empty_run = 0;
            }
            zeros += (effect == 0 && param > 2) as u32;
            ones += (effect == 1) as u32;
            vibratos += (effect == 4 && param >> 4 != 0 && param & 0x0F != 0) as u32;
            slides_up += (effect == 0x0A && param != 0 && param & 0x0F == 0) as u32;
            slides_down += (effect == 0x0A && param != 0 && param >> 4 == 0) as u32;
            modulations += matches!(effect, 5..=9) as u32;
            match effect {
                1 | 2 => {
                    if param > 0x1F && version == Soundtracker::Ust1_80 {
                        // Too large for a slide: Ultimate Soundtracker's
                        // arpeggio or two-way slide.
                        version = if disk_names { Soundtracker::Ust1_80 } else { Soundtracker::Ust1_00 };
                    } else if effect == 1 && param > 0 && param < 3 {
                        // Not an arpeggio.
                        version = version.max(Soundtracker::St2_00Exterminator);
                    } else if effect == 1 && matches!(param, 0x37 | 0x47) && version <= Soundtracker::St2_00Exterminator {
                        // Very much an arpeggio.
                        version = if disk_names { Soundtracker::Ust1_80 } else { Soundtracker::Ust1_00 };
                    }
                }
                0x0B => version = Soundtracker::St2_00,
                0x0C..=0x0E => {
                    version = version.max(Soundtracker::St2_00Exterminator);
                    if effect == 0x0D {
                        empty_run = 1;
                        // A break on the very first row is a mistake.
                        if param != 0 || index >= 4 {
                            breaks += 1;
                        }
                        slides += 1;
                    } else if effect == 0x0E {
                        auto_slides += (param > 1) as u32;
                    }
                }
                0x0F => version = version.max(Soundtracker::StIII),
                _ => {}
            }
        }
        // Only a few Dxx in a pattern: they were pattern breaks.
        if (1..3).contains(&breaks) {
            version = Soundtracker::St2_00;
        }
        total_breaks += breaks;
    }
    // A flood of Dxx is unlikely to be pattern breaks after all.
    if total_breaks > pattern_count as u32 + 32 && version == Soundtracker::St2_00 {
        version = Soundtracker::Mst1_00;
    }

    // NoiseTracker and ProTracker songs with only 15 samples: their effects
    // are ProTracker's already, and their loops start in words.
    let later_effects = modulations == 0 && (vibratos > 3 || (slides_up > 0 && slides_down > 0));
    if (restart_filler || later_effects)
        // (Volume slides by the old number are an older song's, saved again.)
        && (slides == 0 || version == Soundtracker::St2_00)
        && let Ok(module) = load_signed(&with_31_samples(data))
    {
        return Ok(module);
    }

    // Ultimate Soundtracker has no effect 0. (One or two can be slips.)
    if version <= Soundtracker::Ust1_80 && zeros > ones.max(2) {
        version = Soundtracker::St2_00Exterminator;
    }

    // (To the one that brought in tempos, 120 is one like any other.)
    if version == Soundtracker::Ust1_80 {
        initial_tempo = soundtracker_tempo(tempo_byte);
    }

    let mut patterns = Vec::with_capacity(pattern_count);
    for index in 0..pattern_count {
        let raw_pattern = pattern_at(index);
        let mut cells = Vec::with_capacity(ROWS * 4);
        for raw in raw_pattern.as_chunks::<4>().0 {
            let mut cell = decode_cell(*raw);
            let (mut effect, mut param) = (cell.effect, cell.param);
            if effect != 0 || param != 0 {
                match effect {
                    // A volume slide until SoundTracker 2.0 made it the
                    // pattern break, which takes no row.
                    0x0D if version != Soundtracker::St2_00 => effect = 0x0A,
                    0x0D => param = 0,
                    // The Amiga ignores the volume's top bit.
                    0x0C => param &= 0x7F,
                    // The third to the sixth slid on for as long as the rows
                    // after had a parameter, others switched the filter. The
                    // filter is by far the likelier, unless slides are used.
                    0x0E if version == Soundtracker::StIII && slides > 0 && auto_slides > 0 => effect = 0x0A,
                    // Only the low nibble counts.
                    0x0F => param &= 0x0F,
                    // The third to the sixth had its arpeggio and slides
                    // twice more, there to modulate the next channel too;
                    // the others none of these.
                    3..=0x0B if version == Soundtracker::StIII => effect = (effect - 3) / 3,
                    3..=0x0A => (effect, param) = (0, 0),
                    _ => {}
                }
                if version <= Soundtracker::Ust1_80 {
                    // Ultimate Soundtracker: 1 is the arpeggio, 2 slides
                    // up by the low nibble or down by the high one.
                    (effect, param) = match effect {
                        1 => (0, param),
                        2 if param & 0x0F != 0 => (1, param & 0x0F),
                        2 if param >> 4 != 0 => (2, param >> 4),
                        _ => (0, 0),
                    };
                }
            }
            cell.effect = effect;
            cell.param = param;
            cells.push(cell);
        }
        patterns.push(Pattern { rows: ROWS, cells });
    }

    let mut samples = Vec::with_capacity(15);
    seek_lenient(&mut reader, HEADER_BYTES + pattern_count * PATTERN_BYTES);
    for (header, shape) in headers.iter().zip(shapes.iter_mut()) {
        // Soundtracker never plays what comes before a loop's start, nor
        // what comes after its end. One from the very start it does not
        // loop at all: the whole sample goes round.
        let stored = shape.length;
        if shape.looped && shape.loop_start > 0 {
            shape.length = shape.length.min(shape.loop_end);
        } else if shape.looped {
            shape.loop_end = shape.length;
        }
        let skipped = shape.loop_start.min(shape.length);
        let next = reader.pos() + skipped as usize;
        seek_lenient(&mut reader, next);
        shape.length -= skipped;
        shape.loop_end = shape.loop_end.saturating_sub(skipped);
        shape.loop_start = 0;
        let length = shape.length as usize;
        let sample_data = if length == 0 { Vec::new() } else { Pcm::default().decode(reader.bytes_lenient(length), length).0 };
        shape.sanitize();
        seek_lenient(&mut reader, next - skipped as usize + stored as usize);
        samples.push(header.sample(*shape, sample_data, 0));
    }

    let mut module = Module::new(Format::Mod);
    module.format_name = "Soundtracker".to_string();
    module.tracker = version.name().to_string();
    module.title = text(title_bytes);
    module.channels = 4;
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    module.channel_settings = channel_settings(4);
    module.initial_speed = 6;
    module.set_initial_tempo(initial_tempo);
    module.global_volume = 128;
    // MOD files carry no mixing level: fewer channels play louder.
    module.mix_volume = (256 / module.channels.max(1)).clamp(32, 128) as u8;
    module.amiga_limits = true;
    module.amiga = true;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sample header: length and loop in words.
    fn header(name: &str, length: u16, finetune: u8, volume: u8, loop_start: u16, loop_length: u16) -> Vec<u8> {
        let mut bytes = name.as_bytes().to_vec();
        bytes.resize(22, 0);
        bytes.extend(length.to_be_bytes());
        bytes.extend([finetune, volume]);
        bytes.extend(loop_start.to_be_bytes());
        bytes.extend(loop_length.to_be_bytes());
        bytes
    }

    fn cell(period: u16, instrument: u8, effect: u8, param: u8) -> [u8; 4] {
        [(instrument & 0x10) | (period >> 8) as u8, period as u8, (instrument & 0x0F) << 4 | effect, param]
    }

    /// A file with `samples` sample slots (the first one given, the rest
    /// empty), the given orders and patterns of `channels` channels, each
    /// a list of (row, channel, cell).
    fn build(
        samples: usize,
        signature: &[u8],
        first_sample: (Vec<u8>, Vec<u8>),
        song: (u8, u8, &[u8]),
        channels: usize,
        patterns: &[&[(usize, usize, [u8; 4])]],
    ) -> Vec<u8> {
        let mut file = b"test song".to_vec();
        file.resize(20, 0);
        file.extend(&first_sample.0);
        for _ in 1..samples {
            file.extend(header("", 0, 0, 0, 0, 1));
        }
        file.extend([song.0, song.1]);
        let mut orders = song.2.to_vec();
        orders.resize(128, 0);
        file.extend(orders);
        file.extend(signature);
        for cells in patterns {
            let mut pattern = vec![0u8; ROWS * channels * 4];
            for (row, channel, bytes) in cells.iter() {
                let at = (row * channels + channel) * 4;
                pattern[at..at + 4].copy_from_slice(bytes);
            }
            file.extend(pattern);
        }
        file.extend(&first_sample.1);
        file
    }

    fn protracker() -> Vec<u8> {
        build(
            31,
            b"M.K.",
            (header("bass", 4, 0x0F, 40, 1, 2), vec![1, 2, 3, 4, 0x7F, 0x80, 0xFF, 0]),
            (2, 127, &[1, 0]),
            4,
            &[&[(0, 0, cell(428, 1, 0xC, 0x20)), (5, 2, cell(0, 0, 0, 0x37))], &[(63, 3, cell(0, 31, 0xD, 0x32))]],
        )
    }

    /// Deterministic noise.
    fn garbage(count: usize, mut seed: u32) -> Vec<u8> {
        (0..count)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect()
    }

    #[test]
    fn periods_map_to_notes() {
        assert_eq!(period_to_note(428), 61);
        assert_eq!(period_to_note(856), 49);
        assert_eq!(period_to_note(113), 84);
        assert_eq!(period_to_note(1712), 37);
        assert_eq!(period_to_note(3424), 25);
        assert_eq!(period_to_note(4000), 25);
        assert_eq!(period_to_note(28), 108);
        assert_eq!(period_to_note(5), 108);
        assert_eq!(period_to_note(0), 0);
        assert_eq!(period_to_note(0xFFF), 0);
        // Detuned periods go to the nearest entry: 428 and 404 are C-5, C#5.
        assert_eq!(period_to_note(429), 61);
        assert_eq!(period_to_note(427), 61);
        assert_eq!(period_to_note(417), 61);
        assert_eq!(period_to_note(416), 62);
        assert_eq!(period_to_note(415), 62);
        for (index, period) in PERIODS.iter().enumerate() {
            assert_eq!(period_to_note(*period) as usize, index + 25);
        }
    }

    #[test]
    fn finetune_table_matches_its_formula() {
        for (nibble, hz) in FINETUNE_HZ.iter().enumerate() {
            let finetune = if nibble >= 8 { nibble as f64 - 16.0 } else { nibble as f64 };
            assert_eq!(*hz, (8363.0 * 2f64.powf(finetune / 96.0)).round() as u32);
        }
    }

    #[test]
    fn a_one_word_sample_still_takes_its_word() {
        // Sample 1 is the one-word placeholder; sample 2 follows it.
        let mut file = build(
            31,
            b"M.K.",
            (header("", 1, 0, 64, 0, 1), vec![9, 9, 1, 2, 3, 4]),
            (1, 127, &[0]),
            4,
            &[&[]],
        );
        file[20 + 30 + 22..20 + 30 + 24].copy_from_slice(&2u16.to_be_bytes());
        let module = load(&file).unwrap();
        assert!(module.samples[0].data.is_empty());
        assert_eq!(module.samples[1].data, [0x100, 0x200, 0x300, 0x400]);
    }

    #[test]
    fn notes_below_protracker_range_still_play_on_the_amiga() {
        let with = |period: u16| {
            let file = build(
                31,
                b"M.K.",
                (header("", 2, 0, 64, 0, 1), vec![1, 2, 3, 4]),
                (1, 127, &[0]),
                4,
                &[&[(0, 0, cell(period, 1, 0, 0))]],
            );
            load(&file).unwrap().amiga
        };
        // An octave below C-1, and one above B-3.
        assert!(with(1712));
        assert!(!with(57));
    }

    #[test]
    fn loads_a_protracker_file() {
        let module = load(&protracker()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert_eq!(module.format_name, "ProTracker MOD (M.K.)");
        assert_eq!(module.tracker, "ProTracker or compatible");
        assert_eq!(module.title, "test song");
        assert_eq!(module.message, "");
        assert_eq!(module.channels, 4);
        assert_eq!(module.channel_settings.iter().map(|channel| channel.pan).collect::<Vec<_>>(), [64, 192, 192, 64]);
        assert_eq!(module.orders, [1, 0]);
        // 127 is filler, not a restart position.
        assert_eq!(module.restart, 0);
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (6, 125, 128));
        assert!(module.amiga_limits);
        assert!(module.warnings.is_empty());
        assert!(module.instruments.is_empty() && !module.use_instruments);

        assert_eq!(module.patterns.len(), 2);
        assert!(module.patterns.iter().all(|pattern| pattern.rows == 64 && pattern.cells.len() == 256));
        let first = *module.cell(0, 0, 0).unwrap();
        assert_eq!((first.note, first.instrument, first.effect, first.param), (61, 1, 0xC, 0x20));
        assert_eq!(first.vol_cmd, crate::module::VolCmd::None);
        // An arpeggio is effect 0 with a parameter.
        let arpeggio = *module.cell(0, 5, 2).unwrap();
        assert_eq!((arpeggio.note, arpeggio.effect, arpeggio.param), (0, 0, 0x37));
        // The pattern break keeps the file's binary-coded decimal.
        let last = *module.cell(1, 63, 3).unwrap();
        assert_eq!((last.note, last.instrument, last.effect, last.param), (0, 31, 0xD, 0x32));
        assert_eq!(module.patterns.iter().flat_map(|pattern| &pattern.cells).filter(|cell| !cell.is_empty()).count(), 3);

        assert_eq!(module.samples.len(), 31);
        let sample = &module.samples[0];
        assert_eq!(sample.name, "bass");
        assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x7F00, -0x8000, -0x100, 0]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!((sample.volume, sample.global_volume, sample.finetune, sample.c5_speed), (40, 64, -1, 8303));
        assert!(!sample.sustain.is_active());
        assert!(module.samples.iter().all(|sample| sample.right.is_empty()));
        assert!(module.samples[1].data.is_empty() && !module.samples[1].loop_.is_active());
    }

    #[test]
    fn notes_beyond_the_amiga_lift_its_limits() {
        let file = build(
            31,
            b"M.K.",
            (header("", 0, 0, 0, 0, 1), vec![]),
            (1, 0, &[0]),
            4,
            &[&[(0, 0, cell(107, 1, 0, 0))]],
        );
        let module = load(&file).unwrap();
        assert_eq!(module.cell(0, 0, 0).unwrap().note, 85);
        assert!(!module.amiga_limits);
    }

    #[test]
    fn sample_loops() {
        let shape = |length, start, loop_length, four| header("", length, 0, 64, start, loop_length).as_slice().pipe(four);
        trait Pipe {
            fn pipe(&self, four: bool) -> (u32, u32, u32, bool);
        }
        impl Pipe for [u8] {
            fn pipe(&self, four: bool) -> (u32, u32, u32, bool) {
                let header = Header::read(&mut Reader::new(self)).unwrap();
                let mut shape = header.shape(four);
                shape.sanitize();
                (shape.length, shape.loop_start, shape.loop_end, shape.looped)
            }
        }
        // No loop: a length of one word, or none.
        assert_eq!(shape(100, 0, 1, true), (200, 0, 0, false));
        assert_eq!(shape(100, 0, 0, true), (200, 0, 0, false));
        // The whole sample, and a part of it.
        assert_eq!(shape(100, 0, 100, true), (200, 0, 200, true));
        assert_eq!(shape(100, 10, 20, true), (200, 20, 60, true));
        // Running past the end, however the start is read: clamped.
        assert_eq!(shape(100, 90, 60, true), (200, 180, 200, true));
        // A start that only fits the sample when read as bytes.
        assert_eq!(shape(100, 150, 25, true), (200, 150, 200, true));
        assert_eq!(shape(100, 90, 20, true), (200, 90, 130, true));
        // A tiny loop at the start is dropped with four channels only.
        assert_eq!(shape(100, 0, 2, true), (200, 0, 0, false));
        assert_eq!(shape(100, 0, 2, false), (200, 0, 4, true));
        // One word of data is no sample.
        assert_eq!(shape(1, 0, 1, true), (0, 0, 0, false));
    }

    #[test]
    fn fasttracker_s_mods_play_as_it_plays_them() {
        // A note between two periods is the higher one; a slide of nothing
        // is dropped; the finetune is in FastTracker's steps.
        assert_eq!(decode_fasttracker_cell([0x01, 0xAC, 0x10, 0]).note, 61);
        assert_eq!(decode_fasttracker_cell([0x01, 0xAD, 0x10, 0]).note, 61);
        assert_eq!(decode_cell([0x01, 0xAD, 0x10, 0]).note, 61);
        assert_eq!(decode_fasttracker_cell([0x01, 0xAB, 0x1A, 0]), Cell { note: 62, instrument: 1, ..Cell::default() });
        assert_eq!(decode_cell([0x01, 0xAB, 0x1A, 0]).note, 61);
        for (signature, format) in [(b"8CHN", Format::Xm), (b"10CH", Format::Xm), (b"5CHN", Format::Mod), (b"11CH", Format::Mod), (b"M.K.", Format::Mod)] {
            assert_eq!(fasttracker_signature(signature), format == Format::Xm);
        }
    }

    #[test]
    fn channel_counts_follow_the_signature() {
        for (signature, channels, limits) in
            [(&b"6CHN"[..], 6, false), (b"8CHN", 8, false), (b"12CH", 12, false), (b"32CN", 32, false), (b"CD81", 8, false),
             (b"OKTA", 8, false), (b"TDZ3", 3, false), (b"M!K!", 4, true), (b"N.T.", 4, true), (b"FLT4", 4, true), (b"4CHN", 4, false)]
        {
            let file = build(
                31,
                signature,
                (header("x", 2, 0, 64, 0, 1), vec![5, 6, 7, 8]),
                (1, 0, &[0]),
                channels,
                &[&[(1, channels - 1, cell(428, 1, 0xF, 3))]],
            );
            let module = load(&file).unwrap();
            assert_eq!(module.channels, channels, "{signature:?}");
            assert_eq!(module.channel_settings.len(), channels);
            assert_eq!(module.amiga_limits, limits, "{signature:?}");
            assert_eq!(module.patterns.len(), 1);
            assert_eq!(module.patterns[0].cells.len(), 64 * channels);
            assert_eq!(module.cell(0, 1, channels - 1).unwrap().param, 3);
            assert_eq!(module.samples[0].data, [0x500, 0x600, 0x700, 0x800]);
        }
        for signature in [&b"33CH"[..], b"0CHN", b"XXXX", b"FLT5"] {
            let file = build(31, signature, (header("x", 2, 0, 64, 0, 1), vec![5, 6, 7, 8]), (1, 0, &[0]), 4, &[&[]]);
            assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat, "{signature:?}");
        }
    }

    #[test]
    fn startrekker_eight_channel_patterns_come_in_pairs() {
        // Orders count in twos; each pattern is two four-channel halves.
        let file = build(
            31,
            b"FLT8",
            (header("", 0, 0, 0, 0, 1), vec![]),
            (2, 0, &[2, 0]),
            4,
            &[
                &[(0, 1, cell(428, 1, 0, 0))],
                &[(0, 1, cell(404, 2, 0, 0))],
                &[(9, 0, cell(381, 3, 0, 0))],
                &[(9, 3, cell(360, 4, 0, 0))],
            ],
        );
        let module = load(&file).unwrap();
        assert_eq!(module.channels, 8);
        assert_eq!(module.orders, [1, 0]);
        assert_eq!(module.patterns.len(), 2);
        assert_eq!(module.patterns[0].cells.len(), 64 * 8);
        assert_eq!(module.cell(0, 0, 1).unwrap().instrument, 1);
        assert_eq!(module.cell(0, 0, 5).unwrap().instrument, 2);
        assert_eq!(module.cell(1, 9, 0).unwrap().instrument, 3);
        assert_eq!(module.cell(1, 9, 7).unwrap().instrument, 4);
    }

    #[test]
    fn pattern_count_comes_from_the_whole_order_table() {
        // Song length 1, but the table goes on to mention pattern 2: the
        // samples start after three patterns.
        let file = build(
            31,
            b"M.K.",
            (header("x", 2, 0, 64, 0, 1), vec![9, 9, 9, 9]),
            (1, 0, &[0, 2]),
            4,
            &[&[], &[], &[(0, 0, cell(428, 1, 0, 0))]],
        );
        let module = load(&file).unwrap();
        assert_eq!(module.orders, [0]);
        assert_eq!(module.patterns.len(), 3);
        assert_eq!(module.samples[0].data, [0x900; 4]);
    }

    #[test]
    fn restart_position() {
        let with_restart = |restart, signature: &[u8], channels| {
            let file = build(31, signature, (header("", 0, 0, 0, 0, 1), vec![]), (3, restart, &[0, 0, 0]), channels, &[&[]]);
            load(&file).unwrap().restart
        };
        assert_eq!(with_restart(2, b"8CHN", 8), 2);
        assert_eq!(with_restart(1, b"M.K.", 4), 1);
        assert_eq!(with_restart(3, b"8CHN", 8), 0);
        assert_eq!(with_restart(127, b"8CHN", 8), 0);
        assert_eq!(with_restart(120, b"M.K.", 4), 0);
    }

    #[test]
    fn truncated_files_still_load() {
        let whole = protracker();
        // Inside the sample data: the rest is silence.
        let module = load(&whole[..whole.len() - 5]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0, 0, 0, 0, 0]);
        assert_eq!(module.samples[0].loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        // Inside the second pattern: what is missing is empty.
        let module = load(&whole[..1084 + 1024 + 100]).unwrap();
        assert_eq!(module.patterns.len(), 2);
        assert_eq!(module.patterns[1].cells.len(), 256);
        assert!(module.patterns[1].cells.iter().all(Cell::is_empty));
        assert_eq!(module.cell(0, 0, 0).unwrap().note, 61);
        assert_eq!(module.samples[0].data, [0; 8]);
        // Right after the signature.
        let module = load(&whole[..1084]).unwrap();
        assert_eq!(module.patterns.len(), 2);
        // Every length there is must do something sensible.
        for length in 0..whole.len() {
            match load(&whole[..length]) {
                Ok(module) => assert!(length >= 1084 && module.patterns.iter().all(|pattern| pattern.cells.len() == 256)),
                Err(error) => assert!(length < 1084 && error == LoadError::NotThisFormat, "{length}: {error}"),
            }
        }
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(load(&[]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"M.K.").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0; 4000]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0xFF; 4000]).unwrap_err(), LoadError::NotThisFormat);
        for seed in 0..200 {
            assert_eq!(load(&garbage(3000, seed)).unwrap_err(), LoadError::NotThisFormat);
        }
        // The right signature over nonsense sample headers.
        for seed in 0..50 {
            let mut noise = garbage(3000, seed);
            noise[1080..1084].copy_from_slice(b"M.K.");
            assert_eq!(load(&noise).unwrap_err(), LoadError::NotThisFormat);
        }
        // Text that happens to be long enough.
        assert_eq!(load("module example.com/thing\n".repeat(80).as_bytes()).unwrap_err(), LoadError::NotThisFormat);
    }

    fn soundtracker() -> Vec<u8> {
        build(
            15,
            b"",
            // The loop start is in bytes here: 4..8.
            (header("strings", 4, 0, 64, 4, 2), vec![1, 2, 3, 4, 5, 6, 7, 8]),
            (2, 0x78, &[0, 1]),
            4,
            &[
                &[(0, 0, cell(428, 1, 1, 0x37)), (1, 0, cell(0, 0, 2, 0x03)), (2, 0, cell(0, 0, 2, 0x30))],
                &[(0, 1, cell(214, 1, 0, 0))],
            ],
        )
    }

    #[test]
    fn loads_a_soundtracker_file() {
        let module = load(&soundtracker()).unwrap();
        assert_eq!(module.format, Format::Mod);
        assert_eq!(module.format_name, "Soundtracker");
        assert_eq!(module.tracker, "Ultimate Soundtracker 1.0-1.21");
        assert_eq!(module.channels, 4);
        assert_eq!(module.channel_settings.len(), 4);
        assert_eq!(module.samples.len(), 15);
        assert_eq!(module.orders, [0, 1]);
        assert_eq!(module.patterns.len(), 2);
        assert_eq!((module.initial_speed, module.initial_tempo), (6, 125));
        assert!(module.amiga_limits);
        // Ultimate Soundtracker's effects, as ProTracker would write them:
        // 1xy is the arpeggio, 2xy a slide up by y or down by x.
        let effect = |row| module.cell(0, row, 0).map(|cell| (cell.effect, cell.param)).unwrap();
        assert_eq!(module.cell(0, 0, 0).unwrap().note, 61);
        assert_eq!(effect(0), (0, 0x37));
        assert_eq!(effect(1), (1, 0x03));
        assert_eq!(effect(2), (2, 0x03));
        assert_eq!(module.cell(1, 0, 1).unwrap().note, 73);
        // What precedes the loop is never played, and is dropped.
        let sample = &module.samples[0];
        assert_eq!(sample.name, "strings");
        assert_eq!(sample.data, [0x500, 0x600, 0x700, 0x800]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 0, end: 4 });
        assert_eq!((sample.finetune, sample.c5_speed, sample.volume), (0, 8363, 64));
    }

    #[test]
    fn ultimate_soundtracker_1_8_is_told_by_its_disk_names() {
        let mut file = soundtracker();
        file[20..33].copy_from_slice(b"st-01:strings");
        // Tempo 120 is the timer's 14640, a little slower than the screen.
        let module = load(&file).unwrap();
        assert_eq!((module.tracker.as_str(), module.initial_tempo), ("Ultimate Soundtracker 1.8-2.0", 121));
        // With a tempo of its own, effect 1 is the arpeggio still.
        (file[471], file[603]) = (184, 0x29);
        let module = load(&file).unwrap();
        assert_eq!(module.tracker, "Ultimate Soundtracker 1.8-2.0");
        assert_eq!(module.cell(0, 0, 0).map(|cell| (cell.effect, cell.param)), Some((0, 0x29)));
        // With one name that has no disk, it is a later tracker's.
        file[50..53].copy_from_slice(b"abc");
        assert_eq!(load(&file).unwrap().tracker, "SoundTracker 2.0 / D.O.C. SoundTracker II");
    }

    #[test]
    fn soundtracker_tempos_come_from_the_timer() {
        let mut file = soundtracker();
        file[471] = 200;
        // (709379 * 125 / 50) / ((240 - 200) * 122) = 363.4
        assert_eq!(load(&file).unwrap().initial_tempo, 363);
    }

    #[test]
    fn soundtracker_loops_a_whole_sample_or_only_its_loop() {
        // (The start in bytes, the lengths in words.)
        let load_with = |start: u16| {
            let mut file = soundtracker();
            file[20 + 22..20 + 30].copy_from_slice(&header("", 64, 0, 64, start, 16)[22..]);
            let sample = load(&file).unwrap().samples[0].clone();
            (sample.data.len(), sample.loop_.start, sample.loop_.end)
        };
        assert_eq!(load_with(0), (128, 0, 128));
        assert_eq!(load_with(40), (32, 0, 32));
    }

    #[test]
    fn noisetracker_is_told_by_its_restart_position() {
        let mut file = protracker();
        let length = file[950];
        assert!(length > 1);
        file[951] = 127;
        assert_eq!(load(&file).unwrap().tracker, "ProTracker or compatible");
        for slot in 0..31 {
            file[20 + slot * 30 + 24] = 0;
        }
        for raw in file[1084..].as_chunks_mut::<4>().0.iter_mut().take(256 * 2) {
            raw[2] &= 0xF0;
            raw[3] = 0;
        }
        file[951] = 1;
        assert_eq!(load(&file).unwrap().tracker, "NoiseTracker");
    }

    /// A 15-sample file with these effects down its first channel.
    fn soundtracker_with(effects: &[(u8, u8)]) -> Module {
        let mut file = soundtracker();
        for (row, &(effect, param)) in effects.iter().enumerate() {
            let at = 600 + row * 16;
            file[at + 2] = file[at + 2] & 0xF0 | effect;
            file[at + 3] = param;
        }
        load(&file).unwrap()
    }

    #[test]
    fn ultimate_soundtracker_has_no_effect_0() {
        // Arpeggios by that number are a later tracker's.
        let later = soundtracker_with(&[(0, 0x37), (0, 0x37), (0, 0x47)]);
        assert_eq!(later.tracker, "SoundTracker 2.0 / D.O.C. SoundTracker II");
        assert_eq!(later.cell(0, 0, 0).unwrap().param, 0x37);
        // One among Ultimate Soundtracker's own is a slip, and does nothing.
        let slip = soundtracker_with(&[(1, 0x37), (0, 0x37), (0, 0)]);
        assert_eq!(slip.tracker, "Ultimate Soundtracker 1.0-1.21");
        let effect = |row| slip.cell(0, row, 0).map(|cell| (cell.effect, cell.param)).unwrap_or_default();
        assert_eq!((effect(0), effect(1)), ((0, 0x37), (0, 0)));
    }

    #[test]
    fn noisetracker_s_15_sample_songs_are_told_by_what_only_it_wrote() {
        // 127 is ProTracker's restart position, not a tempo.
        let mut file = soundtracker();
        file[471] = 127;
        let module = load(&file).unwrap();
        assert_eq!((module.initial_tempo, module.samples.len()), (125, 31));
        // The loop starts in words, and effect 1 is a slide up.
        assert_eq!(module.samples[0].data.len(), 8);
        assert_eq!(module.cell(0, 0, 0).map(|cell| (cell.effect, cell.param)), Some((1, 0x37)));
        // Not so with the names of the trackers that had tempos.
        file[20..33].copy_from_slice(b"st-01:strings");
        assert_eq!(load(&file).unwrap().initial_tempo, 128);
        // Vibratos, or volume slides both ways.
        let effect = |module: &Module| module.cell(0, 0, 0).map(|cell| (cell.effect, cell.param)).unwrap();
        assert_eq!(effect(&soundtracker_with(&[(4, 0x82); 4])), (4, 0x82));
        assert_eq!(effect(&soundtracker_with(&[(0x0A, 0x10), (0x0A, 0x01)])), (0x0A, 0x10));
        assert_eq!(effect(&soundtracker_with(&[(4, 0x82); 3])), (0, 0));
        // Not in a song that still slides by the older number.
        let mut older = [(0x0D, 1); 60];
        (older[0], older[1]) = ((0x0A, 0x10), (0x0A, 0x01));
        assert_eq!(effect(&soundtracker_with(&older)), (0, 0));
    }

    #[test]
    fn effect_e_slides_only_where_slides_are_used() {
        let effect = |module: &Module, row| module.cell(0, row, 0).map(|cell| (cell.effect, cell.param)).unwrap();
        // By itself it is the filter, and beside volume slides one of them.
        let filter = soundtracker_with(&[(0xE, 9), (0xF, 5)]);
        assert_eq!(effect(&filter, 0), (0xE, 9));
        // (Enough of them not to be pattern breaks.)
        let mut effects = [(0xD, 2); 64];
        (effects[0], effects[1]) = ((0xE, 9), (0xF, 5));
        let slides = soundtracker_with(&effects);
        assert_eq!((effect(&slides, 0), effect(&slides, 2)), ((0xA, 9), (0xA, 2)));
    }

    #[test]
    fn soundtracker_detection_is_strict() {
        let whole = soundtracker();
        assert!(load(&whole).is_ok());
        // Without a signature, a file missing most of its data is not
        // taken for a module.
        for length in 0..600 + 1024 {
            assert_eq!(load(&whole[..length]).unwrap_err(), LoadError::NotThisFormat, "{length}");
        }
        // Not a single sample, a sample louder than the maximum, a
        // pattern number out of range, periods no tracker writes.
        let broken = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut file = soundtracker();
            change(&mut file);
            load(&file).unwrap_err()
        };
        assert_eq!(broken(&|file| file[42..44].fill(0)), LoadError::NotThisFormat);
        assert_eq!(broken(&|file| file[45] = 65), LoadError::NotThisFormat);
        assert_eq!(broken(&|file| file[472] = 64), LoadError::NotThisFormat);
        assert_eq!(broken(&|file| file[600..1624].fill(0x55)), LoadError::NotThisFormat);
    }
}
