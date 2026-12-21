//! Scream Tracker 3 `.s3m` files.
//!
//! Cells keep the file's own command number (1..=26 for `A`..`Z`) and
//! info byte; an info byte without a command is kept too, as effect 0
//! with a parameter. Channel counts, default speeds and volumes, and the quirks
//! tied to the saving tracker follow libopenmpt.

use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{
    Cell, ChannelSetting, Format, Loop, LoopKind, Module, NOTE_CUT, NOTE_MAX, NOTE_MIN, NOTE_NONE, ORDER_END,
    ORDER_SKIP, Pattern, Sample, VolCmd,
};

const ROWS: usize = 64;
/// Instrument numbers in patterns are bytes, so later ones are unreachable.
const MAX_SAMPLES: usize = 255;
/// Order entries are bytes, 254 and 255 being markers.
const MAX_PATTERNS: usize = 255;
/// The most silence, in frames, added in all to samples whose data the
/// file lacks. Real truncated files need far less; a hostile header
/// asking for gigabytes gets no more.
const MAX_PADDING: usize = 1 << 24;

/// The fixed part of the file header.
struct Header<'a> {
    title: &'a [u8],
    order_count: usize,
    sample_count: usize,
    pattern_count: usize,
    flags: u16,
    /// "Created with tracker / version".
    cwtv: u16,
    /// File format information: 1 for signed samples, 2 for unsigned.
    ffi: u16,
    global_volume: u8,
    speed: u8,
    tempo: u8,
    master_volume: u8,
    ultra_clicks: u8,
    has_pan_table: bool,
    /// Eight bytes trackers have found their own uses for.
    reserved: [u8; 8],
    special: u16,
    channels: [u8; 32],
}

impl<'a> Header<'a> {
    fn read(reader: &mut Reader<'a>) -> Result<Header<'a>> {
        let title = reader.bytes(28)?;
        reader.skip(1)?;
        let file_type = reader.u8()?;
        reader.skip(2)?;
        let order_count = reader.u16le()? as usize;
        let sample_count = reader.u16le()? as usize;
        let pattern_count = reader.u16le()? as usize;
        let flags = reader.u16le()?;
        let cwtv = reader.u16le()?;
        let ffi = reader.u16le()?;
        let magic = reader.bytes(4)?;
        if magic != b"SCRM" || file_type != 16 || !matches!(ffi, 1 | 2) {
            return Err(LoadError::NotThisFormat);
        }
        let mut header = Header {
            title,
            order_count,
            sample_count,
            pattern_count,
            flags,
            cwtv,
            ffi,
            global_volume: reader.u8()?,
            speed: reader.u8()?,
            tempo: reader.u8()?,
            master_volume: reader.u8()?,
            ultra_clicks: reader.u8()?,
            has_pan_table: reader.u8()? == 0xFC,
            reserved: [0; 8],
            special: 0,
            channels: [0xFF; 32],
        };
        for (to, from) in header.reserved.iter_mut().zip(reader.bytes(8)?) {
            *to = *from;
        }
        header.special = reader.u16le()?;
        for (to, from) in header.channels.iter_mut().zip(reader.bytes(32)?) {
            *to = *from;
        }
        Ok(header)
    }

    /// Up to the last channel the header mentions; four if it mentions
    /// none.
    fn channel_count(&self) -> usize {
        self.channels.iter().rposition(|setting| *setting != 0xFF).map_or(4, |last| last + 1)
    }
}

/// Who wrote the file, and what follows from it.
struct Origin {
    tracker: String,
    /// Scream Tracker 3 itself, whose loading quirks then apply.
    st3: bool,
    /// ModPlug Tracker or OpenMPT, which always mean stereo.
    modplug: bool,
}

fn identify(header: &Header<'_>, first_sample: Option<u16>, first_pattern: Option<u16>) -> Origin {
    let cwtv = header.cwtv;
    let version = format!("{}.{:02X}", (cwtv >> 8) & 0x0F, cwtv & 0xFF);
    let stereo = header.master_volume & 0x80 != 0;
    let (mut st3, mut modplug) = (false, false);
    let tracker = match cwtv >> 12 {
        1 => {
            // Scream Tracker's own id, which other programs borrow: tell
            // them apart by what they leave in the header.
            let as_3_20 = cwtv == 0x1320 && header.special == 0 && header.ultra_clicks == 0;
            // Scream Tracker puts the patterns after the samples' headers.
            let canonical = matches!((first_sample, first_pattern), (Some(sample), Some(pattern)) if pattern > sample);
            if &header.reserved == b"SCLUB2.0" {
                "Sound Club 2".to_string()
            } else if as_3_20
                && header.order_count & 1 == 0
                && header.flags & !0x50 == 0
                && header.has_pan_table
                && canonical
            {
                if header.order_count & 0x0F == 0 {
                    modplug = true;
                    if stereo { "ModPlug Tracker / OpenMPT 1.17" } else { "ModPlug Tracker 1.0 alpha" }.to_string()
                } else if stereo {
                    "Schism Tracker".to_string()
                } else {
                    String::new()
                }
            } else if as_3_20 && header.flags == 0 && !header.has_pan_table {
                if header.global_volume == 64 && header.master_volume == 48 { "PlayerPRO" } else { "Velvet Studio" }
                    .to_string()
            } else if as_3_20 && header.flags == 8 && !header.has_pan_table {
                "Impulse Tracker < 1.03".to_string()
            } else {
                st3 = true;
                // 3.21 also writes 3.20.
                if cwtv == 0x1320 { "Scream Tracker 3.20 - 3.21".to_string() } else { format!("Scream Tracker {version}") }
            }
        }
        2 if cwtv == 0x2013 => "PlayerPRO".to_string(),
        2 => format!("Imago Orpheus {version}"),
        3 if cwtv == 0x3320 => "Impulse Tracker 1.03".to_string(),
        3 => format!("Impulse Tracker {version}"),
        4 if cwtv == 0x4100 => "BeRoTracker".to_string(),
        4 => "Schism Tracker".to_string(),
        5 if cwtv & 0xFF00 == 0x5700 => format!("NESMusa {version}"),
        // Liquid Tracker shares OpenMPT's id.
        5 if header.reserved[..2] == [0, 0] && header.ultra_clicks == 16 && header.channels[1] != 1 => {
            format!("Liquid Tracker {version}")
        }
        5 if cwtv == 0x5447 => "Graoumf Tracker".to_string(),
        5 => {
            modplug = true;
            format!("OpenMPT {version}")
        }
        6 => "BeRoTracker".to_string(),
        7 => "CreamTracker".to_string(),
        _ if cwtv == 0xCA00 => "Camoto".to_string(),
        _ if cwtv == 0x0208 => "Akord".to_string(),
        _ => String::new(),
    };
    Origin { tracker, st3, modplug }
}

/// Windows-1252's 0x80..=0x9F, where it differs from Latin-1.
const WINDOWS_1252: [char; 32] = [
    '€', ' ', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', ' ', 'Ž', ' ', ' ', '‘', '’', '“', '”', '•', '–',
    '—', '˜', '™', 'š', '›', 'œ', ' ', 'ž', 'Ÿ',
];

/// Text from ModPlug Tracker and OpenMPT, which write Windows-1252 where
/// the DOS trackers wrote code page 437: up to the first NUL, control
/// characters as spaces, trailing whitespace trimmed.
fn windows_text(bytes: &[u8]) -> String {
    let text: String = bytes
        .iter()
        .take_while(|byte| **byte != 0)
        .map(|byte| match *byte {
            0..=31 | 127 => ' ',
            byte @ 128..=159 => WINDOWS_1252[byte as usize - 128],
            byte => char::from(byte),
        })
        .collect();
    text.trim_end().to_string()
}

/// One 80-byte instrument header.
struct Instrument<'a> {
    kind: u8,
    filename: &'a [u8],
    /// Where the sample data is, in bytes.
    data_offset: usize,
    length: u32,
    loop_start: u32,
    loop_end: u32,
    volume: u8,
    pack: u8,
    flags: u8,
    c5_speed: u32,
    gus_address: u16,
    name: &'a [u8],
}

impl<'a> Instrument<'a> {
    fn read(reader: &mut Reader<'a>) -> Result<Instrument<'a>> {
        let kind = reader.u8()?;
        let filename = reader.bytes(12)?;
        // A 24-bit paragraph number, its high byte first.
        let high = reader.u8()? as usize;
        let low = reader.u16le()? as usize;
        let length = reader.u32le()?;
        let loop_start = reader.u32le()?;
        let loop_end = reader.u32le()?;
        let volume = reader.u8()?;
        reader.skip(1)?;
        let pack = reader.u8()?;
        let flags = reader.u8()?;
        let c5_speed = reader.u32le()?;
        reader.skip(4)?;
        let gus_address = reader.u16le()?;
        reader.skip(6)?;
        let name = reader.bytes(28)?;
        // The "SCRS" / "SCRI" tag, which not every writer gets right.
        reader.skip(4)?;
        Ok(Instrument {
            kind,
            filename,
            data_offset: (high << 16 | low) << 4,
            length,
            loop_start,
            loop_end,
            volume,
            pack,
            flags,
            c5_speed,
            gus_address,
            name,
        })
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let file = Reader::new(data);
    let mut reader = file;
    let header = Header::read(&mut reader).map_err(|error| match error {
        // Too short to hold the header.
        LoadError::Truncated => LoadError::NotThisFormat,
        error => error,
    })?;
    if reader.remaining() < header.order_count + (header.sample_count + header.pattern_count) * 2 {
        return Err(LoadError::Truncated);
    }
    let channels = header.channel_count();

    let mut orders: Vec<u16> = reader
        .bytes(header.order_count)?
        .iter()
        .map(|entry| match *entry {
            0xFE => ORDER_SKIP,
            0xFF => ORDER_END,
            entry => entry as u16,
        })
        .collect();
    while orders.last() == Some(&ORDER_END) {
        orders.pop();
    }
    if orders.is_empty() {
        return Err(LoadError::Invalid("the order list is empty"));
    }

    // Parapointers: offsets in units of 16 bytes.
    let pointers = |bytes: &[u8]| -> Vec<u16> {
        bytes.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
    };
    let sample_pointers = pointers(reader.bytes(header.sample_count * 2)?);
    let pattern_pointers = pointers(reader.bytes(header.pattern_count * 2)?);
    let pan_table = if header.has_pan_table { reader.bytes_lenient(32) } else { &[] };

    let Origin { mut tracker, st3, modplug } =
        identify(&header, sample_pointers.first().copied(), pattern_pointers.first().copied());
    let stereo = header.master_volume & 0x80 != 0 || modplug;

    let mut module = Module::new(Format::S3m);
    module.format_name = "Scream Tracker 3".to_string();
    let text = |bytes: &[u8]| if modplug { windows_text(bytes) } else { decode_text(bytes) };
    module.title = text(header.title);
    module.channels = channels;
    module.orders = orders;
    module.amiga_limits = header.flags & 0x10 != 0;
    module.fast_volume_slides = header.flags & 0x40 != 0 || header.cwtv == 0x1300;
    // Scream Tracker accepts neither speed 255 nor tempo 32 on loading,
    // though it plays both.
    module.initial_speed = match header.speed {
        0 => 6,
        255 if st3 => 6,
        speed => speed as u32,
    };
    module.initial_tempo = match header.tempo {
        0..=32 if st3 => 125,
        0..=32 => 32,
        tempo => tempo as u32,
    };
    module.global_volume = header.global_volume.min(64) * 2;
    // Some early files have 0 here and were never meant to be silent.
    if module.global_volume == 0 && header.cwtv < 0x1320 {
        module.global_volume = 128;
    }
    let master = header.master_volume;
    let mut mix_volume = if header.ffi == 1 && master < 8 {
        // An older layout of the field.
        ((master as u32 + 1) * 16).min(127)
    } else if master == 2 || master == 0x12 {
        32
    } else if master & 0x7F == 0 {
        48
    } else {
        (master as u32 & 0x7F).max(16)
    };
    if !stereo {
        // A mono mix is that much quieter: 8/11, rounded.
        mix_volume = (mix_volume * 8 + 5) / 11;
    }

    // Channels.
    let mut adlib_channel = [false; 32];
    for (index, setting) in header.channels.iter().take(channels).enumerate() {
        let kind = setting & 0x7F;
        let mut channel = ChannelSetting::default();
        if *setting != 0xFF && stereo {
            // Kinds 0..=7 are the left PCM channels, 8..=15 the right.
            channel.pan = if kind & 8 != 0 { 0xCC } else { 0x33 };
        }
        channel.muted = setting & 0x80 != 0;
        if (16..=29).contains(&kind) {
            channel.pan = 128;
            adlib_channel[index] = true;
        }
        // The optional table of pan positions, which Scream Tracker
        // does not apply to its AdLib channels.
        match pan_table.get(index) {
            Some(pan) if pan & 0x20 != 0 && !(st3 && adlib_channel[index]) => channel.pan = (pan & 0x0F) * 17,
            _ => {}
        }
        module.channel_settings.push(channel);
    }

    // Instruments, each of which is one sample.
    let mut padding_left = MAX_PADDING;
    let (mut any_samples, mut gus_addresses) = (false, 0u16);
    let (mut adlib_warned, mut adpcm_warned) = (false, false);
    for pointer in sample_pointers.iter().take(MAX_SAMPLES) {
        let mut sample = Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        let Ok(instrument) = file.at(*pointer as usize * 16).and_then(|mut reader| Instrument::read(&mut reader))
        else {
            module.samples.push(sample);
            continue;
        };
        sample.name = text(instrument.name);
        sample.filename = text(instrument.filename);
        sample.volume = instrument.volume.min(64);
        let adlib = instrument.kind >= 2;
        sample.c5_speed = match instrument.c5_speed {
            // Scream Tracker only has 16 bits for it.
            speed if st3 && adlib => speed & 0xFFFF,
            speed if st3 => speed.min(0xFFFF),
            speed => speed,
        };
        sample.c5_speed = match sample.c5_speed {
            0 => 8363,
            speed => speed.max(1024),
        };

        if adlib {
            if !adlib_warned {
                module.warnings.push("AdLib instruments are not supported and will be silent".to_string());
                adlib_warned = true;
            }
            module.samples.push(sample);
            continue;
        }
        any_samples |= instrument.length != 0;
        gus_addresses |= instrument.gus_address;
        if instrument.kind != 1 || instrument.length == 0 {
            module.samples.push(sample);
            continue;
        }

        let pcm = Pcm {
            bits16: instrument.flags & 4 != 0,
            unsigned: header.ffi == 2,
            // The left channel's block, then the right's.
            stereo: (instrument.flags & 2 != 0).then_some(false),
            ..Pcm::default()
        };
        let packed = instrument.pack == 4 && !pcm.bits16 && pcm.stereo.is_none();
        if let Ok(mut source) = file.at(instrument.data_offset) {
            let present = if packed { 0 } else { source.remaining() / pcm.byte_len(1) };
            let frames = (instrument.length as usize).min(present.saturating_add(padding_left));
            padding_left -= frames.saturating_sub(present);
            if packed {
                // ModPlug's 4-bit packing.
                sample.data = vec![0; frames];
                if !adpcm_warned {
                    module.warnings.push("ADPCM-packed samples are not supported and will be silent".to_string());
                    adpcm_warned = true;
                }
            } else {
                sample.data = pcm.decode(source.bytes_lenient(pcm.byte_len(frames)), frames).0;
            }
        }

        let length = sample.data.len() as u32;
        let start = instrument.loop_start.min(instrument.length - 1);
        let end = instrument.loop_end.min(instrument.length).min(length);
        if instrument.flags & 1 != 0 && end >= 2 && start < end {
            sample.loop_ = Loop { kind: LoopKind::Forward, start, end };
        }
        module.samples.push(sample);
    }

    // Scream Tracker (after 3.00) notes where each sample sits in a
    // Gravis Ultrasound's memory; a file without any such address was
    // written by something else under its name.
    let gus = gus_addresses > 1;
    if st3 && any_samples && gus_addresses == 0 && header.cwtv != 0x1300 {
        tracker = String::new();
    } else if st3 {
        tracker += if gus { " (GUS)" } else { " (SB)" };
        // The Ultrasound driver ignores the master volume.
        if gus {
            mix_volume = 48;
        }
    }
    module.tracker = if tracker.is_empty() { "Unknown".to_string() } else { tracker };
    module.mix_volume = mix_volume.min(128) as u8;

    // Patterns: packed, 64 rows each.
    for pointer in pattern_pointers.iter().take(MAX_PATTERNS) {
        let mut pattern = Pattern { rows: ROWS, cells: vec![Cell::default(); ROWS * channels] };
        // A zero pointer is an empty pattern.
        let source = if *pointer == 0 { None } else { file.at(*pointer as usize * 16).ok() };
        if let Some(mut source) = source {
            // The packed length, which is wrong in some files and not
            // needed anyway.
            let _ = source.bytes_lenient(2);
            unpack(&mut source, &mut pattern, channels);
        }
        module.patterns.push(pattern);
    }

    Ok(module)
}

/// Unpacks one pattern. Past the end of the file everything reads as
/// zero, which ends the pattern.
fn unpack(source: &mut Reader, pattern: &mut Pattern, channels: usize) {
    let mut row = 0;
    while row < ROWS {
        let what = source.u8().unwrap_or(0);
        if what == 0 {
            row += 1;
            continue;
        }
        let channel = (what & 31) as usize;
        // Data for channels beyond those in use is read and dropped.
        let mut scratch = Cell::default();
        let cell = match pattern.cells.get_mut(row * channels + channel) {
            Some(cell) if channel < channels => cell,
            _ => &mut scratch,
        };
        if what & 0x20 != 0 {
            let (note, instrument) = pair(source);
            match note {
                0xFE => cell.note = NOTE_CUT,
                0xFF => cell.note = NOTE_NONE,
                // Octave in the high nibble, semitone in the low.
                0..=0xEF => cell.note = ((note & 0x0F) + 12 * (note >> 4) + 12 + 1).clamp(NOTE_MIN, NOTE_MAX),
                _ => {}
            }
            cell.instrument = instrument;
        }
        if what & 0x40 != 0 {
            let volume = source.u8().unwrap_or(0);
            // 128..=192 is panning, an extension later trackers write.
            (cell.vol_cmd, cell.vol) = match volume {
                128..=192 => (VolCmd::Panning, volume - 128),
                _ => (VolCmd::Volume, volume.min(64)),
            };
        }
        if what & 0x80 != 0 {
            let (command, info) = pair(source);
            (cell.effect, cell.param) = match command {
                // An info byte on its own does nothing, but Scream
                // Tracker still remembers it for later commands.
                0 => (0, info),
                1..=26 => (command, info),
                _ => (0, 0),
            };
        }
    }
}

/// The next two bytes, or zeros (reading nothing) if both are not there.
fn pair(source: &mut Reader) -> (u8, u8) {
    match source.bytes(2) {
        Ok(bytes) => (bytes[0], bytes[1]),
        Err(_) => (0, 0),
    }
}
