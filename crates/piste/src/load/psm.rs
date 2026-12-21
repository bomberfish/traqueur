//! Epic MegaGames MASI modules (`.psm`), in both of its unrelated versions.
//!
//! # The new format (`PSM `)
//!
//! Used by Epic Pinball, Jazz Jackrabbit, One Must Fall and others: a
//! twelve-byte header (`PSM `, a size, `FILE`) and chunks named by four
//! letters: `TITL`, `SDFT` (which must say `MAINSONG`), one `SONG` per
//! subsong with chunks of its own (`OPLH` holds a little playlist program:
//! orders, restart position, speed, tempo, channel panning and volume),
//! one `PBOD` per pattern and one `DSMP` per sample (8-bit delta PCM). The
//! game Sinaria uses a variant with other sample headers, pattern names
//! and effect scaling, recognised by its `PATT` pattern names.
//!
//! The data model has one order list, so the subsongs are laid end to end
//! in it with an end marker (`---`) between them: the first one plays, as
//! in libopenmpt, and the others are there to be seen and sought to. Only
//! the first subsong's speed, tempo, restart position and channel settings
//! are used. As in libopenmpt each subsong gets a first pattern of its own
//! (a copy, if another order plays the same one), and if the subsongs pan
//! their channels differently, each one's panning is written into it.
//!
//! # The old format (`PSM\xFE`, "PSM16")
//!
//! Used by Silverball and the early Epic Pinball: a fixed header with
//! offsets to the order list, panning table, sample headers and patterns.
//!
//! # Both
//!
//! Effects are translated to Scream Tracker's as libopenmpt does. The
//! module plays by Scream Tracker 3's rules if it has at most 16 channels
//! and by Impulse Tracker's otherwise, which is how libopenmpt picks its
//! playback behaviour for these files. Notes the formats cannot hold are
//! dropped. A pattern the file leaves out is a one-row placeholder that
//! the order list skips.

use crate::load::chunk::{self, Data, PadBudget};
use crate::load::fxconv::{Cmd, Fx, pattern_from, to_vol_command};
use crate::load::reader::{LoadError, Pcm, Result};
use crate::module::{ChannelSetting, Format, Module, NOTE_CUT, NOTE_FADE, ORDER_END, ORDER_SKIP, Pattern, Sample, VolCmd};

const MAX_CHANNELS: usize = 192;
const MAX_SAMPLES: usize = 4000;
const MAX_PATTERNS: usize = 4000;
const MAX_ROWS: usize = 4096;
/// Cells over all patterns; beyond it further patterns are left out, so a
/// small file cannot ask for gigabytes.
const MAX_TOTAL_CELLS: usize = 8 << 20;
const SAMPLE_HEADER_SIZE: usize = 96;

/// Loads either kind of MASI module.
pub fn load(data: &[u8]) -> Result<Module> {
    if data.len() >= 4 && &data[..4] == b"PSM\xFE" {
        return load_old(data);
    }
    if data.len() >= 12 && &data[..4] == b"PSM " && &data[8..12] == b"FILE" {
        return load_new(data);
    }
    Err(LoadError::NotThisFormat)
}

/// Which tracker's rules a MASI module plays by.
fn family(channels: usize) -> Format {
    if channels > 16 { Format::It } else { Format::S3m }
}

/// A pattern still in libopenmpt's terms.
struct Grid {
    rows: usize,
    cmds: Vec<Cmd>,
}

/// Keeps a note only if the model can hold it.
fn checked_note(note: u8) -> u8 {
    match note {
        1..=120 | NOTE_FADE..=u8::MAX => note,
        _ => 0,
    }
}

fn blank_sample() -> Sample {
    Sample { c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() }
}

// ---- the new format --------------------------------------------------------------------------

type Chunks<'a> = Vec<([u8; 4], &'a [u8])>;

fn read_chunks<'a>(mut data: Data<'a>) -> Chunks<'a> {
    let mut chunks = Vec::new();
    while data.can_read(8) {
        let id = [data.u8(), data.u8(), data.u8(), data.u8()];
        let length = data.u32le() as usize;
        chunks.push((id, data.take(length)));
    }
    chunks
}

/// One subsong's settings, as its `OPLH` and `PPAN` chunks leave them.
#[derive(Clone)]
struct Subsong {
    orders: Vec<u16>,
    restart: usize,
    speed: u32,
    tempo: u32,
    panning: Vec<u8>,
    volume: Vec<u8>,
    surround: Vec<bool>,
}

impl Subsong {
    fn new(channels: usize) -> Subsong {
        Subsong {
            orders: Vec::new(),
            restart: 0,
            speed: 6,
            tempo: 125,
            panning: vec![128; channels],
            volume: vec![64; channels],
            surround: vec![false; channels],
        }
    }

    /// Applies a panning entry: `kind` 0 sets the position (if one is
    /// given), 2 is surround, 4 the centre. Returns whether the channel is
    /// then panned differently than in the subsong before, which libopenmpt
    /// checks at every entry rather than once at the end.
    fn set_panning(&mut self, channel: usize, kind: u8, pan: Option<u8>, previous: Option<&Subsong>) -> bool {
        if channel >= self.panning.len() {
            return false;
        }
        match kind {
            0 => {
                if let Some(pan) = pan {
                    self.panning[channel] = pan ^ 128;
                }
                self.surround[channel] = false;
            }
            2 => {
                self.panning[channel] = 128;
                self.surround[channel] = true;
            }
            4 => {
                self.panning[channel] = 128;
                self.surround[channel] = false;
            }
            _ => {}
        }
        previous.is_some_and(|previous| {
            previous.panning[channel] != self.panning[channel] || previous.surround[channel] != self.surround[channel]
        })
    }
}

/// Reads a pattern name such as `P0  ` or `P13 `, or Sinaria's `PATT0   `,
/// and returns its number. Seeing the latter sets `sinaria`.
fn pattern_index(data: &mut Data, sinaria: &mut bool) -> usize {
    let mut name = data.take(4);
    if name.is_empty() {
        return 0;
    }
    let mut offset = 1;
    if name == b"PATT" {
        name = data.take(4);
        *sinaria = true;
        offset = 0;
    }
    // A decimal number, as a C++ stream would read it.
    let text: Vec<u8> = name.iter().skip(offset).copied().skip_while(|byte| *byte == b' ' || *byte == 0).collect();
    let mut value: usize = 0;
    for digit in text.iter().take_while(|byte| byte.is_ascii_digit()) {
        value = value * 10 + (digit - b'0') as usize;
    }
    value
}

/// Runs a subsong's `OPLH` playlist program. Returns whether it pans a
/// channel differently than the subsong before.
fn read_playlist(mut data: Data, song: &mut Subsong, previous: Option<&Subsong>, sinaria: &mut bool) -> Result<bool> {
    let mut differs = false;
    if data.len() < 9 {
        return Ok(differs);
    }
    data.skip(2);
    let mut item = 0usize;
    let mut first_order_item = None;
    while data.can_read(1) {
        match data.u8() {
            0x00 => break,
            // Play a pattern.
            0x01 => {
                let order = match pattern_index(&mut data, sinaria) {
                    0xFF => ORDER_END,
                    0xFE => ORDER_SKIP,
                    pattern => pattern.min(ORDER_SKIP as usize - 1) as u16,
                };
                song.orders.push(order);
                first_order_item.get_or_insert(item);
            }
            // Play a range of rows: not supported by anything.
            0x02 => data.skip(4),
            // Jump: the restart position, counted in playlist items.
            opcode @ (0x03 | 0x04) => {
                let target = data.u16le() as usize;
                if let Some(first) = first_order_item
                    && target >= first
                {
                    song.restart = target - first;
                }
                if opcode == 0x03 {
                    data.skip(1);
                }
            }
            // Channel type without a position.
            0x05 => {
                let pair = data.exact(2).unwrap_or(&[0, 0]);
                differs |= song.set_panning(pair[0] as usize, pair[1], None, previous);
            }
            // Transpose, which MASI ignores.
            0x06 => data.skip(1),
            0x07 => song.speed = data.u8() as u32,
            0x08 => song.tempo = data.u8() as u32,
            // The sample map, which is always the identity.
            0x0C => {
                if data.exact(6) != Some(&[0x00, 0xFF, 0x00, 0x00, 0x01, 0x00]) {
                    return Err(LoadError::Unsupported("PSM sample map"));
                }
            }
            0x0D => {
                let entry = data.exact(3).unwrap_or(&[0, 0, 0]);
                differs |= song.set_panning(entry[0] as usize, entry[2], Some(entry[1]), previous);
            }
            0x0E => {
                let pair = data.exact(2).unwrap_or(&[0, 0]);
                if let Some(volume) = song.volume.get_mut(pair[0] as usize) {
                    *volume = pair[1] / 4 + 1;
                }
            }
            _ => return Err(LoadError::Invalid("unknown PSM playlist item")),
        }
        item += 1;
    }
    Ok(differs)
}

fn load_new(data: &[u8]) -> Result<Module> {
    let chunks = read_chunks(Data::new(&data[12..]));
    let find = |id: &[u8; 4]| chunks.iter().find(|(name, _)| name == id).map(|(_, body)| *body);
    match find(b"SDFT") {
        Some(body) if body.starts_with(b"MAINSONG") => {}
        _ => return Err(LoadError::Invalid("PSM file without a song")),
    }

    let song_chunks: Vec<&[u8]> = chunks.iter().filter(|(name, _)| name == b"SONG").map(|(_, body)| *body).collect();
    let mut channels = 0;
    for body in &song_chunks {
        if body.len() < 11 {
            return Err(LoadError::Truncated);
        }
        if body[9] != 0x01 {
            return Err(LoadError::Unsupported("compressed PSM song"));
        }
        channels = channels.max((body[10] as usize).min(MAX_CHANNELS));
    }
    if channels == 0 {
        return Err(LoadError::Invalid("PSM file without channels"));
    }

    // Subsongs. One without orders leaves its settings to the next.
    let mut sinaria = false;
    let mut subsongs: Vec<Subsong> = Vec::new();
    let mut panning_differs = false;
    let mut carried: Option<Subsong> = None;
    for body in &song_chunks {
        let mut song = Subsong::new(channels);
        if let Some(previous) = carried.take() {
            (song.speed, song.tempo, song.restart) = (previous.speed, previous.tempo, previous.restart);
        }
        for (id, sub) in read_chunks(Data::new(&body[11..])) {
            match &id {
                b"OPLH" => panning_differs |= read_playlist(Data::new(sub), &mut song, subsongs.last(), &mut sinaria)?,
                b"PPAN" => {
                    let mut sub = Data::new(sub);
                    for channel in 0..channels {
                        let Some(pair) = sub.exact(2) else { break };
                        panning_differs |= song.set_panning(channel, pair[0], Some(pair[1]), subsongs.last());
                    }
                }
                _ => {}
            }
        }
        if song.orders.is_empty() {
            carried = Some(song);
            continue;
        }
        subsongs.push(song);
    }
    let Some(first) = subsongs.first() else { return Err(LoadError::Invalid("PSM file without orders")) };

    let format = family(channels);
    let mut module = Module::new(format);
    module.type_name = "psm".to_string();
    module.format_name =
        if sinaria { "Epic MegaGames MASI (New Version / Sinaria)" } else { "Epic MegaGames MASI (New Version)" }.to_string();
    module.title = find(b"TITL").map(chunk::padded_text).unwrap_or_default();
    module.channels = channels;
    module.old_effects = true;
    module.compatible_gxx = true;
    module.initial_speed = if first.speed == 0 { 6 } else { first.speed };
    module.initial_tempo = if first.tempo == 0 { 125 } else { first.tempo };
    module.restart = first.restart;
    module.channel_settings = (0..channels)
        .map(|channel| ChannelSetting {
            pan: first.panning[channel],
            volume: first.volume[channel],
            surround: first.surround[channel],
            ..ChannelSetting::default()
        })
        .collect();

    // Samples.
    let mut budget = PadBudget::new();
    for (_, body) in chunks.iter().filter(|(name, _)| name == b"DSMP") {
        let mut body = Data::new(body);
        let Some(header) = body.exact(SAMPLE_HEADER_SIZE) else { continue };
        let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let u32_at = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        // Sinaria's sample names are four bytes further in.
        let shift = if sinaria { 4 } else { 0 };
        let number = u16_at(52 + shift).wrapping_add(1) as usize;
        if number == 0 || number >= MAX_SAMPLES {
            continue;
        }
        let length = u32_at(54 + shift);
        let loop_start = u32_at(58 + shift);
        let (loop_end, volume, c5_speed) = if sinaria {
            (u32_at(66), header[73], u16_at(78) as u32)
        } else {
            // The end is inclusive, and zero means none.
            let end = u32_at(62);
            (if end != 0 { end.saturating_add(1) } else { 0 }, header[68], u32_at(73))
        };
        if module.samples.len() < number {
            module.samples.resize(number, blank_sample());
        }
        let mut sample = blank_sample();
        sample.name = Data::new(&header[13 + shift..46 + shift]).text(33);
        sample.filename = Data::new(&header[1..9]).text(8);
        sample.c5_speed = c5_speed;
        sample.volume = ((volume as u16 + 1) / 2).min(64) as u8;
        let pcm = Pcm { delta: true, ..Pcm::default() };
        sample.data = chunk::read_pcm(&mut body, pcm, length as usize, &mut budget).0;
        let loop_end = loop_end.min(length);
        sample.loop_ = chunk::sample_loop(header[0] & 0x80 != 0, false, loop_start.min(loop_end), loop_end, sample.data.len());
        module.samples[number - 1] = sample;
    }

    // Patterns.
    let pattern_chunks: Vec<&[u8]> = chunks.iter().filter(|(name, _)| name == b"PBOD").map(|(_, body)| *body).collect();
    let mut grids: Vec<Option<Grid>> = Vec::new();
    grids.resize_with(pattern_chunks.len().min(MAX_PATTERNS), || None);
    let mut total_cells = 0usize;
    for body in pattern_chunks {
        let mut body = Data::new(body);
        if body.len() < 8 || body.u32le() as usize != body.len() {
            continue;
        }
        let index = pattern_index(&mut body, &mut sinaria);
        let rows = body.u16le() as usize;
        if rows == 0 || rows > MAX_ROWS || index >= MAX_PATTERNS || matches!(grids.get(index), Some(Some(_))) {
            continue;
        }
        total_cells += rows * channels;
        if total_cells > MAX_TOTAL_CELLS {
            module.warnings.push("Too much pattern data; some patterns were left out.".to_string());
            break;
        }
        let mut cmds = vec![Cmd::default(); rows * channels];
        for row in cmds.chunks_exact_mut(channels) {
            let size = body.u16le() as usize;
            if size <= 2 {
                continue;
            }
            read_row(body.sub(size - 2), row, sinaria);
        }
        if grids.len() <= index {
            grids.resize_with(index + 1, || None);
        }
        grids[index] = Some(Grid { rows, cmds });
    }

    // The order list: every subsong in turn, with end markers between.
    let mut starts = Vec::new();
    for song in &subsongs {
        if !module.orders.is_empty() {
            module.orders.push(ORDER_END);
        }
        starts.push(module.orders.len());
        module.orders.extend_from_slice(&song.orders);
    }
    if subsongs.len() > 1 {
        module.warnings.push(format!("{} subsongs; the first one plays.", subsongs.len()));
        for (song, start) in subsongs.iter().zip(&starts) {
            write_panning(&mut module.orders, *start, song, &mut grids, channels, panning_differs);
        }
    }

    let keep = grids.len();
    let slots = grids.into_iter().map(|grid| grid.map(|grid| pattern_from(&grid.cmds, grid.rows, format))).collect();
    chunk::store_patterns(&mut module, slots, keep);
    Ok(module)
}

/// Unpacks one row of a new-format pattern.
fn read_row(mut data: Data, row: &mut [Cmd], sinaria: bool) {
    while data.can_read(3) {
        let (flags, channel) = (data.u8(), data.u8());
        let cmd = &mut row[(channel as usize).min(row.len() - 1)];
        if flags & 0x80 != 0 {
            let note = data.u8();
            cmd.note = checked_note(if sinaria {
                if note < 85 { note + 36 } else { note }
            } else if note == 0xFF {
                // In a few files, though MASI does not know it.
                NOTE_CUT
            } else if note < 129 {
                (note & 0x0F) + 12 * (note >> 4) + 13
            } else {
                note
            });
        }
        if flags & 0x40 != 0 {
            cmd.instrument = data.u8().wrapping_add(1);
        }
        if flags & 0x20 != 0 {
            cmd.set_vol(VolCmd::Volume, (data.u8().min(127) + 1) / 2);
        }
        if flags & 0x10 != 0 {
            let (command, param) = (data.u8(), data.u8());
            let porta = |param: u8| {
                if sinaria {
                    param
                } else if param < 4 {
                    param | 0xF0
                } else {
                    param >> 2
                }
            };
            let (fx, param) = match command {
                // Volume slides: fine up, up, fine down, down.
                0x01 => (Fx::VolumeSlide, if sinaria { (param << 4) | 0x0F } else { ((param & 0x1E) << 3) | 0x0F }),
                0x02 => (Fx::VolumeSlide, 0xF0 & if sinaria { param << 4 } else { param << 3 }),
                0x03 => (Fx::VolumeSlide, if sinaria { param | 0xF0 } else { 0xF0 | (param >> 1) }),
                0x04 => (
                    Fx::VolumeSlide,
                    if sinaria {
                        param & 0x0F
                    } else if param < 2 {
                        param | 0xF0
                    } else {
                        (param >> 1) & 0x0F
                    },
                ),
                // Portamento: fine up, up, fine down, down, to note.
                0x0B => (Fx::PortaUp, 0xF0 | porta(param)),
                0x0C => (Fx::PortaUp, porta(param)),
                0x0D => (Fx::PortaDown, 0xF0 | porta(param)),
                0x0E => (Fx::PortaDown, porta(param)),
                0x0F => (Fx::TonePorta, if sinaria { param } else { param >> 2 }),
                0x11 => (Fx::S3mCmdEx, 0x10 | (param & 0x01)),
                0x10 => (Fx::TonePortaVol, param & 0xF0),
                0x12 => (Fx::TonePortaVol, (param >> 4) & 0x0F),
                0x13 => (Fx::S3mCmdEx, param),
                0x15 => (Fx::Vibrato, param),
                0x16 => (Fx::S3mCmdEx, 0x30 | (param & 0x0F)),
                0x17 => (Fx::VibratoVol, 0xF0 | param),
                0x18 => (Fx::VibratoVol, param),
                0x1F => (Fx::Tremolo, param),
                0x20 => (Fx::S3mCmdEx, 0x40 | (param & 0x0F)),
                // A three-byte offset, of which the middle byte is used.
                0x29 => {
                    let middle = data.exact(2).map_or(0, |bytes| bytes[0]);
                    (Fx::Offset, middle)
                }
                0x2A => (Fx::Retrig, param),
                0x2B => (Fx::S3mCmdEx, 0xC0 | (param & 0x0F)),
                0x2C => (Fx::S3mCmdEx, 0xD0 | (param & 0x0F)),
                0x33 => {
                    data.skip(1);
                    (Fx::PositionJump, param / 2)
                }
                // MASI ignores the row it is given.
                0x34 => (Fx::PatternBreak, 0),
                0x35 => (Fx::S3mCmdEx, 0xB0 | (param & 0x0F)),
                0x36 => (Fx::S3mCmdEx, 0xE0 | (param & 0x0F)),
                0x3D => (Fx::Speed, param),
                0x3E => (Fx::Tempo, param),
                0x47 => (Fx::Arpeggio, param),
                0x48 => (Fx::S3mCmdEx, 0x20 | (param & 0x0F)),
                0x49 => (Fx::S3mCmdEx, 0x80 | (param & 0x0F)),
                _ => (Fx::None, param),
            };
            cmd.set_fx(fx, param);
        }
    }
}

/// Gives a subsong a first pattern of its own (a copy, if any other order
/// plays the same one) and, if `write` is set, writes the subsong's channel
/// panning into it. libopenmpt makes the copy even when there is nothing to
/// write.
fn write_panning(
    orders: &mut [u16],
    start: usize,
    song: &Subsong,
    grids: &mut Vec<Option<Grid>>,
    channels: usize,
    write: bool,
) {
    let valid = |grids: &[Option<Grid>], order: u16| matches!(grids.get(order as usize), Some(Some(_)));
    let Some(at) = (start..start + song.orders.len()).find(|at| valid(grids, orders[*at])) else { return };
    let mut pattern = orders[at] as usize;
    let shared = orders.iter().enumerate().any(|(other, order)| other != at && *order as usize == pattern);
    debug_assert!(orders[at] < ORDER_SKIP);
    if shared && let Some(Some(grid)) = grids.get(pattern) {
        let copy = Grid { rows: grid.rows, cmds: grid.cmds.clone() };
        // Into the first free slot, else at the end.
        match grids.iter().position(|slot| slot.is_none()) {
            Some(free) => {
                grids[free] = Some(copy);
                pattern = free;
            }
            None if grids.len() < MAX_PATTERNS => {
                grids.push(Some(copy));
                pattern = grids.len() - 1;
            }
            None => {}
        }
        orders[at] = pattern as u16;
    }
    if !write {
        return;
    }
    let Some(Some(grid)) = grids.get_mut(pattern) else { return };
    for channel in 0..channels {
        let (fx, param) = if song.surround[channel] { (Fx::S3mCmdEx, 0x91) } else { (Fx::Panning8, song.panning[channel]) };
        write_effect(grid, channels, channel, fx, param);
    }
}

/// Puts an effect on a channel in the first row that has room for it, as
/// libopenmpt's `WriteEffect` does: in the effect column, else (if it can
/// be one) as a volume-column command, which it then stays for the rows
/// after. Nothing is written if the row already has the effect.
fn write_effect(grid: &mut Grid, channels: usize, channel: usize, mut fx: Fx, mut param: u8) {
    let (mut in_volume, mut vol_cmd, mut vol) = (false, 0u8, 0u8);
    let mut retry = true;
    let mut row = 0;
    while row < grid.rows {
        let cmd = &mut grid.cmds[row * channels + channel];
        if in_volume {
            if cmd.vol_cmd == vol_cmd {
                return;
            }
            if cmd.vol_cmd == 0 {
                (cmd.vol_cmd, cmd.vol) = (vol_cmd, vol);
                return;
            }
        } else {
            if cmd.fx == fx {
                return;
            }
            if cmd.fx == Fx::None {
                cmd.set_fx(fx, param);
                return;
            }
        }
        if retry {
            // Make room by moving a volume or panning to the volume column.
            if !in_volume && matches!(cmd.fx, Fx::Volume | Fx::Panning8) {
                if cmd.fx == Fx::Volume {
                    cmd.set_vol(VolCmd::Volume, cmd.param);
                } else {
                    cmd.set_vol(VolCmd::Panning, ((cmd.param as u16 + 2) / 4) as u8);
                }
                cmd.set_fx(fx, param);
                return;
            }
            // Try the other column, in this row first.
            let other = if in_volume {
                match vol_cmd {
                    1 => Some((Fx::Volume, vol)),
                    2 => Some((Fx::Panning8, vol.saturating_mul(4))),
                    _ => None,
                }
            } else {
                None
            };
            if let Some((other_fx, other_param)) = other {
                (fx, param, in_volume, retry) = (other_fx, other_param, false, false);
                continue;
            }
            if !in_volume && let Some((cmd, value)) = to_vol_command(fx, param, true) {
                (vol_cmd, vol, in_volume, retry) = (cmd, value, true, false);
                continue;
            }
        }
        row += 1;
        retry = true;
    }
}

// ---- the old format --------------------------------------------------------------------------

const OLD_HEADER_SIZE: usize = 146;
const OLD_SAMPLE_HEADER_SIZE: usize = 64;

/// A cursor on the block at `offset`, if its four-letter tag is in front
/// of it.
fn tagged<'a>(data: &'a [u8], offset: u32, tag: &[u8; 4]) -> Option<Data<'a>> {
    let offset = offset as usize;
    if offset <= 4 || data.get(offset - 4..offset)? != tag {
        return None;
    }
    let mut block = Data::new(data);
    block.seek(offset);
    Some(block)
}

fn load_old(data: &[u8]) -> Result<Module> {
    let Some(header) = data.get(..OLD_HEADER_SIZE) else { return Err(LoadError::NotThisFormat) };
    let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
    let (song_type, format_version, pattern_version) = (header[64], header[65], header[66]);
    let (speed, tempo, master_volume) = (header[67], header[68], header[69]);
    let order_count = u16_at(72) as usize;
    let pattern_count = u16_at(74) as usize;
    let sample_count = u16_at(76) as usize;
    let (channels_play, channels_real) = (u16_at(78) as usize, u16_at(80) as usize);
    if header[63] != 0x1A
        || (format_version != 0x10 && format_version != 0x01)
        || pattern_version != 0
        || song_type & 3 != 0
        || channels_play > 32
        || channels_real > 32
        || channels_play.max(channels_real) == 0
    {
        return Err(LoadError::NotThisFormat);
    }
    let channels = channels_play.max(channels_real);
    let (order_offset, pan_offset, pattern_offset) = (u32_at(82), u32_at(86), u32_at(90));
    let (sample_offset, comment_offset) = (u32_at(94), u32_at(98));

    let format = family(channels);
    let mut module = Module::new(format);
    module.type_name = "psm".to_string();
    module.format_name = "Epic MegaGames MASI (Old Version)".to_string();
    module.title = chunk::padded_text(&header[4..63]);
    module.channels = channels;
    module.channel_settings = vec![ChannelSetting::default(); channels];
    // Usually sensible, except when it is 255.
    module.mix_volume = if master_volume == 255 { 48 } else { master_volume.min(128) };
    module.initial_speed = if speed == 0 { 6 } else { speed as u32 };
    module.initial_tempo = if tempo == 0 { 125 } else { tempo as u32 };

    if let Some(mut block) = tagged(data, order_offset, b"PORD")
        && let Some(orders) = block.exact(order_count)
    {
        module.orders = orders.iter().map(|order| *order as u16).collect();
    }
    if let Some(mut block) = tagged(data, pan_offset, b"PPAN") {
        for setting in module.channel_settings.iter_mut() {
            // 15 is the left and 0 the right.
            let position = 15 - (block.u8() & 0x0F) as u32;
            setting.pan = ((position * 256 + 8) / 15).min(255) as u8;
        }
    }

    if let Some(mut block) = tagged(data, sample_offset, b"PSAH") {
        let mut headers = block.sub(sample_count.saturating_mul(OLD_SAMPLE_HEADER_SIZE));
        let mut budget = PadBudget::new();
        while let Some(header) = headers.exact(OLD_SAMPLE_HEADER_SIZE) {
            let u32_at = |at: usize| u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
            let number = u16::from_le_bytes([header[45], header[46]]) as usize;
            // Of several headers for one sample the first with data wins.
            if number == 0 || number >= MAX_SAMPLES || module.samples.get(number - 1).is_some_and(|s| !s.data.is_empty()) {
                continue;
            }
            if module.samples.len() < number {
                module.samples.resize(number, blank_sample());
            }
            let flags = header[47];
            let bits16 = flags & 0x04 != 0;
            let length = u32_at(48) as usize / if bits16 { 2 } else { 1 };
            let c2_speed = u16::from_le_bytes([header[62], header[63]]) as f64;
            // Finetune (low nibble) and transpose (high nibble, 7 is none)
            // apply on top of the stored rate.
            let shift = ((header[60] ^ 0x08) as i32 - 0x78) as f64 / (12.0 * 16.0);

            let mut sample = blank_sample();
            sample.filename = Data::new(&header[..13]).text(13);
            sample.name = Data::new(&header[13..37]).text(24);
            sample.c5_speed = (c2_speed * 2f64.powf(shift)).round() as u32;
            sample.volume = header[61].min(64);
            let unsigned = flags & 0x08 != 0;
            let pcm = Pcm { bits16, unsigned, delta: !unsigned && (flags & 0x10 != 0 || flags & 0x7F == 0), ..Pcm::default() };
            let stored = data.get(u32_at(37) as usize..).unwrap_or(&[]);
            sample.data = chunk::decode_pcm(pcm, stored, length, &mut budget).0;
            sample.loop_ = chunk::sample_loop(flags & 0x80 != 0, flags & 0x20 != 0, u32_at(52), u32_at(56), sample.data.len());
            module.samples[number - 1] = sample;
        }
    }

    let mut slots: Vec<Option<Pattern>> = vec![None; pattern_count];
    if let Some(mut block) = tagged(data, pattern_offset, b"PPAT") {
        for slot in slots.iter_mut() {
            let Some(head) = block.exact(4) else { break };
            let size = u16::from_le_bytes([head[0], head[1]]) as usize;
            let rows = head[2] as usize;
            if size < 4 {
                continue;
            }
            // Patterns are padded to sixteen bytes.
            let body = block.sub(((size + 15) & !15) - 4);
            if rows == 0 {
                continue;
            }
            let mut cmds = vec![Cmd::default(); rows * channels];
            read_old_pattern(body, rows, channels, &mut cmds);
            *slot = Some(pattern_from(&cmds, rows, format));
        }
    }
    chunk::store_patterns(&mut module, slots, pattern_count);

    if comment_offset != 0 {
        let mut block = Data::new(data);
        block.seek(comment_offset as usize);
        let length = block.u16le() as usize;
        module.message = chunk::message_auto(block.take(length));
    }
    Ok(module)
}

fn read_old_pattern(mut data: Data, rows: usize, channels: usize, cmds: &mut [Cmd]) {
    let mut row = 0;
    while data.can_read(1) && row < rows {
        let flags = data.u8();
        if flags == 0 {
            row += 1;
            continue;
        }
        let cmd = &mut cmds[row * channels + ((flags & 0x1F) as usize).min(channels - 1)];
        if flags & 0x80 != 0 {
            let pair = data.exact(2).unwrap_or(&[0, 0]);
            cmd.note = checked_note(pair[0].wrapping_add(36));
            cmd.instrument = pair[1];
        }
        if flags & 0x40 != 0 {
            cmd.set_vol(VolCmd::Volume, data.u8().min(64));
        }
        if flags & 0x20 != 0 {
            let pair = data.exact(2).unwrap_or(&[0, 0]);
            let (command, param) = (pair[0], pair[1]);
            let (fx, param) = match command {
                // Volume slides: fine up, up, fine down, down.
                0x01 => (Fx::VolumeSlide, (param << 4) | 0x0F),
                0x02 => (Fx::VolumeSlide, param << 4),
                0x03 => (Fx::VolumeSlide, 0xF0 | param),
                0x04 => (Fx::VolumeSlide, param & 0x0F),
                // Portamento: fine up, up, fine down, down, to note.
                0x0A => (Fx::PortaUp, 0xF0 | param),
                0x0B => (Fx::PortaUp, param),
                0x0C => (Fx::PortaDown, 0xF0 | param),
                0x0D => (Fx::PortaDown, param),
                0x0E => (Fx::TonePorta, param),
                0x0F => (Fx::S3mCmdEx, 0x10 | (param & 0x0F)),
                0x10 => (Fx::TonePortaVol, param << 4),
                0x11 => (Fx::TonePortaVol, param & 0x0F),
                0x14 => (Fx::Vibrato, param),
                0x15 => (Fx::S3mCmdEx, 0x30 | (param & 0x0F)),
                0x16 => (Fx::VibratoVol, param << 4),
                0x17 => (Fx::VibratoVol, param & 0x0F),
                0x1E => (Fx::Tremolo, param),
                0x1F => (Fx::S3mCmdEx, 0x40 | (param & 0x0F)),
                // A three-byte offset, of which the middle byte is used.
                0x28 => (Fx::Offset, data.exact(2).map_or(0, |bytes| bytes[0])),
                0x29 => (Fx::Retrig, param & 0x0F),
                0x2A => (Fx::S3mCmdEx, 0xC0 | param),
                0x2B => (Fx::S3mCmdEx, 0xD0 | (param & 0x0F)),
                0x32 => (Fx::PositionJump, param),
                0x33 => (Fx::PatternBreak, param),
                0x34 => (Fx::S3mCmdEx, 0xB0 | (param & 0x0F)),
                0x35 => (Fx::S3mCmdEx, 0xE0 | (param & 0x0F)),
                0x3C => (Fx::Speed, param),
                0x3D => (Fx::Tempo, param),
                0x46 => (Fx::Arpeggio, param),
                0x47 => (Fx::S3mCmdEx, 0x20 | (param & 0x0F)),
                0x48 => (Fx::S3mCmdEx, 0x80 | (param & 0x0F)),
                _ => (Fx::None, param),
            };
            cmd.set_fx(fx, param);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind};

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    /// A `SONG` chunk playing `patterns`, with the given first-channel
    /// panning.
    fn song(patterns: &[&[u8; 4]], pan: u8) -> Vec<u8> {
        let mut playlist = vec![0u8, 0];
        playlist.extend_from_slice(&[0x07, 4, 0x08, 150]);
        playlist.extend_from_slice(&[0x0D, 0, pan, 0]);
        playlist.extend_from_slice(&[0x0E, 1, 127]);
        for pattern in patterns {
            playlist.push(0x01);
            playlist.extend_from_slice(*pattern);
        }
        playlist.extend_from_slice(&[0x04, 5, 0, 0x00]);
        let mut body = b"MAINSONG \x01\x02".to_vec();
        body.extend(chunk(b"OPLH", &playlist));
        chunk(b"SONG", &body)
    }

    fn pattern(name: &[u8; 4], rows: &[&[u8]]) -> Vec<u8> {
        let mut body = name.to_vec();
        body.extend_from_slice(&(rows.len() as u16).to_le_bytes());
        for row in rows {
            body.extend_from_slice(&(row.len() as u16 + 2).to_le_bytes());
            body.extend_from_slice(row);
        }
        let mut sized = (body.len() as u32 + 4).to_le_bytes().to_vec();
        sized.extend(body);
        chunk(b"PBOD", &sized)
    }

    fn sample(number: u16, data: &[u8]) -> Vec<u8> {
        let mut header = vec![0u8; SAMPLE_HEADER_SIZE];
        header[0] = 0x80;
        header[13..17].copy_from_slice(b"Bass");
        header[52..54].copy_from_slice(&number.to_le_bytes());
        header[54..58].copy_from_slice(&(data.len() as u32).to_le_bytes());
        header[58..62].copy_from_slice(&1u32.to_le_bytes());
        header[62..66].copy_from_slice(&2u32.to_le_bytes());
        header[68] = 127;
        header[73..77].copy_from_slice(&11025u32.to_le_bytes());
        header.extend_from_slice(data);
        chunk(b"DSMP", &header)
    }

    fn new_file(songs: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(chunk(b"TITL", b"Tiny song  "));
        body.extend(chunk(b"SDFT", b"MAINSONG"));
        for song in songs {
            body.extend_from_slice(song);
        }
        // Row 0: note, instrument, volume and effect on channel 0; row 1: a
        // fine portamento on channel 1.
        body.extend(pattern(b"P0  ", &[&[0xF0, 0, 0x40, 2, 127, 0x3D, 3], &[0x10, 1, 0x0B, 2]]));
        body.extend(pattern(b"P1  ", &[&[0x80, 1, 0xFF]]));
        body.extend(sample(2, &[1, 1, 1, 0xFD]));
        let mut file = b"PSM ".to_vec();
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(b"FILE");
        file.extend(body);
        file
    }

    #[test]
    fn loads_a_new_format_module() {
        let module = load(&new_file(&[song(&[b"P0  ", b"P1  ", b"P0  "], 0x80)])).unwrap();
        assert_eq!(module.format, Format::S3m);
        assert_eq!(module.type_name, "psm");
        assert_eq!(module.format_name, "Epic MegaGames MASI (New Version)");
        assert_eq!(module.title, "Tiny song");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![0, 1, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo, module.restart), (4, 150, 1));
        assert_eq!(module.channel_settings[0].pan, 0);
        assert_eq!(module.channel_settings[1].volume, 32);

        assert_eq!(module.samples.len(), 3);
        let bass = &module.samples[2];
        assert_eq!(bass.name, "Bass");
        assert_eq!(bass.data, vec![0x100, 0x200, 0x300, 0]);
        assert_eq!(bass.loop_, Loop { kind: LoopKind::Forward, start: 1, end: 3 });
        assert_eq!((bass.c5_speed, bass.volume), (11025, 64));

        assert_eq!(module.patterns.len(), 2);
        let first = &module.patterns[0];
        assert_eq!((first.rows, first.cells.len()), (2, 4));
        let cell = first.cells[0];
        // 0x40 is octave 4, note 0.
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 3, VolCmd::Volume, 64));
        assert_eq!((cell.effect, cell.param), (1, 3));
        let cell = first.cells[3];
        assert_eq!((cell.effect, cell.param), (6, 0xF2));
        assert_eq!(module.patterns[1].cells[1].note, NOTE_CUT);
    }

    #[test]
    fn subsongs_are_joined() {
        let songs = [song(&[b"P0  ", b"P1  "], 0x80), song(&[b"P0  "], 0x40)];
        let module = load(&new_file(&songs)).unwrap();
        // Each subsong gets a first pattern of its own, and as they pan
        // differently, its panning is written there. Both start with
        // pattern 0: the first gets a copy, the second keeps the original.
        assert_eq!(module.orders, vec![2, 1, ORDER_END, 0]);
        assert_eq!(module.patterns.len(), 3);
        assert_eq!(module.warnings.len(), 1);
        let copy = &module.patterns[2];
        // Channel 1 is free in row 0.
        assert_eq!((copy.cells[1].effect, copy.cells[1].param), (24, 0x80));
        // Channel 0 has an effect and a volume there, so its panning goes
        // to the next row, by then as a volume-column command.
        assert_eq!((copy.cells[0].effect, copy.cells[0].param), (1, 3));
        assert_eq!((copy.cells[2].vol_cmd, copy.cells[2].vol, copy.cells[2].effect), (VolCmd::Panning, 0, 0));
        let original = &module.patterns[0];
        assert_eq!((original.cells[2].vol_cmd, original.cells[2].vol), (VolCmd::Panning, 48));
        assert_eq!((original.cells[1].effect, original.cells[1].param), (24, 0x80));
    }

    fn old_file() -> Vec<u8> {
        let mut file = vec![0u8; OLD_HEADER_SIZE];
        file[..4].copy_from_slice(b"PSM\xFE");
        file[4..12].copy_from_slice(b"Old song");
        file[63] = 0x1A;
        file[65] = 0x10;
        file[67] = 5;
        file[68] = 130;
        file[69] = 255;
        let put16 = |file: &mut Vec<u8>, at: usize, value: u16| file[at..at + 2].copy_from_slice(&value.to_le_bytes());
        let put32 = |file: &mut Vec<u8>, at: usize, value: u32| file[at..at + 4].copy_from_slice(&value.to_le_bytes());
        put16(&mut file, 70, 2);
        put16(&mut file, 72, 2);
        put16(&mut file, 74, 1);
        put16(&mut file, 76, 1);
        put16(&mut file, 78, 2);
        put16(&mut file, 80, 2);

        file.extend_from_slice(b"PORD");
        let at = file.len() as u32;
        put32(&mut file, 82, at);
        file.extend_from_slice(&[0, 0]);

        file.extend_from_slice(b"PPAN");
        let at = file.len() as u32;
        put32(&mut file, 86, at);
        file.extend_from_slice(&[15, 0]);

        file.extend_from_slice(b"PPAT");
        let at = file.len() as u32;
        put32(&mut file, 90, at);
        // Channel 0: note, instrument, volume; channel 1: an offset effect;
        // end of row; second row empty.
        let body = [0xC0, 25, 1, 70, 0x21, 0x28, 0x00, 0x12, 0x00, 0x00, 0x00];
        file.extend_from_slice(&(body.len() as u16 + 4).to_le_bytes());
        file.extend_from_slice(&[2, 2]);
        file.extend_from_slice(&body);
        file.push(0);

        file.extend_from_slice(b"PSAH");
        let at = file.len() as u32;
        put32(&mut file, 94, at);
        let mut header = vec![0u8; OLD_SAMPLE_HEADER_SIZE];
        header[13..17].copy_from_slice(b"Lead");
        let data_at = at + OLD_SAMPLE_HEADER_SIZE as u32;
        header[37..41].copy_from_slice(&data_at.to_le_bytes());
        header[45] = 1;
        header[47] = 0x80 | 0x20 | 0x08;
        header[48..52].copy_from_slice(&3u32.to_le_bytes());
        header[56..60].copy_from_slice(&3u32.to_le_bytes());
        // A semitone up, no finetune.
        header[60] = 0x80;
        header[61] = 80;
        header[62..64].copy_from_slice(&8363u16.to_le_bytes());
        file.extend(header);
        file.extend_from_slice(&[0x80, 0xFF, 0x00]);

        let at = file.len() as u32;
        put32(&mut file, 98, at);
        file.extend_from_slice(&[9, 0]);
        file.extend_from_slice(b"hi\r\nthere");
        file
    }

    #[test]
    fn loads_an_old_format_module() {
        let module = load(&old_file()).unwrap();
        assert_eq!(module.format, Format::S3m);
        assert_eq!(module.format_name, "Epic MegaGames MASI (Old Version)");
        assert_eq!(module.title, "Old song");
        assert_eq!(module.message, "hi\nthere");
        assert_eq!(module.channels, 2);
        assert_eq!(module.orders, vec![0, 0]);
        assert_eq!((module.initial_speed, module.initial_tempo, module.mix_volume), (5, 130, 48));
        assert_eq!((module.channel_settings[0].pan, module.channel_settings[1].pan), (0, 255));

        let lead = &module.samples[0];
        assert_eq!(lead.name, "Lead");
        assert_eq!(lead.data, vec![0, 0x7F00, -0x8000]);
        assert_eq!(lead.loop_, Loop { kind: LoopKind::PingPong, start: 0, end: 3 });
        assert_eq!((lead.c5_speed, lead.volume), (8860, 64));

        let pattern = &module.patterns[0];
        assert_eq!((pattern.rows, pattern.cells.len()), (2, 4));
        let cell = pattern.cells[0];
        assert_eq!((cell.note, cell.instrument, cell.vol_cmd, cell.vol), (61, 1, VolCmd::Volume, 64));
        let cell = pattern.cells[1];
        assert_eq!((cell.effect, cell.param), (15, 0x12));
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"PSM FILE").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0xAA; 200]).unwrap_err(), LoadError::NotThisFormat);
        // The right signature around nothing useful.
        assert!(load(b"PSM \0\0\0\0FILE").is_err());
        let mut old = old_file();
        old[63] = 0;
        assert_eq!(load(&old).unwrap_err(), LoadError::NotThisFormat);
    }

    #[test]
    fn truncated_files_load_or_fail_cleanly() {
        for file in [new_file(&[song(&[b"P0  ", b"P1  "], 0x80), song(&[b"P0  "], 0x40)]), old_file()] {
            for length in 0..file.len() {
                let _ = load(&file[..length]);
            }
        }
        // Without its last bytes the sample is padded with silence.
        let file = new_file(&[song(&[b"P0  "], 0x80)]);
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[2].data, vec![0x100, 0, 0, 0]);
    }

    #[test]
    fn pattern_names() {
        let mut sinaria = false;
        assert_eq!(pattern_index(&mut Data::new(b"P13 "), &mut sinaria), 13);
        assert_eq!(pattern_index(&mut Data::new(b"P7\0\0"), &mut sinaria), 7);
        assert!(!sinaria);
        assert_eq!(pattern_index(&mut Data::new(b"PATT21  "), &mut sinaria), 21);
        assert!(sinaria);
        assert_eq!(pattern_index(&mut Data::new(b"Pxyz"), &mut sinaria), 0);
    }
}
