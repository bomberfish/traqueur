//! Digital Tracker and Digital Home Studio (`.dtm`), from the Atari
//! Falcon: up to 32 channels, 16-bit and stereo samples, and three
//! pattern layouts (ProTracker's cells, Digital Tracker 2.04's own, and
//! Digital Home Studio's tick-based event lists).
//!
//! The file is the signature `D.T.`, a header and IFF-like chunks.
//! libopenmpt plays the format by Impulse Tracker's rules with Amiga
//! slides, and so does this loader. Two things are folded into the data
//! because the player has no setting for them: a sample's finetune goes
//! into its rate, vibrato is a quarter as deep as ProTracker's, which is
//! what Impulse Tracker's vibrato without "old effects" comes to, and
//! songs with samples of high rates play with linear slides.

use crate::load::amigakit::{
    Cursor, Event, Fx, PADDING, amiga_panning, chunk, chunks, clip_loop, decode_sample, mod_effect, mod_entry, text, vol,
};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{
    AutoVibrato, ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_CUT, ORDER_END,
    Pattern, Sample,
};

const MAX_SAMPLES: usize = 3999;
const MAX_ROWS: usize = 4096;

/// Sample rates above this make a song play with linear slides; see
/// [`load`].
const HIGH_RATE: u32 = 20_000;

/// Cells as ProTracker stores them.
const LAYOUT_PROTRACKER: u32 = 0;
/// Digital Tracker 2.04: a note byte, and volume, instrument and effect
/// packed into the other three.
const LAYOUT_204: u32 = u32::from_be_bytes(*b"2.04");
/// Digital Home Studio: per channel, events with the ticks between them.
const LAYOUT_206: u32 = u32::from_be_bytes(*b"2.06");

/// Periods of C at each finetune (0..=7, then -8..=-1), for folding a
/// finetune into a sample rate.
const TUNED_C: [u32; 16] = [1712, 1700, 1688, 1676, 1664, 1652, 1640, 1628, 1814, 1800, 1788, 1774, 1762, 1750, 1736, 1724];

/// A 50-byte sample header.
#[derive(Clone, Default)]
struct Header {
    name: String,
    /// In frames.
    length: usize,
    loop_: Option<(u32, u32)>,
    volume: u8,
    c5_speed: u32,
    stereo: bool,
    bits16: bool,
    vibrato: AutoVibrato,
    data: Vec<i16>,
    right: Vec<i16>,
}

fn read_header(raw: &[u8], forced_rate: u32, layout: u32) -> Header {
    let mut raw = Cursor::new(raw);
    raw.skip(4);
    let mut length = raw.u32be();
    let finetune = raw.u8();
    let volume = raw.u8().min(64);
    let mut loop_start = raw.u32be();
    let mut loop_end = loop_start.saturating_add(raw.u32be());
    let name = text(&raw.array::<22>());
    let stereo = raw.u8() & 1 != 0;
    let bits16 = raw.u8() > 8;
    let transpose = raw.u16be();
    raw.skip(2);
    let rate = raw.u32be();

    // ProTracker-style files play every sample at the header's rate.
    let mut c5_speed = if layout == LAYOUT_PROTRACKER && forced_rate > 0 { forced_rate } else { rate } as f64;
    if layout == LAYOUT_206 && transpose > 0 && transpose != 48 {
        c5_speed *= 2f64.powf((48.0 - transpose as f64) / 12.0);
    }
    let c5_speed = c5_speed.round().clamp(0.0, u32::MAX as f64) as u32;
    let c5_speed = (c5_speed as u64 * 1712 / TUNED_C[(finetune & 0x0F) as usize] as u64).min(u32::MAX as u64) as u32;

    // Lengths are in bytes.
    for _ in 0..stereo as u32 + bits16 as u32 {
        length /= 2;
        loop_start /= 2;
        loop_end /= 2;
    }
    Header {
        name,
        length: length as usize,
        loop_: (loop_end > loop_start.saturating_add(1)).then_some((loop_start, loop_end)),
        volume,
        c5_speed,
        stereo,
        bits16,
        ..Header::default()
    }
}

/// Tidies an effect that came from a ProTracker-style cell: slides have
/// no memory here, and a slide up wins over a slide down.
fn tidy(event: &mut Event) {
    match event.fx {
        Fx::PortaUp | Fx::PortaDown if event.param == 0 => event.fx = Fx::None,
        Fx::VolumeSlide | Fx::TonePortaVol | Fx::VibratoVol => {
            if event.param & 0xF0 != 0 {
                event.param &= 0xF0;
            } else if event.param == 0 {
                event.fx = Fx::None;
            }
        }
        _ => {}
    }
}

/// Reads a pattern stored as rows of four-byte cells.
fn read_cells(mut body: Cursor, events: &mut [Event], layout: u32) {
    for event in events {
        let raw = body.array::<4>();
        let (command, param);
        if layout == LAYOUT_204 {
            let [note, instrument_volume, instrument_command, parameter] = raw;
            if note > 0 && note < 0x80 {
                event.note = (note >> 4) * 12 + (note & 0x0F) + 12;
            }
            let volume = instrument_volume >> 2;
            if volume != 0 {
                event.set_volume_column(vol::VOLUME, volume - 1);
            }
            event.instrument = (instrument_volume & 0x03) << 4 | instrument_command >> 4;
            (command, param) = (instrument_command & 0x0F, parameter);
        } else {
            let (cell, effect, parameter) = mod_entry(raw);
            *event = cell;
            // Two more bits, for more than 31 instruments.
            event.instrument |= raw[0] & 0x30;
            (command, param) = (effect, parameter);
        }
        (event.fx, event.param) = mod_effect(command, param);
        tidy(event);
    }
}

/// Reads a Digital Home Studio pattern: for each channel, a list of
/// events, each with the number of ticks to the next.
fn read_events(mut body: Cursor, events: &mut [Event], rows: usize, channels: usize, speed: usize) {
    body.skip(4);
    for channel in 0..channels {
        let mut length = body.u16be() as usize;
        length += length % 2;
        let mut list = body.chunk(length);
        let mut tick = 0usize;
        while list.can_read(6) && tick / speed < rows {
            let (row, offset) = (tick / speed, tick % speed);
            let event = &mut events[row * channels + channel];
            let [note, volume, instrument, command, param, delay] = list.array::<6>();
            if (1..=96).contains(&note) {
                event.note = note + 13;
                // Off the row's first tick: a note delay.
                if offset != 0 {
                    event.set_fx(Fx::ModEx, 0xD0 | offset.min(15) as u8);
                }
            } else if note & 0x80 != 0 {
                if offset != 0 {
                    event.set_fx(Fx::ModEx, 0xC0 | offset.min(15) as u8);
                } else {
                    event.note = NOTE_CUT;
                }
            }
            if volume != 0 {
                event.set_volume_column(vol::VOLUME, volume.min(64));
            }
            if instrument != 0 {
                event.instrument = instrument;
            }
            if command != 0 || param != 0 {
                (event.fx, event.param) = mod_effect(command, param);
            }
            tick = tick.saturating_add(if delay & 0x80 != 0 { (delay & 0x7F) as usize * 256 + list.u8() as usize } else { delay as usize });
        }
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    let header = file.take(22).ok_or(LoadError::NotThisFormat)?;
    let mut fields = Cursor::new(header);
    if fields.take(4) != Some(b"D.T.") {
        return Err(LoadError::NotThisFormat);
    }
    let header_size = fields.u32be() as usize;
    let kind = fields.u16be();
    let stereo_mode = fields.u8();
    fields.skip(3);
    let speed = fields.u16be() as u32;
    let tempo = fields.u16be() as u32;
    let forced_rate = fields.u32be();
    if !(14..=256).contains(&header_size) || kind != 0 {
        return Err(LoadError::NotThisFormat);
    }
    let title = text(file.take_lenient(header_size - 14));
    let chunks = chunks(&mut file);

    let mut patt = chunk(&chunks, b"PATT");
    if patt.len() == 0 {
        return Err(LoadError::Invalid("no pattern information"));
    }
    let channels = patt.u16be() as usize;
    if !(1..=32).contains(&channels) {
        return Err(LoadError::Invalid("bad channel count"));
    }
    let stored_patterns = patt.u16be() as usize;
    let layout = patt.u32be();
    if ![LAYOUT_PROTRACKER, LAYOUT_204, LAYOUT_206].contains(&layout) {
        return Err(LoadError::Unsupported("unknown pattern layout"));
    }

    let speed = if speed != 0 { speed } else { 6 };
    let mut tempo = if tempo != 0 { tempo } else { 125 };
    let mut settings = if stereo_mode == 0 { amiga_panning(channels) } else { vec![ChannelSetting::default(); channels] };

    let mut sequence = chunk(&chunks, b"S.Q.");
    if sequence.len() == 0 {
        return Err(LoadError::Invalid("no order list"));
    }
    let order_count = sequence.u16be() as usize;
    let restart = sequence.u16be() as usize;
    sequence.skip(4);
    let mut orders: Vec<u16> = sequence.take(order_count).unwrap_or(&[]).iter().map(|entry| *entry as u16).collect();
    if orders.is_empty() {
        orders.push(ORDER_END);
    }

    // Global settings: tempo fraction, panning, volumes.
    let mut global_volume = 128;
    let mut mix_volume = 48;
    let mut global = chunk(&chunks, b"SV19");
    if global.len() != 0 {
        global.skip(2);
        // The tempo's fraction, of which the player can keep the nearer
        // whole number.
        if global.u32be() >= 1 << 31 {
            tempo += 1;
        }
        // 0..=180 degrees, 90 in the middle.
        let panning = global.take(64).unwrap_or(&[0; 64]);
        for (setting, raw) in settings.iter_mut().zip(panning.as_chunks::<2>().0) {
            let degrees = u16::from_be_bytes(*raw).min(180) as i32 - 90;
            let offset = (degrees * 128 + 45) / 90;
            setting.pan = (128 + offset).clamp(0, 255) as u8;
        }
        global.skip(16);
        if global.can_read(2) {
            global_volume = (global.u16be().min(256) / 2) as u8;
        }
        global.skip(128);
        // 0..=128, 64 being the normal level.
        if let Some(volumes) = global.take(64) {
            for (setting, raw) in settings.iter_mut().zip(volumes.as_chunks::<2>().0) {
                setting.volume = (u16::from_be_bytes(*raw).min(128) / 2) as u8;
            }
            mix_volume = 96;
        }
    }

    // The song's text.
    let mut message = String::new();
    let mut notes = chunk(&chunks, b"TEXT");
    if notes.len() != 0 {
        let head = notes.array::<12>();
        if head[10..12] == [0xFF, 0xFF] {
            notes.skip(1);
        }
        let raw = notes.rest();
        let end = raw.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
        let lines: Vec<String> = raw[..end]
            .split(|byte| *byte == b'\r')
            .map(|line| text(line.strip_prefix(b"\n").unwrap_or(line)).trim_end().to_string())
            .collect();
        message = lines.join("\n");
    }

    // Sample headers, and Digital Home Studio's instruments after them.
    let mut headers: Vec<Option<Header>> = Vec::new();
    let mut instruments: Vec<Instrument> = Vec::new();
    let mut inst = chunk(&chunks, b"INST");
    if inst.len() != 0 {
        let mut count = inst.u16be() as usize;
        // The newer form numbers each sample.
        let numbered = count >= 0x8000;
        count &= 0x7FFF;
        if count > MAX_SAMPLES || !inst.can_read(count * if numbered { 52 } else { 50 }) {
            return Err(LoadError::Invalid("bad sample headers"));
        }
        headers.resize(count, None);
        for index in 0..count {
            let number = if numbered { inst.u16be() as usize + 1 } else { index + 1 };
            let raw = inst.take(50).unwrap_or(&[0; 50]);
            if number > MAX_SAMPLES {
                continue;
            }
            if headers.len() < number {
                headers.resize(number, None);
            }
            headers[number - 1] = Some(read_header(raw, forced_rate, layout));
        }

        if inst.u16be() == 0x0004 {
            let count = headers.len().min(255);
            let envelopes = chunk(&chunks, b"IENV");
            // Instruments the file does not describe play nothing.
            instruments = (0..count).map(|_| Instrument { keymap: (1..=120).map(|note| (note, 0)).collect(), ..Instrument::default() }).collect();
            while let Some(raw) = inst.take(15) {
                let number = u16::from_be_bytes([raw[0], raw[1]]) as usize;
                let (envelope, sustain) = (raw[3], raw[4]);
                let fadeout = u16::from_be_bytes([raw[5], raw[6]]);
                let (vibrato_rate, vibrato_depth) = (raw[7], raw[8]);
                let Some(instrument) = instruments.get_mut(number) else { continue };
                if let Some(Some(header)) = headers.get_mut(number) {
                    header.vibrato = AutoVibrato { waveform: 0, sweep: 255, depth: vibrato_depth, rate: vibrato_rate };
                }
                *instrument = Instrument {
                    keymap: (1..=120).map(|note| (note, number as u8 + 1)).collect(),
                    fadeout: fadeout.min(0xFFF) as u32 * 2,
                    ..Instrument::default()
                };
                let mut shape = envelopes;
                if envelope != 0xFF && shape.seek(2 + 34 * envelope as usize) {
                    let raw = shape.array::<34>();
                    let count = (u16::from_be_bytes([raw[0], raw[1]]) as usize).min(16);
                    let mut last_tick = 0;
                    let points: Vec<EnvelopePoint> = raw[2..]
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .take(count)
                        .enumerate()
                        .map(|(index, point)| {
                            // The first point is at tick 0, and ticks never
                            // run backwards.
                            let tick = if index == 0 { 0 } else { (point[1] as u16).max(last_tick) };
                            last_tick = tick;
                            EnvelopePoint { tick, value: point[0].min(64) }
                        })
                        .collect();
                    let last = points.len().checked_sub(1).map(|last| last as u8);
                    instrument.volume_envelope = Envelope {
                        enabled: true,
                        sustain: last.filter(|_| sustain != 0xFF).map(|last| (sustain.min(last), sustain.min(last))),
                        // The envelope holds its last point.
                        loop_: last.map(|last| (last, last)),
                        points,
                        ..Envelope::default()
                    };
                }
            }
        }
    }

    // Patterns, each in a chunk of its own that says which it is.
    let mut patterns: Vec<Pattern> = vec![Pattern::default(); stored_patterns.min(256)];
    for chunk in chunks.iter().filter(|chunk| &chunk.id == b"DAPT") {
        let mut body = chunk.data;
        body.skip(4);
        let number = body.u16be() as usize;
        let mut rows = body.u16be() as usize;
        if layout == LAYOUT_206 {
            // Stored in ticks.
            rows /= speed as usize;
        }
        if number > 255 || rows == 0 || rows > MAX_ROWS {
            continue;
        }
        if patterns.len() <= number {
            patterns.resize(number + 1, Pattern::default());
        }
        // The first chunk for a pattern is the one that counts.
        if patterns[number].rows != 0 {
            continue;
        }
        let mut events = vec![Event::default(); rows * channels];
        if layout == LAYOUT_206 {
            read_events(body, &mut events, rows, channels, speed as usize);
        } else {
            read_cells(body, &mut events, layout);
        }
        patterns[number] = Pattern { rows, cells: events.into_iter().map(|event| event.to_it(true)).collect() };
    }
    while patterns.last().is_some_and(|pattern| pattern.rows == 0) {
        patterns.pop();
    }

    // Sample data, likewise.
    let mut padding = PADDING;
    for chunk in chunks.iter().filter(|chunk| &chunk.id == b"DAIT") {
        let mut body = chunk.data;
        let number = body.u16be() as usize;
        let Some(Some(header)) = headers.get_mut(number) else { continue };
        let pcm = Pcm { bits16: header.bits16, big_endian: true, stereo: header.stereo.then_some(true), ..Pcm::default() };
        // A second chunk for a sample replaces the first.
        (header.data, header.right) = decode_sample(pcm, body.rest(), header.length, &mut padding);
    }
    let samples: Vec<Sample> = headers
        .into_iter()
        .map(|header| {
            let header = header.unwrap_or_else(|| Header { volume: 64, c5_speed: 8363, ..Header::default() });
            let loop_ = header.loop_.and_then(|(start, end)| clip_loop(start, end, header.data.len()));
            Sample {
                name: header.name,
                loop_: loop_.map_or(Loop::default(), |(start, end)| Loop { kind: LoopKind::Forward, start, end }),
                data: header.data,
                right: header.right,
                c5_speed: if header.c5_speed != 0 { header.c5_speed } else { 8363 },
                volume: header.volume,
                global_volume: 64,
                vibrato: header.vibrato,
                ..Sample::default()
            }
        })
        .collect();

    // Digital Tracker slides and tunes by ProTracker's periods whatever a
    // sample's rate. The player's Amiga slides work on periods scaled by
    // the rate, which is the same thing only for samples recorded near
    // 8363 Hz; for the high rates the Falcon allowed, they would slide
    // several times too fast and tune notes too coarsely. Songs with such
    // samples are played with linear slides instead, which keeps every
    // note in tune and slides at about the right pace.
    let linear_slides = samples.iter().any(|sample| !sample.data.is_empty() && sample.c5_speed > HIGH_RATE);

    let mut module = Module::new(Format::It);
    module.type_name = "dtm".to_string();
    module.format_name = "Digital Tracker".to_string();
    module.tracker = match layout {
        LAYOUT_206 => "Digital Home Studio".to_string(),
        LAYOUT_PROTRACKER => "Digital Tracker 2.3".to_string(),
        _ => {
            let mut version = chunk(&chunks, b"VERS");
            if version.len() != 0 {
                let version = version.u32be();
                format!("Digital Tracker {}.{}", version >> 4, version & 0x0F)
            } else {
                "Digital Tracker".to_string()
            }
        }
    };
    module.title = title;
    module.message = message;
    module.channels = channels;
    module.channel_settings = settings;
    module.restart = if restart < orders.len() { restart } else { 0 };
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    module.use_instruments = !instruments.is_empty();
    module.instruments = instruments;
    module.initial_speed = speed;
    module.initial_tempo = tempo;
    module.global_volume = global_volume;
    module.mix_volume = mix_volume;
    module.linear_slides = linear_slides;
    module.compatible_gxx = true;
    // Not "old effects": see the note on vibrato at the top.
    module.old_effects = false;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::VolCmd;

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn be16(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }

    fn sample_header(name: &str, bytes: u32, finetune: u8, loop_: (u32, u32), stereo: bool, bits: u8, rate: u32) -> Vec<u8> {
        let mut header = vec![0u8; 50];
        header[4..8].copy_from_slice(&bytes.to_be_bytes());
        header[8] = finetune;
        header[9] = 50;
        header[10..14].copy_from_slice(&loop_.0.to_be_bytes());
        header[14..18].copy_from_slice(&loop_.1.to_be_bytes());
        header[18..18 + name.len()].copy_from_slice(name.as_bytes());
        header[40] = stereo as u8;
        header[41] = bits;
        header[46..50].copy_from_slice(&rate.to_be_bytes());
        header
    }

    /// A two-channel file in the given layout with one pattern of two
    /// rows and two samples: 8-bit mono, and 16-bit stereo.
    fn tiny(layout: &[u8; 4], pattern: &[u8], rows: u16) -> Vec<u8> {
        let mut file = b"D.T.".to_vec();
        file.extend((14u32 + 8).to_be_bytes());
        file.extend(be16(&[0, 0xFF08, 0, 3, 140]));
        file.extend(0u32.to_be_bytes());
        file.extend(b"a song\0\0");
        let mut sequence = be16(&[3, 1, 0, 0]);
        sequence.extend([0, 0, 0]);
        file.extend(chunk(b"S.Q.", &sequence));
        let mut patt = be16(&[2, 1]);
        patt.extend(layout);
        file.extend(chunk(b"PATT", &patt));
        let mut inst = be16(&[2]);
        inst.extend(sample_header("mono", 6, 0, (2, 4), false, 8, 8363));
        inst.extend(sample_header("wide", 8, 1, (0, 0), true, 16, 44100));
        file.extend(chunk(b"INST", &inst));
        let mut body = vec![0xFF; 4];
        body.extend(be16(&[0, rows]));
        body.extend(pattern);
        file.extend(chunk(b"DAPT", &body));
        file.extend(chunk(b"DAIT", &[0, 0, 1, 2, 3, 4, 5, 6]));
        file.extend(chunk(b"DAIT", &[0, 1, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x04, 0x00]));
        file
    }

    fn protracker_cells() -> Vec<u8> {
        let mut cells = [[0u8; 4]; 4];
        cells[0] = [0x01, 0xAC, 0x1C, 0x20]; // C-5, instrument 1, volume 32
        cells[1] = [0x20, 0x00, 0x2F, 0x05]; // instrument 34, speed 5
        cells[2] = [0x00, 0x00, 0x0A, 0x34]; // slide: up wins
        cells[3] = [0x00, 0x00, 0x01, 0xF0]; // portamento up by 0xF0
        cells.concat()
    }

    #[test]
    fn loads_protracker_style_patterns() {
        let module = load(&tiny(&[0; 4], &protracker_cells(), 2)).unwrap();
        assert_eq!((module.format, module.type_name.as_str()), (Format::It, "dtm"));
        assert_eq!((module.tracker.as_str(), module.title.as_str()), ("Digital Tracker 2.3", "a song"));
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (2, 3, 140));
        assert_eq!((module.orders.as_slice(), module.restart), (&[0u16, 0, 0][..], 1));
        assert_eq!(module.channel_settings[0].pan, 128);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 4));
        // The set-volume effect moves to the volume column.
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol, cell.effect), (61, 1, VolCmd::Volume, 32, 0));
        assert_eq!((pattern.cells[1].instrument, pattern.cells[1].effect, pattern.cells[1].param), (34, 1, 5));
        assert_eq!((pattern.cells[2].effect, pattern.cells[2].param), (4, 0x30));
        // An ordinary slide stays below Impulse Tracker's fine slides.
        assert_eq!((pattern.cells[3].effect, pattern.cells[3].param), (6, 0xDF));

        assert_eq!(module.samples.len(), 2);
        let mono = &module.samples[0];
        assert_eq!((mono.name.as_str(), mono.volume, mono.c5_speed), ("mono", 50, 8363));
        assert_eq!(mono.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600]);
        assert_eq!(mono.loop_, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        let wide = &module.samples[1];
        assert_eq!((wide.data.as_slice(), wide.right.as_slice()), (&[0x100i16, 0x300][..], &[0x200i16, 0x400][..]));
        // Finetune +1 is folded into the rate.
        assert_eq!(wide.c5_speed, 44100 * 1712 / 1700);
    }

    #[test]
    fn loads_digital_tracker_204_patterns() {
        let cells = [[0x40, 0x84, 0x1C, 0x10], [0, 0, 0, 0], [0x85, 0, 0x0D, 0x12], [0, 0, 0, 0]].concat();
        let module = load(&tiny(b"2.04", &cells, 2)).unwrap();
        assert_eq!(module.tracker, "Digital Tracker");
        let cell = module.patterns[0].cells[0];
        // Octave 4, note 0; instrument 1; the volume column's 33 - 1 gives
        // way to the set-volume effect, which acts after it.
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol, cell.effect), (60, 1, VolCmd::Volume, 16, 0));
        let cell = module.patterns[0].cells[2];
        assert_eq!((cell.note, cell.effect, cell.param), (0, 3, 12));
    }

    #[test]
    fn loads_digital_home_studio_patterns() {
        // Channel 1: a note, then three ticks later (same row at speed 3?
        // no: the next row) another; channel 2: a note one tick late.
        let mut body = vec![0; 4];
        body.extend(be16(&[12]));
        body.extend([48, 40, 1, 0, 0, 3, 50, 0, 2, 0, 0, 0]);
        body.extend(be16(&[14]));
        body.extend([0, 0, 0, 0, 0, 1, 60, 0, 2, 0, 0, 0x80, 2, 0]);
        let module = load(&tiny(b"2.06", &body, 6)).unwrap();
        assert_eq!(module.tracker, "Digital Home Studio");
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 4));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 40));
        assert_eq!((pattern.cells[2].note, pattern.cells[2].instrument), (63, 2));
        // One tick into the row: a note delay.
        let cell = pattern.cells[1];
        assert_eq!((cell.note, cell.effect, cell.param), (73, 19, 0xD1));
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny(&[0; 4], &protracker_cells(), 2);
        let module = load(&file[..file.len() - 5]).unwrap();
        // The stereo sample is cut short and padded with silence.
        assert_eq!((module.samples[1].data.as_slice(), module.samples[1].right.as_slice()), (&[0x100i16, 0][..], &[0i16, 0][..]));
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert_eq!(module.channel_settings.len(), module.channels);
                for pattern in &module.patterns {
                    assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
                }
                for sample in &module.samples {
                    assert!(sample.loop_.end as usize <= sample.data.len());
                    assert!(sample.right.is_empty() || sample.right.len() == sample.data.len());
                }
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        let mut file = tiny(&[0; 4], &protracker_cells(), 2);
        file[9] = 1; // not a module
        assert_eq!(load(&file).unwrap_err(), LoadError::NotThisFormat);
        assert!(matches!(load(&tiny(b"9.99", &[], 2)), Err(LoadError::Unsupported(_))));
    }
}
