//! A song as a Standard MIDI File, for carrying on with it in a sequencer.
//!
//! Made by playing the song through, not by translating its patterns, so
//! what a MIDI file has no word for comes out as it sounds: slides, vibratos
//! and arpeggios are pitch bends, volume slides and envelopes the expression
//! controller, and notes end where they stop sounding. Pattern loops, jumps
//! and delays are played out.
//!
//! Each channel that plays is a track, and a MIDI channel of its own (the
//! tenth, for drum kits, is left out; past fifteen, the rest go to another
//! port). A program change gives the number of the instrument, less one, as
//! nothing says what it sounds like. A row is a fixed share of a beat, so
//! rows fall on the sequencer's grid: speeds become tempos.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::module::{NOTE_MAX, VolCmd};
use crate::player::{Player, Sounding};
use crate::song::Song;

/// MIDI ticks in a quarter note.
const BEAT: u16 = 960;
/// Semitones a full pitch bend reaches, either way.
const BEND_RANGE: f64 = 24.0;
/// Songs that never end are cut off here, in seconds.
const MAX_SECONDS: f64 = 3600.0;
const RATE: u32 = 48_000;

/// A tick of the song.
struct Tick {
    /// Which row played it (counted from the song's start), and which of the
    /// row's ticks it is.
    row: usize,
    number: u32,
    seconds: f64,
}

/// A row as played.
struct Row {
    ticks: u32,
    speed: u32,
    /// The order list position it is in, if it is the first row played there.
    order: Option<(usize, usize)>,
}

/// How a note sounds from one tick on.
#[derive(Clone, Copy, PartialEq)]
struct Shape {
    tick: usize,
    level: f32,
    /// Semitones from the note's key.
    bend: f64,
    pan: f32,
}

struct Note {
    channel: usize,
    /// The MIDI key.
    key: u8,
    /// The pattern's note, and the sample, to know it by once left ringing.
    note: u8,
    sample: usize,
    /// Counted from 0.
    instrument: usize,
    shapes: Vec<Shape>,
    end: Option<usize>,
    /// The rate its key sounds at.
    rate: f64,
}

/// The notes of a song being played through.
struct Listener {
    notes: Vec<Note>,
    /// Each channel's note, and those its new notes left ringing.
    current: Vec<Option<usize>>,
    ringing: Vec<usize>,
}

impl Listener {
    fn start(&mut self, voice: &Sounding, instrument: usize, key: u8, tick: usize) {
        self.current[voice.channel] = Some(self.notes.len());
        self.notes.push(Note {
            channel: voice.channel,
            key,
            note: voice.note,
            sample: voice.sample,
            instrument,
            shapes: vec![Shape { tick, level: voice.level, bend: 0.0, pan: voice.pan }],
            end: None,
            rate: voice.rate,
        });
    }

    /// Ends a channel's note, unless `voices` has it ringing on.
    fn leave(&mut self, channel: usize, tick: usize, voices: &[Sounding]) {
        let Some(index) = self.current[channel].take() else { return };
        if rings(&self.notes[index], voices) {
            self.ringing.push(index);
        } else {
            self.notes[index].end.get_or_insert(tick);
        }
    }

    fn hear(&mut self, song: &Song, voices: &[Sounding], tick: usize) {
        let notes = &mut self.notes;
        self.ringing.retain(|index| {
            let stays = rings(&notes[*index], voices);
            if !stays {
                notes[*index].end = Some(tick);
            }
            stays
        });
        for channel in 0..self.current.len() {
            let Some(voice) = voices.iter().find(|voice| voice.channel == channel && voice.foreground) else {
                // Silent, perhaps only for a while: where it fell silent is
                // where it ends, unless it is heard again.
                match self.current[channel] {
                    Some(index) if rings(&self.notes[index], voices) => self.leave(channel, tick, voices),
                    Some(index) => {
                        self.notes[index].end.get_or_insert(tick);
                    }
                    None => {}
                }
                continue;
            };
            let instrument = voice.instrument.unwrap_or(voice.sample);
            match self.current[channel] {
                Some(index) if !voice.started => {
                    let note = &mut self.notes[index];
                    // (Heard again after a silence.)
                    if let Some(end) = note.end.take() {
                        let last = note.shapes[note.shapes.len() - 1];
                        note.shapes.push(Shape { tick: end, level: 0.0, ..last });
                    }
                    let bend = 12.0 * (voice.rate / note.rate).log2();
                    if bend.abs() > BEND_RANGE {
                        // Out of a bend's reach: another key takes over.
                        let key = (note.key as i32 + bend.round() as i32).clamp(0, 127) as u8;
                        note.end = Some(tick);
                        self.start(voice, instrument, key, tick);
                        continue;
                    }
                    let shape = Shape { tick, level: voice.level, bend, pan: voice.pan };
                    if note.shapes.last().is_some_and(|last| Shape { tick, ..*last } != shape) {
                        note.shapes.push(shape);
                    }
                }
                _ => {
                    self.leave(channel, tick, voices);
                    let key = match voice.note {
                        note @ 1..=NOTE_MAX => note - 1,
                        // By its pitch, where the pattern does not say.
                        _ => {
                            let c5 = song.module.samples.get(voice.sample).map_or(8363, |sample| sample.c5_speed);
                            (60.0 + 12.0 * (voice.rate / c5.max(1) as f64).log2()).round().clamp(0.0, 127.0) as u8
                        }
                    };
                    self.start(voice, instrument, key, tick);
                }
            }
        }
    }
}

/// Whether a voice past its channel's control is this note.
fn rings(note: &Note, voices: &[Sounding]) -> bool {
    voices.iter().any(|voice| {
        !voice.foreground && voice.channel == note.channel && voice.note == note.note && voice.sample == note.sample
    })
}

/// Scream Tracker's AdLib channels, which no sample voice plays: their notes
/// are read from the pattern.
#[derive(Clone, Default)]
struct AdlibChannel {
    instrument: usize,
    note: Option<Sounding>,
}

impl AdlibChannel {
    /// Its row's cell, on the row's first tick.
    fn row(&mut self, song: &Song, player: &Player, channel: usize) {
        if let Some(note) = &mut self.note {
            note.started = false;
        }
        let Some(cell) = song.module.cell(player.pattern(), player.row(), channel) else { return };
        if cell.instrument > 0 {
            self.instrument = cell.instrument as usize - 1;
        }
        let set = (cell.vol_cmd == VolCmd::Volume).then_some(cell.vol);
        match cell.note {
            0 => {
                if let (Some(note), Some(volume)) = (&mut self.note, set) {
                    note.level = volume as f32 / 64.0;
                }
            }
            1..=NOTE_MAX => {
                let default = song.module.samples.get(self.instrument).map_or(64, |sample| sample.volume);
                let volume = set.unwrap_or(default) as f32 / 64.0;
                self.note = Some(Sounding {
                    channel,
                    sample: self.instrument,
                    rate: 2f64.powf((cell.note as f64 - 1.0) / 12.0),
                    level: volume,
                    note: cell.note,
                    instrument: None,
                    volume,
                    pan: 0.0,
                    foreground: true,
                    started: true,
                });
            }
            _ => self.note = None,
        }
    }
}

/// The song once through as a Standard MIDI File (format 1).
pub fn export(song: &Arc<Song>) -> Vec<u8> {
    let module = &song.module;
    let mut player = Player::new(song.clone(), RATE);
    player.set_repeat(false);
    let mut listener = Listener { notes: Vec::new(), current: vec![None; module.channels], ringing: Vec::new() };
    let mut adlib = vec![AdlibChannel::default(); module.channels];
    let (mut ticks, mut rows): (Vec<Tick>, Vec<Row>) = (Vec::new(), Vec::new());
    let (mut begun, mut order, mut seconds) = (None, None, 0.0);
    while seconds < MAX_SECONDS {
        let frames = player.skip_tick();
        if frames == 0 {
            break;
        }
        let first = begun != Some(player.rows_begun());
        if first {
            begun = Some(player.rows_begun());
            let new = (order != Some(player.order())).then(|| (player.order(), player.pattern()));
            order = Some(player.order());
            rows.push(Row { ticks: 0, speed: 1, order: new });
        }
        let row = rows.len() - 1;
        let tick = ticks.len();
        let length = frames as f64 / RATE as f64;
        ticks.push(Tick { row, number: rows[row].ticks, seconds: length });
        seconds += length;
        rows[row].ticks += 1;
        rows[row].speed = player.speed().max(1);

        let mut voices: Vec<Sounding> = player.voices_sounding().collect();
        for (channel, state) in adlib.iter_mut().enumerate() {
            if module.channel_settings.get(channel).is_some_and(|settings| settings.adlib.is_some()) {
                if first {
                    state.row(song, &player, channel);
                } else if let Some(note) = &mut state.note {
                    note.started = false;
                }
                voices.extend(state.note);
            }
        }
        listener.hear(song, &voices, tick);
    }
    write(song, &listener.notes, &ticks, &rows)
}

/// A track being written: events, each at its time in MIDI ticks. Those of
/// one time stay in the order of their ranks, then as they came.
#[derive(Default)]
struct Track(Vec<(u32, u8, Vec<u8>)>);

const NOTE_OFF: u8 = 0;
const SETTING: u8 = 1;
const NOTE_ON: u8 = 2;

impl Track {
    fn add(&mut self, at: u32, rank: u8, bytes: &[u8]) {
        self.0.push((at, rank, bytes.to_vec()));
    }

    fn meta(&mut self, at: u32, kind: u8, content: &[u8]) {
        let mut bytes = vec![0xFF, kind];
        length(&mut bytes, content.len() as u32);
        bytes.extend_from_slice(content);
        self.add(at, SETTING, &bytes);
    }

    /// Writes the track out as a chunk that ends at `end`.
    fn finish(mut self, end: u32, out: &mut Vec<u8>) {
        self.0.sort_by_key(|(at, rank, _)| (*at, *rank));
        let mut bytes = Vec::new();
        let mut now = 0;
        for (at, _, event) in &self.0 {
            length(&mut bytes, at - now);
            bytes.extend_from_slice(event);
            now = *at;
        }
        length(&mut bytes, end.saturating_sub(now));
        bytes.extend_from_slice(&[0xFF, 0x2F, 0]);
        out.extend_from_slice(b"MTrk");
        out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
}

/// A number in MIDI files' variable length.
fn length(out: &mut Vec<u8>, value: u32) {
    for shift in [21, 14, 7] {
        if value >> shift != 0 {
            out.push((value >> shift) as u8 & 0x7F | 0x80);
        }
    }
    out.push(value as u8 & 0x7F);
}

/// A level as MIDI has it, where loudness goes by the square.
fn midi_level(level: f32) -> u8 {
    (127.0 * level.clamp(0.0, 1.0).sqrt()).round() as u8
}

fn write(song: &Song, notes: &[Note], ticks: &[Tick], rows: &[Row]) -> Vec<u8> {
    let module = &song.module;
    let per_row = BEAT as f64 / module.rows_per_beat.max(1) as f64;
    // The slowest tempo a file can give is under four beats a minute: rows
    // slower yet are written as several.
    let mut rows_long = vec![1.0f64; rows.len()];
    for tick in ticks {
        let quarter = tick.seconds * (rows[tick.row].speed * module.rows_per_beat.max(1) as u32) as f64;
        rows_long[tick.row] = rows_long[tick.row].max((quarter / 16.0).ceil());
    }
    let mut starts = Vec::with_capacity(rows.len() + 1);
    let mut start = 0.0;
    for (row, long) in rows.iter().zip(&rows_long) {
        starts.push(start);
        start += per_row * long * row.ticks as f64 / row.speed as f64;
    }
    let end = start.round() as u32;
    let place = |tick: &Tick| starts[tick.row] + per_row * rows_long[tick.row] * tick.number as f64 / rows[tick.row].speed as f64;
    let mut times: Vec<u32> = ticks.iter().map(|tick| place(tick).round() as u32).collect();
    times.push(end);

    let mut conductor = Track::default();
    conductor.meta(0, 0x03, module.title.trim().as_bytes());
    let (measure, beat) = (module.rows_per_measure as u32, module.rows_per_beat.max(1) as u32);
    if measure % beat == 0 && (1..=255).contains(&(measure / beat)) {
        conductor.meta(0, 0x58, &[(measure / beat) as u8, 2, 24, 8]);
    }
    for (row, start) in rows.iter().zip(&starts) {
        if let Some((order, pattern)) = row.order {
            conductor.meta(start.round() as u32, 0x06, format!("order {order}, pattern {pattern}").as_bytes());
        }
    }
    // Ticks are whole frames, so they vary a little at one tempo: a new
    // tempo is written only for a real change, or to stay in time.
    let (mut tempo, mut since, mut beats) = (0.0, 0.0, 0.0);
    for (tick, time) in ticks.iter().zip(&times) {
        let share = rows_long[tick.row] / rows[tick.row].speed as f64 / beat as f64;
        let quarter = tick.seconds / share;
        let error: f64 = since - beats * tempo;
        if (quarter / tempo - 1.0).abs() > 0.003 || error.abs() > 0.001 {
            tempo = if (quarter / tempo - 1.0).abs() > 0.003 { quarter } else { since / beats };
            let micros = ((tempo * 1e6).round() as u32).clamp(1, 0xFF_FFFF);
            tempo = micros as f64 / 1e6;
            conductor.meta(*time, 0x51, &micros.to_be_bytes()[1..]);
            (since, beats) = (0.0, 0.0);
        }
        since += tick.seconds;
        beats += share;
    }

    let peak = |note: &Note| note.shapes.iter().map(|shape| shape.level).fold(0.0, f32::max);
    let loudest = notes.iter().map(peak).fold(f32::MIN_POSITIVE, f32::max);
    // A note may begin away from its pitch, in a slide or an arpeggio. What
    // most of a sample's notes on that key begin at is taken for the key's.
    let mut begun: BTreeMap<(usize, u8), Vec<f64>> = BTreeMap::new();
    for note in notes {
        begun.entry((note.sample, note.key)).or_default().push(note.rate);
    }
    for rates in begun.values_mut() {
        rates.sort_by(f64::total_cmp);
    }
    let off = |note: &Note| {
        let rates = &begun[&(note.sample, note.key)];
        let away = 12.0 * (note.rate / rates[rates.len() / 2]).log2();
        if rates.len() > 2 && away.abs() <= 12.0 { away } else { 0.0 }
    };
    let mut used: Vec<usize> = notes.iter().map(|note| note.channel).collect();
    used.sort_unstable();
    used.dedup();

    let mut out = Vec::new();
    out.extend_from_slice(b"MThd\0\0\0\x06\0\x01");
    out.extend_from_slice(&(used.len() as u16 + 1).to_be_bytes());
    out.extend_from_slice(&BEAT.to_be_bytes());
    conductor.finish(end, &mut out);
    for (index, &channel) in used.iter().enumerate() {
        let (port, slot) = (index / 15, (index % 15) as u8);
        let midi = if slot < 9 { slot } else { slot + 1 };
        let control = |number: u8, value: u8| [0xB0 | midi, number, value];
        let mut track = Track::default();
        track.meta(0, 0x03, format!("channel {}", channel + 1).as_bytes());
        if used.len() > 15 {
            track.meta(0, 0x21, &[port as u8]);
        }
        for (number, value) in [(101, 0), (100, 0), (6, BEND_RANGE as u8), (38, 0), (101, 127), (100, 127)] {
            track.add(0, SETTING, &control(number, value));
        }
        let (mut program, mut last) = (None, (255, 255, u16::MAX));
        let mine: Vec<&Note> = notes.iter().filter(|note| note.channel == channel).collect();
        for (index, note) in mine.iter().enumerate() {
            let end = times[note.end.unwrap_or(ticks.len())];
            let begin = times[note.shapes[0].tick];
            let peak = peak(note);
            if end <= begin || peak <= 0.0 {
                continue;
            }
            if program != Some(note.instrument) {
                program = Some(note.instrument);
                let names = [
                    module.instruments.get(note.instrument).map(|instrument| instrument.name.trim()),
                    module.samples.get(note.sample).map(|sample| sample.name.trim()),
                ];
                let name = names.into_iter().flatten().find(|name| !name.is_empty()).unwrap_or_default();
                track.meta(begin, 0x01, format!("{:02} {name}", note.instrument + 1).trim_end().as_bytes());
                track.add(begin, SETTING, &[0xC0 | midi, (note.instrument % 128) as u8]);
            }
            // The channel's settings are the newest note's: one left ringing
            // follows along.
            let off = off(note);
            let next = mine.get(index + 1).map_or(u32::MAX, |next| times[next.shapes[0].tick]);
            for shape in &note.shapes {
                let at = times[shape.tick];
                if at >= next {
                    break;
                }
                let bend = (8192.0 + 8192.0 * (shape.bend + off) / BEND_RANGE).round().clamp(0.0, 16383.0) as u16;
                let now = (midi_level(shape.level / peak), (64.0 + 63.0 * shape.pan).round() as u8, bend);
                if now.0 != last.0 {
                    track.add(at, SETTING, &control(11, now.0));
                }
                if now.1 != last.1 {
                    track.add(at, SETTING, &control(10, now.1));
                }
                if now.2 != last.2 {
                    track.add(at, SETTING, &[0xE0 | midi, bend as u8 & 0x7F, (bend >> 7) as u8]);
                }
                last = now;
            }
            // One key cannot sound twice at once: the later note ends it.
            let again = mine[index + 1..].iter().find(|later| later.key == note.key);
            let end = again.map_or(end, |later| end.min(times[later.shapes[0].tick]));
            track.add(begin, NOTE_ON, &[0x90 | midi, note.key, midi_level(peak / loudest).max(1)]);
            track.add(end, NOTE_OFF, &[0x80 | midi, note.key, 64]);
        }
        track.finish(end, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Cell, Format, Module, Pattern, Sample};

    fn song(format: Format, cells: Vec<Cell>) -> Arc<Song> {
        let mut module = Module::new(format);
        module.title = "test".into();
        module.channels = 1;
        module.orders = vec![0];
        module.patterns = vec![Pattern { rows: cells.len(), cells }];
        let mut sample = Sample { data: vec![1000; 200_000], c5_speed: 8363, volume: 64, global_volume: 64, ..Sample::default() };
        sample.name = "tone".into();
        module.samples = vec![sample];
        Song::new(module)
    }

    fn note(note: u8) -> Cell {
        Cell { note, instrument: 1, ..Cell::default() }
    }

    /// The events of every track: time, status, data (for a meta event, its
    /// kind and content).
    fn read(file: &[u8]) -> Vec<Vec<(u32, u8, Vec<u8>)>> {
        assert_eq!(&file[..10], b"MThd\0\0\0\x06\0\x01");
        let count = u16::from_be_bytes([file[10], file[11]]);
        let mut at = 14;
        let mut tracks = Vec::new();
        for _ in 0..count {
            assert_eq!(&file[at..at + 4], b"MTrk");
            let end = at + 8 + u32::from_be_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
            at += 8;
            let (mut time, mut events) = (0, Vec::new());
            while at < end {
                let mut number = || {
                    let mut value = 0;
                    loop {
                        at += 1;
                        value = value << 7 | (file[at - 1] & 0x7F) as u32;
                        if file[at - 1] < 0x80 {
                            return value;
                        }
                    }
                };
                time += number();
                let status = file[at];
                at += 1;
                let mut data = Vec::new();
                let size = match status >> 4 {
                    0xF => {
                        data.push(file[at]);
                        at += 1;
                        let mut size = 0;
                        loop {
                            at += 1;
                            size = size << 7 | (file[at - 1] & 0x7F) as usize;
                            if file[at - 1] < 0x80 {
                                break size;
                            }
                        }
                    }
                    0xC | 0xD => 1,
                    _ => 2,
                };
                data.extend_from_slice(&file[at..at + size]);
                at += size;
                events.push((time, status, data));
            }
            assert_eq!(at, end);
            assert_eq!(events.last().map(|event| (event.1, event.2[0])), Some((0xFF, 0x2F)));
            tracks.push(events);
        }
        assert_eq!(at, file.len());
        tracks
    }

    fn of(events: &[(u32, u8, Vec<u8>)], status: u8) -> Vec<(u32, Vec<u8>)> {
        events.iter().filter(|event| event.1 == status).map(|event| (event.0, event.2.clone())).collect()
    }

    #[test]
    fn numbers_take_as_many_bytes_as_they_need() {
        for (value, bytes) in [(0, &[0u8][..]), (127, &[127]), (128, &[0x81, 0]), (16384, &[0x81, 0x80, 0]), (0x0FFF_FFFF, &[255, 255, 255, 127])] {
            let mut out = Vec::new();
            length(&mut out, value);
            assert_eq!(out, bytes);
        }
    }

    #[test]
    fn notes_fall_on_rows_and_end_with_the_next() {
        let tracks = read(&export(&song(Format::S3m, vec![note(61), Cell::default(), note(65), Cell { note: 0xFE, ..Cell::default() }])));
        assert_eq!(tracks.len(), 2);
        let (on, off) = (of(&tracks[1], 0x90), of(&tracks[1], 0x80));
        // Four rows to a beat of 960; C-5 is the middle C.
        assert_eq!(on, [(0, vec![60, 127]), (480, vec![64, 127])]);
        assert_eq!(off.iter().map(|(time, data)| (*time, data[0])).collect::<Vec<_>>(), [(480, 60), (720, 64)]);
        assert_eq!(of(&tracks[1], 0xC0), [(0, vec![0])]);
        // Speed 6 at tempo 125 is 125 beats a minute, all the way.
        let tempos: Vec<_> = of(&tracks[0], 0xFF).into_iter().filter(|(_, data)| data[0] == 0x51).collect();
        assert_eq!(tempos, [(0, vec![0x51, 0x07, 0x53, 0x00])]);
    }

    #[test]
    fn speeds_become_tempos_and_rows_keep_to_the_grid() {
        // (A03: three ticks a row.)
        let fast = Cell { effect: 1, param: 3, ..note(61) };
        let tracks = read(&export(&song(Format::S3m, vec![fast, note(62), note(63)])));
        assert_eq!(of(&tracks[1], 0x90).iter().map(|event| event.0).collect::<Vec<_>>(), [0, 240, 480]);
        let tempos: Vec<_> = of(&tracks[0], 0xFF).into_iter().filter(|(_, data)| data[0] == 0x51).collect();
        assert_eq!(tempos, [(0, vec![0x51, 0x03, 0xA9, 0x80])]);
    }

    #[test]
    fn rows_too_slow_for_midi_take_several() {
        let mut module = Module::new(Format::S3m);
        module.channels = 1;
        module.orders = vec![0];
        module.patterns = vec![Pattern { rows: 2, cells: vec![Cell::default(); 2] }];
        (module.initial_speed, module.initial_tempo) = (255, 32);
        let tracks = read(&export(&Song::new(module)));
        // A beat of four rows would last 79.7 seconds: five times too long.
        assert_eq!(tracks[0].last().unwrap().0, 2 * 5 * 240);
    }

    #[test]
    fn slides_bend_the_note_and_volumes_are_its_expression() {
        let slide = Cell { effect: 6, param: 0x10, ..Cell::default() };
        let quiet = Cell { vol_cmd: VolCmd::Volume, vol: 16, ..Cell::default() };
        let tracks = read(&export(&song(Format::S3m, vec![note(61), slide, quiet])));
        assert_eq!(of(&tracks[1], 0x90).len(), 1);
        let bends = of(&tracks[1], 0xE0);
        let values: Vec<u16> = bends.iter().map(|(_, data)| data[0] as u16 | (data[1] as u16) << 7).collect();
        assert_eq!(values[0], 8192);
        assert!(values.len() > 3 && values.is_sorted(), "{values:?}");
        // A quarter of the volume is half the controller.
        let expression: Vec<_> = of(&tracks[1], 0xB0).into_iter().filter(|(_, data)| data[0] == 11).collect();
        assert_eq!(expression, [(0, vec![11, 127]), (480, vec![11, 64])]);
    }

    #[test]
    fn retriggers_are_notes_of_their_own() {
        // (Q02: every other tick.)
        let tracks = read(&export(&song(Format::S3m, vec![Cell { effect: 17, param: 2, ..note(61) }])));
        assert_eq!(of(&tracks[1], 0x90).len(), 3);
    }

    #[test]
    fn a_song_without_notes_is_a_file_all_the_same() {
        assert_eq!(read(&export(&song(Format::Xm, vec![Cell::default(); 4]))).len(), 1);
    }
}
