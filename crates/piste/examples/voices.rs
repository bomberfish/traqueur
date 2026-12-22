//! What a song's voices do, for seeing exactly what a change to the player
//! changed: `voices <song> [seconds]` writes a line for each channel's note
//! on each tick, and `voices --compare <before> <after>` tells where two
//! such lists part: which notes appear, vanish, or change sample, pitch or
//! level, when, and for how long.

use std::collections::BTreeMap;
use std::io::{BufWriter, Write};

const RATE: u32 = 48_000;

/// What a channel plays on a tick: sample, frames a second, level.
type Note = (usize, f64, f64);

struct Tick {
    seconds: f64,
    order: usize,
    row: usize,
    notes: BTreeMap<usize, Note>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match &args[..] {
        [flag, before, after] if flag == "--compare" => compare(&read(before)?, &read(after)?),
        [song] => list(song, 600.0),
        [song, seconds] => list(song, seconds.parse()?),
        _ => Err("usage: voices <song> [seconds], or voices --compare <before> <after>".into()),
    }
}

fn list(song: &str, limit: f64) -> Result<(), Box<dyn std::error::Error>> {
    let song = piste::Song::load(&std::fs::read(song)?)?;
    let mut player = piste::Player::new(song, RATE);
    let mut out = BufWriter::new(std::io::stdout().lock());
    loop {
        let seconds = player.position_seconds();
        if seconds >= limit || player.skip_tick() == 0 {
            break;
        }
        write!(out, "{seconds:.3} {} {}", player.order(), player.row())?;
        for voice in player.voices_sounding().filter(|voice| voice.foreground) {
            write!(out, " {}:{}:{:.2}:{:.3e}", voice.channel, voice.sample, voice.rate, voice.level)?;
        }
        writeln!(out)?;
    }
    Ok(out.flush()?)
}

fn read(path: &str) -> Result<Vec<Tick>, Box<dyn std::error::Error>> {
    let mut ticks = Vec::new();
    for line in std::fs::read_to_string(path)?.lines() {
        let mut words = line.split(' ');
        let mut word = || words.next().ok_or("a line is cut short");
        let (seconds, order, row) = (word()?.parse()?, word()?.parse()?, word()?.parse()?);
        let mut notes = BTreeMap::new();
        for note in words {
            let parts: Vec<&str> = note.split(':').collect();
            let [channel, sample, rate, level] = parts[..] else { return Err("not a note".into()) };
            notes.insert(channel.parse()?, (sample.parse()?, rate.parse()?, level.parse()?));
        }
        ticks.push(Tick { seconds, order, row, notes });
    }
    Ok(ticks)
}

/// How a channel's note differs, if it does enough to hear.
fn difference(before: Option<&Note>, after: Option<&Note>) -> Option<&'static str> {
    let far = |a: f64, b: f64, share: f64| (a - b).abs() > share * a.abs().max(b.abs());
    match (before, after) {
        (None, None) => None,
        (None, Some(_)) => Some("appears"),
        (Some(_), None) => Some("vanishes"),
        (Some(a), Some(b)) if a.0 != b.0 => Some("other sample"),
        (Some(a), Some(b)) if far(a.1, b.1, 0.001) => Some("other pitch"),
        (Some(a), Some(b)) if far(a.2, b.2, 0.02) => Some("other level"),
        _ => None,
    }
}

fn compare(before: &[Tick], after: &[Tick]) -> Result<(), Box<dyn std::error::Error>> {
    let mut out = BufWriter::new(std::io::stdout().lock());
    // For each channel, the passage under way: what differs, the tick it
    // began on and the last one it was seen on.
    let mut open: BTreeMap<usize, (&str, usize, usize)> = BTreeMap::new();
    let mut found: Vec<(usize, usize, usize, &str)> = Vec::new();
    for (index, (a, b)) in before.iter().zip(after).enumerate() {
        if (a.order, a.row) != (b.order, b.row) {
            writeln!(out, "{:.2} s: the songs part ways: order {} row {}, then {} {}", a.seconds, a.order, a.row, b.order, b.row)?;
            break;
        }
        let channels: std::collections::BTreeSet<usize> = a.notes.keys().chain(b.notes.keys()).copied().collect();
        for channel in channels {
            let Some(kind) = difference(a.notes.get(&channel), b.notes.get(&channel)) else { continue };
            match open.get_mut(&channel) {
                Some((same, _, last)) if *same == kind && index - *last <= 1 => *last = index,
                _ => {
                    if let Some((kind, first, last)) = open.insert(channel, (kind, index, index)) {
                        found.push((first, last, channel, kind));
                    }
                }
            }
        }
    }
    found.extend(open.into_iter().map(|(channel, (kind, first, last))| (first, last, channel, kind)));
    found.sort();
    for (first, last, channel, kind) in &found {
        let tick = &before[*first];
        let place = format!("order {} row {} channel {}", tick.order, tick.row, channel + 1);
        let of = |ticks: &[Tick]| match ticks[*first].notes.get(channel) {
            Some((sample, rate, level)) => format!("sample {} at {rate:.0} Hz, level {level:.3e}", sample + 1),
            None => "nothing".into(),
        };
        writeln!(out, "{:.2} s, {place}, {} ticks: {kind}: {} -> {}", tick.seconds, last - first + 1, of(before), of(after))?;
    }
    if before.len() != after.len() {
        writeln!(out, "{} ticks before, {} after", before.len(), after.len())?;
    }
    writeln!(out, "{} passages differ", found.len())?;
    Ok(out.flush()?)
}
