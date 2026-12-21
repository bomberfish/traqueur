//! Oktalyzer (`.okt`): an Amiga tracker that plays up to eight channels
//! by mixing two software channels into each hardware one it "pairs".
//!
//! The file is a run of IFF-like chunks after the signature `OKTASONG`.
//! Paired (mixed) channels differ from plain hardware ones: their notes
//! ignore a sample's default volume, their volume effects are permanent
//! and shared by both channels of the pair, and samples are marked for one
//! kind of channel, the other, or both. The translation of all that into
//! cells follows libopenmpt, which plays the format by Impulse Tracker's
//! rules.

use crate::load::amigakit::{Cursor, Event, Fx, clip_loop, text, to_volume_column, vol};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{ChannelSetting, Format, Loop, LoopKind, Module, NOTE_OFF, ORDER_END, ORDER_SKIP, Pattern, Sample};

/// Sample slots in the file; samples usable on both kinds of channel may
/// get a second, unlooped copy this far above their own number.
const SLOTS: usize = 36;
const MAX_ROWS: usize = 4096;
/// Oktalyzer plays by ProTracker's periods on a PAL Amiga, which puts C-5
/// at 8287 Hz; the module says so (`Pitch::ProTracker`), and the rate is
/// what a sample is shown with.
const C5_SPEED: u32 = 8287;

/// A 32-byte sample header.
struct Header {
    name: String,
    /// In bytes, rounded down to even.
    length: usize,
    /// The loop, which only hardware channels play, in bytes.
    loop_: Option<(u32, u32)>,
    volume: u8,
    /// 0: for paired channels; 1: for hardware channels; 2: for both.
    kind: u16,
    /// A paired channel plays it, so an unlooped copy is wanted.
    needs_copy: bool,
}

fn read_headers(mut chunk: Cursor) -> Vec<Header> {
    let count = (chunk.left() / 32).min(SLOTS);
    let mut headers = Vec::with_capacity(count);
    for _ in 0..count {
        let name = text(&chunk.array::<20>());
        let length = (chunk.u32be() & !1) as usize;
        let loop_start = chunk.u16be() as u32 * 2;
        let loop_length = chunk.u16be() as u32 * 2;
        let volume = chunk.u16be().min(64) as u8;
        let kind = chunk.u16be();
        let looped = loop_length > 2 && (loop_start + loop_length) as usize <= length;
        headers.push(Header {
            name,
            length,
            loop_: looped.then_some((loop_start, loop_start + loop_length)),
            volume,
            kind,
            needs_copy: false,
        });
    }
    headers
}

/// Turns a downward arpeggio offset into the upward one an octave away.
fn invert_arpeggio(param: u8) -> u8 {
    match param & 0x0F {
        0 => 0,
        param @ 1..=0x0C => 0x0C - param,
        param => 0x18 - param,
    }
}

/// Reads one pattern body. `paired[channel]` is 1 for the first channel of
/// a mixed pair, -1 for the second and 0 for a hardware channel.
fn read_pattern(mut chunk: Cursor, channels: usize, paired: &[i8; 8], headers: &mut [Header]) -> (usize, Vec<Event>) {
    if !chunk.can_read(2) {
        return (64, vec![Event::default(); 64 * channels]);
    }
    let rows = (chunk.u16be() as usize).clamp(1, MAX_ROWS);
    let mut events = vec![Event::default(); rows * channels];
    for row in 0..rows {
        for channel in 0..channels {
            let at = row * channels + channel;
            let pair = paired[channel];
            let mixed = pair != 0;
            // The other channel of a pair may have left an effect here.
            let mut m = events[at];
            let (old_fx, old_param) = (m.fx, m.param);
            let [note, instrument, effect, param] = chunk.array::<4>();

            if (1..=36).contains(&note) {
                m.note = note + 48;
                // Mixed channels run out of range sooner.
                if mixed && m.note >= 83 {
                    m.note = 82;
                }
                m.instrument = instrument.wrapping_add(1);
                if let Some(header) = headers.get_mut((m.instrument as usize).wrapping_sub(1)) {
                    // Default volumes only work on hardware channels.
                    if mixed && header.volume < 64 {
                        m.set_volume_column(vol::VOLUME, 64);
                    }
                    if (header.kind == 1 && mixed) || (header.kind == 0 && !mixed) {
                        // The wrong kind of sample for the channel plays
                        // nothing: point at a sample that does not exist.
                        m.instrument += 100;
                    } else if header.kind == 2 && mixed && header.loop_.is_some() {
                        // Loops only work on hardware channels.
                        header.needs_copy = true;
                        m.instrument += SLOTS as u8;
                    }
                }
            }

            match effect {
                // The file's "down" and "up" are in periods.
                1 if param != 0 => m.set_fx(Fx::PortaUp, param),
                2 if param != 0 => m.set_fx(Fx::PortaDown, param),
                // Arpeggios: down-base-up, base-up-base-down, up-up-base.
                10 if param != 0 => m.set_fx(Fx::Arpeggio, (param & 0x0F) | invert_arpeggio(param >> 4) << 4),
                11 if param != 0 => m.set_fx(Fx::Arpeggio, (param & 0xF0) | invert_arpeggio(param & 0x0F)),
                12 if param != 0 => m.set_fx(Fx::Arpeggio, param),
                // Slides by whole notes, every tick or once.
                13 if param != 0 => m.set_fx(Fx::NoteSlideDown, 0x10 | param.min(0x0F)),
                30 if param != 0 => m.set_fx(Fx::NoteSlideUp, 0x10 | param.min(0x0F)),
                21 if param != 0 => m.set_fx(Fx::NoteSlideDown, 0x50 | param.min(0x0F)),
                17 if param != 0 => m.set_fx(Fx::NoteSlideUp, 0x50 | param.min(0x0F)),
                // The Amiga's filter.
                15 => m.set_fx(Fx::ModEx, (param != 0) as u8),
                25 => m.set_fx(Fx::Jump, param),
                27 => {
                    m.note = NOTE_OFF;
                    m.instrument = 0;
                }
                28 if param < 0x20 => m.set_fx(Fx::Speed, param),
                31 => {
                    // Volume: permanent on mixed channels, as usual on
                    // hardware ones.
                    if param & 0x0F != 0 {
                        m.set_fx(if mixed { Fx::ChannelVolSlide } else { Fx::VolumeSlide }, param & 0x0F);
                    }
                    match param >> 4 {
                        // 40 sets the volume too; 41 to 4F slide down.
                        0..=4 if param <= 0x40 => {
                            if mixed {
                                m.set_fx(Fx::ChannelVolume, param);
                            } else {
                                m.set_volume_column(vol::VOLUME, param);
                                m.set_fx(old_fx, old_param);
                            }
                        }
                        4 => {}
                        5 => m.param <<= 4,
                        6 => m.param = 0xF0 | m.param.min(0x0E),
                        7 => m.param = m.param.min(0x0E) << 4 | 0x0F,
                        _ => m.set_fx(old_fx, old_param),
                    }

                    // The two channels of a pair share one volume; the
                    // effect is copied to the other, this row or the next.
                    if matches!(m.fx, Fx::ChannelVolume | Fx::ChannelVolSlide) {
                        let other_channel = (channel as isize + pair as isize) as usize;
                        if other_channel < channels {
                            let other = &mut events[row * channels + other_channel];
                            if let Some((command, value)) = to_volume_column(other.fx, other.param, true) {
                                other.set_volume_column(command, value);
                            }
                            if other.fx.weight() < m.fx.weight() {
                                other.set_fx(m.fx, m.param);
                            } else if row + 1 < rows {
                                events[(row + 1) * channels + other_channel].set_fx(m.fx, m.param);
                            }
                        }
                    }
                }
                _ => {}
            }

            // An effect from the other channel of the pair was here first.
            if old_fx != Fx::None && m.fx != old_fx {
                m.fill_two(m.fx, m.param, old_fx, old_param, false);
            }
            events[at] = m;
        }
    }
    (rows, events)
}

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    if file.take(8) != Some(b"OKTASONG") {
        return Err(LoadError::NotThisFormat);
    }

    let mut channels = 0;
    let mut paired = [0i8; 8];
    let mut settings: Vec<ChannelSetting> = Vec::new();
    let mut headers: Vec<Header> = Vec::new();
    let mut speed = 6;
    let mut order_count = 0;
    let mut orders: Vec<u16> = Vec::new();
    let mut pattern_chunks: Vec<Cursor> = Vec::new();
    let mut sample_chunks: Vec<Cursor> = Vec::new();

    while file.can_read(8) {
        let id = file.array::<4>();
        let length = file.u32be() as usize;
        let mut chunk = file.chunk(length);
        if chunk.len() == 0 {
            continue;
        }
        match &id {
            // Which of the four hardware channels are split in two.
            b"CMOD" if channels == 0 && chunk.can_read(8) => {
                for hardware in 0..4 {
                    let pan = if matches!(hardware, 1 | 2) { 192 } else { 64 };
                    if chunk.u16be() != 0 {
                        paired[channels] = 1;
                        paired[channels + 1] = -1;
                        channels += 1;
                        settings.push(ChannelSetting { pan, ..ChannelSetting::default() });
                    }
                    channels += 1;
                    settings.push(ChannelSetting { pan, ..ChannelSetting::default() });
                }
            }
            b"SAMP" if headers.is_empty() => headers = read_headers(chunk),
            b"SPEE" if chunk.len() >= 2 => speed = chunk.u16be().clamp(1, 255) as u32,
            b"PLEN" if chunk.len() >= 2 => order_count = chunk.u16be() as usize,
            b"PATT" => {
                orders = chunk
                    .rest()
                    .iter()
                    .map(|entry| match *entry {
                        0xFF => ORDER_END,
                        0xFE => ORDER_SKIP,
                        entry => entry as u16,
                    })
                    .collect();
            }
            b"PBOD" if pattern_chunks.len() < 256 => pattern_chunks.push(chunk),
            b"SBOD" if sample_chunks.len() < 4000 => sample_chunks.push(chunk),
            _ => {}
        }
    }
    if channels == 0 {
        return Err(LoadError::Invalid("no channel setup"));
    }

    orders.resize(order_count, ORDER_END);
    while orders.last() == Some(&ORDER_END) {
        orders.pop();
    }
    if orders.is_empty() {
        // Nothing to play.
        orders.push(ORDER_END);
    }

    let mut patterns = Vec::with_capacity(pattern_chunks.len());
    for chunk in &pattern_chunks {
        let (rows, events) = read_pattern(*chunk, channels, &paired, &mut headers);
        patterns.push(Pattern { rows, cells: events.into_iter().map(|event| event.to_it(false)).collect() });
    }

    // Sample bodies come in the order of the samples that have a length.
    let blank = || Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
    let mut samples: Vec<Sample> = headers
        .iter()
        .map(|header| Sample { name: header.name.clone(), c5_speed: C5_SPEED, volume: header.volume, ..blank() })
        .collect();
    let mut bodies = sample_chunks.iter();
    for (index, header) in headers.iter().enumerate() {
        if header.length == 0 {
            continue;
        }
        let Some(body) = bodies.next() else { break };
        let length = header.length.min(body.len());
        let sample_data = Pcm::default().decode(body.rest(), length).0;
        if header.needs_copy {
            // The copy a paired channel plays: the same, without the loop.
            if samples.len() < index + SLOTS + 1 {
                samples.resize_with(index + SLOTS + 1, blank);
            }
            samples[index + SLOTS] =
                Sample { name: header.name.clone(), data: sample_data.clone(), c5_speed: C5_SPEED, volume: header.volume, ..blank() };
        }
        let sample = &mut samples[index];
        // The loop ends when the key is released.
        if let Some((start, end)) = header.loop_.and_then(|(start, end)| clip_loop(start, end, length)) {
            sample.sustain = Loop { kind: LoopKind::Forward, start, end };
        }
        sample.data = sample_data;
    }

    let mut module = Module::new(Format::It);
    module.type_name = "okt".to_string();
    module.format_name = "Oktalyzer".to_string();
    module.channels = channels;
    module.channel_settings = settings;
    module.orders = orders;
    module.patterns = patterns;
    module.samples = samples;
    module.initial_speed = speed;
    module.initial_tempo = 125;
    // Slides stop at the edge of the Amiga's range (as near as the player's
    // limits for this family come to it).
    module.amiga_limits = true;
    module.pitch = crate::module::Pitch::ProTracker;
    // Portamentos slide on every tick of a row, the first included.
    module.fast_portamentos = true;
    // A note slide steps on the first tick, and on every tick after only
    // at speed 1 (`D`, `U`; `L` and `H` step once).
    module.note_slides_on_first_tick = true;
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

    /// Five channels (the first hardware channel paired), one looped
    /// sample for both kinds of channel, one two-row pattern.
    fn tiny() -> Vec<u8> {
        let mut file = b"OKTASONG".to_vec();
        file.extend(chunk(b"CMOD", &[0, 1, 0, 0, 0, 0, 0, 0]));
        let mut header = [0u8; 32];
        header[..4].copy_from_slice(b"bass");
        header[20..24].copy_from_slice(&8u32.to_be_bytes());
        header[24..26].copy_from_slice(&1u16.to_be_bytes()); // loop start 2
        header[26..28].copy_from_slice(&2u16.to_be_bytes()); // loop length 4
        header[28..30].copy_from_slice(&40u16.to_be_bytes());
        header[30..32].copy_from_slice(&2u16.to_be_bytes());
        file.extend(chunk(b"SAMP", &header));
        file.extend(chunk(b"SPEE", &[0, 3]));
        file.extend(chunk(b"PLEN", &[0, 2]));
        file.extend(chunk(b"PATT", &[0, 0, 9, 9]));
        let mut body = vec![0, 2];
        let mut cells = [[0u8; 4]; 10];
        cells[0] = [1, 0, 31, 0x20]; // note on the paired channel, volume 32
        cells[2] = [13, 0, 28, 5]; // note on a hardware channel, speed 5
        cells[5 + 3] = [0, 0, 27, 0]; // release
        cells[5 + 4] = [0, 0, 1, 7];
        cells[5 + 2] = [0, 0, 21, 3]; // a note slide down, once
        body.extend(cells.iter().flatten());
        file.extend(chunk(b"PBOD", &body));
        file.extend(chunk(b"SBOD", &[1, 2, 3, 4, 5, 6, 7, 8]));
        file
    }

    #[test]
    fn loads_a_tiny_file() {
        let module = load(&tiny()).unwrap();
        assert_eq!((module.format, module.type_name.as_str()), (Format::It, "okt"));
        assert!(module.fast_portamentos && module.note_slides_on_first_tick);
        assert_eq!(module.channels, 5);
        assert_eq!(module.channel_settings.iter().map(|setting| setting.pan).collect::<Vec<_>>(), [64, 64, 192, 192, 64]);
        assert_eq!(module.orders, [0, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo), (3, 125));
        assert_eq!(module.patterns.len(), 1);
        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 10));

        // The paired channel plays the unlooped copy at full volume, and
        // its volume effect is a channel volume, shared with its partner.
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (49, 37, VolCmd::Volume, 64));
        assert_eq!((cell.effect, cell.param), (13, 0x20));
        assert_eq!((pattern.cells[1].effect, pattern.cells[1].param), (13, 0x20));
        let cell = pattern.cells[2];
        assert_eq!((cell.note, cell.instrument, cell.effect, cell.param), (61, 1, 1, 5));
        assert_eq!(pattern.cells[5 + 3].note, NOTE_OFF);
        assert_eq!((pattern.cells[5 + 4].effect, pattern.cells[5 + 4].param), (6, 7));
        let slide = pattern.cells[5 + 2];
        assert_eq!((slide.effect, slide.param), (crate::module::EFFECT_NOTE_SLIDE_DOWN, 0x53));

        assert_eq!(module.samples.len(), 37);
        let sample = &module.samples[0];
        assert_eq!((sample.name.as_str(), sample.volume, sample.c5_speed), ("bass", 40, C5_SPEED));
        assert_eq!(sample.data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        assert_eq!(sample.sustain, Loop { kind: LoopKind::Forward, start: 2, end: 6 });
        let copy = &module.samples[36];
        assert_eq!(copy.data, sample.data);
        assert!(!copy.sustain.is_active() && !copy.loop_.is_active());
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny();
        // Cut inside the sample body: the sample is shorter.
        let module = load(&file[..file.len() - 6]).unwrap();
        assert_eq!(module.samples[0].data.len(), 2);
        assert!(!module.samples[0].sustain.is_active());
        // Cut at every length: never a panic, and never a wrong shape.
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert_eq!(module.channel_settings.len(), module.channels);
                for pattern in &module.patterns {
                    assert_eq!(pattern.cells.len(), pattern.rows * module.channels);
                }
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"OKTASONG").unwrap_err(), LoadError::Invalid("no channel setup"));
        assert!(load(b"OKTASONGCMOD\xFF\xFF\xFF\xFF\0\0").is_err());
    }
}
