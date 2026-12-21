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
use crate::module::{
    Cell, ChannelSetting, Format, Loop, LoopKind, Module, ORDER_END, ORDER_SKIP, Pattern, Sample,
};

/// Finetune-0 periods for C-2 to B-8 in the unified note numbering: the
/// ProTracker table (third to fifth row) extended by two octaves below
/// and above.
const PERIODS: [u16; 84] = [
    3424, 3232, 3048, 2880, 2712, 2560, 2416, 2280, 2152, 2032, 1920, 1812, //
    1712, 1616, 1524, 1440, 1356, 1280, 1208, 1140, 1076, 1016, 960, 907, //
    856, 808, 762, 720, 678, 640, 604, 570, 538, 508, 480, 453, //
    428, 404, 381, 360, 339, 320, 302, 285, 269, 254, 240, 226, //
    214, 202, 190, 180, 170, 160, 151, 143, 135, 127, 120, 113, //
    107, 101, 95, 90, 85, 80, 75, 71, 67, 63, 60, 56, //
    53, 50, 47, 45, 42, 40, 37, 35, 33, 31, 30, 28,
];

/// The note of the first entry of [`PERIODS`].
const FIRST_NOTE: usize = 25;
/// Notes a real Amiga can play: periods 856 to 113.
const AMIGA_NOTES: core::ops::RangeInclusive<u8> = 49..=84;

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

/// One four-byte pattern entry, effect untranslated.
fn decode_cell(raw: &[u8]) -> Cell {
    let [b0, b1, b2, b3] = *raw else {
        return Cell::default();
    };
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
    for raw in pattern.chunks_exact(4) {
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
fn count_patterns(
    file: &Reader,
    order_table: &[u8],
    song_length: usize,
    mut channels: usize,
    pattern_offset: usize,
    total_sample_len: usize,
    wow_sample_len: usize,
    validate_hidden: bool,
) -> PatternCount {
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
        song_length,
        signature.channels,
        signature.pattern_offset,
        total_sample_len,
        wow_sample_len,
        false,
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
    seek_lenient(&mut reader, signature.pattern_offset);
    for file_pattern in 0..file_patterns {
        let bytes = reader.bytes_lenient(ROWS * read_channels * 4);
        let (target, first_channel) = if flt8 { (file_pattern / 2, file_pattern % 2 * 4) } else { (file_pattern, 0) };
        let Some(pattern) = patterns.get_mut(target) else { continue };
        for (index, raw) in bytes.chunks_exact(4).enumerate() {
            let cell = decode_cell(raw);
            if cell.note != 0 && !AMIGA_NOTES.contains(&cell.note) {
                only_amiga_notes = false;
            }
            let (row, channel) = (index / read_channels, index % read_channels + first_channel);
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
        if shape.length != 0 {
            let length = shape.length as usize;
            let mut peek = reader;
            let packed = peek.bytes(5).is_ok_and(|magic| magic == b"ADPCM");
            if packed {
                // ModPlug's 4-bit packing: a 16-byte table, then a nibble
                // per sample.
                let next = reader.pos() + 5 + 16 + length.div_ceil(2);
                seek_lenient(&mut reader, next);
                sample_data = vec![0; length];
                if warnings.is_empty() {
                    warnings.push("ADPCM-packed samples are not supported and will be silent".to_string());
                }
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
        samples.push(header.sample(*shape, sample_data, header.finetune()));
    }

    let mut module = Module::new(Format::Mod);
    let shown: String = magic.iter().map(|byte| if (32..127).contains(byte) { *byte as char } else { ' ' }).collect();
    module.format_name = format!("ProTracker MOD ({shown})");
    module.tracker = if count.wow {
        "Mod's Grave"
    } else if is_mk && restart_byte == 0x7F && !only_amiga_notes {
        "Scream Tracker"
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
    module.amiga_limits = channels == 4
        && matches!(&magic, b"M.K." | b"M!K!" | b"M&K!" | b"N.T." | b"FLT4")
        && only_amiga_notes
        && !has_zero_loop_length;
    module.warnings = warnings;
    Ok(module)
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
    // sample names with the disk's name in them.
    let no_disk_names = !headers.iter().any(|header| {
        let name = header.name;
        (name.starts_with(b"st-") || name.starts_with(b"ST-")) && name.get(5) == Some(&b':')
    });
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

    let count = count_patterns(&file, order_table, song_length, 4, HEADER_BYTES, total_sample_len, 0, true);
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
    if tempo_byte == 0 || title_bytes.starts_with(b"jjk55\0") {
        tempo_byte = 0x78;
    }
    let mut initial_tempo = 125;
    if tempo_byte != 0x78 {
        // From the timer value Soundtracker derives to beats per minute:
        // (709379 * 125 / 50) / ((240 - tempo) * 122), rounded.
        let divisor = (240 - tempo_byte as u32) * 122;
        initial_tempo = (3_546_895 + divisor) / (2 * divisor);
        version = if version > Soundtracker::Ust1_80 {
            version.max(if no_disk_names { Soundtracker::StIX } else { Soundtracker::Mst1_00 })
        } else {
            version.max(if no_disk_names { Soundtracker::Ust1_80 } else { Soundtracker::St2_00Exterminator })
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
    let mut auto_slides_used = false;
    for index in 0..pattern_count {
        let pattern = pattern_at(index);
        // Unused patterns may be garbage without harm.
        if orders.contains(&(index as u16)) {
            illegal_bytes += malformed_bytes(&pattern, false);
            if illegal_bytes > 512.max(pattern_count as u32 * 128) {
                return Err(LoadError::NotThisFormat);
            }
        }
        let (mut breaks, mut auto_slides, mut empty_run) = (0u32, 0u32, 0u32);
        for (index, raw) in pattern.chunks_exact(4).enumerate() {
            let (effect, param) = (raw[2] & 0x0F, raw[3]);
            // A long stretch of nothing after a Dxx: it was a pattern
            // break, not a volume slide.
            if empty_run != 0 && raw == [0, 0, 0, 0] {
                empty_run += 1;
                if empty_run > 32 {
                    version = Soundtracker::St2_00;
                }
            } else {
                empty_run = 0;
            }
            match effect {
                1 | 2 => {
                    if param > 0x1F && version == Soundtracker::Ust1_80 {
                        // Too large for a slide: Ultimate Soundtracker's
                        // arpeggio or two-way slide.
                        version = if no_disk_names { Soundtracker::Ust1_80 } else { Soundtracker::Ust1_00 };
                    } else if effect == 1 && param > 0 && param < 3 {
                        // Not an arpeggio.
                        version = version.max(Soundtracker::St2_00Exterminator);
                    } else if effect == 1 && matches!(param, 0x37 | 0x47) && version <= Soundtracker::St2_00Exterminator {
                        // Very much an arpeggio.
                        version = if no_disk_names { Soundtracker::Ust1_80 } else { Soundtracker::Ust1_00 };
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
                    } else if effect == 0x0E {
                        auto_slides += 1;
                        if param > 1 || auto_slides > 1 {
                            auto_slides_used = true;
                        }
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

    let mut warnings = Vec::new();
    let mut patterns = Vec::with_capacity(pattern_count);
    for index in 0..pattern_count {
        let raw_pattern = pattern_at(index);
        let mut cells = Vec::with_capacity(ROWS * 4);
        for raw in raw_pattern.chunks_exact(4) {
            let mut cell = decode_cell(raw);
            let (mut effect, mut param) = (cell.effect, cell.param);
            if effect != 0 || param != 0 {
                let mut auto_slide = false;
                match effect {
                    // A volume slide until SoundTracker 2.0 made it the
                    // pattern break, which takes no row.
                    0x0D if version != Soundtracker::St2_00 => effect = 0x0A,
                    0x0D => param = 0,
                    // The Amiga ignores the volume's top bit.
                    0x0C => param &= 0x7F,
                    0x0E if (param > 1 || version < Soundtracker::StIX) && auto_slides_used => auto_slide = true,
                    // Only the low nibble counts.
                    0x0F => param &= 0x0F,
                    _ => {}
                }
                if auto_slide {
                    // A volume slide that carries on over the following
                    // rows, which ProTracker has no effect for.
                    (effect, param) = (0, 0);
                    if warnings.is_empty() {
                        warnings.push("Soundtracker automatic volume slides are not supported".to_string());
                    }
                } else if version <= Soundtracker::Ust1_80 {
                    // Ultimate Soundtracker: 1 is the arpeggio (though some
                    // of its songs have ProTracker's 0 as well), 2 slides
                    // up by the low nibble or down by the high one.
                    (effect, param) = match effect {
                        0 if param >= 3 => (0, param),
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
        // Soundtracker never plays what comes before a loop's start.
        let skipped = shape.loop_start.min(shape.length);
        let next = reader.pos() + skipped as usize;
        seek_lenient(&mut reader, next);
        shape.length -= skipped;
        shape.loop_end = shape.loop_end.saturating_sub(skipped);
        shape.loop_start = 0;
        let length = shape.length as usize;
        let sample_data = if length == 0 { Vec::new() } else { Pcm::default().decode(reader.bytes_lenient(length), length).0 };
        shape.sanitize();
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
    module.initial_tempo = initial_tempo;
    module.global_volume = 128;
    module.amiga_limits = true;
    module.warnings = warnings;
    Ok(module)
}
