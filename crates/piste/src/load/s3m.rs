//! Scream Tracker 3 `.s3m` files.
//!
//! Cells keep the file's own command number (1..=26 for `A`..`Z`) and
//! info byte; an info byte without a command is kept too, as effect 0
//! with a parameter. Channel counts, default speeds and volumes, and the quirks
//! tied to the saving tracker follow libopenmpt.

use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::quirks::Quirk;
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
        bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect()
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
    module.st2_vibrato = header.flags & 1 != 0;
    // (Scream Tracker 3.00 always slid on a row's first tick too, and 3.01
    // never does, whatever the flag says. From 3.03 on the flag decides.)
    module.fast_volume_slides = match header.cwtv {
        0x1300 => true,
        0x1301 => false,
        _ => header.flags & 0x40 != 0,
    };
    // Its first versions played some effects otherwise.
    if st3 && header.cwtv < 0x1320 {
        module.quirks.set(Quirk::ScreamTracker303);
        if header.cwtv < 0x1303 {
            module.quirks.set(Quirk::ScreamTracker301);
        }
    }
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
    let master_level = mix_volume;
    if !stereo {
        // A mono mix is that much quieter: 8/11, rounded.
        mix_volume = (mix_volume * 8 + 5) / 11;
    }
    // Scream Tracker mixes for the Sound Blaster at 22000 Hz in stereo and
    // 43478 Hz in mono, and steps through samples in sixteenths of sixteen
    // bits at that rate.
    if st3 {
        module.mix_rate = Some(if stereo { 22000 } else { 43478 });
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
            // Kinds 16..=24 are the nine melody channels; the drums after
            // them Scream Tracker never plays.
            channel.adlib = (kind <= 24 && *setting != 0xFF).then_some(kind - 16);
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
            // A melody instrument's OPL2 settings sit where a sample's
            // pointer and lengths would; Scream Tracker takes a C-4 speed
            // under 1000 as the default. Its drums it never plays.
            if instrument.kind == 2 {
                if let Some(bytes) = file.at(*pointer as usize * 16 + 16).ok().and_then(|mut reader| reader.bytes(12).ok()) {
                    let mut settings = [0u8; 12];
                    settings.copy_from_slice(bytes);
                    sample.adlib = Some(settings);
                }
                sample.c5_speed = match instrument.c5_speed & 0xFFFF {
                    speed if speed < 1000 => 8363,
                    speed => speed,
                };
            } else if !adlib_warned {
                module.warnings.push("AdLib drums are not supported and will be silent".to_string());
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
                let table = source.bytes_lenient(16);
                let packed = source.bytes_lenient((instrument.length as usize).div_ceil(2));
                let (data, complete) = crate::load::reader::modplug_adpcm(table, packed, instrument.length as usize);
                sample.data = data;
                if !complete && !adpcm_warned {
                    module.warnings.push("An ADPCM-packed sample is cut short.".to_string());
                    adpcm_warned = true;
                }
            } else {
                (sample.data, sample.right) = pcm.decode(source.bytes_lenient(pcm.byte_len(frames)), frames);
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
    // The Gravis Ultrasound interpolated in hardware.
    if gus {
        module.native_interpolation = crate::mixer::Interpolation::Linear;
    }
    if st3 && any_samples && gus_addresses == 0 && header.cwtv != 0x1300 {
        tracker.clear();
    } else if st3 {
        tracker += if gus { " (GUS)" } else { " (SB)" };
        // The Ultrasound driver ignores the master volume.
        if gus {
            mix_volume = 48;
            module.mix_rate = None;
            let voices = match header.ultra_clicks {
                voices @ (24 | 32) if header.cwtv >= 0x1310 => voices,
                _ => 16,
            };
            module.ultrasound = Some(crate::module::Ultrasound { voices, stereo });
            // A card that has played a sample out keeps its pitch, and a
            // retrigger plays it again.
            module.retrigger_restarts_ended_notes = true;
        } else if !stereo {
            // The Sound Blaster's mono mix puts every channel on both
            // sides at the master volume, where in stereo each has one
            // side to itself: twice as loud, heard in mono.
            mix_volume = master_level * 2;
        }
    }
    if st3 && !gus && !tracker.is_empty() {
        // The Sound Blaster Pro has a left and a right and nothing between,
        // and Scream Tracker there takes no notice of panning.
        module.fixed_panning = true;
        for (channel, setting) in module.channel_settings.iter_mut().zip(&header.channels) {
            if channel.adlib.is_none() && stereo && *setting != 0xFF {
                channel.pan = if setting & 8 != 0 { 255 } else { 0 };
            }
        }
    }
    // Scream Tracker's period limits are kept for files Scream Tracker
    // saved; other trackers played S3M files without them.
    // (OpenMPT plays S3M files with them too.)
    if !st3 && !tracker.starts_with("OpenMPT") {
        module.quirks.unset(crate::quirks::Quirk::St3PeriodLimits);
    }
    module.tracker = if tracker.is_empty() { "Unknown".to_string() } else { tracker };
    module.mix_volume = mix_volume.min(255) as u8;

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

#[cfg(test)]
mod tests {
    use super::*;

    struct Instrument {
        kind: u8,
        flags: u8,
        length: u32,
        loop_: (u32, u32),
        volume: u8,
        c5_speed: u32,
        data: Vec<u8>,
    }

    struct File {
        cwtv: u16,
        ffi: u16,
        flags: u16,
        global_volume: u8,
        speed: u8,
        tempo: u8,
        master_volume: u8,
        /// Scream Tracker 3.20 writes 16, 24 or 32 here; its imitators
        /// mostly leave 0.
        ultra_clicks: u8,
        channels: Vec<u8>,
        orders: Vec<u8>,
        pan_table: Option<[u8; 32]>,
        instruments: Vec<Instrument>,
        /// Packed pattern data; `None` for a zero pointer.
        patterns: Vec<Option<Vec<u8>>>,
    }

    impl File {
        fn build(&self) -> Vec<u8> {
            let mut file = b"test song".to_vec();
            file.resize(28, 0);
            file.extend([0x1A, 16, 0, 0]);
            for count in [self.orders.len(), self.instruments.len(), self.patterns.len()] {
                file.extend((count as u16).to_le_bytes());
            }
            for word in [self.flags, self.cwtv, self.ffi] {
                file.extend(word.to_le_bytes());
            }
            file.extend(b"SCRM");
            file.extend([self.global_volume, self.speed, self.tempo, self.master_volume, self.ultra_clicks]);
            file.push(if self.pan_table.is_some() { 0xFC } else { 0 });
            file.resize(0x40, 0);
            let mut channels = self.channels.clone();
            channels.resize(32, 0xFF);
            file.extend(channels);
            file.extend(&self.orders);
            let pointers_at = file.len();
            file.resize(pointers_at + (self.instruments.len() + self.patterns.len()) * 2, 0);
            if let Some(table) = self.pan_table {
                file.extend(table);
            }
            let align = |file: &mut Vec<u8>| {
                file.resize(file.len().div_ceil(16) * 16, 0);
                file.len() / 16
            };
            let mut pointers = Vec::new();
            for (index, instrument) in self.instruments.iter().enumerate() {
                let at = align(&mut file);
                pointers.push(at as u16);
                // The data goes right after the header.
                let data_at = at + 5;
                file.push(instrument.kind);
                file.extend(format!("SAMPLE{index}.RAW\0").as_bytes());
                file.extend([(data_at >> 16) as u8, data_at as u8, (data_at >> 8) as u8]);
                for value in [instrument.length, instrument.loop_.0, instrument.loop_.1] {
                    file.extend(value.to_le_bytes());
                }
                file.extend([instrument.volume, 0, 0, instrument.flags]);
                file.extend(instrument.c5_speed.to_le_bytes());
                file.extend([0; 4]);
                // An address in the Ultrasound's memory, as Scream Tracker
                // itself leaves.
                file.extend([0x34, 0x12]);
                file.extend([0; 6]);
                let mut name = format!("sample {index}").into_bytes();
                name.resize(28, 0);
                file.extend(name);
                file.extend(if instrument.kind >= 2 { b"SCRI" } else { b"SCRS" });
                file.extend(&instrument.data);
            }
            for pattern in &self.patterns {
                match pattern {
                    None => pointers.push(0),
                    Some(packed) => {
                        pointers.push(align(&mut file) as u16);
                        file.extend((packed.len() as u16 + 2).to_le_bytes());
                        file.extend(packed);
                    }
                }
            }
            for (index, pointer) in pointers.iter().enumerate() {
                file[pointers_at + index * 2..pointers_at + index * 2 + 2].copy_from_slice(&pointer.to_le_bytes());
            }
            file
        }
    }

    fn pattern() -> Vec<u8> {
        let mut packed = vec![
            // Row 0. Channel 0: C-4, instrument 1, volume 32, A06.
            0xE0, 0x40, 1, 32, 1, 6, //
            // Channel 1: panning in the volume column.
            0x41, 130, //
            // Channel 2: note cut, and a break to row 32 (in BCD).
            0xA2, 254, 0, 3, 0x32, //
            // Channel 9, which the file does not have: skipped over.
            0xE9, 0x40, 1, 32, 1, 6, //
            0,
            // Row 1. Channel 0: an info byte with no command, kept.
            0x80, 0, 5, //
            // Channel 1: an unknown command, dropped. Volume too high.
            0xC1, 99, 30, 7, //
            // Channel 3: B-7 with no instrument.
            0x23, 0x7B, 0, //
            0,
        ];
        packed.resize(packed.len() + 62, 0);
        packed
    }

    fn file() -> File {
        let mut pan_table = [0; 32];
        pan_table[1] = 0x2F;
        pan_table[3] = 0x20;
        File {
            cwtv: 0x1320,
            ffi: 2,
            flags: 0x10,
            global_volume: 48,
            speed: 4,
            tempo: 140,
            master_volume: 0x80 | 60,
            ultra_clicks: 16,
            channels: vec![0, 8, 0x81, 16],
            orders: vec![0, 254, 1, 200, 255, 255],
            pan_table: Some(pan_table),
            instruments: vec![
                Instrument {
                    kind: 1,
                    flags: 1,
                    length: 6,
                    loop_: (2, 6),
                    volume: 50,
                    c5_speed: 22050,
                    data: vec![0x80, 0x81, 0xFF, 0x00, 0x7F, 0x90],
                },
                Instrument { kind: 2, flags: 0, length: 0x1234, loop_: (7, 8), volume: 64, c5_speed: 8363, data: vec![] },
                Instrument { kind: 3, flags: 0, length: 0, loop_: (0, 0), volume: 70, c5_speed: 0, data: vec![] },
                // 16-bit stereo: three frames of left, then of right.
                Instrument {
                    kind: 1,
                    flags: 2 | 4,
                    length: 3,
                    loop_: (0, 0),
                    volume: 64,
                    c5_speed: 500,
                    data: [0x8000u16, 0x8100, 0x7F00, 0x8000, 0x8300, 0x7D00].iter().flat_map(|v| v.to_le_bytes()).collect(),
                },
            ],
            patterns: vec![Some(pattern()), None],
        }
    }

    #[test]
    fn loads_a_file() {
        let module = load(&file().build()).unwrap();
        assert_eq!(module.format, Format::S3m);
        assert_eq!(module.format_name, "Scream Tracker 3");
        assert_eq!(module.tracker, "Scream Tracker 3.20 - 3.21 (GUS)");
        assert_eq!(module.title, "test song");
        assert_eq!(module.orders, [0, ORDER_SKIP, 1, 200]);
        assert_eq!(module.restart, 0);
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (4, 140, 96));
        // The Ultrasound driver ignores the master volume.
        assert_eq!(module.mix_volume, 48);
        assert!(module.amiga_limits && !module.fast_volume_slides);

        assert_eq!(module.channels, 4);
        let channels = &module.channel_settings;
        assert_eq!(channels.iter().map(|channel| channel.pan).collect::<Vec<_>>(), [51, 255, 51, 128]);
        assert_eq!(channels.iter().map(|channel| channel.muted).collect::<Vec<_>>(), [false, false, true, false]);

        assert_eq!(module.patterns.len(), 2);
        assert!(module.patterns.iter().all(|pattern| pattern.rows == 64 && pattern.cells.len() == 256));
        let cell = |row, channel| *module.cell(0, row, channel).unwrap();
        assert_eq!(cell(0, 0), Cell { note: 61, instrument: 1, vol_cmd: VolCmd::Volume, vol: 32, effect: 1, param: 6 });
        assert_eq!(cell(0, 1), Cell { vol_cmd: VolCmd::Panning, vol: 2, ..Cell::default() });
        assert_eq!(cell(0, 2), Cell { note: NOTE_CUT, effect: 3, param: 0x32, ..Cell::default() });
        assert_eq!(cell(0, 3), Cell::default());
        assert_eq!(cell(1, 0), Cell { effect: 0, param: 5, ..Cell::default() });
        assert_eq!(cell(1, 1), Cell { vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() });
        assert_eq!(cell(1, 3), Cell { note: 108, ..Cell::default() });
        assert_eq!(module.patterns[0].cells.iter().filter(|cell| !cell.is_empty()).count(), 6);
        assert!(module.patterns[1].cells.iter().all(Cell::is_empty));

        assert_eq!(module.samples.len(), 4);
        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.filename.as_str()), ("sample 0", "SAMPLE0.RAW"));
        assert_eq!(sample.data, [0, 0x100, 0x7F00, -0x8000, -0x100, 0x1000]);
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        assert_eq!((sample.volume, sample.global_volume, sample.c5_speed), (50, 64, 22050));
        assert!(!sample.sustain.is_active());
        // AdLib instruments are kept as empty samples. A melody one keeps
        // its twelve bytes of OPL2 settings (here the length and loop
        // fields); drums get a warning.
        for adlib in &module.samples[1..3] {
            assert!(adlib.data.is_empty() && !adlib.loop_.is_active());
        }
        assert_eq!(module.samples[1].name, "sample 1");
        assert_eq!(module.samples[1].adlib, Some([0x34, 0x12, 0, 0, 7, 0, 0, 0, 8, 0, 0, 0]));
        assert_eq!(module.samples[2].adlib, None);
        assert_eq!((module.samples[2].volume, module.samples[2].c5_speed), (64, 8363));
        assert_eq!(module.warnings, ["AdLib drums are not supported and will be silent"]);
        // Stereo keeps both channels; very low speeds are raised.
        assert_eq!(module.samples[3].data, [0, 0x100, -0x100]);
        assert_eq!(module.samples[3].right, [0, 0x300, -0x300]);
        assert_eq!(module.samples[3].c5_speed, 1024);
        assert!(module.samples[..3].iter().all(|sample| sample.right.is_empty()));
    }

    #[test]
    fn header_variants() {
        let load_with = |change: &dyn Fn(&mut File)| {
            let mut file = file();
            change(&mut file);
            load(&file.build()).unwrap()
        };
        // Signed samples in the old format.
        let module = load_with(&|file| file.ffi = 1);
        assert_eq!(module.samples[0].data, [-0x8000, -0x7F00, -0x100, 0, 0x7F00, -0x7000]);
        // Mono: every channel in the centre, and on Scream Tracker's own
        // Sound Blaster mix every channel on both sides: twice the level.
        let module = load_with(&|file| {
            file.master_volume = 60;
            file.pan_table = None;
            file.instruments.clear();
        });
        assert!(module.channel_settings.iter().all(|channel| channel.pan == 128));
        assert_eq!(module.mix_volume, 120);
        assert_eq!(module.tracker, "Scream Tracker 3.20 - 3.21 (SB)");
        // Scream Tracker's loading quirks.
        let module = load_with(&|file| (file.speed, file.tempo, file.global_volume) = (255, 32, 0));
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (6, 125, 0));
        let module = load_with(&|file| (file.cwtv, file.speed, file.tempo, file.global_volume) = (0x3214, 255, 32, 0));
        assert_eq!((module.initial_speed, module.initial_tempo, module.global_volume), (255, 32, 0));
        assert_eq!(module.tracker, "Impulse Tracker 2.14");
        // Scream Tracker 3.00 always slides volumes fast.
        let module = load_with(&|file| (file.cwtv, file.flags, file.global_volume) = (0x1300, 0, 0));
        assert!(module.fast_volume_slides && !module.amiga_limits);
        assert_eq!(module.global_volume, 128);
        assert_eq!(module.tracker, "Scream Tracker 3.00 (GUS)");
        assert!(load_with(&|file| file.flags = 0x40).fast_volume_slides);
        assert!(!load_with(&|file| (file.cwtv, file.flags) = (0x1301, 0x40)).fast_volume_slides);
        for (cwtv, before_3_03, before_3_20) in [(0x1300, true, true), (0x1301, true, true), (0x1303, false, true), (0x1320, false, false)] {
            let quirks = load_with(&|file| file.cwtv = cwtv).quirks;
            assert_eq!((quirks.has(Quirk::ScreamTracker301), quirks.has(Quirk::ScreamTracker303)), (before_3_03, before_3_20));
        }
        // The channel count runs to the last channel mentioned, disabled or not.
        assert_eq!(load_with(&|file| file.channels = vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x85]).channels, 6);
        assert_eq!(load_with(&|file| file.channels = vec![1]).channels, 1);
        for (cwtv, ultra_clicks, tracker) in [
            (0x2100, 16, "Imago Orpheus 1.00"),
            (0x4100, 16, "BeRoTracker"),
            (0x4050, 16, "Schism Tracker"),
            (0x5129, 8, "OpenMPT 1.29"),
            (0x5129, 16, "Liquid Tracker 1.29"),
            (0x9999, 16, "Unknown"),
            // Scream Tracker's id, but not its habits.
            (0x1320, 0, "Schism Tracker"),
        ] {
            assert_eq!(load_with(&|file| (file.cwtv, file.ultra_clicks) = (cwtv, ultra_clicks)).tracker, tracker);
        }
    }

    #[test]
    fn truncated_files() {
        let whole = file().build();
        // Sample data cut short: silence in its place.
        let cut = file();
        let first_data = whole.windows(6).position(|window| window == cut.instruments[0].data).unwrap();
        let module = load(&whole[..first_data + 3]).unwrap();
        assert_eq!(module.samples[0].data, [0, 0x100, 0x7F00, 0, 0, 0]);
        assert_eq!(module.samples[0].loop_.end, 6);
        // Later instruments, whose headers are gone, are empty; so are
        // the patterns.
        assert_eq!(module.samples.len(), 4);
        assert!(module.samples[3].data.is_empty() && module.samples[3].right.is_empty());
        // A stereo sample that stops inside its right channel's block:
        // both channels keep their full length.
        let stereo_data = whole.windows(4).position(|window| window == [0x00, 0x80, 0x00, 0x81]).unwrap();
        let module = load(&whole[..stereo_data + 9]).unwrap();
        assert_eq!(module.samples[3].data, [0, 0x100, -0x100]);
        assert_eq!(module.samples[3].right, [0, 0, 0]);
        let module = load(&whole[..stereo_data + 10]).unwrap();
        assert_eq!(module.samples[3].right, [0, 0x300, 0]);
        assert_eq!(module.patterns.len(), 2);
        assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == 256 && pattern.cells.iter().all(Cell::is_empty)));
        // The header itself cut short.
        for length in 0..0x60 {
            assert_eq!(load(&whole[..length]).unwrap_err(), LoadError::NotThisFormat, "{length}");
        }
        // The order list and pointers cut short.
        for length in 0x60..0x60 + 6 + 12 {
            assert_eq!(load(&whole[..length]).unwrap_err(), LoadError::Truncated, "{length}");
        }
        // Anything longer loads.
        for length in 0x60 + 6 + 12..whole.len() {
            let module = load(&whole[..length]).unwrap();
            assert_eq!((module.channels, module.samples.len(), module.patterns.len()), (4, 4, 2), "{length}");
        }
    }

    #[test]
    fn a_pattern_without_an_end() {
        let mut file = file();
        // A note on every row and then nothing: the file ends mid-pattern.
        file.patterns = vec![Some([0x20, 0x40, 1, 0].repeat(10)), Some(vec![0x20, 0x40])];
        let bytes = file.build();
        let module = load(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(module.patterns[0].cells.iter().filter(|cell| cell.note == 61).count(), 10);
        assert!(module.patterns[1].cells.iter().all(|cell| cell.instrument == 0));
    }

    #[test]
    fn absurd_sample_lengths_are_bounded() {
        let mut file = file();
        for instrument in &mut file.instruments {
            instrument.length = u32::MAX;
            instrument.loop_ = (0, u32::MAX);
        }
        let module = load(&file.build()).unwrap();
        let frames: usize = module.samples.iter().map(|sample| sample.data.len()).sum();
        assert!(frames <= MAX_PADDING + 1024, "{frames}");
        for sample in &module.samples {
            assert!(sample.loop_.end as usize <= sample.data.len());
            assert!(sample.right.is_empty() || sample.right.len() == sample.data.len());
        }
    }

    #[test]
    fn garbage_is_rejected() {
        assert_eq!(load(&[]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0; 4000]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"SCRM").unwrap_err(), LoadError::NotThisFormat);
        let mut seed = 1u32;
        let mut noise: Vec<u8> = (0..4000)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        assert_eq!(load(&noise).unwrap_err(), LoadError::NotThisFormat);
        // The signature alone is not enough...
        noise[0x2C..0x30].copy_from_slice(b"SCRM");
        assert_eq!(load(&noise).unwrap_err(), LoadError::NotThisFormat);
        // ...and with the type bytes right, the counts are still nonsense.
        noise[0x1D] = 16;
        noise[0x2A..0x2C].copy_from_slice(&[2, 0]);
        assert!(load(&noise).is_err());
        // A song with nothing in its order list.
        let mut empty = file();
        empty.orders = vec![255, 255];
        assert_eq!(load(&empty.build()).unwrap_err(), LoadError::Invalid("the order list is empty"));
    }
}
