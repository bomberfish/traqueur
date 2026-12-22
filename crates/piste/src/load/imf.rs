//! Imago Orpheus `.imf` files.
//!
//! Instruments with envelopes and key maps over their own samples, and
//! two effects per cell. The player goes by those as the file has them (see
//! `player/orpheus.rs`). On show they are Impulse Tracker's, as libopenmpt
//! has them: one of a cell's two effects moves to the volume column where it
//! can, else the more important one is kept.

use crate::load::common::{Cmd, Event, Grid, MAX_PADDING, Rules, is_global, no_pattern, read_sample};
use crate::load::reader::{LoadError, Pcm, Reader, Result, decode_text};
use crate::module::{
    ChannelSetting, Envelope, EnvelopePoint, Format, Instrument, Loop, LoopKind, Module, NOTE_MAX, NOTE_OFF, ORDER_SKIP,
    Orpheus, OrpheusCell, OrpheusEnvelope, OrpheusInstrument, Pattern, Sample,
};
use crate::player::needs_awe32;

const HEADER_LENGTH: usize = 576;
const INSTRUMENT_LENGTH: usize = 384;
const SAMPLE_HEADER_LENGTH: usize = 64;
const MAX_INSTRUMENTS: usize = 255;
const MAX_SAMPLES: usize = 4000;
/// How long a pattern is that the file lacks.
const BLANK_ROWS: usize = 64;

const EFFECTS: [Cmd; 36] = [
    Cmd::None,
    Cmd::Speed,
    Cmd::Tempo,
    Cmd::TonePorta,
    Cmd::TonePortaVol,
    Cmd::Vibrato,
    Cmd::VibratoVol,
    Cmd::FineVibrato,
    Cmd::Tremolo,
    Cmd::Arpeggio,
    Cmd::Panning,
    Cmd::PanSlide,
    Cmd::Volume,
    Cmd::VolumeSlide,
    // Fine volume slide.
    Cmd::VolumeSlide,
    Cmd::Finetune,
    Cmd::NoteSlideUp,
    Cmd::NoteSlideDown,
    Cmd::PortaUp,
    Cmd::PortaDown,
    // Fine slides up and down.
    Cmd::PortaUp,
    Cmd::PortaDown,
    // Filter cutoff; filter slide and resonance.
    Cmd::Filter,
    Cmd::Filter,
    Cmd::Offset,
    // Fine sample offset.
    Cmd::None,
    Cmd::KeyOff,
    Cmd::Retrig,
    Cmd::Tremor,
    Cmd::Jump,
    Cmd::Break,
    Cmd::GlobalVolume,
    Cmd::GlobalVolSlide,
    Cmd::S3mEx,
    // Chorus and reverb.
    Cmd::None,
    Cmd::None,
];

/// One of a cell's effects.
fn effect(mut command: u8, mut param: u8) -> (Cmd, u8) {
    match command {
        // Fine volume slide: up by the high nibble, else down by the low.
        0x0E => {
            param = match param {
                0 => 0,
                0xF0 => 0xEF,
                0x0F => 0xFE,
                _ if param & 0xF0 != 0 => param | 0x0F,
                _ => param | 0xF0,
            }
        }
        0x0F => param ^= 0x80,
        // Fine slides: by the high nibble, or extra-fine by the low.
        0x14 | 0x15 => param = if param >> 4 != 0 { 0xF0 | param >> 4 } else { param | 0xE0 },
        0x16 => param = (0xFF - param) / 2,
        // The filter slide is not handled, only the resonance.
        0x17 => param = 0x80 | param & 0x0F,
        0x1F => param = param.saturating_mul(2),
        0x21 => {
            let to = match param >> 4 {
                0x0 | 0xC | 0xD => 0,
                // Glissando, vibrato and tremolo waveforms, pattern loop and delay.
                0x3 => 0x20,
                0x5 => 0x30,
                0x8 => 0x40,
                0xA => 0xB0,
                0xB => 0xE0,
                // Ignore envelopes.
                0xE => {
                    param = match param & 0x0F {
                        0 | 1 => 0x77,
                        2 => 0x79,
                        3 => 0x7B,
                        _ => param,
                    };
                    0
                }
                // Set filter, invert loop, and the undefined ones.
                _ => {
                    command = 0;
                    0
                }
            };
            if to != 0 {
                param = to | param & 0x0F;
            }
        }
        _ => {}
    }
    (EFFECTS.get(command as usize).copied().unwrap_or(Cmd::None), param)
}

/// An envelope: FastTracker's kind, turned into Impulse Tracker's.
fn envelope(nodes: &[u8], header: &[u8], shift: u8, mirror: u8) -> Envelope {
    let (count, sustain, mut loop_start, mut loop_end, flags) = (header[0], header[1], header[2], header[3], header[4]);
    let mut points: Vec<EnvelopePoint> = Vec::new();
    let mut min_tick = 0u16;
    for node in nodes.chunks_exact(4).take(count.clamp(2, 16) as usize) {
        let tick = u16::from_le_bytes([node[0], node[1]]).max(min_tick);
        min_tick = tick.saturating_add(1);
        points.push(EnvelopePoint { tick, value: ((node[2] ^ mirror) >> shift).min(64) });
    }
    let last = points.len() as u8 - 1;
    let mut looped = flags & 4 != 0;
    let mut sustained = flags & 2 != 0;
    // Impulse Tracker looks at the sustain point before the loop;
    // FastTracker at whichever comes first.
    if sustain > loop_end && looped {
        sustained = false;
    }
    let mut sustain = sustain;
    if !looped && !sustained {
        // No fading out by itself at the end of the envelope.
        (sustained, sustain) = (true, last);
    }
    // A FastTracker loop is a tick longer: end it a tick before its last point.
    if loop_end > loop_start && looped && (loop_end as usize) < points.len() {
        let (end, before) = (points[loop_end as usize], points[loop_end as usize - 1]);
        if end.tick - 1 > before.tick {
            let tick = end.tick - 1;
            // Interpolated as libopenmpt does it, in 16-bit fixed point.
            let (from, to) = (before.value as i64 * 1024, end.value as i64 * 1024);
            let fixed = from + (tick - before.tick) as i64 * (to - from) / (end.tick - before.tick) as i64;
            let value = (fixed.clamp(0, 65536) * 64 + 32768) / 65536;
            points.insert(loop_end as usize, EnvelopePoint { tick, value: value.clamp(0, 64) as u8 });
            if sustain >= loop_end {
                sustain += 1;
            }
        } else {
            loop_end -= 1;
        }
    }
    let last = points.len() as u8 - 1;
    loop_start = loop_start.min(last);
    loop_end = loop_end.min(last);
    looped &= loop_start <= loop_end;
    Envelope {
        enabled: flags & 1 != 0,
        carry: false,
        filter: false,
        points,
        loop_: looped.then_some((loop_start, loop_end)),
        sustain: sustained.then_some((sustain.min(last), sustain.min(last))),
    }
}

/// The same as Imago Orpheus itself reads it.
fn own_envelope(nodes: &[u8], header: &[u8]) -> OrpheusEnvelope {
    let word = |at: usize| u16::from_le_bytes([nodes[at], nodes[at + 1]]);
    OrpheusEnvelope {
        on: header[4] & 1 != 0,
        points: (0..header[0].clamp(1, 16) as usize).map(|point| (word(point * 4), word(point * 4 + 2))).collect(),
        sustained: header[4] & 2 != 0,
        sustain: header[1],
        loop_: (header[4] & 4 != 0).then_some((header[2], header[3])),
    }
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut reader = Reader::new(data);
    if data.get(60..64) != Some(b"IM10") {
        return Err(LoadError::NotThisFormat);
    }
    let Ok(header) = reader.bytes(HEADER_LENGTH) else { return Err(LoadError::NotThisFormat) };
    let word = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]) as usize;
    let (order_count, pattern_count, instrument_count, flags) = (word(32), word(34), word(36), word(38));
    let (speed, tempo, master, amplification) = (header[48], header[49], header[50], header[51]);
    let channel_headers = &header[64..];
    // Channels up to the last that is not disabled.
    let mut channels = 0;
    for (index, channel) in channel_headers.chunks_exact(16).enumerate() {
        match channel[15] {
            0 | 1 => channels = index + 1,
            2 => {}
            _ => return Err(LoadError::NotThisFormat),
        }
    }
    if order_count > 256
        || instrument_count > MAX_INSTRUMENTS
        || tempo < 32
        || master > 64
        || !(4..=127).contains(&amplification)
        || channels == 0
    {
        return Err(LoadError::NotThisFormat);
    }
    if reader.remaining() < 256 + pattern_count * 4 + instrument_count * INSTRUMENT_LENGTH {
        return Err(LoadError::Truncated);
    }

    // The master volume effect runs 0..=128.
    let rules = Rules { global7: true, ..Rules::new(Format::It) };
    let mut module = Module::new(rules.family);
    module.type_name = "imf".to_string();
    module.format_name = "Imago Orpheus".to_string();
    module.title = decode_text(&header[..32]);
    module.channels = channels;
    module.linear_slides = flags & 1 != 0;
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = tempo as u32;
    module.global_volume = master * 2;
    module.mix_volume = amplification;
    module.use_instruments = true;

    let mut own = Orpheus { master, ..Orpheus::default() };
    let mut ignored = [false; 32];
    let mut statuses = 0u64;
    for (index, channel) in channel_headers.chunks_exact(16).take(channels).enumerate() {
        let status = channel[15];
        statuses |= (status as u64) << (index * 2);
        ignored[index] = status == 2;
        module.channel_settings.push(ChannelSetting {
            pan: (channel[14] as u32 * 256 / 255).min(255) as u8,
            muted: status != 0,
            ..ChannelSetting::default()
        });
    }
    // Files saved with only the first channel on are taken to mean all on.
    if channels == 16 && statuses == 0x5555_5554 {
        for setting in module.channel_settings.iter_mut() {
            setting.muted = false;
        }
    }

    // (It goes by the last order that is no marker, not by the header.)
    let orders = reader.bytes(256)?;
    let order_count = orders.iter().rposition(|order| *order != 0xFF).map_or(0, |last| last + 1);
    module.orders = orders[..order_count]
        .iter()
        .map(|order| if *order == 0xFF { ORDER_SKIP } else { *order as u16 })
        .collect();

    for _ in 0..pattern_count {
        let length = reader.u16le().unwrap_or(0) as usize;
        let rows = reader.u16le().unwrap_or(0) as usize;
        // A length too short for its own header takes in the rest of the file.
        let chunk = reader.bytes_lenient(length.checked_sub(4).unwrap_or(usize::MAX));
        if rows == 0 || rows > 1024 {
            module.patterns.push(no_pattern());
            own.patterns.push(Vec::new());
            continue;
        }
        let mut chunk = Reader::new(chunk);
        let mut grid = Grid::new(rows, channels);
        let mut cells = vec![OrpheusCell::default(); rows * channels];
        let mut row = 0;
        while row < rows {
            let mask = chunk.u8().unwrap_or(0);
            if mask == 0 {
                row += 1;
                continue;
            }
            let channel = (mask & 0x1F) as usize;
            // Channels beyond those in use are read and dropped.
            let mut scratch = Event::default();
            let event = grid.get_mut(row, channel).unwrap_or(&mut scratch);
            let mut cell = OrpheusCell::default();
            if mask & 0x20 != 0 {
                let (note, instrument) = match chunk.bytes(2) {
                    Ok(bytes) => (bytes[0], bytes[1]),
                    Err(_) => (0, 0),
                };
                (cell.note, cell.instrument) = (note, instrument);
                event.instrument = instrument;
                event.note = match note {
                    160 => NOTE_OFF,
                    255 => 0,
                    _ => {
                        let note = (note >> 4) as u32 * 12 + (note & 0x0F) as u32 + 13;
                        if note <= NOTE_MAX as u32 { note as u8 } else { 0 }
                    }
                };
            }
            if mask & 0xC0 == 0xC0 {
                let bytes = chunk.bytes(4).unwrap_or(&[0; 4]);
                cell.effects = [(bytes[0], bytes[1]), (bytes[2], bytes[3])];
                event.fill_two(effect(bytes[0], bytes[1]), effect(bytes[2], bytes[3]));
            } else if mask & 0xC0 != 0 {
                let bytes = chunk.bytes(2).unwrap_or(&[0; 2]);
                cell.effects[(mask & 0x40 == 0) as usize] = (bytes[0], bytes[1]);
                match effect(bytes[0], bytes[1]) {
                    (Cmd::Volume, volume) => event.set_volume(volume),
                    effect => (event.cmd, event.param) = effect,
                }
            }
            if channel < channels && !ignored[channel] {
                cells[row * channels + channel] = cell;
            }
            if ignored[channel] && is_global(event.cmd, event.param) {
                (event.cmd, event.param) = (Cmd::None, 0);
            }
        }
        module.patterns.push(grid.pattern(&rules));
        own.awe32 |= needs_awe32(cells.iter());
        own.patterns.push(cells);
    }
    // One the file lacks is blank.
    for order in module.orders.iter_mut().filter(|order| **order != ORDER_SKIP) {
        while module.patterns.len() <= *order as usize {
            module.patterns.push(Pattern { rows: BLANK_ROWS, cells: vec![Default::default(); BLANK_ROWS * channels] });
            own.patterns.push(Vec::new());
        }
        if module.patterns[*order as usize].rows == 0 {
            *order = ORDER_SKIP;
        }
    }

    // Instruments, each followed by its samples: headers and data in turn.
    let mut padding = MAX_PADDING;
    let mut first_sample = 1usize;
    for _ in 0..instrument_count {
        let mut instrument = Instrument::default();
        let Ok(header) = reader.bytes(INSTRUMENT_LENGTH) else {
            module.instruments.push(instrument);
            own.instruments.push(OrpheusInstrument::default());
            continue;
        };
        instrument.name = decode_text(&header[..32]);
        let map = &header[32..152];
        let nodes = &header[160..352];
        let envelopes = &header[352..376];
        let fadeout = u16::from_le_bytes([header[376], header[377]]) as u32;
        let sample_count = u16::from_le_bytes([header[378], header[379]]) as usize;
        if sample_count != 0 {
            // The map starts an octave up.
            for (index, sample) in map.iter().take(108).enumerate() {
                let sample = first_sample + *sample as usize;
                instrument.keymap[index + 12].1 = if sample <= 255 { sample as u8 } else { 0 };
            }
        }
        instrument.volume_envelope = envelope(&nodes[..64], &envelopes[..8], 0, 0);
        instrument.panning_envelope = envelope(&nodes[64..128], &envelopes[8..16], 2, 0);
        instrument.pitch_envelope = envelope(&nodes[128..], &envelopes[16..], 2, 0xFF);
        instrument.pitch_envelope.filter = instrument.pitch_envelope.enabled;
        instrument.fadeout = match fadeout {
            0 if !instrument.volume_envelope.enabled => 32767 * 2,
            fadeout => fadeout * 2,
        };
        module.instruments.push(instrument);
        let mut played = OrpheusInstrument {
            map: map.to_vec(),
            samples: Vec::new(),
            envelopes: [0, 1, 2].map(|kind| own_envelope(&nodes[kind * 64..][..64], &envelopes[kind * 8..][..8])),
            fade: header[376],
        };
        own.awe32 |= played.envelopes[2].on;

        for index in 0..sample_count {
            if reader.remaining() == 0 {
                break;
            }
            let mut bytes = [0u8; SAMPLE_HEADER_LENGTH];
            if let Ok(present) = reader.bytes(SAMPLE_HEADER_LENGTH) {
                bytes.copy_from_slice(present);
            }
            let mut header = Reader::new(&bytes);
            let filename = header.string(13)?;
            header.skip(3)?;
            let byte_length = header.u32le()? as usize;
            let mut loop_start = header.u32le()?;
            let mut loop_end = header.u32le()?;
            let c5_speed = header.u32le()?;
            let volume = header.u8()?;
            let panning = header.u8()?;
            header.skip(14)?;
            let flags = header.u8()?;
            let number = first_sample + index;
            if number >= MAX_SAMPLES {
                let _ = reader.bytes_lenient(byte_length);
                continue;
            }
            let pcm = Pcm { bits16: flags & 4 != 0, ..Pcm::default() };
            let mut frames = byte_length;
            if pcm.bits16 {
                frames /= 2;
                loop_start /= 2;
                loop_end /= 2;
            }
            // It plays neither with its own mixer.
            own.awe32 |= pcm.bits16 || flags & 3 == 3;
            let mut sample = Sample { global_volume: 64, bits16: pcm.bits16, ..Sample::default() };
            sample.name = filename.clone();
            sample.filename = filename;
            sample.c5_speed = c5_speed;
            sample.volume = volume.min(64);
            sample.panning = (flags & 8 != 0).then_some(panning);
            // The data is the bytes the header counts, and no more.
            let mut chunk = Reader::new(reader.bytes_lenient(byte_length));
            let present = chunk.remaining() / pcm.byte_len(1);
            let decoded = frames.min(present + padding);
            padding -= decoded - decoded.min(present);
            (sample.data, _) = read_sample(&mut chunk, pcm, decoded, &mut 0);
            sample.data.resize(decoded, 0);
            let end = loop_end.min(sample.data.len() as u32);
            if flags & 1 != 0 && loop_start < end {
                let kind = if flags & 2 != 0 { LoopKind::PingPong } else { LoopKind::Forward };
                sample.loop_ = Loop { kind, start: loop_start, end };
            }
            if module.samples.len() < number {
                module.samples.resize_with(number, || Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() });
            }
            module.samples[number - 1] = sample;
            played.samples.push(number - 1);
        }
        own.instruments.push(played);
        first_sample = first_sample.saturating_add(sample_count);
    }
    module.orpheus = Some(Box::new(own));
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::VolCmd;

    /// Two channels (and a third, disabled), one pattern, one instrument
    /// with two samples.
    fn demo() -> Vec<u8> {
        let mut file = b"demo".to_vec();
        file.resize(32, 0);
        // Orders, patterns, instruments, flags (linear slides).
        for word in [2u16, 1, 1, 1] {
            file.extend(word.to_le_bytes());
        }
        file.extend([0; 8]);
        file.extend([5, 140, 48, 30]);
        file.extend([0; 8]);
        file.extend(b"IM10");
        for (pan, status) in [(0u8, 0u8), (0xFF, 1), (0x80, 2)] {
            let mut channel = vec![0u8; 14];
            channel.extend([pan, status]);
            file.extend(channel);
        }
        for _ in 3..32 {
            let mut channel = vec![0u8; 15];
            channel.push(2);
            file.extend(channel);
        }
        assert_eq!(file.len(), HEADER_LENGTH);
        let mut orders = [0xFFu8; 256];
        (orders[0], orders[2]) = (0, 0);
        file.extend(orders);
        // The pattern: two rows. A note with a volume effect; two effects
        // (a pan and a slide up); a key-off; a tempo on a disabled channel.
        let pattern = [
            0x20 | 0x40, 0x40, 1, 0x0C, 40, //
            0xC0 | 1, 0x0A, 0x80, 0x12, 0x08, //
            0, //
            0x20, 160, 0, //
            0x40 | 2, 0x02, 150, //
            0,
        ];
        file.extend((pattern.len() as u16 + 4).to_le_bytes());
        file.extend(2u16.to_le_bytes());
        file.extend(pattern);
        // The instrument: the second sample for the notes from C-5 up.
        let mut instrument = b"lead".to_vec();
        instrument.resize(32, 0);
        let mut map = [0u8; 120];
        map[48..].fill(1);
        instrument.extend(map);
        instrument.extend([0; 8]);
        let mut nodes = [0u8; 192];
        // Volume: (0, 64), (10, 32), (20, 0), looping from point 0 to 1.
        for (index, (tick, value)) in [(0u16, 64u16), (10, 32), (20, 0)].into_iter().enumerate() {
            nodes[index * 4..index * 4 + 2].copy_from_slice(&tick.to_le_bytes());
            nodes[index * 4 + 2..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        instrument.extend(nodes);
        instrument.extend([3, 2, 0, 1, 1 | 4, 0, 0, 0]);
        instrument.extend([0; 16]);
        instrument.extend(100u16.to_le_bytes());
        instrument.extend(2u16.to_le_bytes());
        instrument.extend(b"II10");
        assert_eq!(instrument.len(), INSTRUMENT_LENGTH);
        file.extend(instrument);
        for (flags, data) in [(0x01u8, &[1u8, 2, 3, 4][..]), (0x04 | 0x08, &[0, 1, 0, 2][..])] {
            let mut header = b"s.smp\0\0\0\0\0\0\0\0".to_vec();
            header.extend([0; 3]);
            header.extend((data.len() as u32).to_le_bytes());
            header.extend(1u32.to_le_bytes());
            header.extend(4u32.to_le_bytes());
            header.extend(8000u32.to_le_bytes());
            header.extend([50, 200]);
            header.extend([0; 14]);
            header.push(flags);
            header.extend([0; 11]);
            header.extend(b"IS10");
            assert_eq!(header.len(), SAMPLE_HEADER_LENGTH);
            file.extend(header);
            file.extend(data);
        }
        file
    }

    #[test]
    fn loads_a_small_file() {
        let module = load(&demo()).unwrap();
        assert_eq!((module.type_name.as_str(), module.format), ("imf", Format::It));
        assert_eq!(module.title, "demo");
        assert_eq!((module.channels, module.initial_speed, module.initial_tempo), (2, 5, 140));
        assert_eq!((module.global_volume, module.mix_volume, module.linear_slides), (96, 30, true));
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 0]);
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 255));
        assert!(module.channel_settings[1].muted && !module.channel_settings[0].muted);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 4));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 40));
        // The pan goes to the volume column, the slide stays.
        let cell = pattern.cells[1];
        assert_eq!((cell.vol_cmd, cell.vol, cell.effect, cell.param), (VolCmd::Panning, 32, 6, 0x08));
        assert_eq!(pattern.cells[2].note, NOTE_OFF);

        assert!(module.use_instruments);
        let instrument = &module.instruments[0];
        assert_eq!(instrument.name, "lead");
        assert_eq!((instrument.keymap[11].1, instrument.keymap[12], instrument.keymap[60]), (0, (13, 1), (61, 2)));
        assert_eq!(instrument.fadeout, 200);
        let envelope = &instrument.volume_envelope;
        assert!(envelope.enabled);
        // The loop ends a tick early, at a point put in for the purpose.
        let points: Vec<(u16, u8)> = envelope.points.iter().map(|point| (point.tick, point.value)).collect();
        assert_eq!(points, [(0, 64), (9, 35), (10, 32), (20, 0)]);
        assert_eq!((envelope.loop_, envelope.sustain), (Some((0, 1)), None));
        // An envelope that is off still gets its two points and a sustain.
        assert!(!instrument.panning_envelope.enabled);
        assert_eq!(instrument.panning_envelope.sustain, Some((1, 1)));

        assert_eq!(module.samples.len(), 2);
        let sample = &module.samples[0];
        assert_eq!(sample.data, vec![0x100, 0x200, 0x300, 0x400]);
        assert_eq!((sample.volume, sample.c5_speed, sample.panning), (50, 8000, None));
        assert_eq!(sample.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 4 });
        let sample = &module.samples[1];
        assert_eq!((sample.data.as_slice(), sample.panning), (&[0x100, 0x200][..], Some(200)));
    }

    #[test]
    fn effects() {
        assert_eq!(effect(0x0E, 0x30), (Cmd::VolumeSlide, 0x3F));
        assert_eq!(effect(0x0E, 0x03), (Cmd::VolumeSlide, 0xF3));
        assert_eq!(effect(0x14, 0x30), (Cmd::PortaUp, 0xF3));
        assert_eq!(effect(0x15, 0x03), (Cmd::PortaDown, 0xE3));
        assert_eq!(effect(0x16, 0x01), (Cmd::Filter, 0x7F));
        assert_eq!(effect(0x17, 0x25), (Cmd::Filter, 0x85));
        assert_eq!(effect(0x1F, 0x40), (Cmd::GlobalVolume, 0x80));
        assert_eq!(effect(0x21, 0xA3), (Cmd::S3mEx, 0xB3));
        assert_eq!(effect(0x21, 0xE2), (Cmd::S3mEx, 0x79));
        assert_eq!(effect(0x21, 0x10).0, Cmd::None);
        assert_eq!(effect(0x40, 1).0, Cmd::None);
    }

    #[test]
    fn truncated_and_garbage() {
        let file = demo();
        assert_eq!(load(&[0x55; 4096]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..100]).err(), Some(LoadError::NotThisFormat));
        assert_eq!(load(&file[..700]).err(), Some(LoadError::Truncated));
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[1].data, vec![0, 0]);
        for length in 0..file.len() {
            let _ = load(&file[..length]);
        }
    }
}
