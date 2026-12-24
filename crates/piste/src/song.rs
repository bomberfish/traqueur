//! A loaded song, ready to play.

use std::sync::{Arc, OnceLock};

use crate::load::LoadError;
use crate::module::{Envelope, Format, Instrument, Loop, Module, ORDER_SKIP};
use crate::player::{Player, Rests};
use crate::quirks::Quirk;
use crate::wave::{GUARD_BEFORE, Prepared, Turn};

/// The longest pattern played; longer ones are cut. (OctaMED's reach 3200
/// rows, and no format here goes beyond this.)
const MAX_ROWS: usize = 4096;
/// Tempo fractions count ten-thousandths of a beat per minute.
pub(crate) const TEMPO_UNIT: u32 = 10_000;

/// A module together with its samples laid out for playback. Immutable and
/// cheap to share: players and the interface hold it by [`Arc`].
pub struct Song {
    pub module: Module,
    pub(crate) waves: Vec<Prepared>,
    /// Some instrument is synthetic: the player need look out for scripts.
    pub(crate) scripted: bool,
    duration: OnceLock<f64>,
}

/// Songs that have not ended by this many seconds are taken to loop forever.
const LONGEST_SONG: f64 = 3.0 * 3600.0;
/// A ProTracker song this long has probably had its speeds read as tempos.
const VBLANK_SUSPICIOUS: f64 = 480.0;

impl Song {
    /// Parses a module file.
    pub fn load(data: &[u8]) -> Result<Arc<Song>, LoadError> {
        Ok(Song::new(crate::load::load(data)?))
    }

    /// Takes a parsed module, checks it over and prepares its samples.
    pub fn new(mut module: Module) -> Arc<Song> {
        sanitise(&mut module);
        module.long_samples |= module.samples.iter().any(|sample| sample.data.len() > 65_535);
        let suspect = module.quirks.has(Quirk::VblankSuspect);
        module.quirks.unset(Quirk::VblankSuspect);
        // Impulse Tracker's ping-pong loops turn a frame early; ModPlug
        // Tracker played its own files with the usual kind. (So, as far as is
        // known, did the trackers whose formats play by its rules here.)
        let own = matches!(module.type_name.as_str(), "it" | "mo3");
        let turn = if module.format == Format::It && own && !module.quirks.has(Quirk::ModPlugPingPong) {
            Turn::OnLastFrame
        } else {
            Turn::AtEnd
        };
        // Backwards layouts, for songs with effects that play backwards.
        let backwards = crate::player::plays_backwards(&module);
        let held = module.ultratracker.is_some();
        let rests = crate::player::rests(&module);
        let nexts: Vec<Option<i16>> = match rests {
            // (After the last is whatever was in the card's memory.)
            Rests::OnNext => (1..=module.samples.len())
                .map(|index| module.samples[index..].iter().find_map(|sample| sample.data.first().copied()))
                .collect(),
            _ => Vec::new(),
        };
        if module.amiga {
            crate::paula::prepare();
        }
        // ProTracker plays a sample looped from its start through to the
        // end the first time, past where the loop ends: laid out here as
        // the whole sample, then the loop. (Soundtracker's 15-sample files
        // play only the loop, as do other trackers' MODs.)
        let tails = module.format == Format::Mod
            && module.type_name == "mod"
            && module.samples.len() > 15
            && module.quirks.has(Quirk::SampleSwap);
        let waves = module
            .samples
            .iter_mut()
            .enumerate()
            .map(|(index, sample)| {
                let (frames, loop_) = (sample.data.len() as u32, sample.loop_);
                let lead = tails && sample.right.is_empty() && loop_.is_active() && loop_.start == 0 && loop_.end < frames;
                if !lead {
                    let mut prepared = Prepared::take_with(sample, turn, backwards, held);
                    match rests {
                        Rests::Never => {}
                        Rests::OnLast => prepared.rest(None),
                        Rests::OnNext => {
                            if let Some(value) = nexts[index].filter(|&value| value != 0) {
                                prepared.rest(Some(value));
                            }
                        }
                    }
                    return prepared;
                }
                sample.data.extend_from_within(..loop_.end as usize);
                sample.loop_ = Loop { start: frames, end: frames + loop_.end, ..loop_ };
                let mut prepared = Prepared::take_with(sample, turn, backwards, held);
                sample.loop_ = loop_;
                prepared.frames = frames;
                prepared
            })
            .collect();
        let scripted = module.instruments.iter().any(|instrument| instrument.synth.is_some());
        let mut song = Arc::new(Song { module, waves, scripted, duration: OnceLock::new() });
        if suspect {
            // Read as tempos, do the song's Fxx commands make it implausibly
            // long? Then they were speeds, unless that makes it longer yet.
            let length = |song: &Arc<Song>| Player::new(song.clone(), 48_000).skip_to_end(LONGEST_SONG);
            let as_tempos = length(&song);
            if as_tempos >= VBLANK_SUSPICIOUS {
                let Some(inner) = Arc::get_mut(&mut song) else { return song };
                inner.module.quirks.set(Quirk::VblankTiming);
                if length(&song) >= as_tempos {
                    if let Some(inner) = Arc::get_mut(&mut song) {
                        inner.module.quirks.unset(Quirk::VblankTiming);
                    }
                } else if let Some(inner) = Arc::get_mut(&mut song) {
                    inner.module.tracker = "ProTracker (VBlank)".to_string();
                }
            }
        }
        song
    }

    /// Whether any sample is in stereo, for which a channel's own signal is
    /// worth having in stereo (see [`Player::render`]).
    pub fn has_stereo_samples(&self) -> bool {
        self.waves.iter().any(|wave| wave.main.is_stereo())
    }

    /// Frames in a sample as it was loaded.
    pub fn sample_frames(&self, sample: usize) -> u32 {
        self.waves.get(sample).map_or(0, |wave| wave.frames)
    }

    /// A sample's frames as they play, its sustain loop held if it has one:
    /// those before its loop, then the loop once (a ping-pong loop unrolled,
    /// there and back), with where the loop begins in them, if it has one.
    /// The left channel of a stereo sample. For working out what a sample
    /// sounds like; `None` for a sample the song lacks.
    pub fn sample_wave(&self, sample: usize) -> Option<(&[i16], Option<usize>)> {
        let prepared = self.waves.get(sample)?;
        let wave = prepared.sustain.as_ref().unwrap_or(&prepared.main);
        // (One that only rests where it ends has no loop to speak of.)
        let end = if wave.rests { wave.loop_start } else { wave.end };
        let frames = wave.data.get(GUARD_BEFORE..GUARD_BEFORE + end as usize)?;
        Some((frames, (wave.loops() && !wave.rests).then_some(wave.loop_start as usize)))
    }

    /// How long the song plays before it ends or returns to a row it has
    /// already played, in seconds. Found by running the sequencer with the
    /// mixer switched off, so it costs a few milliseconds the first time.
    pub fn duration(self: &Arc<Self>) -> f64 {
        *self.duration.get_or_init(|| {
            let mut player = Player::new(self.clone(), 48_000);
            player.set_repeat(false);
            player.skip_to_end(LONGEST_SONG)
        })
    }
}

/// Makes the invariants the player relies on true of any module, however
/// odd the file it came from: every index it follows is in range.
fn sanitise(module: &mut Module) {
    module.channels = module.channels.clamp(1, 256);
    module.channel_settings.resize(module.channels, Default::default());
    // A pattern without rows stands for one the file does not have: the
    // orders that name it are passed over, as markers are.
    for order in &mut module.orders {
        if module.patterns.get(*order as usize).is_some_and(|pattern| pattern.rows == 0) {
            *order = ORDER_SKIP;
        }
    }
    for pattern in &mut module.patterns {
        pattern.rows = pattern.rows.clamp(1, MAX_ROWS);
        pattern.cells.resize(pattern.rows * module.channels, Default::default());
    }
    if module.orders.is_empty() {
        module.orders.push(0);
    }
    if module.restart >= module.orders.len() {
        module.restart = 0;
    }
    module.initial_speed = module.initial_speed.clamp(1, 255);
    module.initial_tempo = module.initial_tempo.clamp(1, 65_535);
    module.initial_tempo_fraction = module.initial_tempo_fraction.min(TEMPO_UNIT - 1);
    module.global_volume = module.global_volume.min(128);
    // (Scream Tracker's mono mix goes to twice as much.)
    module.mix_volume = module.mix_volume.min(if module.type_name == "s3m" { 254 } else { 128 });
    module.pan_separation = module.pan_separation.min(128);
    if module.rows_per_beat == 0 {
        module.rows_per_beat = 4;
    }
    if module.rows_per_measure == 0 {
        module.rows_per_measure = 16;
    }

    for sample in &mut module.samples {
        let length = sample.data.len() as u32;
        for loop_ in [&mut sample.loop_, &mut sample.sustain] {
            loop_.end = loop_.end.min(length);
            if loop_.start >= loop_.end {
                *loop_ = Default::default();
            }
        }
        sample.volume = sample.volume.min(64);
        sample.global_volume = sample.global_volume.min(64);
        if sample.c5_speed == 0 {
            sample.c5_speed = 8363;
        }
    }

    let leaps = crate::player::fasttrackers_own(module);
    for instrument in &mut module.instruments {
        sanitise_instrument(instrument, leaps);
    }
    if module.instruments.is_empty() {
        module.use_instruments = false;
    }
}

/// `leaps`: envelope loops may end before they start, as FastTracker 2 has them.
fn sanitise_instrument(instrument: &mut Instrument, leaps: bool) {
    instrument.keymap.resize(120, (0, 0));
    // A sample number the file has no sample for stays as it is: to
    // Impulse Tracker that is a key with a (silent) sample, not a key with
    // none, and the two play differently. The player checks the number.
    for (index, (note, _)) in instrument.keymap.iter_mut().enumerate() {
        if !(1..=120).contains(note) {
            *note = index as u8 + 1;
        }
    }
    instrument.global_volume = instrument.global_volume.min(128);
    for envelope in
        [&mut instrument.volume_envelope, &mut instrument.panning_envelope, &mut instrument.pitch_envelope]
    {
        sanitise_envelope(envelope, leaps);
    }
}

fn sanitise_envelope(envelope: &mut Envelope, leaps: bool) {
    envelope.points.truncate(32);
    // Ticks must not run backwards.
    let mut last = 0;
    for point in &mut envelope.points {
        point.tick = point.tick.max(last);
        last = point.tick;
        point.value = point.value.min(64);
    }
    if envelope.points.is_empty() {
        envelope.enabled = false;
    }
    let count = envelope.points.len() as u8;
    let valid = |range: Option<(u8, u8)>| range.filter(|(start, end)| start <= end && *end < count);
    if !(leaps && envelope.loop_.is_some_and(|(start, end)| start.max(end) < count)) {
        envelope.loop_ = valid(envelope.loop_);
    }
    envelope.sustain = valid(envelope.sustain);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Cell, Pattern};

    #[test]
    fn orders_naming_a_pattern_without_rows_are_passed_over() {
        let mut module = Module::new(Format::S3m);
        module.channels = 1;
        module.patterns = vec![Pattern { rows: 2, cells: vec![Cell::default(); 2] }, Pattern::default()];
        module.orders = vec![1, 0, 1];
        let song = Song::new(module);
        assert_eq!(song.module.orders, [ORDER_SKIP, 0, ORDER_SKIP]);
        // The pattern itself stays, with a row to show.
        assert_eq!(song.module.patterns[1].rows, 1);
        let player = Player::new(song.clone(), 48_000);
        assert_eq!((player.order(), player.pattern()), (1, 0));
        // Two rows of six ticks at 125 beats per minute.
        assert!((song.duration() - 0.24).abs() < 0.001, "{}", song.duration());
    }

    #[test]
    fn a_samples_wave_is_its_frames_up_to_the_end_of_its_loop() {
        use crate::module::{LoopKind, Sample};
        let mut module = Module::new(Format::It);
        module.channels = 1;
        let data: Vec<i16> = (0..10).collect();
        let sample = |loop_| Sample { data: data.clone(), loop_, ..Sample::default() };
        module.samples = vec![
            sample(Loop::default()),
            sample(Loop { kind: LoopKind::Forward, start: 2, end: 6 }),
            sample(Loop { kind: LoopKind::PingPong, start: 6, end: 9 }),
        ];
        let song = Song::new(module);
        assert_eq!(song.sample_wave(0), Some((&data[..], None)));
        assert_eq!(song.sample_wave(1), Some((&data[..6], Some(2))));
        // Up to 8, then Impulse Tracker's cycle: 9 (the frame after the
        // loop, read at the turn), 8, 7, 7 (twice at the bottom), 8.
        let (frames, start) = song.sample_wave(2).unwrap();
        assert_eq!((frames, start), (&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 8, 7, 7, 8][..], Some(9)));
        assert_eq!(song.sample_wave(3), None);
    }
}
