//! Impulse Tracker's way with the note and instrument columns.
//!
//! Impulse Tracker keeps, for each channel, the instrument and sample in
//! use, the last note played and the last note asked for, and an
//! instrument number may arrive before, with or after the note it is for.
//! What a cell does depends on all of these, on whether the channel's note
//! is still sounding, and on the song's "old effects" and "compatible Gxx"
//! switches. The rules here are the tracker's own, as far as they are
//! known; other formats take the simpler road in `Player::trigger`.

use super::effects::Fx;
use super::voice::EnvelopeCursor;
use super::{Player, recall};
use crate::mixer::{Cursor, FRAC_BITS, Filter, Gains};
use crate::module::{
    DuplicateAction, DuplicateCheck, Instrument, Module, NOTE_CUT, NOTE_MAX, NOTE_NONE, NOTE_OFF, NewNoteAction,
    Oscillator, Sample, VolCmd,
};
use crate::quirks::Quirk;
use crate::song::Song;
use crate::tables::{digibooster_waveform, impulse_random, impulse_waveform, modplug_waveform};

fn is_note(note: u8) -> bool {
    (1..=NOTE_MAX).contains(&note)
}

impl Player {
    /// The channel's note is making sound: it has not been cut, has not
    /// faded away and has not run off the end of its sample.
    pub(super) fn sounding(&self, channel: usize) -> bool {
        let voice = &self.voices[channel];
        voice.active && !voice.dying
    }

    /// The instrument a number names, when the song has instruments.
    fn instrument_named<'a>(&self, module: &'a Module, number: usize) -> Option<&'a Instrument> {
        if module.use_instruments { module.instruments.get(number.wrapping_sub(1)) } else { None }
    }

    /// The one-based sample an instrument or sample number plays `note`
    /// with, or 0 for none.
    fn sample_number(&self, module: &Module, number: usize, note: u8) -> usize {
        if module.use_instruments {
            match module.instruments.get(number.wrapping_sub(1)) {
                Some(instrument) if is_note(note) => instrument.keymap[note as usize - 1].1 as usize,
                _ => 0,
            }
        } else if number <= module.samples.len() {
            number
        } else {
            0
        }
    }

    /// Looks a cell over before anything in it happens. In a song with
    /// instruments, a note whose instrument has no sample for it takes the
    /// whole cell with it, effects and all: Impulse Tracker gives up on the
    /// cell as soon as it finds nothing to play.
    pub(super) fn impulse_cell(&mut self, module: &Module, channel: usize, cell: crate::module::Cell) -> crate::module::Cell {
        // A tremor mutes only on rows that have one.
        self.channels[channel].tremor_muted = false;
        if self.quirks.has(Quirk::ModPlugOscillators) {
            self.channels[channel].panbrello_hold = 0;
        }
        if !self.quirks.has(Quirk::EmptyKeySwallowsCell) {
            return cell;
        }
        let number = cell.instrument as usize;
        let Some(instrument) = self.instrument_named(module, number) else { return cell };
        let state = &mut self.channels[channel];
        let note = if cell.note != NOTE_NONE { cell.note } else { state.asked_note };
        if is_note(note) && instrument.keymap[note as usize - 1].1 == 0 {
            state.asked_note = note;
            state.last_note = note;
            state.waiting_instrument = number;
            return crate::module::Cell::default();
        }
        cell
    }

    /// Handles the note, instrument and volume columns of a channel's cell.
    pub(super) fn trigger_impulse(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let cell = self.channels[channel].cell;
        let fx = self.channels[channel].fx;
        let instruments = module.use_instruments;
        let glide = matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_)) || cell.vol_cmd == VolCmd::TonePorta;
        let mut note = cell.note;
        let mut number = cell.instrument as usize;
        // Whether a note was sounding as the row began: making way for a
        // new note does not change the answer.
        let playing = self.sounding(channel);

        if number != 0 {
            self.channels[channel].waiting_instrument = number;
        }
        // An instrument that does not exist plays nothing, and nor do the
        // notes after it that name no other.
        if instruments && (note == NOTE_NONE || is_note(note)) {
            let named = if number != 0 { number } else { self.channels[channel].seen_instrument };
            if named > module.instruments.len() {
                note = NOTE_NONE;
                number = 0;
            }
        }

        let alone = note == NOTE_NONE && number != 0;
        if alone {
            // An instrument number on its own brings the default volume back.
            let state = &mut self.channels[channel];
            let sample = if instruments { state.sample_number } else { number };
            if let Some(sample) = module.samples.get(sample.wrapping_sub(1)) {
                state.volume = sample.volume as i32;
            }
        }
        // Whether it also starts the envelopes over depends on the two
        // switches: with "old effects" when there is no portamento, with
        // "compatible Gxx" when there is.
        if instruments && number != 0 && !is_note(note) {
            if (glide && module.compatible_gxx) || (!glide && module.old_effects) {
                let voice = &mut self.voices[channel];
                voice.reset_envelopes();
                voice.fade = 65536;
            }
        }
        if alone {
            // A different instrument, or the same one once its note has
            // ended, plays the channel's last note again.
            let ended = !playing;
            let state = &self.channels[channel];
            let differs = if instruments { state.instrument != number } else { state.sample_number != number };
            if differs || ended {
                note = state.pattern_note;
            }
        }

        if note > NOTE_MAX {
            // Note off, cut or fade: an instrument number beside it only
            // recalls the default volume, unless "old effects" is on.
            if number != 0 && self.quirks.has(Quirk::ModPlugLevels) {
                let last = self.channels[channel].last_note;
                let sample = self.sample_number(module, number, last);
                if let Some(sample) = module.samples.get(sample.wrapping_sub(1)) {
                    self.channels[channel].volume = sample.volume as i32;
                }
            } else if number != 0 {
                // Impulse Tracker reads the number as a sample's, whatever
                // the instrument holds; there being no such sample, the
                // volume falls to nothing.
                self.channels[channel].volume = module.samples.get(number - 1).map_or(0, |sample| sample.volume as i32);
            }
            if !module.old_effects {
                number = 0;
            }
        }

        let asked_before = self.channels[channel].asked_note;
        if is_note(note) {
            let state = &mut self.channels[channel];
            state.asked_note = note;
            state.last_note = note;
            if !glide {
                self.make_way(song, channel, number, note);
            }
            // The last note's own panning gives way to the channel's.
            let state = &mut self.channels[channel];
            if let Some((pan, surround)) = state.restore_pan.take() {
                state.pan = pan;
                state.surround = surround;
            }
        }

        // A sample number alone under a glide, on a note that was let go
        // and so forgotten: Impulse Tracker still hands the sounding note
        // the new sample, from its top.
        let forgotten = alone
            && glide
            && !instruments
            && playing
            && self.channels[channel].asked_note == NOTE_NONE
            && self.channels[channel].sample_number != number
            && is_note(self.channels[channel].last_note)
            && !self.quirks.has(Quirk::ModPlugOscillators);
        if forgotten {
            self.channels[channel].asked_note = self.channels[channel].last_note;
        }
        if number != 0 {
            let before = self.channels[channel].sample_number;
            self.change_instrument(song, channel, number, glide, true, playing);
            if forgotten {
                self.channels[channel].asked_note = NOTE_NONE;
                if before != self.channels[channel].sample_number {
                    self.voices[channel].cursor.position = 0;
                }
            }
            if is_note(note) {
                let state = &mut self.channels[channel];
                state.waiting_instrument = 0;
                // A glide onto another sample starts that sample from its top.
                if before != state.sample_number {
                    let voice = &mut self.voices[channel];
                    voice.cursor.position = 0;
                    // Without instruments it is a new note to the mixer,
                    // too: the filter forgets its past, and whether to
                    // filter at all is asked again.
                    if glide && !instruments {
                        voice.filter = Default::default();
                    }
                }
            }
        }

        if note != NOTE_NONE {
            let waiting = self.channels[channel].waiting_instrument;
            if number == 0 && waiting != 0 && is_note(note) {
                // An instrument number that came earlier is taken up now,
                // by the sample the note before this one would have played.
                let state = &mut self.channels[channel];
                if is_note(asked_before) {
                    state.asked_note = asked_before;
                }
                let nothing_yet = state.sample_number == 0 && state.instrument == 0;
                self.change_instrument(song, channel, waiting, glide, nothing_yet, playing);
                let state = &mut self.channels[channel];
                state.asked_note = note;
                state.waiting_instrument = 0;
            }
            self.change_note(song, channel, note, glide, playing);
        }

        if matches!(fx, Fx::Offset(_)) || cell.vol_cmd == VolCmd::Offset {
            self.offset_impulse(song, channel);
        }

        let state = &mut self.channels[channel];
        match cell.vol_cmd {
            VolCmd::Volume => state.volume = (cell.vol as i32).min(64),
            VolCmd::Panning => {
                state.pan = (cell.vol as i32 * 4).min(255);
                state.surround = false;
                state.restore_pan = None;
                state.panbrello_hold = 0;
                self.voices[channel].pan_offset = 0;
            }
            VolCmd::FineUp | VolCmd::FineDown => {
                // The volume column's slides keep a memory of their own.
                let amount = recall(&mut state.mem_volcol_slide, cell.vol) as i32;
                let delta = if cell.vol_cmd == VolCmd::FineUp { amount } else { -amount };
                state.volume = (state.volume + delta).clamp(0, 64);
            }
            VolCmd::SlideUp | VolCmd::SlideDown => {
                // The slide itself waits for the later ticks, but its
                // parameter is remembered now, later ticks or none.
                recall(&mut state.mem_volcol_slide, cell.vol);
            }
            VolCmd::VibratoSpeed => state.vibrato_speed = cell.vol,
            _ => {}
        }
        if cell.instrument != 0 {
            state.seen_instrument = cell.instrument as usize;
        }
    }

    /// A new note is about to start: the notes the channel has sounding
    /// or left ringing get their duplicate checks, and the one sounding
    /// its new-note action.
    fn make_way(&mut self, song: &Song, channel: usize, number: usize, note: u8) {
        let module = &song.module;
        if !module.use_instruments {
            // Without instruments a new note simply cuts the old.
            self.part_with(song, channel, NewNoteAction::Cut);
            return;
        }
        let state = &self.channels[channel];
        let number = if number > module.instruments.len() { 0 } else { number };
        // With no instrument named, the one in use still counts.
        let instrument = if number != 0 { number } else { state.instrument };
        let mut sample = state.sample_number;
        if let Some(definition) = module.instruments.get(instrument.wrapping_sub(1)) {
            sample = definition.keymap[note as usize - 1].1 as usize;
            if sample == 0 {
                // Nothing will play, so nothing gives way.
                return;
            }
        }

        // Each earlier note is judged by its own instrument's check,
        // against a new note of that same instrument. The channel's own
        // note counts too, by the channel's memory of it, which a note-off
        // or cut has cleared.
        let (own_instrument, own_note, own_sample) = (state.instrument, state.pattern_note, state.sample_number);
        let first = self.channels.len();
        let mut silence_channel = false;
        for index in 0..self.voices.len() {
            let own = index == channel;
            let voice = &mut self.voices[index];
            if !own && (index < first || !voice.active || voice.channel != channel) {
                continue;
            }
            let (theirs, their_note, their_sample) =
                if own { (own_instrument, own_note, own_sample) } else { (voice.instrument, voice.pattern_note, voice.sample + 1) };
            let Some(definition) = module.instruments.get(theirs.wrapping_sub(1)) else { continue };
            let duplicate = instrument == theirs
                && match definition.duplicate_check {
                    DuplicateCheck::Off => false,
                    DuplicateCheck::Note => their_note == note,
                    DuplicateCheck::Sample => sample == their_sample,
                    DuplicateCheck::Instrument => true,
                };
            if !duplicate {
                continue;
            }
            match definition.duplicate_action {
                DuplicateAction::Cut => {
                    voice.release(song, module);
                    voice.dying = true;
                    silence_channel |= own;
                }
                DuplicateAction::Off => voice.release(song, module),
                DuplicateAction::Fade => voice.fading = true,
            }
        }
        if silence_channel {
            // The cut reaches the channel's own volume, which the new note
            // inherits unless its instrument number or volume column sets it.
            self.channels[channel].volume = 0;
        }

        let action = self.voices[channel].new_note_action;
        self.part_with(song, channel, action);
    }

    /// Moves the channel's sounding note into the background, to end as
    /// `action` says. The channel keeps the note's envelope positions and
    /// switches, for the next note to carry on from.
    fn part_with(&mut self, song: &Song, channel: usize, action: NewNoteAction) {
        if !self.voices[channel].active {
            return;
        }
        let slot = self.background_slot();
        let mut voice = self.voices[channel].clone();
        self.voices[channel].active = false;
        voice.foreground = false;
        voice.pattern_note = self.channels[channel].pattern_note;
        match action {
            NewNoteAction::Cut => voice.dying = true,
            NewNoteAction::Continue => {}
            NewNoteAction::Off => voice.release(song, &song.module),
            NewNoteAction::Fade => voice.fading = true,
        }
        if self.channels[channel].volume == 0 {
            voice.dying = true;
        }
        self.voices[slot] = voice;
    }

    /// Takes an instrument number: the channel's instrument, sample,
    /// default volume and envelopes change as Impulse Tracker has them
    /// change, which may be under a note that carries on sounding.
    fn change_instrument(
        &mut self,
        song: &Song,
        channel: usize,
        number: usize,
        glide: bool,
        update_volume: bool,
        playing: bool,
    ) {
        let module = &song.module;
        let cell = self.channels[channel].cell;
        let note = self.channels[channel].asked_note;
        if note == NOTE_NONE {
            return;
        }
        let instruments = module.use_instruments;
        let definition = self.instrument_named(module, number);
        let mut sample;
        if let (Some(definition), true) = (definition, is_note(note)) {
            sample = definition.keymap[note as usize - 1].1 as usize;
            if sample == 0 {
                // No sample for this key: only the instrument is noted.
                self.channels[channel].instrument = number;
                return;
            }
        } else if instruments {
            if note <= NOTE_MAX {
                let state = &mut self.channels[channel];
                state.instrument = 0;
                state.waiting_instrument = 0;
            }
            return;
        } else {
            sample = number;
        }

        let state = &mut self.channels[channel];
        let sample_before = state.sample_number;
        let mut instrument_changed = instruments && state.instrument != number;
        let sample_changed = sample_before != 0 && sample != sample_before;
        if sample_changed && glide && module.compatible_gxx && playing {
            // "Compatible Gxx": a glide never changes the sample.
            sample = sample_before;
        }
        // An instrument number alone, for the instrument already playing
        // but landing on another of its samples: the sample plays on, with
        // the other's default volume.
        let volume_only = instruments && !instrument_changed && sample_changed && playing && !is_note(cell.note);
        if !playing {
            instrument_changed = true;
        }
        state.instrument = if instruments { number } else { 0 };
        // The note sounding takes the instrument's envelopes from here on,
        // whatever becomes of its sample.
        let previous_instrument = self.voices[channel].instrument;
        self.voices[channel].instrument = state.instrument;
        if update_volume {
            state.volume = module.samples.get(sample.wrapping_sub(1)).map_or(0, |sample| sample.volume as i32);
        }
        if volume_only {
            return;
        }
        state.waiting_instrument = 0;

        if !self.quirks.has(Quirk::NotePanning) {
            // Elsewhere the instrument number brings its panning, to stay.
            self.default_pan(channel, definition, module.samples.get(sample.wrapping_sub(1)));
            self.channels[channel].restore_pan = None;
        }
        let state = &mut self.channels[channel];
        let voice = &mut self.voices[channel];
        if let Some(definition) = definition {
            if instrument_changed {
                voice.new_note_action = definition.new_note_action;
            }
            // Envelopes start over when nothing is sounding, on a glide
            // with "compatible Gxx", and with "old effects" on a released
            // note; an envelope that carries keeps its place unless the
            // instrument changed or the note had faded right out.
            let released = voice.key_off || voice.fading;
            let reset =
                !voice.active || (glide && module.compatible_gxx) || (!glide && released && module.old_effects);
            if reset {
                let always = voice.fade == 0 || instrument_changed || !is_note(cell.note);
                if always || !definition.volume_envelope.carry {
                    voice.volume_envelope = EnvelopeCursor::default();
                }
                if always || !definition.panning_envelope.carry {
                    voice.panning_envelope = EnvelopeCursor::default();
                }
                if always || !definition.pitch_envelope.carry {
                    voice.pitch_envelope = EnvelopeCursor::default();
                }
            } else if !definition.volume_envelope.enabled {
                voice.volume_envelope = EnvelopeCursor::default();
            }
        }
        let Some(data) = module.samples.get(sample.wrapping_sub(1)) else {
            // A number with no sample behind it is a silent sample all the
            // same: whatever was sounding stops.
            state.sample_number = sample;
            if sample != 0 {
                voice.active = false;
                voice.key_off = false;
                voice.fading = false;
            }
            return;
        };

        let was_key_off = voice.key_off;
        if glide && sample == sample_before {
            // A glide within the same sample leaves the note as it is.
            if instrument_changed && definition.is_some() {
                voice.key_off = false;
                voice.fading = false;
            }
            if voice.active {
                return;
            }
            voice.key_off = false;
            voice.fading = false;
        } else {
            voice.key_off = false;
            voice.fading = false;
            if let Some(definition) = definition {
                voice.volume_envelope_on = definition.volume_envelope.enabled;
                voice.panning_envelope_on = definition.panning_envelope.enabled;
                voice.pitch_envelope_on = definition.pitch_envelope.enabled;
                if let Some(cutoff) = definition.cutoff {
                    state.cutoff = cutoff;
                }
                if let Some(resonance) = definition.resonance {
                    state.resonance = resonance;
                }
            }
        }
        if cell.note == NOTE_OFF && module.old_effects && sample_changed {
            // "Old effects": a note-off with another sample's number keeps
            // the sample playing, with the other's volume and panning.
            state.volume = data.volume as i32;
            self.default_pan(channel, None, Some(data));
            // The level stays the old instrument's.
            let voice = &mut self.voices[channel];
            voice.level_instrument = voice.level_instrument.or(Some(previous_instrument));
            return;
        }

        // From here the channel plays the new sample, in place of the old
        // one if a note is sounding.
        state.sample_number = sample;
        state.sample = sample - 1;
        // The pitch stays where it was; only notes played from now on
        // follow the new sample's tuning.
        state.c5_speed = data.c5_speed;
        state.has_target = false;
        voice.vibrato_position = 0;
        voice.vibrato_depth = 0;
        // A note that had stopped is given its sample back, and picks up
        // where it stopped unless a note beside the number starts it over.
        if !voice.active {
            voice.active = true;
            voice.dying = false;
            voice.stopping = false;
            voice.foreground = true;
            voice.channel = channel;
            voice.gains = Gains::default();
            voice.sample = usize::MAX;
        }
        {
            // Another sample plays forwards.
            if voice.sample != sample - 1 && voice.layout != crate::wave::Layout::Forwards {
                if let Some(old) = song.waves.get(voice.sample) {
                    voice.cursor.position = old.turn_around(voice.cursor.position, voice.layout, crate::wave::Layout::Forwards);
                }
                voice.layout = crate::wave::Layout::Forwards;
            }
            let prepared = &song.waves[sample - 1];
            let hold = prepared.sustain.is_some() && (!glide || (definition.is_some() && !was_key_off));
            let wave = if hold { prepared.sustain.as_ref().unwrap_or(&prepared.main) } else { &prepared.main };
            if voice.sample != sample - 1 || voice.in_sustain != hold {
                let frames = (voice.cursor.position >> FRAC_BITS) as u32;
                let limit = if wave.loops() { wave.loop_end } else { wave.end };
                if frames >= limit {
                    voice.cursor.position = 0;
                }
            }
            voice.sample = sample - 1;
            voice.instrument = state.instrument;
            voice.in_sustain = hold;
            if wave.is_empty() {
                voice.active = false;
            }
        }
    }

    /// Plays a note, or glides to it, or takes a note-off, cut or fade.
    fn change_note(&mut self, song: &Song, channel: usize, note: u8, mut glide: bool, playing: bool) {
        let module = &song.module;
        let cell = self.channels[channel].cell;
        let state = &self.channels[channel];
        let definition = self.instrument_named(module, state.instrument);
        let mut sample = state.sample_number;
        let mut play = note;
        if let (Some(definition), true) = (definition, is_note(note)) {
            let (mapped, number) = definition.keymap[note as usize - 1];
            if number == 0 {
                // A key with no sample is ignored.
                return;
            }
            sample = number as usize;
            play = mapped;
        }

        if note > NOTE_MAX {
            let voice = &mut self.voices[channel];
            match note {
                NOTE_OFF => {
                    voice.release(song, module);
                    // "Old effects": beside an instrument number the note
                    // leaves its sustain loop but is not released.
                    if !glide && module.old_effects && cell.instrument != 0 {
                        voice.key_off = false;
                        voice.fading = false;
                    }
                }
                NOTE_CUT => voice.cut(),
                _ => {
                    if module.use_instruments {
                        voice.fading = true;
                    }
                }
            }
            // The channel forgets its note: an instrument number alone
            // will not play it again.
            let state = &mut self.channels[channel];
            state.pattern_note = NOTE_NONE;
            state.asked_note = NOTE_NONE;
            return;
        }

        let data = module.samples.get(sample.wrapping_sub(1));
        if glide && !playing && self.quirks.has(Quirk::GlideNeedsNote) {
            // Nothing to glide from: the note simply plays.
            glide = false;
        }
        let state = &mut self.channels[channel];
        if let (false, Some(data)) = (glide, data) {
            state.c5_speed = data.c5_speed;
            // (Only formats with their own pitch rules have a finetune.)
            state.finetune = data.finetune;
        }
        state.pattern_note = note;
        state.note = play;
        state.waiting_instrument = 0;
        state.panbrello_hold = 0;
        let (c5_speed, finetune) = (state.c5_speed, state.finetune);
        let fallback = Sample::default();
        let period = self.note_period(module, play, data.unwrap_or(&fallback), c5_speed, finetune);
        let period = period.map(|period| self.clamp_period(module, period));

        // The instrument's and the sample's own panning hold for this note.
        if self.quirks.has(Quirk::NotePanning) {
            self.default_pan(channel, definition, data);
        }
        let state = &mut self.channels[channel];
        if let Some(definition) = definition {
            if definition.pitch_pan_separation != 0 {
                // Pitch-pan separation spreads notes across the stereo field.
                if state.restore_pan.is_none() {
                    state.restore_pan = Some((state.pan, state.surround));
                }
                let distance = note as i32 - 1 - definition.pitch_pan_centre as i32;
                state.pan = (state.pan + distance * definition.pitch_pan_separation as i32 / 2).clamp(0, 255);
            }
        }

        let voice = &mut self.voices[channel];
        if !glide {
            voice.volume_swing = 0;
            voice.pan_offset = 0;
            if let Some(definition) = definition {
                voice.new_note_action = definition.new_note_action;
                if !definition.volume_envelope.carry {
                    voice.volume_envelope = EnvelopeCursor::default();
                }
                if !definition.panning_envelope.carry {
                    voice.panning_envelope = EnvelopeCursor::default();
                }
                if !definition.pitch_envelope.carry {
                    voice.pitch_envelope = EnvelopeCursor::default();
                }
                // Random variation of volume and panning. Impulse Tracker
                // draws both numbers for every note, varied or not, and
                // rounds down.
                if !self.quirks.has(Quirk::ModPlugOscillators) {
                    let volume = impulse_random(&mut self.impulse_seed) as i8 as i32;
                    let pan = impulse_random(&mut self.impulse_seed) as i8 as i32;
                    if definition.volume_swing != 0 {
                        voice.volume_swing = (((volume * definition.volume_swing as i32) >> 6) + 1) * 64 / 199;
                    }
                    if definition.pan_swing != 0 {
                        voice.pan_offset = ((pan * definition.pan_swing as i32) >> 7) * 4;
                    }
                } else if definition.volume_swing != 0 || definition.pan_swing != 0 {
                    let mut next = || {
                        self.random ^= self.random << 13;
                        self.random ^= self.random >> 17;
                        self.random ^= self.random << 5;
                        (self.random & 0xFF) as i32 - 128
                    };
                    // In sixty-fourths of the note's own volume, and in
                    // panning positions.
                    voice.volume_swing = (next() * definition.volume_swing as i32 / 64 + 1) * 64 / 199;
                    voice.pan_offset = next() * definition.pan_swing as i32 / 32;
                }
            }
        }
        let (Some(_), Some(period)) = (data, period) else { return };

        if glide {
            state.target_period = period;
            state.has_target = true;
        } else {
            state.period = period;
        }
        // The sample starts from its top, unless this is a glide and
        // there is a note to glide from.
        if !glide || !voice.active {
            let was_active = voice.active;
            state.sample_number = sample;
            state.sample = sample - 1;
            let digibooster = module.oscillator == Oscillator::DigiBooster;
            if state.vibrato_wave < 4 && !digibooster {
                state.vibrato_position = 0;
            }
            if self.quirks.has(Quirk::ModPlugOscillators) || digibooster {
                if state.vibrato_wave < 4 && !module.old_effects {
                    state.vibrato_position = 0x10;
                }
                if state.tremolo_wave < 4 {
                    state.tremolo_position = 0;
                }
            }
            let prepared = &song.waves[sample - 1];
            voice.active = !prepared.main.is_empty();
            voice.foreground = true;
            voice.dying = false;
            voice.stopping = false;
            voice.fresh = true;
            voice.channel = channel;
            voice.sample = sample - 1;
            voice.instrument = state.instrument;
            voice.pattern_note = note;
            voice.in_sustain = prepared.sustain.is_some();
            voice.layout = crate::wave::Layout::Forwards;
            voice.cursor = Cursor::default();
            voice.paula = Default::default();
            voice.audition_fade = 0;
            if !glide || !was_active {
                voice.gains = Gains::default();
            }
            if !glide {
                // A note proper starts with its filter at rest.
                voice.filter = Filter::default();
                voice.vibrato_position = 0;
                voice.vibrato_depth = 0;
            }
        }

        // A note ends any fade; a glide does so only with "compatible Gxx"
        // and an instrument number, and otherwise leaves a released note
        // released.
        let faded = voice.fading && voice.fade == 0;
        if !glide || faded || (module.compatible_gxx && cell.instrument != 0) {
            if faded {
                voice.reset_envelopes();
            }
            if faded || !glide || !module.compatible_gxx || cell.instrument != 0 {
                voice.fading = false;
                voice.fade = 65536;
            }
        }
        if !glide || (module.compatible_gxx && cell.instrument != 0) {
            voice.key_off = false;
        }
    }

    /// Gives the channel the default panning of an instrument and of a
    /// sample, the sample's winning. It holds until the next note, when
    /// the channel's own panning returns.
    fn default_pan(&mut self, channel: usize, instrument: Option<&Instrument>, sample: Option<&Sample>) {
        let pan = sample.and_then(|sample| sample.panning).or(instrument.and_then(|instrument| instrument.default_pan));
        let Some(pan) = pan else { return };
        let state = &mut self.channels[channel];
        state.restore_pan = Some((state.pan, state.surround));
        state.pan = pan as i32;
        state.surround = false;
    }

    /// One tick of `Ixy`: `x` ticks on, `y` ticks off (one more of each
    /// with "old effects"). The count carries on from row to row and from
    /// note to note, and waits while no note is held.
    pub(super) fn tremor_impulse(&mut self, song: &Song, channel: usize, parameter: u8, first_tick: bool) {
        let (mut on, mut off) = (parameter >> 4, parameter & 15);
        if !song.module.old_effects {
            on = on.saturating_sub(1);
            off = off.saturating_sub(1);
        }
        let held = self.voices[channel].active;
        let state = &mut self.channels[channel];
        // The top bit says a tremor is running, the next that it is in
        // its sounding half; the rest counts the half down.
        const RUNNING: u32 = 0x80;
        const SOUNDING: u32 = 0x40;
        if first_tick {
            state.tremor_count |= RUNNING;
        }
        if state.tremor_count & RUNNING != 0 && held {
            state.tremor_count = if state.tremor_count == RUNNING {
                on as u32 | RUNNING | SOUNDING
            } else if state.tremor_count == RUNNING | SOUNDING {
                off as u32 | RUNNING
            } else {
                state.tremor_count - 1
            };
        }
        state.tremor_muted = state.tremor_count & (RUNNING | SOUNDING) == RUNNING;
    }

    /// One tick of `Qxy`: every `y` ticks the sample starts over, with
    /// the volume changed as `x` says. The count runs from row to row; a
    /// note on the row starts it afresh, and a sample that has run out is
    /// not brought back. The note restarts the way a glide would leave
    /// it: envelopes and fade carry on where they were.
    pub(super) fn retrigger_impulse(&mut self, song: &Song, channel: usize, parameter: u8) {
        // With nothing to remember, the interval is one tick.
        let parameter = if parameter == 0 { 1 } else { parameter };
        let interval = (parameter & 15) as u32;
        let first_tick = self.tick == 0 && self.pass == 0;
        let state = &mut self.channels[channel];
        let mut due = false;
        if first_tick && state.cell.note != NOTE_NONE {
            state.retrigger_count = interval;
        } else {
            state.retrigger_count = state.retrigger_count.saturating_sub(1);
            if state.retrigger_count == 0 {
                state.retrigger_count = interval;
                due = true;
            }
        }
        if !due || !self.voices[channel].active {
            return;
        }
        // Impulse Tracker's volumes run four times finer than ours, and
        // its "two thirds" is ten sixteenths.
        let fine = state.volume * 4;
        let fine = match parameter >> 4 {
            1 => fine - 4,
            2 => fine - 8,
            3 => fine - 16,
            4 => fine - 32,
            5 => fine - 64,
            6 => fine * 10 / 16,
            7 => fine / 2,
            9 => fine + 4,
            10 => fine + 8,
            11 => fine + 16,
            12 => fine + 32,
            13 => fine + 64,
            14 => fine * 3 / 2,
            15 => fine * 2,
            _ => fine,
        };
        let volume = fine.clamp(0, 256) / 4;
        let note = state.asked_note;
        if is_note(note) {
            // The restarted note carries on at the level it had, with no
            // ramp up from silence.
            let gains = self.voices[channel].gains;
            self.part_with(song, channel, NewNoteAction::Cut);
            self.change_note(song, channel, note, true, true);
            self.voices[channel].gains = gains;
        }
        self.channels[channel].volume = volume;
        self.voices[channel].cursor.position = 0;
    }

    /// Runs the MIDI macro a `Zxx` names: below `Z80` the channel's
    /// chosen macro with the parameter put in for `z`, from `Z80` up the
    /// fixed macro of that number. Only what the macro tells the tracker's
    /// own filter is acted on: cutoff and resonance. The sliding kind
    /// (`\xx`) moves towards the value a step a tick and arrives on the
    /// row's last.
    pub(super) fn run_macro(&mut self, song: &Song, channel: usize, parameter: u8, fx: Fx) {
        let module = &song.module;
        let defaults;
        let macros = match &module.macros {
            Some(macros) => macros,
            None => {
                defaults = crate::module::Macros::default();
                &defaults
            }
        };
        let state = &self.channels[channel];
        let text = if parameter < 0x80 {
            macros.parametric.get(state.active_macro as usize)
        } else {
            macros.fixed.get(parameter as usize - 0x80)
        };
        let Some(text) = text else { return };
        if text.is_empty() {
            return;
        }

        // The values a letter can stand for.
        let sample = module.samples.get(state.sample);
        let instrument = self.instrument_named(module, state.instrument);
        let level = (state.volume * 4 * self.global_volume * 2) as i64
            * (state.channel_volume as i64
                * sample.map_or(64, |sample| sample.global_volume as i64)
                * instrument.map_or(128, |instrument| instrument.global_volume as i64)
                / 128)
            >> 20;
        // A muted channel sends nothing for either volume.
        let muted = module.channel_settings.get(channel).is_some_and(|setting| setting.muted);
        let velocity = if muted { 0 } else { (level / 2).clamp(1, 127) as u8 };
        let final_volume = match self.voices[channel].final_volume {
            _ if muted => 0,
            0 => 1,
            level if level >= 128 => level - 1,
            level => level,
        };
        let mut bytes = [0u8; 32];
        let mut count = 0;
        let mut half: Option<u8> = None;
        for letter in text.bytes() {
            let nibble = match letter {
                b'0'..=b'9' => Some(letter - b'0'),
                b'A'..=b'F' => Some(letter - b'A' + 10),
                // The MIDI channel: there is none.
                b'c' => Some(0),
                _ => None,
            };
            let byte = match (nibble, half.take()) {
                (Some(low), Some(high)) => Some(high << 4 | low),
                (Some(high), None) => {
                    half = Some(high);
                    None
                }
                (None, pending) => {
                    // A lone digit before a letter is a byte of its own.
                    if let (Some(digit), true) = (pending, count < bytes.len()) {
                        bytes[count] = digit;
                        count += 1;
                    }
                    match letter {
                        b'z' => Some(parameter),
                        b'n' => Some(state.last_note.saturating_sub(1)),
                        b'v' => Some(velocity),
                        // The volume the mixer last worked out, kept a
                        // MIDI value as the velocity is.
                        b'u' => Some(final_volume),
                        b'x' | b'y' => Some((state.pan / 2).clamp(0, 127) as u8),
                        b'o' => Some(state.mem_offset),
                        b'h' => Some((channel & 0x7F) as u8),
                        b'a' | b'b' | b'p' | b'm' => Some(0),
                        _ => None,
                    }
                }
            };
            if let (Some(byte), true) = (byte, count < bytes.len()) {
                bytes[count] = byte;
                count += 1;
            }
        }

        // Rows left to go, for the sliding kind: it arrives on the last tick.
        let smooth = matches!(fx, Fx::SmoothFilter(_));
        let ticks = (self.speed + self.fine_delay) * self.pattern_delay.max(1);
        let done = self.pass * (self.speed + self.fine_delay) + self.tick;
        let left = ticks.saturating_sub(done).max(1) as i32;
        let approach = |current: u8, target: u8| {
            if smooth && left > 1 {
                (current as f32 + (target as f32 - current as f32) / left as f32).round() as u8
            } else {
                target
            }
        };
        let mut at = 0;
        while at < count {
            if at + 3 < count && bytes[at] == 0xF0 && bytes[at + 1] == 0xF0 {
                let state = &mut self.channels[channel];
                let (what, value) = (bytes[at + 2], bytes[at + 3]);
                if value < 0x80 {
                    match what {
                        0 => state.cutoff = approach(state.cutoff, value),
                        1 => state.resonance = approach(state.resonance, value),
                        _ => {}
                    }
                }
                at += 4;
            } else {
                // Start, stop and reset (FA, FC, FF) open every channel's
                // filter wide, to Impulse Tracker's drivers.
                if matches!(bytes[at], 0xFA | 0xFC | 0xFF) {
                    for state in &mut self.channels {
                        state.cutoff = 127;
                        state.resonance = 0;
                    }
                }
                at += 1;
            }
        }
    }

    /// One tick of vibrato. The oscillator moves on before it is read, on
    /// every tick of the row; "old effects" holds it still on the first
    /// tick, doubles the depth and turns the wave upside down.
    pub(super) fn vibrato_impulse(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let first_tick = self.tick == 0;
        let state = &mut self.channels[channel];
        if let crate::module::Vibrato::Alternating { hertz } = module.vibrato {
            // In hertz, as slide units.
            let (numerator, denominator) = module.slide_hertz.unwrap_or((1, 1));
            let rise = state.vibrato_depth as i64 * hertz as i64 * denominator as i64 / numerator.max(1) as i64;
            state.vibrato_delta = if state.vibrato_position & 1 != 0 { -(rise as i32) } else { 0 };
            state.vibrato_position = state.vibrato_position.wrapping_add(1);
            return;
        }
        if let crate::module::Vibrato::Plain { shift, rests } = module.vibrato {
            if first_tick && rests {
                return;
            }
            let wave = match module.oscillator {
                Oscillator::DigiBooster => digibooster_waveform(state.vibrato_position),
                Oscillator::Family => modplug_waveform(state.vibrato_wave, state.vibrato_position, &mut self.random),
            };
            state.vibrato_delta = wave * state.vibrato_depth as i32 / (1 << shift.min(16));
            if !first_tick {
                state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed);
            }
            return;
        }
        if self.quirks.has(Quirk::ModPlugOscillators) {
            // ModPlug's own: read, then moved on, and upside down.
            let wave = modplug_waveform(state.vibrato_wave, state.vibrato_position, &mut self.random);
            let depth = state.vibrato_depth as i32;
            state.vibrato_delta = wave * depth / if module.old_effects { 64 } else { 128 };
            if !first_tick || !module.old_effects {
                state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed);
            }
            return;
        }
        let wave = if first_tick && module.old_effects {
            // "Old effects" holds the vibrato on the first tick at the
            // last value read, which a note starts again from nothing.
            if is_note(state.cell.note) {
                state.vibrato_last = 0;
            }
            state.vibrato_last
        } else {
            state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed.wrapping_mul(4));
            impulse_waveform(state.vibrato_wave, state.vibrato_position, &mut self.impulse_seed)
        };
        state.vibrato_last = wave;
        let depth = state.vibrato_depth as i32;
        // How far the pitch rises, in the units slides use, rounded to
        // the nearest (half up) as Impulse Tracker does: "old effects"
        // doubles the depth and turns the wave upside down.
        let amount = if module.old_effects { -((wave * depth * 8 + 128) >> 8) } else { (wave * depth * 4 + 128) >> 8 };
        // A vibrato in each column makes two of these in a tick, and
        // both count, each slid on its own.
        state.vibrato_split = state.vibrato_delta;
        state.vibrato_delta -= amount;
    }

    /// One tick of tremolo: read, then moved on.
    pub(super) fn tremolo_impulse(&mut self, song: &Song, channel: usize) {
        let first_tick = self.tick == 0;
        let digibooster = song.module.oscillator == Oscillator::DigiBooster;
        let modplug = self.quirks.has(Quirk::ModPlugOscillators) || digibooster;
        let state = &mut self.channels[channel];
        // Impulse Tracker's volumes run four times finer than ours.
        let fine = if digibooster {
            digibooster_waveform(state.tremolo_position) * state.tremolo_depth as i32 / 16
        } else if modplug {
            modplug_waveform(state.tremolo_wave, state.tremolo_position, &mut self.random) * state.tremolo_depth as i32 / 16
        } else {
            impulse_waveform(state.tremolo_wave, state.tremolo_position, &mut self.impulse_seed) * state.tremolo_depth as i32 / 8
        };
        state.tremolo_delta = (fine + 2).div_euclid(4);
        if !first_tick || !song.module.old_effects {
            let step = if modplug { state.tremolo_speed } else { state.tremolo_speed.wrapping_mul(4) };
            state.tremolo_position = state.tremolo_position.wrapping_add(step);
        }
    }

    /// One tick of panbrello. The noise waveform holds each value for as
    /// many ticks as the speed says.
    pub(super) fn panbrello_impulse(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        if self.quirks.has(Quirk::ModPlugOscillators) {
            let position = (state.panbrello_position.wrapping_add(0x10)) >> 2;
            state.panbrello_hold = modplug_waveform(state.panbrello_wave, position, &mut self.random);
            state.panbrello_position = state.panbrello_position.wrapping_add(state.panbrello_speed);
            return;
        }
        // Moved on, then read. The random wave counts down its speed in
        // ticks between draws.
        if state.panbrello_wave & 3 == 3 {
            state.panbrello_position = state.panbrello_position.wrapping_sub(1);
            if state.panbrello_position as i8 <= 0 {
                state.panbrello_position = state.panbrello_speed;
                state.panbrello_hold = impulse_waveform(3, 0, &mut self.impulse_seed);
            }
        } else {
            state.panbrello_position = state.panbrello_position.wrapping_add(state.panbrello_speed);
            state.panbrello_hold = impulse_waveform(state.panbrello_wave, state.panbrello_position, &mut self.impulse_seed);
        }
    }

    /// The panning offset a panbrello leaves behind: it holds its last
    /// value until a note or a panning command.
    pub(super) fn panbrello_offset(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        state.panbrello_delta = if self.quirks.has(Quirk::ModPlugOscillators) {
            (state.panbrello_hold * state.panbrello_depth as i32 + 2) / 8
        } else {
            // In Impulse Tracker's sixty-fourths, rounded half up.
            ((state.panbrello_hold * state.panbrello_depth as i32 * 8 + 128) >> 8) * 4
        };
    }

    /// `Oxx` beside a note, or beside an instrument number alone, which
    /// applies it to the note already sounding.
    fn offset_impulse(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let state = &self.channels[channel];
        let cell = state.cell;
        let note = if cell.instrument != 0 { state.asked_note } else { cell.note };
        if !is_note(note) {
            return;
        }
        if let Some(definition) = self.instrument_named(module, state.instrument) {
            if definition.keymap[note as usize - 1].1 == 0 {
                return;
            }
        }
        // (The volume column's offset counts in steps of 65536 frames.)
        let column = if cell.vol_cmd == VolCmd::Offset { (cell.vol as u32) << 16 } else { 0 };
        let wanted = match state.fx {
            Fx::Offset(_) => state.high_offset + ((state.mem_offset as u32) << 8) + column,
            _ => column,
        };
        let voice = &mut self.voices[channel];
        if !voice.active {
            return;
        }
        let Some(sample) = module.samples.get(voice.sample) else { return };
        let frames = song.sample_frames(voice.sample);
        let loop_ = if voice.in_sustain { sample.sustain } else { sample.loop_ };
        let length = if loop_.is_active() { loop_.end.min(frames) } else { frames };
        let modplug = self.quirks.has(Quirk::ModPlugOscillators);
        if wanted < length {
            voice.cursor.position = (wanted as u64) << FRAC_BITS;
        } else if module.old_effects {
            // "Old effects": an offset past the end plays the very end
            // (Impulse Tracker's last frame, ModPlug's end itself).
            let end = if modplug { length } else { length.saturating_sub(1) };
            voice.cursor.position = (end as u64) << FRAC_BITS;
        } else if modplug {
            voice.cursor.position = 0;
        }
        // Otherwise Impulse Tracker ignores an offset past the end: a new
        // note plays from its start, a gliding one carries on where it is.
    }
}

/// One tick of a tone portamento. Impulse Tracker forgets where it was
/// heading once it has arrived, and an instrument change makes it forget
/// too: a later portamento with no note then has nowhere to go.
pub(super) fn glide(state: &mut super::Channel, amount: u8, rule: super::effects::Slides) {
    if !state.has_target {
        return;
    }
    super::effects::tone_porta(state, amount, rule);
    if state.period == state.target_period {
        state.has_target = false;
    }
}

/// Settles a row's portamento memories and returns its effect with the
/// parameter it will use.
///
/// Impulse Tracker keeps one memory for `Exx` and `Fxx` and, unless the
/// song asks for "compatible Gxx", shares it with `Gxx`; the volume
/// column's `ex`, `fx` and `gx` use the same memories. The effect
/// column's tone portamento is looked at first, then the volume column's,
/// then the volume column's slide, then the effect column's: whichever
/// comes last has the last word, and a slide in one column then moves by
/// what the other left in the memory.
pub(super) fn slide_memories(state: &mut super::Channel, fx: Fx, compatible_gxx: bool) -> Fx {
    let shares = !compatible_gxx;
    let cell = state.cell;
    let effect_glide = matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_));
    let start_glide = |state: &mut super::Channel, mut parameter: u8| {
        if shares {
            if parameter == 0 {
                parameter = state.mem_porta_up;
            }
            state.mem_porta_up = parameter;
        }
        if parameter != 0 {
            state.mem_tone_porta = parameter;
        }
    };
    match fx {
        Fx::TonePorta(parameter) => start_glide(state, parameter),
        Fx::TonePortaVol(_) => start_glide(state, 0),
        _ => {}
    }
    match cell.vol_cmd {
        VolCmd::TonePorta => start_glide(state, crate::tables::IT_VOLUME_PORTA[(cell.vol as usize).min(9)]),
        VolCmd::PortaUp | VolCmd::PortaDown if cell.vol != 0 => {
            state.mem_porta_up = cell.vol.saturating_mul(4);
            if !effect_glide && shares {
                state.mem_tone_porta = state.mem_porta_up;
            }
        }
        _ => {}
    }
    if let Fx::PortaUp(parameter) | Fx::PortaDown(parameter) = fx {
        if parameter != 0 {
            state.mem_porta_up = parameter;
            if shares {
                state.mem_tone_porta = parameter;
            }
        }
    }
    match fx {
        Fx::PortaUp(_) => Fx::PortaUp(state.mem_porta_up),
        Fx::PortaDown(_) => Fx::PortaDown(state.mem_porta_up),
        Fx::TonePorta(_) => Fx::TonePorta(state.mem_tone_porta),
        other => other,
    }
}
