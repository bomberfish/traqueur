//! Automix on songs made up for the purpose.

use std::sync::Arc;

use piste::module::{Cell, Format, Loop, LoopKind, Module, NOTE_CUT, Pattern, Sample};
use piste::{Player, Song};

use super::*;

const RATE: u32 = 48_000;
/// C-5, in piste's numbering.
const C5: u8 = 61;
const CHANNELS: usize = 4;

/// Sample 1 is a looped sine tuned to C-5; sample 2 a short burst of
/// noise, a drum; sample 3 the sine again, tuned three semitones up;
/// sample 4 a sine that is really an A, played where the pattern says C.
fn module(speed: u32, tempo: u32, patterns: Vec<Vec<[Cell; CHANNELS]>>) -> Module {
    let mut module = Module::new(Format::It);
    module.channels = CHANNELS;
    module.channel_settings = vec![Default::default(); CHANNELS];
    module.initial_speed = speed;
    module.initial_tempo = tempo;
    let sine: Vec<i16> = (0..64).map(|i| ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 12000.0) as i16).collect();
    let mut noise = 0x1234_5678u32;
    let burst: Vec<i16> = (0..300)
        .map(|_| {
            noise ^= noise << 13;
            noise ^= noise >> 17;
            noise ^= noise << 5;
            (noise >> 17) as i16
        })
        .collect();
    let looped = Loop { kind: LoopKind::Forward, start: 0, end: 64 };
    let sample = |data: Vec<i16>, loop_: Loop, c5_speed: u32| Sample {
        data,
        loop_,
        c5_speed,
        volume: 64,
        global_volume: 64,
        ..Sample::default()
    };
    module.samples = vec![
        sample(sine.clone(), looped, 8363),
        sample(burst, Loop::default(), 8363),
        sample(sine, looped, (8363.0 * 2f64.powf(3.0 / 12.0)) as u32),
        // 8363 / 38 is 220 Hz.
        sample(
            (0..38).map(|i| ((i as f64 / 38.0 * std::f64::consts::TAU).sin() * 12000.0) as i16).collect(),
            Loop { kind: LoopKind::Forward, start: 0, end: 38 },
            8363,
        ),
    ];
    module.orders = (0..patterns.len() as u16).collect();
    module.patterns = patterns
        .into_iter()
        .map(|rows| Pattern { rows: rows.len(), cells: rows.into_iter().flatten().collect() })
        .collect();
    module
}

fn note(note: u8, sample: u8) -> Cell {
    Cell { note, instrument: sample, ..Cell::default() }
}

/// A 64-row pattern playing a chord a bar (16 rows) on channels 0 to 2,
/// each chord given in semitones above C-5, from `sample`; with `drum`, a
/// loud drum on C#-5 on every beat in channel 3.
fn chords(progression: [[u8; 3]; 4], sample: u8, drum: bool) -> Vec<[Cell; CHANNELS]> {
    let mut rows = vec![[Cell::default(); CHANNELS]; 64];
    for (bar, chord) in progression.iter().enumerate() {
        for (channel, pitch) in chord.iter().enumerate() {
            rows[bar * 16][channel] = note(C5 + pitch, sample);
        }
    }
    if drum {
        for beat in 0..16 {
            rows[beat * 4][3] = Cell { vol_cmd: piste::module::VolCmd::Volume, vol: 64, ..note(C5 + 1, 2) };
        }
    }
    rows
}

/// I IV V I in C, and i iv V i in A minor.
const C_MAJOR: [[u8; 3]; 4] = [[0, 4, 7], [5, 9, 12], [7, 11, 14], [0, 4, 7]];
const A_MINOR: [[u8; 3]; 4] = [[9, 12, 16], [2, 5, 9], [4, 8, 11], [9, 12, 16]];

fn transpose(progression: [[u8; 3]; 4], semitones: u8) -> [[u8; 3]; 4] {
    progression.map(|chord| chord.map(|pitch| pitch + semitones))
}

fn song(speed: u32, tempo: u32, patterns: Vec<Vec<[Cell; CHANNELS]>>) -> Arc<Song> {
    Song::new(module(speed, tempo, patterns))
}

fn key(analysis: &Analysis) -> (u8, bool) {
    let key = analysis.key.expect("a key");
    (key.tonic, key.minor)
}

#[test]
fn tempo_is_read_from_the_rows_at_either_end() {
    // Speed 6 at 125: a row of 6 ticks of 20 ms, four rows a beat.
    let mut fast = chords(C_MAJOR, 1, false);
    fast[0][3] = Cell { effect: 1, param: 3, ..Cell::default() };
    let patterns = vec![chords(C_MAJOR, 1, false); 8].into_iter().chain(vec![fast; 1]).chain(vec![chords(C_MAJOR, 1, false); 3]).collect();
    let analysis = analyse(&song(6, 125, patterns), RATE);
    assert!((analysis.bpm_start - 125.0).abs() < 0.01, "{}", analysis.bpm_start);
    // Speed 3 from the ninth pattern on: twice as fast.
    assert!((analysis.bpm_end - 250.0).abs() < 0.01, "{}", analysis.bpm_end);
    assert_eq!((analysis.rows_per_beat, analysis.rows_per_bar), (4, 16));
    // A bar line every 16 rows.
    let bar = 16.0 * 6.0 * 0.02;
    assert!((analysis.bars[1] - analysis.bars[0] - bar).abs() < 1e-3);

    // Mostly at speed 3, the beat is eight rows, as it would sound.
    let analysis = analyse(&song(3, 125, vec![chords(C_MAJOR, 1, false); 4]), RATE);
    assert!((analysis.bpm_start - 125.0).abs() < 0.01, "{}", analysis.bpm_start);
    assert_eq!((analysis.rows_per_beat, analysis.rows_per_bar), (8, 32));
}

#[test]
fn tempo_follows_the_module_highlight() {
    let mut module = module(4, 150, vec![chords(C_MAJOR, 1, false); 4]);
    module.rows_per_beat = 6;
    module.rows_per_measure = 24;
    let analysis = analyse(&Song::new(module), RATE);
    // A row is 4 ticks of 2.5/150 s; six of them make a beat.
    assert!((analysis.bpm_start - 60.0 / (6.0 * 4.0 * 2.5 / 150.0)).abs() < 0.01, "{}", analysis.bpm_start);
    assert_eq!(analysis.rows_per_bar, 24);
}

#[test]
fn keys_are_found_major_and_minor() {
    let analysis = analyse(&song(6, 125, vec![chords(C_MAJOR, 1, false); 6]), RATE);
    assert_eq!(key(&analysis), (0, false));
    assert!(analysis.key.unwrap().confidence >= analysis::KEY_CONFIDENCE);
    let analysis = analyse(&song(6, 125, vec![chords(transpose(C_MAJOR, 2), 1, false); 6]), RATE);
    assert_eq!(key(&analysis), (2, false));
    let analysis = analyse(&song(6, 125, vec![chords(A_MINOR, 1, false); 6]), RATE);
    assert_eq!(key(&analysis), (9, true));
}

#[test]
fn keys_take_in_each_samples_tuning() {
    // The sample tuned three up plays C major as E flat major.
    let analysis = analyse(&song(6, 125, vec![chords(C_MAJOR, 3, false); 6]), RATE);
    assert_eq!(key(&analysis), (3, false));
    // And what each sample really is: written in C, played on a sample of
    // an A at the speed meant for a C, it sounds in A.
    let analysis = analyse(&song(6, 125, vec![chords(C_MAJOR, 4, false); 6]), RATE);
    assert_eq!(key(&analysis), (9, false));
}

#[test]
fn percussion_does_not_count_towards_the_key() {
    // A loud drum on C# on every beat would pull towards C# or F#.
    let analysis = analyse(&song(6, 125, vec![chords(C_MAJOR, 1, true); 6]), RATE);
    assert_eq!(key(&analysis), (0, false));
}

#[test]
fn a_song_without_notes_has_no_key_and_a_vague_one_no_confidence() {
    let silent = vec![vec![[Cell::default(); CHANNELS]; 64]; 2];
    assert_eq!(analyse(&song(6, 125, silent), RATE).key, None);
    // All twelve notes at once, evenly: no key at all to speak of.
    let mut rows = vec![[Cell::default(); CHANNELS]; 64];
    for (index, pitch) in (0..12u8).enumerate() {
        rows[index * 4][index % 3] = note(C5 + pitch, 1);
    }
    let analysis = analyse(&song(6, 125, vec![rows; 8]), RATE);
    assert!(analysis.key.is_none_or(|key| key.confidence < analysis::KEY_CONFIDENCE), "{:?}", analysis.key);
}

#[test]
fn the_music_ends_before_a_silence_at_the_end() {
    let mut quiet = vec![[Cell::default(); CHANNELS]; 64];
    quiet[0] = [Cell { note: NOTE_CUT, ..Cell::default() }; CHANNELS];
    let patterns = vec![chords(C_MAJOR, 1, false); 4].into_iter().chain(vec![quiet.clone()]).chain(vec![vec![[Cell::default(); CHANNELS]; 64]; 3]).collect();
    let analysis = analyse(&song(6, 125, patterns), RATE);
    let pattern = 64.0 * 6.0 * 0.02;
    assert!((analysis.duration - 8.0 * pattern).abs() < 0.01);
    assert!((analysis.end - 4.0 * pattern).abs() <= 0.5, "{}", analysis.end);
    assert!(analysis.bars.iter().all(|bar| *bar < analysis.end));
    assert!(analysis.level_start > 0.01 && analysis.level_end > 0.01);
}

#[test]
fn keys_that_clash_are_shifted_the_shortest_way() {
    let key = |tonic, minor| Key { tonic, minor, confidence: 1.0 };
    let c = key(0, false);
    assert_eq!(key_shift(&c, &c), Some(0));
    // The fifth either way, and the relative minor: already compatible.
    assert_eq!(key_shift(&c, &key(7, false)), Some(0));
    assert_eq!(key_shift(&c, &key(5, false)), Some(0));
    assert_eq!(key_shift(&c, &key(9, true)), Some(0));
    // D major comes down a tone; F sharp (opposite C) up a semitone to G.
    assert_eq!(key_shift(&c, &key(2, false)), Some(-2));
    assert_eq!(key_shift(&c, &key(6, false)), Some(1));
    // A minor's fifth, but in the other mode, does not count.
    assert!(!c.compatible(&key(4, true)));
    assert_eq!(key(4, true).name(), "E minor");
}

/// Two songs' analyses and the plan between them.
fn planned(outgoing: &Arc<Song>, incoming: &Arc<Song>, bars: u32) -> (Analysis, Analysis, Plan) {
    let (out, into) = (analyse(outgoing, RATE), analyse(incoming, RATE));
    let plan = Plan::new(&out, &into, bars).expect("a plan");
    (out, into, plan)
}

#[test]
fn a_plan_starts_on_a_bar_and_meets_in_tempo_and_key() {
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(6, 140, vec![chords(transpose(C_MAJOR, 2), 1, false); 8]);
    let (out, _, plan) = planned(&outgoing, &incoming, 8);
    assert!(out.bars.contains(&plan.start));
    assert_eq!(plan.bars, 8);
    let bar = plan.bar_seconds();
    assert!(plan.start + 8.0 * bar <= out.end + 1e-6 && plan.start + 9.0 * bar > out.end);
    assert_eq!(plan.beat_ratio, 1.0);
    assert!((plan.meet - (140.0f64 / 125.0).sqrt()).abs() < 1e-3);
    assert_eq!(plan.shift, -2);

    // Twice as fast is mixed in double time; a short song gets a short
    // transition.
    let mut double = module(3, 125, vec![chords(C_MAJOR, 1, false); 2]);
    // (Four rows a beat, as the module says so.)
    double.rows_per_measure = 32;
    let double = Song::new(double);
    let (_, _, plan) = planned(&outgoing, &double, 8);
    assert_eq!((plan.beat_ratio, plan.shift), (2.0, 0));
    let (_, _, plan) = planned(&double, &outgoing, 8);
    assert_eq!(plan.beat_ratio, 0.5);
    assert!(plan.bars < 8, "{}", plan.bars);
}

/// Plays `outgoing` into `incoming` through [`Decks`] as the engine does,
/// in blocks of `block`, from four seconds before the plan's start: the
/// output, the frames each song's beats began on while both played, and
/// where the transition began, handed over and finished.
struct Run {
    left: Vec<f32>,
    out_beats: Vec<u64>,
    in_beats: Vec<u64>,
    started: u64,
    handed_over: u64,
    done: u64,
}

/// Notes the frame a beat began on, if one did in the block just ended.
fn beat(player: &Player, origin: u64, rows_per_beat: u32, last: &mut u64, end: u64, beats: &mut Vec<u64>) {
    let rows = player.rows_begun().saturating_sub(origin);
    if rows != *last && rows.is_multiple_of(rows_per_beat as u64) {
        beats.push(end - player.frames_into_row());
    }
    *last = rows;
}

fn run(outgoing: &Arc<Song>, incoming: &Arc<Song>, plan: Plan, block: usize) -> Run {
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing.clone(), RATE);
    player.seek_seconds((plan.start - 4.0).max(0.0));
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming.clone(), RATE), plan.clone());
    let (mut left, mut right) = (vec![0.0f32; block], vec![0.0f32; block]);
    let mut result = Run { left: Vec::new(), out_beats: Vec::new(), in_beats: Vec::new(), started: 0, handed_over: 0, done: 0 };
    let (mut frame, mut origin, mut out_last, mut in_last) = (0u64, 0u64, 0u64, 0u64);
    loop {
        let rendered = decks.render(frame, RATE, &mut left, &mut right, None);
        let end = frame + rendered.frames as u64;
        result.left.extend_from_slice(&left[..rendered.frames]);
        if rendered.started {
            let player = decks.current().unwrap();
            result.started = end - player.frames_into_row();
            origin = player.rows_begun();
            result.out_beats.push(result.started);
            result.in_beats.push(result.started);
        }
        if rendered.handed_over {
            result.handed_over = end;
        }
        if let Some(mixing) = decks.mixing.as_ref() {
            let (out, into) = match (&mixing.incoming, &mixing.outgoing) {
                (Some(incoming), _) => (decks.current.as_ref(), incoming),
                (None, outgoing) => (outgoing.as_ref(), decks.current.as_ref().unwrap()),
            };
            if let Some(out) = out.filter(|_| !rendered.started) {
                beat(out, origin, plan.out_rows_per_beat, &mut out_last, end, &mut result.out_beats);
                beat(into, 1, plan.in_rows_per_beat, &mut in_last, end, &mut result.in_beats);
            }
        }
        if rendered.done {
            result.done = end;
        }
        frame = end;
        if rendered.frames < block || (result.done > 0 && frame > result.done + RATE as u64) {
            break;
        }
    }
    result
}

/// The largest step from one sample to the next.
fn largest_step(samples: &[f32]) -> f32 {
    samples.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max)
}

#[test]
fn a_transition_keeps_the_beats_together_and_hands_over_halfway() {
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, true); 8]);
    let incoming = song(5, 140, vec![chords(C_MAJOR, 1, true); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    let run = run(&outgoing, &incoming, plan.clone(), 256);
    assert!(run.started > 0 && run.handed_over > run.started && run.done > run.handed_over);

    // Every incoming beat while both play falls within a couple of
    // milliseconds of an outgoing one.
    assert!(run.in_beats.len() > 8);
    for beat in &run.in_beats {
        let off = run.out_beats.iter().map(|out| out.abs_diff(*beat)).min().unwrap();
        assert!(off < (RATE as f64 * 0.002) as u64, "incoming beat {off} frames off: {:?} {:?}", run.out_beats, run.in_beats);
    }
    // Crossfading, the outgoing song speeds up towards 140.
    let beats = &run.out_beats;
    let (first, last) = (beats[1] - beats[0], beats[beats.len() - 1] - beats[beats.len() - 2]);
    assert!(first as f64 > last as f64 * 1.03, "{first} {last}");

    // No clicks: nothing jumps more than the music itself does.
    let before = largest_step(&run.left[..run.started as usize]);
    let during = largest_step(&run.left[run.started as usize..run.done as usize]);
    assert!(during < before * 1.5, "{during} against {before}");
}

#[test]
fn a_cancelled_transition_queues_the_incoming_song_again_from_the_top() {
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing.clone(), RATE);
    player.seek_seconds(plan.start - 1.0);
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming.clone(), RATE), plan.clone());
    let (mut left, mut right) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    let mut frame = 0;
    while !decks.is_mixing() {
        frame += decks.render(frame, RATE, &mut left, &mut right, None).frames as u64;
    }
    for _ in 0..100 {
        frame += decks.render(frame, RATE, &mut left, &mut right, None).frames as u64;
    }
    decks.cancel();
    assert!(!decks.is_mixing());
    assert_eq!(decks.queued.as_mut().map(|(player, _)| player.rows_begun()), Some(0));
    // And it starts again at the same bar, if the song comes round to it.
    decks.current_mut().unwrap().seek_seconds(plan.start - 1.0);
    while !decks.is_mixing() {
        frame += decks.render(frame, RATE, &mut left, &mut right, None).frames as u64;
    }
}

/// Decks just into a transition, and the frame they have got to.
fn mixing() -> (Decks<Player>, Plan, u64) {
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing, RATE);
    player.seek_seconds(plan.start - 1.0);
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming, RATE), plan.clone());
    let (mut left, mut right, mut frame) = (vec![0.0f32; 256], vec![0.0f32; 256], 0);
    while !decks.is_mixing() {
        frame += decks.render(frame, RATE, &mut left, &mut right, None).frames as u64;
    }
    (decks, plan, frame)
}

#[test]
fn a_song_taken_out_of_the_queue_does_not_come_back() {
    let (mut decks, plan, _) = mixing();
    decks.dequeue();
    assert!(decks.is_mixing());
    decks.cancel();
    assert!(decks.queued.is_none());

    // Nor in the place of one queued since.
    let (mut decks, _, _) = mixing();
    let other = song(6, 125, vec![chords(C_MAJOR, 1, false); 3]);
    decks.queue(Player::new(other.clone(), RATE), plan.clone());
    decks.cancel();
    assert!(Arc::ptr_eq(decks.queued.as_mut().unwrap().0.song(), &other));

    // One queued to follow the song on its way out does not follow the next.
    let (mut decks, _, mut frame) = mixing();
    decks.queue(Player::new(other, RATE), plan);
    let (mut left, mut right) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    loop {
        let rendered = decks.render(frame, RATE, &mut left, &mut right, None);
        frame += rendered.frames as u64;
        if rendered.handed_over {
            break;
        }
    }
    assert!(decks.queued.is_none());
}

#[test]
fn every_song_follows_the_output_to_another_rate() {
    let (mut decks, _, frame) = mixing();
    let (mut left, mut right) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    decks.render(frame, 44_100, &mut left, &mut right, None);
    let mut rates = Vec::new();
    decks.for_each(|player| rates.push(player.rate()));
    assert_eq!(rates, [44_100; 2]);
}

#[test]
fn a_song_that_starts_on_a_bar_line_after_silence_enters_there() {
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(6, 125, [vec![empty()], vec![chords(C_MAJOR, 1, false); 8]].concat());
    let (_, into, _) = planned(&outgoing, &incoming, 4);
    assert!((into.entry - PATTERN).abs() < 1e-6, "{}", into.entry);
}

#[test]
fn a_bar_beginning_on_a_blocks_first_frame_is_not_missed() {
    // Rows of 4 ticks of 960 frames: every row begins on a block's first
    // frame when blocks are 960 frames.
    let outgoing = song(4, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(4, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    let run = run(&outgoing, &incoming, plan, 960);
    assert!(run.started > 0 && run.started % 960 == 0, "{}", run.started);
    assert!(run.done > run.handed_over);
}

#[test]
fn keys_meet_half_way_and_the_incoming_song_glides_home() {
    // C major into D major: the incoming song comes down a tone, the two
    // sharing it: the outgoing song glides up a semitone, and the
    // incoming one from a tone down back to its own pitch.
    let outgoing = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let incoming = song(6, 125, vec![chords(transpose(C_MAJOR, 2), 1, false); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    assert_eq!(plan.shift, -2);
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing.clone(), RATE);
    player.seek_seconds(plan.start - 1.0);
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming.clone(), RATE), plan);
    let (mut left, mut right) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    let mut frame = 0;
    let mut pitches = Vec::new();
    let mut voices = Vec::new();
    loop {
        let rendered = decks.render(frame, RATE, &mut left, &mut right, None);
        frame += rendered.frames as u64;
        if let Some(mixing) = &decks.mixing {
            pitches.push((mixing.transition.out_pitch, mixing.transition.in_pitch));
            if let Some(into) = mixing.incoming.as_ref().filter(|_| pitches.len() == 2) {
                // What the incoming song's voices really play: D, a tone down.
                voices.extend(into.voices_sounding().map(|voice| voice.rate.round()));
            }
        }
        if rendered.done || rendered.frames == 0 {
            break;
        }
    }
    let (first, last) = (pitches[0], pitches[pitches.len() - 1]);
    assert_eq!(first, (0.0, -2.0));
    assert!(last.1.abs() < 0.01, "{last:?}");
    let peak = pitches.iter().map(|(out, _)| *out).fold(0.0, f64::max);
    assert!((peak - 1.0).abs() < 1e-3, "the outgoing song ends a semitone up: {peak}");
    // (To within the sixteen-bit steps Impulse Tracker's mixer takes.)
    assert!(voices.iter().any(|rate| (rate - 8363.0).abs() < 4.0), "{voices:?}");
    // Smoothly: no step between blocks of more than a few cents.
    for pair in pitches.windows(2) {
        assert!((pair[1].0 - pair[0].0).abs() < 0.03 && (pair[1].1 - pair[0].1).abs() < 0.03, "{pair:?}");
    }
}

/// A pattern with nothing in it, and one that also silences what rings.
fn empty() -> Vec<[Cell; CHANNELS]> {
    vec![[Cell::default(); CHANNELS]; 64]
}

fn silence() -> Vec<[Cell; CHANNELS]> {
    let mut rows = empty();
    rows[0] = [Cell { note: NOTE_CUT, ..Cell::default() }; CHANNELS];
    rows
}

/// How long a pattern at speed 6 and tempo 125 lasts, in seconds.
const PATTERN: f64 = 64.0 * 6.0 * 0.02;

#[test]
fn a_voice_playing_silence_is_not_music() {
    // A sample of nothing, and one stuck off centre, both held at full
    // volume for three patterns after the music.
    for value in [0i16, 9000] {
        let mut held = silence();
        for (channel, cell) in held[1].iter_mut().enumerate() {
            *cell = note(C5 + channel as u8, 5);
        }
        let mut module = module(6, 125, [vec![chords(C_MAJOR, 1, false); 4], vec![held, empty(), empty()]].concat());
        let blank = Sample { data: vec![value; 64], ..module.samples[0].clone() };
        module.samples.push(blank);
        let analysis = analyse(&Song::new(module), RATE);
        assert!((analysis.end - 4.0 * PATTERN).abs() <= 0.5, "{value}: {}", analysis.end);
    }
}

#[test]
fn a_quiet_ending_is_music_but_a_faint_hum_is_not() {
    // The chords carry on for two patterns at volume `volume` of 64.
    let ending = |volume: u8| {
        let mut quiet = chords(C_MAJOR, 1, false);
        for cell in quiet.iter_mut().flatten().filter(|cell| cell.note != 0) {
            (cell.vol_cmd, cell.vol) = (piste::module::VolCmd::Volume, volume);
        }
        let patterns = [vec![chords(C_MAJOR, 1, false); 6], vec![quiet; 4], vec![silence()]].concat();
        analyse(&song(6, 125, patterns), RATE).end
    };
    let (kept, hum) = (ending(5), ending(1));
    assert!((kept - 10.0 * PATTERN).abs() <= 0.5, "{kept}");
    assert!((hum - 6.0 * PATTERN).abs() <= 0.5, "{hum}");
}

/// The longest stretch of near silence in some output, in seconds.
fn longest_silence(samples: &[f32]) -> f64 {
    let (mut run, mut longest) = (0usize, 0usize);
    for sample in samples {
        run = if sample.abs() < 1e-3 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest as f64 / RATE as f64
}

/// Plays `outgoing` from `from` seconds with `incoming` queued, for up to
/// `seconds`: the output, and where in it the incoming song took over.
fn play_from(outgoing: &Arc<Song>, incoming: &Arc<Song>, plan: &Plan, from: f64, seconds: f64) -> (Vec<f32>, Option<f64>) {
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing.clone(), RATE);
    player.seek_seconds(from);
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming.clone(), RATE), plan.clone());
    let (mut left, mut right) = (vec![0.0f32; 256], vec![0.0f32; 256]);
    let (mut output, mut taken_over) = (Vec::new(), None);
    while (output.len() as f64) < seconds * RATE as f64 {
        let rendered = decks.render(output.len() as u64, RATE, &mut left, &mut right, None);
        output.extend_from_slice(&left[..rendered.frames]);
        if rendered.handed_over {
            taken_over = Some(output.len() as f64 / RATE as f64);
        }
        if rendered.frames < 256 {
            break;
        }
    }
    assert!(!decks.is_mixing());
    (output, taken_over)
}

#[test]
fn silence_at_the_end_is_not_waited_out_however_late_the_next_song_is_ready() {
    let outgoing = song(6, 125, [vec![chords(C_MAJOR, 1, false); 6], vec![silence(), empty(), empty()]].concat());
    let incoming = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (out, _, plan) = planned(&outgoing, &incoming, 4);
    // Too near the end for a transition: the music plays out, and the next
    // song follows it.
    let (output, taken_over) = play_from(&outgoing, &incoming, &plan, out.end - 1.0, 8.0);
    assert!((taken_over.expect("a new song") - 1.0).abs() < 0.05, "{taken_over:?}");
    assert!(longest_silence(&output) < 0.6, "{}", longest_silence(&output));
    // In the silence: at once.
    let (output, taken_over) = play_from(&outgoing, &incoming, &plan, out.end + 3.0, 8.0);
    assert!(taken_over.expect("a new song") < 0.05, "{taken_over:?}");
    assert!(longest_silence(&output) < 0.05, "{}", longest_silence(&output));
}

#[test]
fn a_song_too_short_to_mix_out_of_is_still_followed_at_its_end() {
    let mut stab = empty();
    stab[0][0] = note(C5, 1);
    stab[8][0] = Cell { note: NOTE_CUT, ..Cell::default() };
    let outgoing = song(6, 125, vec![stab, empty()]);
    let incoming = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (out, _, plan) = planned(&outgoing, &incoming, 8);
    assert_eq!((plan.start, plan.bars), (out.end, 0));
    let (_, taken_over) = play_from(&outgoing, &incoming, &plan, 0.0, 8.0);
    assert!((taken_over.expect("a new song") - out.end).abs() < 0.05, "{taken_over:?}");
}

#[test]
fn silence_at_the_start_of_the_next_song_is_passed_over() {
    let outgoing = song(6, 125, [vec![chords(C_MAJOR, 1, false); 6], vec![silence(), empty()]].concat());
    // Nothing for a pattern and a bar and a half.
    let mut late = empty();
    late[24][0] = note(C5, 1);
    let incoming = song(6, 125, [vec![empty(), late], vec![chords(C_MAJOR, 1, false); 8]].concat());
    let (out, into, plan) = planned(&outgoing, &incoming, 4);
    let bar = PATTERN / 4.0;
    assert!((into.begin - (PATTERN + 1.5 * bar)).abs() <= 0.1, "{}", into.begin);
    assert!((into.entry - (PATTERN + bar)).abs() < 1e-6, "{}", into.entry);

    // Mixed in, it starts on the bar line before its first note, its beats
    // still on the outgoing song's.
    let mut decks: Decks<Player> = Decks::default();
    let mut player = Player::new(outgoing.clone(), RATE);
    player.seek_seconds(plan.start - 1.0);
    decks.set_current(Some(player));
    decks.queue(Player::new(incoming.clone(), RATE), plan.clone());
    let (mut left, mut right, mut frame) = (vec![0.0f32; 256], vec![0.0f32; 256], 0);
    while !decks.is_mixing() {
        frame += decks.render(frame, RATE, &mut left, &mut right, None).frames as u64;
    }
    let mixing = decks.mixing.as_ref().unwrap();
    let entered = mixing.incoming.as_ref().unwrap();
    assert_eq!((entered.order(), entered.row()), (1, 16));
    assert_eq!(mixing.transition.in_clock.origin, entered.rows_begun());

    // Following on, right at its first note.
    let (output, _) = play_from(&outgoing, &incoming, &plan, out.end + 1.0, 5.0);
    assert!(longest_silence(&output) < 0.15, "{}", longest_silence(&output));
}

#[test]
fn a_transition_does_not_wait_for_a_row_held_at_the_end() {
    // The last pattern strikes a chord and slows to speed 127, whose rows
    // last two and a half seconds; the chord is cut four rows on.
    let mut last = chords(C_MAJOR, 1, false);
    for row in &mut last[1..] {
        *row = [Cell::default(); CHANNELS];
    }
    last[4][3] = Cell { effect: 1, param: 127, ..Cell::default() };
    last[8] = [Cell { note: NOTE_CUT, ..Cell::default() }; CHANNELS];
    let outgoing = song(6, 125, [vec![chords(C_MAJOR, 1, false); 7], vec![last]].concat());
    let incoming = song(6, 125, vec![chords(C_MAJOR, 1, false); 8]);
    let (_, _, plan) = planned(&outgoing, &incoming, 4);
    assert!((plan.start - 7.0 * PATTERN).abs() < 0.01, "{}", plan.start);
    let run = run(&outgoing, &incoming, plan.clone(), 256);
    let mixed = (run.done - run.started) as f64 / RATE as f64;
    let planned = (plan.bars + plan.ease_bars) as f64 * plan.bar_seconds();
    assert!((mixed - planned).abs() < 0.5, "{mixed} s, not {planned}");
}
