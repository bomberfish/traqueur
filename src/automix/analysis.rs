//! Reading a song for automix: its tempo and where its beats and bars
//! fall, its key, how loud it is at either end, and where its music
//! really ends.
//!
//! Hardly any of it is listened for. The song is played through with the
//! mixer off ([`Player::skip_tick`]) and read off the sequencer: the rows
//! give the tempo exactly, and the voices sounding on each tick the speed
//! each sample is played at, every tuning, slide and vibrato included.
//! What that speed sounds as depends on the sample, so each pitched
//! sample's own period is found from its waveform. Only how loud it is, and
//! so where its music starts and ends, is measured, from a quick render: a
//! voice at full volume may be playing a sample that has died away, or
//! nothing but silence.

use std::collections::BTreeMap;
use std::sync::Arc;

use piste::{Amiga, Interpolation, Player, Song};

/// Songs are read this far at most.
const LONGEST: f64 = 3600.0;
/// The tempo at either end is measured over this many seconds.
const TEMPO_WINDOW: f64 = 30.0;
/// The key at either end is read over this many seconds.
const KEY_WINDOW: f64 = 60.0;
/// Loudness at either end is measured over this many seconds.
const LEVEL_WINDOW: f64 = 8.0;
/// How loud the closing part is, is judged over this many seconds.
const CLOSING_WINDOW: f64 = 30.0;
/// Loudness is measured in steps this long, in seconds.
const STEP: f64 = 0.1;
/// Steps that are judged together: a beat or so.
const SPAN: usize = 5;
/// Below this part of a song's usual loudness (-40 dB) is silence.
const SILENCE: f64 = 0.01;
/// Below this confidence a key is not acted on.
pub const KEY_CONFIDENCE: f32 = 0.5;
/// A sample's playback rate at C-5 when nothing says otherwise: the
/// Amiga's, which the PC trackers kept.
const C5: f64 = 8363.0;

/// Krumhansl and Kessler's key profiles: how well each degree of the
/// scale, from the tonic up, was heard to fit a key.
const MAJOR: [f64; 12] = [6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88];
const MINOR: [f64; 12] = [6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17];

const NAMES: [&str; 12] = ["C", "C#", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];

/// A musical key, and how sure the reading of it is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Key {
    /// Pitch class of the tonic: 0 is C.
    pub tonic: u8,
    pub minor: bool,
    /// 0.0..=1.0.
    pub confidence: f32,
}

impl Key {
    pub fn name(&self) -> String {
        format!("{} {}", NAMES[self.tonic as usize % 12], if self.minor { "minor" } else { "major" })
    }

    /// Where its key signature sits on the circle of fifths, counted in
    /// fifths up from C major's (relative major and minor share one).
    fn fifths(&self) -> i32 {
        let major = if self.minor { (self.tonic + 3) % 12 } else { self.tonic % 12 };
        (major as i32 * 7).rem_euclid(12)
    }

    /// The same key, `semitones` higher.
    pub fn transposed(&self, semitones: i32) -> Key {
        Key { tonic: (self.tonic as i32 + semitones).rem_euclid(12) as u8, ..*self }
    }

    /// Whether two keys sit well together: the same key signature (the
    /// key itself or its relative), or a fifth either way in the same mode.
    pub fn compatible(&self, other: &Key) -> bool {
        let apart = (self.fifths() - other.fifths()).rem_euclid(12);
        apart == 0 || ((apart == 1 || apart == 11) && self.minor == other.minor)
    }
}

/// The smallest shift, in semitones, that brings `incoming` into a key
/// compatible with `outgoing`: 0 if they already are, else up to two
/// either way; `None` if no shift that small does.
pub fn key_shift(outgoing: &Key, incoming: &Key) -> Option<i32> {
    [0, 1, -1, 2, -2].into_iter().find(|shift| incoming.transposed(*shift).compatible(outgoing))
}

/// What automix knows of a song.
#[derive(Clone, Debug, PartialEq)]
pub struct Analysis {
    pub rows_per_beat: u32,
    pub rows_per_bar: u32,
    /// Beats per minute around the start and around the end.
    pub bpm_start: f64,
    pub bpm_end: f64,
    /// The key over the whole song, and over its opening and its closing
    /// minute.
    pub key: Option<Key>,
    pub key_start: Option<Key>,
    pub key_end: Option<Key>,
    /// How long it plays before it ends or comes round again, in seconds.
    pub duration: f64,
    /// Where its first sound is, after any silence at the start, and the
    /// last bar line up to there.
    pub begin: f64,
    pub entry: f64,
    /// Where its music ends: before the last of a fade, or silence, at the
    /// end.
    pub end: f64,
    /// Where its bars begin, in song seconds, up to `end`: the last few
    /// hundred.
    pub bars: Vec<f64>,
    /// Loudness (RMS) of its opening and of its closing seconds.
    pub level_start: f32,
    pub level_end: f32,
}

impl Analysis {
    /// The key to mix out of: the closing one if it is clear enough,
    /// else the whole song's.
    pub fn outgoing_key(&self) -> Option<Key> {
        clear(self.key_end).or(clear(self.key))
    }

    /// The key to mix into: the opening one if it is clear enough, else
    /// the whole song's.
    pub fn incoming_key(&self) -> Option<Key> {
        clear(self.key_start).or(clear(self.key))
    }

    /// One line for logs and the interface: tempo and key.
    pub fn summary(&self) -> String {
        let key = match self.key {
            Some(key) => format!("{} ({:.0}%)", key.name(), key.confidence * 100.0),
            None => "no key".into(),
        };
        if (self.bpm_start - self.bpm_end).abs() < 0.5 {
            format!("{:.1} bpm, {key}", self.bpm_start)
        } else {
            format!("{:.1}-{:.1} bpm, {key}", self.bpm_start, self.bpm_end)
        }
    }
}

fn clear(key: Option<Key>) -> Option<Key> {
    key.filter(|key| key.confidence >= KEY_CONFIDENCE)
}

/// Where a row began.
#[derive(Clone, Copy, Debug)]
struct Mark {
    seconds: f64,
    /// Its number in its pattern.
    row: usize,
    /// Rows begun up to and including it.
    index: u64,
}

/// What one sample is played as.
#[derive(Default)]
struct SampleUse {
    weight: f64,
    /// Weight times playback rate, for the typical rate.
    rated: f64,
    /// Weight at each semitone (from C-5), to the nearest.
    notes: BTreeMap<i32, f64>,
}

/// Plays the song through silently, calling `visit` after every tick with
/// the player, the tick's start and length in seconds, and whether it
/// began a row.
fn walk(song: &Arc<Song>, rate: u32, mut visit: impl FnMut(&Player, f64, f64, bool)) {
    let mut player = Player::new(song.clone(), rate);
    player.set_repeat(false);
    while player.position_seconds() < LONGEST {
        let (start, rows) = (player.position_seconds(), player.rows_begun());
        let frames = player.skip_tick();
        if frames == 0 {
            break;
        }
        visit(&player, start, frames as f64 / rate as f64, player.rows_begun() != rows);
    }
}

/// Semitones above C-5 of a voice playing at `rate` frames a second, as
/// the tracker numbers its notes.
fn semitones(rate: f64) -> f64 {
    12.0 * (rate / C5).log2()
}

/// Middle C, in hertz.
const MIDDLE_C: f64 = 261.625_565;

/// The period, in frames, of a sample's own waveform, where it has a
/// clear one (YIN: de Cheveigné and Kawahara's difference function). What
/// a tracker calls a sample's C is only the speed it is played at: a
/// sample of an A, untransposed, plays an A where the pattern says C.
fn sample_period(song: &Song, sample: usize) -> Option<f64> {
    const LENGTH: usize = 2048;
    let (data, loop_start) = song.sample_wave(sample)?;
    // The steady part: the loop, as often as it takes, or past the attack.
    let excerpt: Vec<f32> = if let Some(start) = loop_start.filter(|start| data.len() - start >= 2) {
        data[start..].iter().cycle().take(LENGTH).map(|value| *value as f32).collect()
    } else if data.len() >= LENGTH / 2 {
        let from = data.len() / 10;
        data[from..data.len().min(from + LENGTH)].iter().map(|value| *value as f32).collect()
    } else {
        return None;
    };
    let window = excerpt.len() / 2;
    let difference: Vec<f32> = (0..window)
        .map(|lag| (0..window).map(|at| (excerpt[at] - excerpt[at + lag]).powi(2)).sum())
        .collect();
    // Normalised by the running mean, so that lag 0 does not win.
    let mut normalised = vec![1.0f32; window];
    let mut sum = 0.0;
    for lag in 1..window {
        sum += difference[lag];
        normalised[lag] = if sum > 0.0 { difference[lag] * lag as f32 / sum } else { 1.0 };
    }
    let mut lag = (2..window - 1).find(|lag| normalised[*lag] < 0.15)?;
    while lag + 1 < window - 1 && normalised[lag + 1] < normalised[lag] {
        lag += 1;
    }
    let (before, at, after) = (normalised[lag - 1], normalised[lag], normalised[lag + 1]);
    let bend = before - 2.0 * at + after;
    let shift = if bend.abs() > 1e-9 { 0.5 * (before - after) / bend } else { 0.0 };
    Some(lag as f64 + shift as f64)
}

/// Reads a song. `rate` should be the output rate it will be played at,
/// so that its times agree with the player's to the frame.
pub fn analyse(song: &Arc<Song>, rate: u32) -> Analysis {
    let module = &song.module;
    let mut rows_per_beat = (module.rows_per_beat as u32).max(1);
    let mut rows_per_bar = module.rows_per_measure as u32;
    if rows_per_bar < rows_per_beat || !rows_per_bar.is_multiple_of(rows_per_beat) {
        rows_per_bar = rows_per_beat * 4;
    }
    // Four rows a beat is only what the trackers assume, and what most
    // formats cannot say otherwise; plenty of music runs eight rows a beat
    // at a low speed instead.
    let assumed = rows_per_beat == 4 && rows_per_bar == 16;

    // First pass: the rows, and what each sample is played as.
    let mut marks = Vec::new();
    let mut uses: Vec<SampleUse> = (0..module.samples.len()).map(|_| SampleUse::default()).collect();
    let mut duration = 0.0;
    walk(song, rate, |player, start, length, new_row| {
        if new_row {
            marks.push(Mark { seconds: start, row: player.row(), index: player.rows_begun() });
        }
        for voice in player.voices_sounding() {
            let weight = voice.level as f64 * length;
            if let Some(used) = uses.get_mut(voice.sample) {
                used.weight += weight;
                used.rated += weight * voice.rate;
                *used.notes.entry(semitones(voice.rate).round() as i32).or_default() += weight;
            }
        }
        duration = start + length;
    });

    let loudness = Loudness::measure(song, &marks);
    let (begin, end) = loudness.music(duration);

    // Percussion carries no key: samples only ever played at one note, and
    // short ones that do not loop.
    let pitched: Vec<bool> = uses
        .iter()
        .enumerate()
        .map(|(index, used)| {
            if used.weight <= 0.0 {
                return false;
            }
            let notes = used.notes.values().filter(|weight| **weight >= used.weight * 0.05).count();
            let sample = &module.samples[index];
            let loops = sample.loop_.is_active() || sample.sustain.is_active();
            let seconds = song.sample_frames(index) as f64 / (used.rated / used.weight).max(1.0);
            notes > 1 && (loops || seconds >= 0.15)
        })
        .collect();
    // What each pitched sample really sounds: noise has no period.
    let periods: Vec<Option<f64>> = pitched
        .iter()
        .enumerate()
        .map(|(index, pitched)| if *pitched { sample_period(song, index) } else { None })
        .collect();

    // Second pass: the pitches sounding, in tenths of a semitone above C,
    // for the opening minute, the whole and the closing minute.
    let mut tuning = (0.0f64, 0.0f64);
    let mut fine = [[0.0f64; 120]; 3];
    walk(song, rate, |player, start, length, _| {
        if start >= end {
            return;
        }
        let regions = [start < KEY_WINDOW, true, start >= end - KEY_WINDOW];
        for voice in player.voices_sounding() {
            let Some(period) = periods.get(voice.sample).copied().flatten() else { continue };
            let pitch = 12.0 * (voice.rate / period / MIDDLE_C).log2();
            let weight = voice.level as f64 * length;
            let angle = pitch * std::f64::consts::TAU;
            tuning.0 += angle.cos() * weight;
            tuning.1 += angle.sin() * weight;
            let bin = ((pitch.rem_euclid(12.0) * 10.0) as usize).min(119);
            for (bins, inside) in fine.iter_mut().zip(regions) {
                if inside {
                    bins[bin] += weight;
                }
            }
        }
    });
    // Folded into pitch classes against the song's own tuning (a module a
    // little flat throughout is still in its key); pitches far between
    // two notes, in slides and vibrato, count for less.
    let offset = tuning.1.atan2(tuning.0) / std::f64::consts::TAU;
    let [key_start, key, key_end] = fine.map(|bins| {
        let mut classes = [0.0f64; 12];
        for (bin, weight) in bins.iter().enumerate() {
            let pitch = (bin as f64 + 0.5) / 10.0 - offset;
            let nearest = pitch.round();
            classes[(nearest as i32).rem_euclid(12) as usize] += weight * (1.0 - 2.0 * (pitch - nearest).abs()).max(0.0);
        }
        find_key(&classes)
    });

    if assumed {
        // Where the song spends most of its time, a beat should come out
        // between 70 and 190 a minute.
        if let Some(mut bpm) = measure_bpm(&marks, rows_per_beat, 0.0, f64::INFINITY) {
            while bpm > 190.0 && rows_per_beat < 16 {
                (rows_per_beat, rows_per_bar, bpm) = (rows_per_beat * 2, rows_per_bar * 2, bpm / 2.0);
            }
            while bpm < 70.0 && rows_per_beat > 1 {
                (rows_per_beat, rows_per_bar, bpm) = (rows_per_beat / 2, rows_per_bar / 2, bpm * 2.0);
            }
        }
    }
    let tempo = |from: f64, to: f64| measure_bpm(&marks, rows_per_beat, from, to);
    let bpm_start = tempo(0.0, TEMPO_WINDOW).unwrap_or(125.0);
    let bpm_end = tempo(end - TEMPO_WINDOW, end).unwrap_or(bpm_start);

    // (A song that starts between bar lines, or with an upbeat, comes in on
    // the bar line before. The sound is only placed to a [`STEP`], so a bar
    // line within that is taken to be where it is.)
    let entry = marks
        .iter()
        .take_while(|mark| mark.seconds < begin + STEP * 0.999)
        .filter(|mark| mark.row % rows_per_bar as usize == 0)
        .last()
        .map_or(0.0, |mark| mark.seconds);
    let mut bars: Vec<f64> = marks
        .iter()
        .filter(|mark| mark.row % rows_per_bar as usize == 0 && mark.seconds < end)
        .map(|mark| mark.seconds)
        .collect();
    bars.drain(..bars.len().saturating_sub(512));

    Analysis {
        rows_per_beat,
        rows_per_bar,
        bpm_start,
        bpm_end,
        key,
        key_start,
        key_end,
        duration,
        begin,
        entry,
        end,
        bars,
        level_start: loudness.level(begin, begin + LEVEL_WINDOW),
        level_end: loudness.level(end - LEVEL_WINDOW, end),
    }
}

/// Beats per minute over the beats that begin between `from` and `to`
/// seconds: the median beat, so that a swing (rows of alternating length)
/// averages out within each beat and a row delay or two does not count.
/// Beats are the rows a multiple of `rows_per_beat` into their pattern.
fn measure_bpm(marks: &[Mark], rows_per_beat: u32, from: f64, to: f64) -> Option<f64> {
    let rows = rows_per_beat as u64;
    let beats: Vec<&Mark> = marks.iter().filter(|mark| (mark.row as u64).is_multiple_of(rows)).collect();
    let lengths = |from: f64, to: f64| -> Vec<f64> {
        beats
            .windows(2)
            .filter(|pair| pair[0].seconds >= from && pair[0].seconds < to && pair[1].index - pair[0].index == rows)
            .map(|pair| pair[1].seconds - pair[0].seconds)
            .collect()
    };
    let mut found = lengths(from, to);
    if found.len() < 8 {
        // A short song, or a window at the very end: widen it.
        found = lengths(from - TEMPO_WINDOW, to + TEMPO_WINDOW);
    }
    if found.is_empty() {
        // No regular beats at all: go by the rows.
        found = marks
            .windows(2)
            .filter(|pair| pair[1].index - pair[0].index == 1)
            .map(|pair| (pair[1].seconds - pair[0].seconds) * rows_per_beat as f64)
            .collect();
    }
    found.retain(|length| *length > 0.0);
    found.sort_by(f64::total_cmp);
    let median = *found.get(found.len() / 2)?;
    Some(60.0 / median)
}

/// The key whose profile best fits a pitch-class histogram (Pearson's
/// correlation, Krumhansl and Schmuckler's method). Its confidence is how
/// clearly it beats the best key with another key signature (a relative
/// major or minor reads the same for mixing), and how well it fits at
/// all.
fn find_key(classes: &[f64; 12]) -> Option<Key> {
    if classes.iter().sum::<f64>() <= 0.0 {
        return None;
    }
    let mut fits = Vec::with_capacity(24);
    for minor in [false, true] {
        let profile = if minor { &MINOR } else { &MAJOR };
        for tonic in 0..12u8 {
            let rotated: [f64; 12] = std::array::from_fn(|degree| classes[(degree + tonic as usize) % 12]);
            fits.push((Key { tonic, minor, confidence: 0.0 }, correlation(&rotated, profile)));
        }
    }
    let (best, fit) = fits.iter().copied().max_by(|a, b| a.1.total_cmp(&b.1))?;
    let rival = fits
        .iter()
        .filter(|(key, _)| key.fifths() != best.fifths())
        .map(|(_, fit)| *fit)
        .fold(-1.0, f64::max);
    let margin = ((fit - rival) / 0.15).clamp(0.0, 1.0);
    let strength = ((fit - 0.4) / 0.4).clamp(0.0, 1.0);
    Some(Key { confidence: (margin * strength) as f32, ..best })
}

fn correlation(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let mean = |values: &[f64; 12]| values.iter().sum::<f64>() / 12.0;
    let (mean_a, mean_b) = (mean(a), mean(b));
    let (mut both, mut only_a, mut only_b) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (x - mean_a, y - mean_b);
        both += x * y;
        only_a += x * x;
        only_b += y * y;
    }
    if only_a <= 0.0 || only_b <= 0.0 { 0.0 } else { both / (only_a * only_b).sqrt() }
}

/// How loud a song is all the way through, as it really sounds.
struct Loudness {
    /// The mean square of each [`STEP`].
    steps: Vec<f64>,
}

impl Loudness {
    /// Renders the song at a rate far too low to listen to, but which
    /// leaves its loudness as it is: with no interpolation, what does not
    /// fit under the rate is folded back, not lost.
    fn measure(song: &Arc<Song>, marks: &[Mark]) -> Loudness {
        const RATE: u32 = 4000;
        const BLOCK: usize = 40;
        let mut player = Player::new(song.clone(), RATE);
        player.set_repeat(false);
        player.set_interpolation(Interpolation::Nearest);
        player.set_amiga(Amiga::Off);
        // Each step's frames, and the sum and the sum of squares of each
        // side's.
        let mut sums: Vec<(f64, [f64; 2], [f64; 2])> = Vec::new();
        let (mut left, mut right) = ([0.0f32; BLOCK], [0.0f32; BLOCK]);
        while player.position_seconds() < LONGEST {
            let produced = player.render(&mut left, &mut right, None);
            if produced == 0 {
                break;
            }
            // A tick is a whole number of frames, so at this rate the song
            // runs up to a few seconds fast: the time is taken from the row.
            let Some(mark) = (player.rows_begun() as usize).checked_sub(1).and_then(|row| marks.get(row)) else { continue };
            let seconds = mark.seconds + player.frames_into_row() as f64 / RATE as f64;
            let step = (seconds / STEP) as usize;
            if sums.len() <= step {
                sums.resize(step + 1, Default::default());
            }
            let (frames, sum, squares) = &mut sums[step];
            *frames += produced as f64;
            for (side, samples) in [&left, &right].into_iter().enumerate() {
                for value in &samples[..produced] {
                    sum[side] += *value as f64;
                    squares[side] += (*value as f64).powi(2);
                }
            }
        }
        // Less the average: a sample held off centre makes no sound.
        let steps = sums
            .into_iter()
            .map(|(frames, sum, squares)| {
                let frames = f64::max(frames, 1.0);
                (0..2).map(|side| (squares[side] / frames - (sum[side] / frames).powi(2)).max(0.0)).sum::<f64>() / 2.0
            })
            .collect();
        Loudness { steps }
    }

    /// RMS level between two times, in seconds.
    fn level(&self, from: f64, to: f64) -> f32 {
        let from = ((from / STEP).round().max(0.0) as usize).min(self.steps.len());
        let to = ((to / STEP).round().max(0.0) as usize).clamp(from, self.steps.len());
        let steps = &self.steps[from..to];
        (steps.iter().sum::<f64>() / steps.len().max(1) as f64).sqrt() as f32
    }

    /// Where the song's first sound is, and where its music ends, in
    /// seconds.
    fn music(&self, duration: f64) -> (f64, f64) {
        let spans: Vec<f64> =
            self.steps.chunks(SPAN).map(|steps| (steps.iter().sum::<f64>() / steps.len() as f64).sqrt()).collect();
        let median = |mut levels: Vec<f64>| {
            levels.sort_by(f64::total_cmp);
            levels.get(levels.len() / 2).copied()
        };
        let loudest = spans.iter().copied().fold(0.0, f64::max);
        let Some(typical) = median(spans.iter().copied().filter(|level| *level > loudest * SILENCE).collect()) else {
            return (0.0, duration);
        };
        let begin = self.steps.iter().position(|level| level.sqrt() > typical * SILENCE).unwrap_or(0) as f64 * STEP;

        // The music ends where the last of it at all near its usual
        // loudness (-20 dB) does: the rest of a fade is not waited for, nor
        // silence. A quiet ending is music too, though, so the mark comes
        // down with the loudness of the closing part, but not so far that a
        // faint hum left on would count.
        let heard = |level: &f64| *level > typical * SILENCE;
        let last = spans.iter().rposition(heard).unwrap_or(0);
        let window = (CLOSING_WINDOW / (STEP * SPAN as f64)) as usize;
        let closing = median(spans[(last + 1).saturating_sub(window)..=last].iter().copied().filter(heard).collect()).unwrap_or(typical);
        let near = (closing * 0.35).clamp(typical * 0.05, typical * 0.1);
        let end = spans.iter().rposition(|level| *level >= near).map_or(duration, |last| (last + 1) as f64 * STEP * SPAN as f64);
        (begin, end.min(duration))
    }
}
