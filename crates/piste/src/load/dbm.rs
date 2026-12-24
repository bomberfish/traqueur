//! DigiBooster Pro (`.dbm`): an Amiga tracker with many channels,
//! instruments with volume and panning envelopes, two effects per cell and
//! 16-bit samples.
//!
//! The file is the signature `DBM0`, a version, and IFF-like chunks.
//! libopenmpt plays the format by Impulse Tracker's rules with "old
//! effects" and "compatible Gxx" on, and so does this loader; the
//! translation of effects and the fitting of two effects into one cell
//! follow it.
//!
//! The echo (the `DSPE` chunk, `Vxx` to `Zxx`) becomes the module's
//! [`Echo`], as libopenmpt plays it.
//!
//! Not supported: a sample offset beside two other effects, and songs
//! after the first in a file that holds several.

use crate::load::amigakit::{Cursor, Event, Fx, PADDING, chunk, chunks, clip_loop, decode_sample, text, write_effect};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{
    Cell, ChannelSetting, EFFECT_ECHO_SWITCH, Echo, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_OFF, ORDER_END, Pattern, Sample, VolCmd,
};

/// Impulse Tracker's `Oxx`.
const IT_OFFSET: u8 = 15;
const MAX_CHANNELS: usize = 192;
const MAX_INSTRUMENTS: usize = 255;
const MAX_SAMPLES: usize = 3999;
const MAX_ROWS: usize = 4096;
/// Pattern cells one file may ask for in all.
const MAX_CELLS: usize = 1 << 22;

const COPY_WARNING: &str = "too many instruments share large samples; some are silent";

/// What an instrument says about the sample it plays.
#[derive(Clone, Default, PartialEq, Eq)]
struct Shape {
    volume: u8,
    c5_speed: u32,
    /// Start, end and whether it runs back and forth.
    loop_: Option<(u32, u32, bool)>,
}

#[derive(Clone, Default)]
struct Slot {
    shape: Shape,
    name: String,
    used: bool,
}

/// An effect number and parameter from the file, by name.
fn convert_effect(command: u8, mut param: u8) -> (Fx, u8) {
    const NAMES: [Fx; 36] = [
        Fx::Arpeggio,
        Fx::PortaUp,
        Fx::PortaDown,
        Fx::TonePorta,
        Fx::Vibrato,
        Fx::TonePortaVol,
        Fx::VibratoVol,
        Fx::Tremolo,
        Fx::Panning,
        Fx::Offset,
        Fx::VolumeSlide,
        Fx::Jump,
        Fx::Volume,
        Fx::Break,
        Fx::ModEx,
        Fx::Tempo,
        Fx::GlobalVolume,
        Fx::GlobalVolSlide,
        Fx::None,
        Fx::None,
        Fx::KeyOff,
        Fx::EnvelopePosition,
        Fx::None,
        Fx::None,
        Fx::None,
        Fx::PanSlide,
        Fx::None,
        Fx::None,
        Fx::None,
        Fx::None,
        Fx::None,
        // Echo on or off, then its delay, feedback, mix and cross.
        Fx::Echo,
        Fx::Macro,
        Fx::Macro,
        Fx::Macro,
        Fx::Macro,
    ];
    let mut fx = NAMES.get(command as usize).copied().unwrap_or(Fx::None);
    match fx {
        Fx::Arpeggio if param == 0 => fx = Fx::None,
        Fx::Break => param = (param >> 4) * 10 + (param & 0x0F),
        // With both nibbles set, the slide up wins (fine slides apart).
        Fx::VolumeSlide | Fx::TonePortaVol | Fx::VibratoVol => {
            if param & 0xF0 != 0x00 && param & 0xF0 != 0xF0 && param & 0x0F != 0x0F {
                param &= 0xF0;
            }
        }
        Fx::GlobalVolume => param = if param <= 64 { param * 2 } else { 128 },
        Fx::ModEx => match param & 0xF0 {
            // Play backwards.
            0x30 => (fx, param) = (Fx::Special, 0x9F),
            // Silence the channel.
            0x40 => (fx, param) = (Fx::Special, 0xC0),
            // Channel off or on.
            0x50 if param & 0x0F <= 1 => (fx, param) = (Fx::ChannelVolume, if param == 0x50 { 0x00 } else { 0x40 }),
            // Coarse offset.
            0x70 => (fx, param) = (Fx::Special, 0xA0 | (param & 0x0F)),
            _ => {}
        },
        Fx::Tempo if param <= 0x1F => fx = Fx::Speed,
        Fx::Macro => param = (128 + (command as u32 - 32) * 32 + param as u32 / 8) as u8,
        _ => {}
    }
    (fx, param)
}

/// Reads a chunk of volume or panning envelopes into their instruments.
fn read_envelopes(mut chunk: Cursor, instruments: &mut [Instrument], panning: bool, scale: bool) {
    let count = chunk.u16be();
    for _ in 0..count {
        let Some(raw) = chunk.take(136) else { break };
        let mut raw = Cursor::new(raw);
        let instrument = raw.u16be() as usize;
        let flags = raw.u8();
        let segments = raw.u8();
        let sustain1 = raw.u8();
        let loop_start = raw.u8();
        let loop_end = raw.u8();
        let sustain2 = raw.u8();
        let Some(instrument) = instrument.checked_sub(1).and_then(|index| instruments.get_mut(index)) else { continue };

        let count = segments.min(31) as usize + 1;
        let mut points = Vec::with_capacity(count);
        let mut last_tick = 0;
        for index in 0..count {
            let tick = raw.u16be();
            let mut value = raw.u16be() as u32;
            if scale {
                // Version 3 stores panning as -128..=128.
                value = ((value as u16 as i16 as i32 + 128) / 4).max(0) as u32;
            }
            // The first point is at tick 0, and ticks never run backwards.
            let tick = if index == 0 { 0 } else { tick.max(last_tick) };
            last_tick = tick;
            points.push(EnvelopePoint { tick, value: value.min(64) as u8 });
        }
        let last = (count - 1) as u8;
        let sustain = match flags & 0x0A {
            0x02 => sustain1,
            0x08 => sustain2,
            _ => sustain1.min(sustain2),
        }
        .min(last);
        let loop_end = loop_end.min(last);
        let loop_start = loop_start.min(loop_end);
        let active = segments != 0;
        let envelope = Envelope {
            enabled: active && flags & 0x01 != 0,
            points,
            loop_: (active && flags & 0x04 != 0).then_some((loop_start, loop_end)),
            sustain: (active && flags & 0x0A != 0).then_some((sustain, sustain)),
            ..Envelope::default()
        };
        if panning {
            instrument.panning_envelope = envelope;
        } else {
            instrument.volume_envelope = envelope;
        }
    }
}

/// Unpacks one pattern's cells.
fn read_pattern(mut packed: Cursor, rows: usize, channels: usize) -> Vec<Event> {
    let mut events = vec![Event::default(); rows * channels];
    let mut row = 0;
    // Effects for the whole song that found no room in their own cell.
    let mut lost: Vec<(Fx, u8)> = Vec::new();
    while packed.can_read(1) {
        let channel = packed.u8() as usize;
        if channel == 0 {
            // End of the row: give the lost effects another cell.
            let cells = &mut events[row * channels..(row + 1) * channels];
            for (fx, param) in lost.drain(..) {
                write_effect(cells, fx, param, true);
            }
            row += 1;
            if row >= rows {
                break;
            }
            continue;
        }

        // Cells for channels the song lacks are read and dropped.
        let mut dummy = Event::default();
        let m = if channel <= channels { &mut events[row * channels + channel - 1] } else { &mut dummy };
        let mask = packed.u8();
        if mask & 0x01 != 0 {
            let note = packed.u8();
            if note == 0x1F {
                m.note = NOTE_OFF;
            } else if note > 0 && note < 0xFE {
                let note = (note >> 4) as u32 * 12 + (note & 0x0F) as u32 + 13;
                // Notes above the model's range cannot play.
                m.note = if note <= 120 { note as u8 } else { 0 };
            }
        }
        if mask & 0x02 != 0 {
            m.instrument = packed.u8();
        }
        if mask & 0x3C != 0 {
            let (mut c1, mut p1, mut c2, mut p2) = (0, 0, 0, 0);
            if mask & 0x04 != 0 {
                c2 = packed.u8();
            }
            if mask & 0x08 != 0 {
                p2 = packed.u8();
            }
            if mask & 0x10 != 0 {
                c1 = packed.u8();
            }
            if mask & 0x20 != 0 {
                p1 = packed.u8();
            }
            let (mut fx1, mut param1) = convert_effect(c1, p1);
            let (mut fx2, mut param2) = convert_effect(c2, p2);
            if fx2 == Fx::Volume || (fx2 == Fx::None && fx1 != Fx::Volume) {
                core::mem::swap(&mut fx1, &mut fx2);
                core::mem::swap(&mut param1, &mut param2);
            } else if fx1 == Fx::TonePorta && fx2 == Fx::Offset && param2 == 0 {
                // Offset beside a portamento does nothing without a
                // parameter (which would still be remembered).
                fx2 = Fx::None;
            } else if fx2 == Fx::TonePorta && fx1 == Fx::Offset && param1 == 0 {
                fx1 = Fx::None;
            }
            let (lost_fx, lost_param) = m.fill_two(fx1, param1, fx2, param2, true);
            if lost_fx.is_global(lost_param) {
                // At the front, so that the last one of a kind wins.
                lost.insert(0, (lost_fx, lost_param));
            }
        }
    }
    events
}

/// A cell for the player. An offset beside a portamento to a note does
/// nothing, and is not remembered either.
fn cell(event: Event) -> Cell {
    let mut cell = event.to_it(false);
    if cell.vol_cmd == VolCmd::TonePorta && cell.effect == IT_OFFSET {
        (cell.effect, cell.param) = (0, 0);
    }
    cell
}

/// 32-bit samples, which libopenmpt scales to their peak on the way to 16
/// bits.
fn decode_32bit(bytes: &[u8], frames: usize) -> Vec<i16> {
    let values: Vec<i32> = bytes.as_chunks::<4>().0.iter().take(frames).map(|raw| i32::from_be_bytes(*raw)).collect();
    let peak = values.iter().map(|value| value.unsigned_abs()).max().unwrap_or(0) as i64;
    let mut out: Vec<i16> = if peak == 0 {
        vec![0; values.len()]
    } else {
        values.iter().map(|value| ((((*value as i64) << 31) / peak).clamp(i32::MIN as i64, i32::MAX as i64) >> 16) as i16).collect()
    };
    out.resize(frames, 0);
    out
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    let header = file.take(8).ok_or(LoadError::NotThisFormat)?;
    if &header[..4] != b"DBM0" || header[4] > 3 {
        return Err(LoadError::NotThisFormat);
    }
    let (version_high, version_low) = (header[4], header[5]);
    let chunks = chunks(&mut file);

    let mut info = chunk(&chunks, b"INFO");
    if !info.can_read(10) {
        return Err(LoadError::Invalid("no song information"));
    }
    let instrument_count = (info.u16be() as usize).min(MAX_INSTRUMENTS);
    let mut sample_count = (info.u16be() as usize).min(MAX_SAMPLES);
    let song_count = info.u16be();
    let pattern_count = info.u16be() as usize;
    let channels = (info.u16be() as usize).clamp(1, MAX_CHANNELS);
    let mut warnings = Vec::new();

    let mut title = text(chunk(&chunks, b"NAME").rest());

    // The songs: only the first one that has any orders is kept.
    let mut songs = chunk(&chunks, b"SONG");
    let mut orders: Vec<u16> = Vec::new();
    let mut later_songs = false;
    for _ in 0..song_count {
        if !songs.can_read(46) {
            break;
        }
        let name = text(&songs.array::<44>());
        if title.is_empty() {
            title = name;
        }
        let count = songs.u16be() as usize;
        if !orders.is_empty() {
            later_songs = true;
            break;
        }
        if let Some(raw) = songs.take(count * 2) {
            orders = raw.as_chunks::<2>().0.iter().map(|entry| u16::from_be_bytes(*entry)).collect();
        }
    }
    if later_songs {
        warnings.push("only the first of the file's songs is played".to_string());
    }
    while orders.last() == Some(&ORDER_END) {
        orders.pop();
    }
    if orders.is_empty() {
        orders.push(ORDER_END);
    }

    // Instruments, each naming the sample it plays and that sample's
    // volume, rate and loop. Two instruments that disagree about one
    // sample get a copy each.
    let mut slots: Vec<Slot> = vec![Slot::default(); MAX_SAMPLES + 1];
    let mut copies: Vec<(usize, usize)> = Vec::new();
    let mut instruments: Vec<Instrument> = Vec::new();
    let mut mapping: Vec<usize> = Vec::new();
    let mut inst = chunk(&chunks, b"INST");
    if inst.len() != 0 {
        for _ in 0..instrument_count {
            let mut raw = Cursor::new(inst.take(50).unwrap_or(&[0; 50]));
            let name = text(&raw.array::<30>());
            let sample = raw.u16be() as usize;
            let volume = raw.u16be().min(64) as u8;
            let rate = raw.u32be();
            let loop_start = raw.u32be();
            let loop_length = raw.u32be();
            let panning = raw.u16be() as i16;
            let flags = raw.u16be();
            let shape = Shape {
                volume,
                c5_speed: ((rate as u64 * 8303 + 4181) / 8363).min(i32::MAX as u64) as u32,
                loop_: (loop_length != 0 && flags & 3 != 0)
                    .then_some((loop_start, loop_start.saturating_add(loop_length), flags & 2 != 0)),
            };

            let mut mapped = sample;
            if slots.get(mapped).is_some_and(|slot| slot.used && slot.shape != shape) && sample_count < MAX_SAMPLES {
                sample_count += 1;
                mapped = sample_count;
                copies.push((mapped, sample));
            }
            let mut instrument = Instrument::default();
            if let Some(slot) = slots.get_mut(mapped) {
                instrument.name = name.clone();
                instrument.default_pan = Some((panning as i32 + 128).clamp(0, 255) as u8);
                // A panning below -128 wraps to the far right.
                if (panning as i32) < -128 {
                    instrument.default_pan = Some(255);
                }
                *slot = Slot { shape, name, used: true };
            }
            instruments.push(instrument);
            mapping.push(mapped);
        }
        read_envelopes(chunk(&chunks, b"VENV"), &mut instruments, false, false);
        read_envelopes(chunk(&chunks, b"PENV"), &mut instruments, true, version_high > 2);
        // Without a volume envelope, releasing the key cuts the note.
        for instrument in &mut instruments {
            instrument.fadeout = if instrument.volume_envelope.enabled { 0 } else { 65534 };
        }
    } else {
        instruments.resize_with(instrument_count, Instrument::default);
        mapping.resize(instrument_count, 0);
    }
    if mapping.iter().any(|sample| *sample > 255 && *sample <= sample_count) {
        warnings.push("instruments cannot reach samples above 255".to_string());
    }
    for (instrument, sample) in instruments.iter_mut().zip(&mapping) {
        let sample = if *sample <= sample_count.min(255) { *sample as u8 } else { 0 };
        instrument.keymap = (1..=120).map(|note| (note, sample)).collect();
    }

    // Patterns.
    let mut packed = chunk(&chunks, b"PATT");
    let mut patterns: Vec<Pattern> = Vec::new();
    let mut cell_budget = MAX_CELLS;
    if packed.len() != 0 {
        for _ in 0..pattern_count {
            let rows = packed.u16be() as usize;
            let size = packed.u32be() as usize;
            let body = packed.chunk(size);
            if rows == 0 || rows > MAX_ROWS || rows * channels > cell_budget {
                // No such pattern: orders naming it are skipped.
                patterns.push(Pattern::default());
                continue;
            }
            cell_budget -= rows * channels;
            let events = read_pattern(body, rows, channels);
            patterns.push(Pattern { rows, cells: events.into_iter().map(cell).collect() });
        }
    }
    while patterns.last().is_some_and(|pattern| pattern.rows == 0) {
        patterns.pop();
    }

    // Samples, in order; the copies made above follow the file's own.
    let mut samples: Vec<Sample> = Vec::with_capacity(sample_count);
    let mut bodies = chunk(&chunks, b"SMPL");
    let mut padding = PADDING;
    let mut copy_budget = data.len().saturating_mul(4).saturating_add(PADDING);
    for number in 1..=sample_count {
        let slot = &slots[number];
        let mut sample = Sample {
            name: slot.name.clone(),
            volume: if slot.used { slot.shape.volume } else { 64 },
            c5_speed: if slot.used && slot.shape.c5_speed != 0 { slot.shape.c5_speed } else { 8363 },
            global_volume: 64,
            ..Sample::default()
        };
        if let Some((_, source)) = copies.iter().find(|(copy, _)| *copy == number) {
            if let Some(original) = source.checked_sub(1).and_then(|index| samples.get(index)) {
                // Copies are not free either: a file gets a few times
                // its own size of them.
                if original.data.len() <= copy_budget {
                    copy_budget -= original.data.len();
                    sample.data = original.data.clone();
                } else if !warnings.iter().any(|known| known == COPY_WARNING) {
                    warnings.push(COPY_WARNING.to_string());
                }
            }
        } else if bodies.len() != 0 {
            let flags = bodies.u32be();
            let frames = bodies.u32be() as usize;
            if flags & 4 != 0 {
                let bytes = bodies.take_lenient(frames.saturating_mul(4));
                let present = bytes.len() / 4;
                let padded = frames.saturating_sub(present).min(padding);
                padding -= padded;
                sample.data = decode_32bit(bytes, present + padded);
            } else if flags & 3 != 0 {
                let pcm = Pcm { bits16: flags & 2 != 0, big_endian: true, ..Pcm::default() };
                sample.data = decode_sample(pcm, bodies.take_lenient(pcm.byte_len(frames)), frames, &mut padding).0;
            }
        }
        if let Some((start, end, ping_pong)) = slot.shape.loop_ {
            if let Some((start, end)) = clip_loop(start, end, sample.data.len()) {
                sample.loop_ = Loop { kind: if ping_pong { LoopKind::PingPong } else { LoopKind::Forward }, start, end };
            }
        }
        samples.push(sample);
    }

    // The echo. Channels the `DSPE` chunk names feed it from the start;
    // with any `Vxx` in the patterns, every channel can be switched to it.
    let switched = patterns.iter().any(|pattern| pattern.cells.iter().any(|cell| cell.effect == EFFECT_ECHO_SWITCH));
    // DigiBooster Pro 2.21's defaults.
    let mut settings = [0, 80, 0, 150, 0, 80, 0, 255];
    let mut feeding = vec![false; channels];
    let mut echo = chunk(&chunks, b"DSPE");
    if echo.len() != 0 {
        let count = echo.u16be() as usize;
        for index in 0..count {
            // (A mask cut short reads as zeroes: on.)
            let on = echo.u8() == 0;
            if let Some(feeds) = feeding.get_mut(index) {
                *feeds = on;
            }
        }
        // Delay, feedback, mix and cross, each after an unused byte; all
        // zero if the chunk is cut short.
        settings = echo.take(8).map_or([0; 8], |raw| raw.try_into().unwrap_or([0; 8]));
    }
    let echo = (switched || feeding.contains(&true)).then(|| Echo {
        delay: settings[1],
        feedback: settings[3],
        mix: settings[5],
        cross: settings[7],
        channels: feeding,
    });

    let mut module = Module::new(Format::It);
    module.type_name = "dbm".to_string();
    // An arpeggio plays its notes outright, starting on the second.
    module.arpeggio = crate::module::Arpeggio::HeldFromSecond;
    // Vibrato by libopenmpt's own oscillators, silent on a row's first tick.
    module.vibrato = crate::module::Vibrato::Plain { shift: 7, rests: true };
    // On DigiBooster's own wave, which tremolo reads too.
    module.oscillator = crate::module::Oscillator::DigiBooster;
    module.format_name = "DigiBooster Pro".to_string();
    module.tracker = format!("DigiBooster Pro {version_high:x}.{version_low:x}");
    module.title = title;
    module.channels = channels;
    module.channel_settings = vec![ChannelSetting::default(); channels];
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    module.use_instruments = !instruments.is_empty();
    module.instruments = instruments;
    module.old_effects = true;
    module.first_tick_glide = true;
    module.slides_at_speed_one = true;
    module.compatible_gxx = true;
    module.echo = echo;
    module.warnings = warnings;
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    fn be16(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|value| value.to_be_bytes()).collect()
    }

    /// Two instruments sharing one 16-bit sample with different loops, a
    /// volume envelope on the first, one three-row pattern.
    fn tiny() -> Vec<u8> {
        let mut file = b"DBM0\x02\x21\0\0".to_vec();
        file.extend(chunk(b"NAME", b"tiny song\0junk"));
        file.extend(chunk(b"INFO", &be16(&[2, 1, 1, 1, 3])));
        let mut song = [0u8; 44].to_vec();
        song.extend(be16(&[2, 0, 0]));
        file.extend(chunk(b"SONG", &song));
        let mut inst = Vec::new();
        for (name, volume, loop_length, panning, flags) in [("lead", 48u16, 2u32, 0i16, 1u16), ("echo", 48, 3, -64, 2)] {
            let mut header = [0u8; 50];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[30..32].copy_from_slice(&1u16.to_be_bytes());
            header[32..34].copy_from_slice(&volume.to_be_bytes());
            header[34..38].copy_from_slice(&8363u32.to_be_bytes());
            header[38..42].copy_from_slice(&1u32.to_be_bytes());
            header[42..46].copy_from_slice(&loop_length.to_be_bytes());
            header[46..48].copy_from_slice(&panning.to_be_bytes());
            header[48..50].copy_from_slice(&flags.to_be_bytes());
            inst.extend(header);
        }
        file.extend(chunk(b"INST", &inst));
        let mut envelope = be16(&[1, 1]); // one envelope, for instrument 1
        envelope.extend([0x07, 2, 1, 0, 2, 0]); // on, sustain at 1, loop 0..2, two segments
        envelope.extend(be16(&[0, 64, 10, 32, 20, 0]));
        envelope.resize(2 + 136, 0);
        file.extend(chunk(b"VENV", &envelope));
        let mut pattern = be16(&[3]);
        let packed = [
            1, 0x3F, 0x30, 1, 0x0C, 0x20, 0x04, 0x81, // C-3 instrument 1, volume 32 and vibrato
            2, 0x33, 0x1F, 2, 0x0F, 0x05, // key off, instrument 2, speed 5
            0, // next row
            3, 0x3C, 0x0D, 0x12, 0x0B, 0x01, // break to row 12 and jump to order 1
            9, 0x01, 0x30, // a channel the song lacks
            0,
        ];
        pattern.extend((packed.len() as u32).to_be_bytes());
        pattern.extend(packed);
        file.extend(chunk(b"PATT", &pattern));
        let mut body = Vec::new();
        body.extend(2u32.to_be_bytes());
        body.extend(4u32.to_be_bytes());
        body.extend(be16(&[0x0100, 0x0200, 0xFF00, 0x7FFF]));
        file.extend(chunk(b"SMPL", &body));
        file
    }

    #[test]
    fn loads_a_tiny_file() {
        let module = load(&tiny()).unwrap();
        assert_eq!((module.format, module.type_name.as_str()), (Format::It, "dbm"));
        assert_eq!(module.arpeggio, crate::module::Arpeggio::HeldFromSecond);
        assert_eq!(module.vibrato, crate::module::Vibrato::Plain { shift: 7, rests: true });
        assert_eq!(module.oscillator, crate::module::Oscillator::DigiBooster);
        assert_eq!(module.tracker, "DigiBooster Pro 2.21");
        assert_eq!(module.title, "tiny song");
        assert_eq!(module.channels, 3);
        assert_eq!(module.orders, [0, 0]);
        assert!(module.use_instruments && module.old_effects && module.compatible_gxx);
        assert!(module.first_tick_glide && module.slides_at_speed_one);

        // The second instrument disagrees about the loop: it gets a copy.
        assert_eq!(module.samples.len(), 2);
        assert_eq!(module.samples[0].data, [0x0100, 0x0200, -0x0100, 0x7FFF]);
        assert_eq!(module.samples[1].data, module.samples[0].data);
        assert_eq!(module.samples[0].loop_, Loop { kind: LoopKind::Forward, start: 1, end: 3 });
        assert_eq!(module.samples[1].loop_, Loop { kind: LoopKind::PingPong, start: 1, end: 4 });
        assert_eq!((module.samples[0].volume, module.samples[0].c5_speed), (48, 8303));
        assert_eq!(module.instruments.len(), 2);
        let lead = &module.instruments[0];
        assert_eq!((lead.name.as_str(), lead.keymap[60], lead.default_pan, lead.fadeout), ("lead", (61, 1), Some(128), 0));
        assert!(lead.volume_envelope.enabled);
        assert_eq!(lead.volume_envelope.points.len(), 3);
        assert_eq!(lead.volume_envelope.points[1], EnvelopePoint { tick: 10, value: 32 });
        assert_eq!((lead.volume_envelope.loop_, lead.volume_envelope.sustain), (Some((0, 2)), Some((1, 1))));
        let echo = &module.instruments[1];
        assert_eq!((echo.keymap[0], echo.default_pan, echo.fadeout), ((1, 2), Some(64), 65534));

        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (3, 9));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 1, VolCmd::Volume, 32));
        assert_eq!((cell.effect, cell.param), (8, 0x81));
        let cell = pattern.cells[1];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (NOTE_OFF, 2, 1, 5));
        // Two song-wide effects in one cell: the break stays, and the
        // jump moves to a free cell of the row.
        assert_eq!((pattern.cells[3 + 2].effect, pattern.cells[3 + 2].param), (3, 12));
        assert_eq!((pattern.cells[3].effect, pattern.cells[3].param), (2, 1));
    }

    #[test]
    fn the_echo_is_kept() {
        // Without an echo chunk or switches: none.
        assert_eq!(load(&tiny()).unwrap().echo, None);

        // Channels 1 and 3 feed the echo; its settings follow the mask.
        let mut file = tiny();
        let mut dspe = be16(&[3]);
        dspe.extend([0, 1, 0, 0, 90, 0, 100, 0, 110, 0, 120]);
        file.extend(chunk(b"DSPE", &dspe));
        let echo = load(&file).unwrap().echo.unwrap();
        assert_eq!((echo.delay, echo.feedback, echo.mix, echo.cross), (90, 100, 110, 120));
        assert_eq!(echo.channels, [true, false, true]);

        // A mask of no channels and no switches: no echo.
        let mut file = tiny();
        let mut dspe = be16(&[3]);
        dspe.extend([1, 1, 1, 0, 90, 0, 100, 0, 110, 0, 120]);
        file.extend(chunk(b"DSPE", &dspe));
        assert_eq!(load(&file).unwrap().echo, None);
    }

    #[test]
    fn an_offset_beside_a_glide_is_dropped() {
        let mut event = Event::default();
        let lost = event.fill_two(Fx::TonePorta, 0x01, Fx::Offset, 0x30, true);
        assert_eq!(lost.0, Fx::None);
        let plain = event.to_it(false);
        assert_eq!((plain.vol_cmd, plain.effect), (VolCmd::TonePorta, IT_OFFSET));
        let kept = cell(event);
        assert_eq!((kept.vol_cmd, kept.effect, kept.param), (VolCmd::TonePorta, 0, 0));
    }

    #[test]
    fn echo_effects_are_translated() {
        let (fx, param) = convert_effect(31, 0x11);
        assert_eq!((fx, param), (Fx::Echo, 0x11));
        // `Yxx` (the mix) at 0x40: setting 2, step 8.
        let (fx, param) = convert_effect(34, 0x40);
        assert_eq!((fx, param), (Fx::Macro, 128 + 2 * 32 + 8));
        let mut event = Event::default();
        event.set_fx(fx, param);
        let cell = event.to_it(false);
        assert_eq!((cell.effect, cell.param), (crate::module::EFFECT_ECHO_SETTING, 0xC8));
        let mut event = Event::default();
        event.set_fx(Fx::Echo, 0x11);
        let cell = event.to_it(false);
        assert_eq!((cell.effect, cell.param), (EFFECT_ECHO_SWITCH, 0x11));
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny();
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[0].data, [0x0100, 0x0200, 0, 0]);
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert_eq!(module.channel_settings.len(), module.channels);
                for pattern in &module.patterns {
                    assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
                }
                for sample in &module.samples {
                    assert!(sample.loop_.end as usize <= sample.data.len());
                }
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"DBM0\x04\0\0\0").unwrap_err(), LoadError::NotThisFormat);
        assert!(matches!(load(b"DBM0\x02\0\0\0"), Err(LoadError::Invalid(_))));
    }

    #[test]
    fn effects_are_translated() {
        assert_eq!(convert_effect(0x0D, 0x32), (Fx::Break, 32));
        assert_eq!(convert_effect(0x0F, 0x1F), (Fx::Speed, 0x1F));
        assert_eq!(convert_effect(0x0F, 0x20), (Fx::Tempo, 0x20));
        assert_eq!(convert_effect(0x0A, 0x34), (Fx::VolumeSlide, 0x30));
        assert_eq!(convert_effect(0x0A, 0x3F), (Fx::VolumeSlide, 0x3F));
        assert_eq!(convert_effect(0x10, 0x40), (Fx::GlobalVolume, 128));
        assert_eq!(convert_effect(0x0E, 0x51), (Fx::ChannelVolume, 0x40));
        assert_eq!(convert_effect(0x0E, 0x73), (Fx::Special, 0xA3));
        assert_eq!(convert_effect(0x00, 0x00), (Fx::None, 0));
    }
}
