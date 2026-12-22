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
    DuplicateAction, DuplicateCheck, Instrument, LoopKind, Module, NOTE_CUT, NOTE_MAX, NOTE_NONE, NOTE_OFF,
    NewNoteAction, Oscillator, Sample, VolCmd,
};
use crate::quirks::Quirk;
use crate::song::Song;
use crate::tables::{digibooster_waveform, impulse_random, impulse_waveform, modplug_waveform};

/// Whether the song plays by Impulse Tracker's rules to the letter, rather
/// than as OpenMPT or ModPlug Tracker, which made it, understood them.
/// (Schism Tracker's songs mean to be played as Impulse Tracker would.)
pub(super) fn exactly(module: &Module) -> bool {
    module.format == crate::Format::It
        && matches!(module.type_name.as_str(), "it" | "mo3")
        && module.oscillator == Oscillator::Family
        && !module.by_modplug() && !module.by_openmpt()
}

/// Whether the song was made with Impulse Tracker itself and uses its filters,
/// and so was heard with its Sound Blaster 16 MMX driver, the one that has
/// them. That driver also ramps volumes.
pub(crate) fn heard_with_mmx(module: &Module) -> bool {
    exactly(module)
        && module.tracker.starts_with("Impulse Tracker")
        && (module.instruments.iter().any(|instrument| {
            instrument.cutoff.is_some()
                || instrument.resonance.is_some()
                || (instrument.pitch_envelope.enabled && instrument.pitch_envelope.filter)
        }) || module.patterns.iter().flat_map(|pattern| &pattern.cells).any(|cell| matches!(cell.effect, 26 | 28)))
}

/// What is left over in the filter as a note starts. The driver means to clear
/// both of the filter's past samples but for the second stores the wrong register, which holds the remainder
/// of the division that made the note's speed. With a low cutoff it is heard
/// as a thump.
pub(super) fn filter_left_over(hertz: u32, rate: u32) -> f32 {
    let remainder = (hertz % rate.max(1)).wrapping_shl(16) % rate.max(1);
    // (The driver filters samples of fifteen bits.)
    remainder as u16 as i16 as f32 * 2.0
}

impl super::Channel {
    /// A tick of a glide as Impulse Tracker makes it: the way it set out,
    /// until it is there or past, when the note it went to is forgotten.
    pub(super) fn glide_exactly(&mut self, amount: u8, rule: super::effects::Slides) {
        if !self.has_target {
            return;
        }
        let step = amount as i32 * 4;
        // (Pitches are minus their hertz here.)
        self.period = super::effects::bend(self.period, if self.glide_up { step } else { -step }, rule);
        let there = if self.glide_up { self.period <= self.target_period } else { self.period >= self.target_period };
        if there {
            self.period = self.target_period;
            self.has_target = false;
        }
    }

    /// The volume column's slides on a row's later ticks. One that would go
    /// past either end stops for the row.
    pub(super) fn slide_column(&mut self, amount: i32) {
        if !self.column_stopped {
            let volume = self.volume + amount;
            self.volume = volume.clamp(0, 64);
            self.column_stopped = volume != self.volume;
        }
    }
}

/// A panning position with all the way right as the whole 256 it stands
/// for: Impulse Tracker's positions go from 0 to 64 of 64.
pub(super) fn whole_pan(pan: i32) -> i32 {
    if pan == 255 { 256 } else { pan }
}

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
        if self.chibi && cell.instrument != 0 && is_note(cell.note) {
            self.channels[channel].tremor_count = 0;
            self.channels[channel].retrigger_count = 0;
        }
        // (A note starts its panbrello over, but not a sine.)
        if self.chibi && is_note(cell.note) && self.channels[channel].panbrello_wave != 0 {
            self.channels[channel].panbrello_position = 0;
        }
        self.channels[channel].column_stopped = false;
        self.channels[channel].left_volume = self.channels[channel].volume;
        if cell.note != NOTE_NONE {
            self.channels[channel].written_note = cell.note;
        }
        // `Lxy` does nothing at all where nothing sounds, not even play the
        // note beside it, though that is remembered. (ChibiTracker plays it.)
        if cell.effect == 12 && exactly(module) && !self.chibi && !self.sounding(channel) {
            let state = &mut self.channels[channel];
            recall(&mut state.mem_vol_slide, cell.param);
            if cell.note != NOTE_NONE {
                state.asked_note = cell.note;
                state.last_note = cell.note;
            }
            if cell.instrument != 0 {
                state.waiting_instrument = cell.instrument as usize;
                state.seen_instrument = cell.instrument as usize;
            }
            return Default::default();
        }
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
        let starts = is_note(note) || (note != NOTE_NONE && self.quirks.has(Quirk::ImpulseTracker208));
        // (ChibiTracker's own rule is with its vibrato.)
        if exactly(module) && !self.chibi && (matches!(fx, Fx::Vibrato(_)) && starts || matches!(fx, Fx::FineVibrato(_)) && note != NOTE_NONE) {
            // Only a note beside a vibrato starts its wave over.
            self.channels[channel].vibrato_position = 0;
            self.channels[channel].vibrato_last = 0;
        }
        // Whether a note was sounding as the row began: making way for a
        // new note does not change the answer.
        let playing = self.sounding(channel);
        // Where nothing sounds, a glide's note is a note like any other.
        let glide = glide && (playing || !exactly(module) || !self.quirks.has(Quirk::GlideNeedsNote));
        // (ChibiTracker has nothing to glide from on a channel that has
        // had no pitch.)
        let glide = glide && !(self.chibi && self.channels[channel].period == 0);
        self.channels[channel].glide_changes = !playing;
        let mut varies_already = std::mem::take(&mut self.channels[channel].varies);
        let empty = cell.note == NOTE_NONE && cell.instrument == 0 && cell.vol_cmd == VolCmd::None && cell.effect == 0;
        if varies_already && glide && playing {
            // A glide in the effect column leaves the random part for a
            // later row; one in the volume column only beside a note.
            let state = &self.channels[channel];
            let by_effect = matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_));
            let same = cell.note == NOTE_NONE
                && (number == 0 || state.sounding_note == state.asked_note && state.sounding_instrument == number);
            let off = if cell.note == NOTE_NONE { state.written_note } else { cell.note } > NOTE_MAX;
            if !by_effect && (same || off) {
                self.vary(module, channel);
                varies_already = false;
            }
        }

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
            // (The one that the last note asked for would play.)
            let asked = self.channels[channel].asked_note;
            let asked = match asked {
                _ if !exactly(module) || !instruments => 0,
                // After a note-off or cut, the number is a sample's.
                NOTE_NONE => number,
                asked => self.sample_number(module, number, asked),
            };
            let state = &mut self.channels[channel];
            let sample = if asked != 0 { asked } else if instruments { state.sample_number } else { number };
            if let Some(sample) = module.samples.get(sample.wrapping_sub(1)) {
                state.volume = sample.volume as i32;
            }
        }
        // Whether it also starts the envelopes over depends on the two
        // switches: with "old effects" when there is no portamento, with
        // "compatible Gxx" when there is.
        if instruments && number != 0 && !is_note(note) {
            if (glide && module.compatible_gxx) || (!glide && module.old_effects && !(alone && exactly(module) && is_note(self.channels[channel].asked_note))) {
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
            let mut differs = if instruments { state.instrument != number } else { state.sample_number != number };
            if exactly(module) && !glide {
                // (What a "compatible Gxx" named does not count as sounding.)
                differs = (differs && !instruments)
                    || state.sounding_note != state.asked_note
                    || (instruments && state.sounding_instrument != number);
            }
            // ("Compatible Gxx" starts the instrument over whichever it is.)
            differs |= exactly(module) && glide && instruments && module.compatible_gxx;
            // (Without instruments, a glide's number alone leaves its aim.)
            let keeps_aim = glide && playing && !instruments && exactly(module);
            if (differs || ended) && !keeps_aim {
                note = if exactly(module) { state.asked_note } else { state.pattern_note };
            } else if !glide && exactly(module) {
                // For the note that is playing, it is the volume and no more.
                number = 0;
                self.channels[channel].waiting_instrument = 0;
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

        // Beside a glide after a note-off, a number names a sample as well as
        // an instrument, and the glide goes to them; the note-off comes
        // again below.
        let after = self.channels[channel].written_note;
        if exactly(module) && instruments && playing && glide && cell.instrument != 0 && after > NOTE_MAX {
            let named = cell.instrument as usize;
            let state = &mut self.channels[channel];
            let other = !module.compatible_gxx && state.sample_number != named;
            if module.compatible_gxx || other || state.sounding_instrument != named {
                if let (true, Some(sample)) = (other, module.samples.get(named - 1)) {
                    state.sample_number = named;
                    state.sample = named - 1;
                    state.c5_speed = sample.c5_speed;
                    let prepared = &song.waves[named - 1];
                    let voice = &mut self.voices[channel];
                    voice.sample = named - 1;
                    voice.active = !prepared.main.is_empty();
                    voice.in_sustain = prepared.sustain.is_some();
                    voice.layout = crate::wave::Layout::Forwards;
                    voice.cursor.position = 0;
                    voice.vibrato_depth = 0;
                }
                if let Some((pan, surround)) = self.channels[channel].restore_pan.take() {
                    self.channels[channel].pan = pan;
                    self.channels[channel].surround = surround;
                }
                self.start_instrument(module, channel, named);
                let data = module.samples.get(self.channels[channel].sample);
                self.default_pan(module, channel, module.instruments.get(named - 1), data);
                self.channels[channel].instrument = named;
                self.voices[channel].instrument = named;
                self.voices[channel].level_instrument = None;
                self.voices[channel].varied_volume = None;
            }
            let data = module.samples.get(self.channels[channel].sample);
            self.channels[channel].volume = data.map_or(0, |sample| sample.volume as i32);
            note = NOTE_NONE;
            number = 0;
            if cell.note != NOTE_NONE {
                self.channels[channel].asked_note = NOTE_NONE;
                self.channels[channel].pattern_note = NOTE_NONE;
            }
        }
        // "Old effects": a number beside a note-off, or on its own after one,
        // starts the instrument over under the sample that sounds.
        let named = cell.instrument as usize;
        if exactly(module)
            && instruments
            && module.old_effects
            && playing
            && !glide
            && named != 0
            && (note == NOTE_NONE || note == NOTE_OFF)
            && self.channels[channel].written_note == NOTE_OFF
        {
            if cell.note == NOTE_OFF {
                self.voices[channel].release(song, module);
                self.channels[channel].asked_note = NOTE_NONE;
                self.channels[channel].pattern_note = NOTE_NONE;
            }
            if let Some((pan, surround)) = self.channels[channel].restore_pan.take() {
                self.channels[channel].pan = pan;
                self.channels[channel].surround = surround;
            }
            self.start_instrument(module, channel, named);
            self.default_pan(module, channel, module.instruments.get(named - 1), module.samples.get(named - 1));
            let voice = &mut self.voices[channel];
            voice.level_instrument = voice.level_instrument.or(Some(voice.instrument));
            voice.instrument = named;
            note = NOTE_NONE;
            number = 0;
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
            let new = if number != 0 { self.sample_number(module, number, note) } else { 0 };
            let state = &mut self.channels[channel];
            if exactly(module)
                && glide
                && instruments
                && number != 0
                && !module.compatible_gxx
                && state.sounding_instrument == number
                && state.sample_number == new
            {
                // The one that started the note is named again: whatever
                // took its place since ("old effects") stays.
                state.volume = module.samples.get(new.wrapping_sub(1)).map_or(0, |sample| sample.volume as i32);
                state.instrument = number;
                number = 0;
            }
            state.glide_changes = !playing
                || instruments
                    && number != 0
                    && (module.compatible_gxx || state.instrument != number || state.sample_number != new);
            let stays = glide && exactly(module) && !state.glide_changes;
            if let (false, Some((pan, surround))) = (stays, state.restore_pan) {
                state.restore_pan = None;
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
            let aim = self.channels[channel].has_target;
            self.change_instrument(song, channel, number, glide, true, playing);
            if glide && playing && exactly(module) {
                self.channels[channel].has_target = aim;
                if before != self.channels[channel].sample_number {
                    self.voices[channel].cursor.position = 0;
                }
                if instruments && self.channels[channel].glide_changes {
                    self.start_instrument(module, channel, number);
                    self.voices[channel].level_instrument = None;
                    if !self.chibi {
                        self.voices[channel].varied_volume = None;
                    }
                }
            }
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
            let mut waiting = self.channels[channel].waiting_instrument;
            if exactly(module) {
                // A note without a number takes the last one named, whatever
                // came of it; a glide's only follows what sounds.
                let state = &self.channels[channel];
                waiting = if glide && playing { 0 } else if waiting != 0 { waiting } else { state.seen_instrument };
            }
            if number == 0 && waiting != 0 && is_note(note) {
                // An instrument number that came earlier is taken up now,
                // by the sample the note before this one would have played.
                let state = &mut self.channels[channel];
                if is_note(asked_before) && !exactly(module) {
                    state.asked_note = asked_before;
                }
                let nothing_yet = state.sample_number == 0 && state.instrument == 0 && !exactly(module);
                self.change_instrument(song, channel, waiting, glide, nothing_yet, playing);
                let state = &mut self.channels[channel];
                state.asked_note = note;
                state.waiting_instrument = 0;
            }
            self.change_note(song, channel, note, glide, playing);
        } else if glide && playing && instruments && exactly(module) {
            // With instruments, a glide aims at the last note every time,
            // and a note-off or cut comes again.
            match self.channels[channel].written_note {
                NOTE_OFF => self.voices[channel].release(song, module),
                NOTE_CUT => self.voices[channel].cut(),
                written if written > NOTE_MAX => self.voices[channel].fading = true,
                _ => self.aim_at_note(module, channel),
            }
        }

        // (ChibiTracker's `Nxy` runs on into its `Oxx`.)
        let falls_through = self.chibi && matches!(fx, Fx::ChannelVolSlide(_));
        // (Its `SAy` starts the row's own note that far in.)
        let falls_through = falls_through || self.chibi && matches!(fx, Fx::HighOffset(_)) && cell.param & 15 != 0;
        if matches!(fx, Fx::Offset(_)) || cell.vol_cmd == VolCmd::Offset || falls_through {
            self.offset_impulse(song, channel);
        }

        let state = &mut self.channels[channel];
        match cell.vol_cmd {
            VolCmd::Volume => state.volume = (cell.vol as i32).min(64),
            VolCmd::Panning => {
                state.pan = (cell.vol as i32 * 4).min(255);
                state.surround = false;
                state.restore_pan = None;
                state.pan_base = None;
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
        if empty || glide && playing {
            state.varies |= varies_already;
        } else if varies_already || std::mem::take(&mut state.varies) && cell.vol_cmd != VolCmd::Panning {
            // (A panning in the volume column makes Impulse Tracker forget
            // to vary what starts beside it, and draws no numbers.)
            state.varies = false;
            self.vary(module, channel);
        }
        let state = &mut self.channels[channel];
        if cell.instrument != 0 {
            state.seen_instrument = cell.instrument as usize;
        }
        if glide && playing && cell.instrument != 0 && !module.compatible_gxx {
            state.sounding_instrument = cell.instrument as usize;
        }
        let raw = state.asked_note;
        if !(glide && playing) {
            if is_note(note) {
                state.sounding_note = raw;
                state.sounding_instrument = state.seen_instrument;
            }
        } else if instruments || cell.note != NOTE_NONE {
            let named = module.instruments.get(state.seen_instrument.wrapping_sub(1));
            state.sounding_note = match named {
                Some(named) if instruments && is_note(raw) => named.keymap[raw as usize - 1].0,
                _ => raw,
            };
        } else if cell.instrument != 0 && !module.compatible_gxx {
            state.sounding_note = raw;
        }
    }

    /// The random part of a started instrument's volume and panning. Both
    /// numbers are drawn, varied or not.
    fn vary(&mut self, module: &Module, channel: usize) {
        if self.chibi {
            return self.vary_chibi(module, channel);
        }
        let state = &mut self.channels[channel];
        let volume = impulse_random(&mut self.impulse_seed) as i8 as i32;
        let pan = impulse_random(&mut self.impulse_seed) as i8 as i32;
        let voice = &mut self.voices[channel];
        let Some(definition) = module.instruments.get(voice.instrument.wrapping_sub(1)) else { return };
        if definition.volume_swing != 0 {
            // (Started over under "old effects", it varies what it was.)
            let level = voice.level_instrument.map_or(Some(definition), |number| module.instruments.get(number.wrapping_sub(1)));
            let own = module.samples.get(voice.sample).map_or(64, |sample| sample.global_volume as i32);
            let own = voice.varied_volume.unwrap_or((own * level.map_or(128, |level| level.global_volume as i32)) >> 6);
            let swing = ((volume * definition.volume_swing as i32) >> 6) + 1;
            voice.varied_volume = Some((own + swing * own / 199).clamp(0, 128));
        }
        if definition.pan_swing != 0 && !state.surround {
            state.restore_pan.get_or_insert((state.pan, state.surround));
            state.pan = (whole_pan(state.pan) + ((pan * definition.pan_swing as i32) >> 7) * 4).clamp(0, 255);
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
        let instrument = match number {
            0 if exactly(module) => state.seen_instrument,
            0 => state.instrument,
            number => number,
        };
        let mut sample = state.sample_number;
        if let Some(definition) = module.instruments.get(instrument.wrapping_sub(1)) {
            sample = definition.keymap[note as usize - 1].1 as usize;
            if sample == 0 {
                // Nothing will play, so nothing gives way.
                return;
            }
        }

        if exactly(module) {
            let action = self.voices[channel].new_note_action;
            // (ChibiTracker's `S77` to `S7C` last only on a note let go by
            // the row that has them.)
            let cell = self.channels[channel].cell;
            if self.chibi && cell.effect == 19 {
                let voice = &mut self.voices[channel];
                match cell.param {
                    0x77 | 0x78 => voice.volume_envelope_on = cell.param == 0x78,
                    0x79 | 0x7A => voice.panning_envelope_on = cell.param == 0x7A,
                    0x7B | 0x7C => voice.pitch_envelope_on = cell.param == 0x7C,
                    _ => {}
                }
            }
            self.part_with(song, channel, action);
            if self.chibi {
                // (It carries envelopes on only between notes of one
                // instrument, and not one that has run to its end.)
                let voice = &mut self.voices[channel];
                let other = voice.instrument != instrument;
                for cursor in [&mut voice.volume_envelope, &mut voice.panning_envelope, &mut voice.pitch_envelope] {
                    if other || cursor.ended {
                        *cursor = EnvelopeCursor::default();
                    }
                }
                return self.check_duplicates_chibi(song, channel, instrument, sample, note);
            }
            return self.check_duplicates_exactly(song, channel, instrument, sample, note);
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

    /// ChibiTracker goes by the new note's instrument alone: every note its
    /// channel has let go of that instrument, and that is the same by its
    /// check, gets its action.
    fn check_duplicates_chibi(&mut self, song: &Song, channel: usize, instrument: usize, sample: usize, note: u8) {
        let module = &song.module;
        let Some(definition) = module.instruments.get(instrument.wrapping_sub(1)) else { return };
        // (Notes are compared as the keyboard table maps them.)
        let mapped = |note: u8| definition.keymap.get(usize::from(note.wrapping_sub(1))).map(|entry| entry.0);
        let first = self.channels.len();
        for voice in self.voices.iter_mut().skip(first) {
            if !voice.active || voice.channel != channel || voice.instrument != instrument {
                continue;
            }
            let same = match definition.duplicate_check {
                DuplicateCheck::Off => false,
                DuplicateCheck::Note => mapped(voice.pattern_note) == mapped(note),
                DuplicateCheck::Sample => voice.sample + 1 == sample,
                DuplicateCheck::Instrument => true,
            };
            if !same {
                continue;
            }
            match definition.duplicate_action {
                DuplicateAction::Cut => voice.dying = true,
                DuplicateAction::Off => voice.release(song, module),
                DuplicateAction::Fade => voice.fading = true,
            }
        }
    }

    /// The new note's instrument looks over the notes its channel has let
    /// go, the last one included: those of the same instrument that are the
    /// same by its check, and would act alike, get its action. One that has
    /// had it answers to a cut from then on, whatever its instrument says.
    fn check_duplicates_exactly(&mut self, song: &Song, channel: usize, instrument: usize, sample: usize, note: u8) {
        let module = &song.module;
        let Some(definition) = module.instruments.get(instrument.wrapping_sub(1)) else { return };
        let first = self.channels.len();
        for voice in self.voices.iter_mut().skip(first) {
            if !voice.active || voice.dying || voice.channel != channel || voice.known_as.1 != instrument {
                continue;
            }
            let same = match definition.duplicate_check {
                DuplicateCheck::Off => false,
                DuplicateCheck::Note => voice.known_as.0 == note,
                DuplicateCheck::Sample => voice.sample + 1 == sample,
                DuplicateCheck::Instrument => true,
            };
            let theirs = module.instruments.get(voice.instrument.wrapping_sub(1));
            let theirs = theirs.map_or(DuplicateAction::Cut, |theirs| theirs.duplicate_action);
            let theirs = if voice.checked { DuplicateAction::Cut } else { theirs };
            if !same || theirs != definition.duplicate_action {
                continue;
            }
            voice.checked = true;
            match definition.duplicate_action {
                DuplicateAction::Cut => voice.dying = true,
                DuplicateAction::Off => voice.release(song, module),
                DuplicateAction::Fade => voice.fading = true,
            }
        }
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
        let state = &self.channels[channel];
        if self.chibi {
            // ChibiTracker leaves it just as it was last heard.
        } else if exactly(&song.module) {
            // Let go, it is back at its own pitch and volume, without the
            // last tick's vibrato, arpeggio or tremolo.
            voice.period = state.period;
            voice.arpeggio = 0;
            voice.volume = state.left_volume;
            voice.known_as = (state.sounding_note, state.sounding_instrument);
            voice.checked = false;
            voice.dying |= state.left_volume == 0 || state.channel_volume == 0;
        } else if state.volume == 0 {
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
        // (ChibiTracker takes the level of the sample the number names,
        // though the glide leaves the other sounding.)
        let level_sample = if self.chibi { sample } else { 0 };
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
            let of = if level_sample != 0 { level_sample } else { sample };
            state.volume = module.samples.get(of.wrapping_sub(1)).map_or(0, |sample| sample.volume as i32);
            if level_sample != 0 && glide && instruments {
                // (And that sample's global volume.)
                let own = module.samples.get(of.wrapping_sub(1)).map_or(64, |sample| sample.global_volume as i32);
                let named = definition.map_or(128, |definition| definition.global_volume as i32);
                self.voices[channel].varied_volume = Some((own * named) >> 6);
            }
        }
        if volume_only {
            return;
        }
        state.waiting_instrument = 0;

        if !self.quirks.has(Quirk::NotePanning) {
            // Elsewhere the instrument number brings its panning, to stay.
            self.default_pan(module, channel, definition, module.samples.get(sample.wrapping_sub(1)));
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
            self.default_pan(module, channel, None, Some(data));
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
        if !(glide && playing && exactly(module)) {
            voice.vibrato_position = 0;
        }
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
        if !(glide && exactly(module)) || state.glide_changes {
            state.panbrello_hold = 0;
        }
        let (c5_speed, finetune) = (state.c5_speed, state.finetune);
        let fallback = Sample::default();
        let period = self.note_period(module, play, data.unwrap_or(&fallback), c5_speed, finetune);
        let period = period.map(|period| self.clamp_period(module, period));

        // The instrument's and the sample's own panning hold for this note.
        // (A glide leaves it alone, unless it goes to another instrument
        // or sample.)
        let glides_on = glide && exactly(module) && !self.channels[channel].glide_changes;
        if self.quirks.has(Quirk::NotePanning) && !glides_on {
            // ("Compatible Gxx" keeps to the sample that sounds.)
            let keeps = glide && playing && module.compatible_gxx && exactly(module);
            let data = if keeps && !self.chibi { module.samples.get(self.channels[channel].sample) } else { data };
            // (ChibiTracker's glide takes its panning from the sample the
            // number names, though another sounds on.)
            let named = if self.chibi && glide && cell.instrument != 0 { self.sample_number(module, cell.instrument as usize, note) } else { 0 };
            let data = if named != 0 { module.samples.get(named - 1) } else { data };
            self.default_pan(module, channel, definition, data);
        }
        let state = &mut self.channels[channel];
        if let (Some(definition), false) = (definition, glides_on) {
            if definition.pitch_pan_separation != 0 && !self.chibi {
                // Pitch-pan separation spreads notes across the stereo field.
                if state.restore_pan.is_none() {
                    state.restore_pan = Some((state.pan, state.surround));
                }
                let distance = note as i32 - 1 - definition.pitch_pan_centre as i32;
                let spread = distance * definition.pitch_pan_separation as i32;
                state.pan = if exactly(module) {
                    (whole_pan(state.pan) + (spread >> 3) * 4).clamp(0, 255)
                } else {
                    (state.pan + spread / 2).clamp(0, 255)
                };
            }
        }

        let voice = &mut self.voices[channel];
        if !glide {
            voice.volume_swing = 0;
            voice.pan_offset = 0;
            // (ChibiTracker's pitch-pan separation is a quarter as wide, and
            // goes into the panning now sounding, so that `X` and `S8x` on
            // the note's row replace it.)
            if let Some(definition) = definition.filter(|definition| self.chibi && is_note(note) && definition.pitch_pan_separation != 0) {
                let channel_surround = state.restore_pan.map_or(state.surround, |(_, surround)| surround);
                if !channel_surround {
                    let distance = note as i32 - 1 - definition.pitch_pan_centre as i32;
                    state.restore_pan.get_or_insert((state.pan, state.surround));
                    state.pan = (state.pan + distance * definition.pitch_pan_separation as i32 / 8).clamp(0, 255);
                }
            }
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
                if exactly(module) {
                    voice.varied_volume = None;
                    state.varies = true;
                } else if !self.quirks.has(Quirk::ModPlugOscillators) {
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

        state.first_pitch = state.period == 0;
        if glide {
            state.target_period = period;
            state.has_target = true;
        } else {
            state.period = period;
            if exactly(module) {
                state.has_target = false;
            }
        }
        // The sample starts from its top, unless this is a glide and
        // there is a note to glide from.
        if !glide || !voice.active {
            let was_active = voice.active;
            state.sample_number = sample;
            state.sample = sample - 1;
            let digibooster = module.oscillator == Oscillator::DigiBooster;
            if state.vibrato_wave < 4 && !digibooster && !exactly(module) {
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
            voice.level_instrument = None;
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
    /// the channel's own panning returns; without instruments, Impulse
    /// Tracker makes it the channel's own.
    fn default_pan(&mut self, module: &Module, channel: usize, instrument: Option<&Instrument>, sample: Option<&Sample>) {
        let samples = sample.and_then(|sample| sample.panning).filter(|_| !self.quirks.has(Quirk::ImpulseTracker208));
        let instruments = instrument.and_then(|instrument| instrument.default_pan);
        // (Which goes first went back and forth.)
        let named = self.channels[channel].cell.instrument != 0;
        let pan = if self.quirks.has(Quirk::InstrumentPansFirst) {
            instruments.or(samples.filter(|_| module.use_instruments))
        } else if self.quirks.has(Quirk::ImpulseTracker211) && module.old_effects && named {
            instruments.or(samples)
        } else {
            samples.or(instruments)
        };
        let state = &mut self.channels[channel];
        let own = exactly(module) && !module.use_instruments;
        if own {
            state.pan_base = None;
        }
        let Some(pan) = pan else { return };
        if own {
            state.pan_base = Some(state.pan);
        }
        if module.use_instruments || !exactly(module) {
            state.restore_pan = Some((state.pan, state.surround));
        }
        state.pan = pan as i32;
        state.surround = false;
    }

    /// One tick of `Ixy`: `x` ticks on, `y` ticks off (one more of each
    /// with "old effects"). The count carries on from row to row and from
    /// note to note, and waits while no note is held.
    pub(super) fn tremor_impulse(&mut self, song: &Song, channel: usize, parameter: u8, first_tick: bool) {
        let (mut on, mut off) = (parameter >> 4, parameter & 15);
        if self.chibi {
            // ChibiTracker counts a cycle of exactly `on` and `off` ticks,
            // from the last instrument number.
            let state = &mut self.channels[channel];
            let cycle = u32::from(on) + u32::from(off);
            if cycle != 0 {
                state.tremor_count %= cycle;
                state.tremor_muted = state.tremor_count >= u32::from(on);
                state.tremor_count += 1;
            }
            return;
        }
        if !song.module.old_effects {
            on = on.saturating_sub(1);
            off = off.saturating_sub(1);
        }
        let held = if exactly(&song.module) { self.sounding(channel) } else { self.voices[channel].active };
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
        if self.chibi {
            return self.retrigger_chibi(channel, parameter);
        }
        // With nothing to remember, the interval is one tick.
        let parameter = if parameter == 0 { 1 } else { parameter };
        let interval = (parameter & 15) as u32;
        let first_tick = self.tick == 0 && self.pass == 0;
        if exactly(&song.module) && !self.sounding(channel) {
            return;
        }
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
        let mut volume = fine.clamp(0, 256) / 4;
        if exactly(&song.module) {
            volume = match parameter >> 4 {
                6 => state.volume * 2 / 3,
                // Twice full volume is 128, which a signed byte has as less
                // than nothing.
                15 if state.volume == 64 => 0,
                _ => volume,
            };
        }
        let note = state.asked_note;
        // (Impulse Tracker only winds the sample back.)
        if is_note(note) && !exactly(&song.module) {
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
        if self.chibi {
            return self.vibrato_chibi(module, channel);
        }
        if exactly(module) && !self.sounding(channel) {
            // Nor does the wave move where nothing sounds.
            return;
        }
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
            if is_note(state.cell.note) && !exactly(module) {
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
        // (Of Impulse Tracker's own, the depth was doubled as it was set.)
        let double = if exactly(module) { 4 } else { 8 };
        let amount = if module.old_effects { -((wave * depth * double + 128) >> 8) } else { (wave * depth * 4 + 128) >> 8 };
        // A vibrato in each column makes two of these in a tick, and
        // both count, each slid on its own.
        state.vibrato_split = state.vibrato_delta;
        state.vibrato_delta -= amount;
    }

    /// One tick of tremolo: read, then moved on.
    pub(super) fn tremolo_impulse(&mut self, song: &Song, channel: usize) {
        let first_tick = self.tick == 0;
        if self.chibi {
            return self.tremolo_chibi(channel);
        }
        if exactly(&song.module) {
            // Moved on, then read; "old effects" stays on the last value for
            // the first tick.
            if !self.sounding(channel) {
                return;
            }
            let state = &mut self.channels[channel];
            if !first_tick || !song.module.old_effects {
                state.tremolo_position = state.tremolo_position.wrapping_add(state.tremolo_speed.wrapping_mul(4));
                state.tremolo_last = impulse_waveform(state.tremolo_wave, state.tremolo_position, &mut self.impulse_seed);
            }
            state.tremolo_delta = (state.tremolo_last * state.tremolo_depth as i32 * 8 + 128) >> 8;
            let bent = (state.volume + state.tremolo_delta).clamp(0, 64) != state.volume;
            if first_tick && song.module.old_effects {
                // That one is heard only where the volume is worked out
                // again for another reason.
                let cell = state.cell;
                let again = state.tremolo_bent
                    || is_note(cell.note)
                    || cell.instrument != 0
                    || matches!(cell.vol_cmd, VolCmd::Volume | VolCmd::FineUp | VolCmd::FineDown)
                    || self.voices[channel].volume_envelope_on && song.module.use_instruments;
                if !again {
                    state.tremolo_delta = 0;
                }
            }
            state.tremolo_bent = bent;
            return;
        }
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

    /// Impulse Tracker's `Yxy` swings about the panning the channel had
    /// before the note brought its sample's.
    pub(super) fn panbrello_base(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        if let Some(base) = state.pan_base.take() {
            state.restore_pan = Some((state.pan, state.surround));
            state.pan = base;
        }
    }

    /// Impulse Tracker's volume slides as a row starts: `Dxy`, and those of
    /// `Kxy` and `Lxy`. Two digits that mean nothing together leave the last
    /// slide's step standing, by which `Kxy` slides all the same, and `Lxy`
    /// while it glides.
    pub(super) fn start_slide(&mut self, channel: usize, fx: Fx) {
        let (Fx::VolSlide(parameter) | Fx::VibratoVol(parameter) | Fx::TonePortaVol(parameter)) = fx else { return };
        let sounding = self.sounding(channel);
        let chibi = self.chibi;
        let state = &mut self.channels[channel];
        state.slide_runs = false;
        if !sounding && !chibi {
            return;
        }
        let (up, down) = ((parameter >> 4) as i32, (parameter & 15) as i32);
        let mut now = 0;
        state.slide_runs = up == 0 || down == 0;
        if chibi {
            now = super::chibi::first_tick_slide(parameter);
            state.slide_step = if up == 0 || down == 0 { up - down } else { 0 };
        } else if down == 0 || up == 0 {
            state.slide_step = up - down;
            now = if up + down == 15 { up - down } else { 0 };
        } else if down == 15 {
            (state.slide_step, now) = (0, up);
        } else if up == 15 {
            (state.slide_step, now) = (0, -down);
        }
        state.slide_runs |= match fx {
            Fx::VibratoVol(_) => true,
            Fx::TonePortaVol(_) => state.has_target && state.mem_tone_porta != 0 && state.period != state.target_period,
            _ => false,
        };
        let volume = state.volume + now;
        state.volume = volume.clamp(0, 64);
        // Past either end the slide stops, and a glide with it. (A fine
        // one does not.)
        state.slide_runs &= volume == state.volume || (up != 0 && down != 0) || matches!(fx, Fx::VibratoVol(_));
    }

    /// A slide in the effect column beside a vibrato in the volume column
    /// starts from the pitch the vibrato has just bent, and leaves it so.
    pub(super) fn keep_bend(&mut self, module: &Module, channel: usize) {
        let rule = self.slides(module);
        let state = &mut self.channels[channel];
        if exactly(module) && state.cell.vol_cmd == VolCmd::VibratoDepth {
            state.period = super::effects::bend(state.period, -state.vibrato_delta, rule);
            state.vibrato_delta = 0;
        }
    }

    /// Settles a glide's direction as its row starts. One already where it
    /// is going does not run on this row, whatever else moves the pitch.
    pub(super) fn aim_glide(&mut self, channel: usize, exactly: bool) {
        let state = &mut self.channels[channel];
        let glides = matches!(state.fx, Fx::TonePorta(_) | Fx::TonePortaVol(_)) || state.cell.vol_cmd == VolCmd::TonePorta;
        state.glide_runs = false;
        if glides && state.has_target && state.mem_tone_porta != 0 && state.period != state.target_period {
            // (`Jxy` keeps its notes where the direction was, which then
            // reads as down: up, the first step is past the end already.)
            let forgets = matches!(state.fx, Fx::Arpeggio(_)) && exactly;
            state.glide_up = state.period > state.target_period && !forgets;
            state.glide_runs = true;
        }
    }

    /// Stops a note whose slide has run off the top.
    pub(super) fn stop_beyond_top(&mut self, module: &Module, channel: usize) {
        if exactly(module) && self.hertz(module) && -(self.channels[channel].period as f64) >= TOP_HERTZ {
            self.voices[channel].cut();
        }
    }

    /// ...and on its later ticks.
    pub(super) fn continue_slide(&mut self, channel: usize) {
        // (ChibiTracker slides a channel's volume whether it sounds or not.)
        if self.channels[channel].slide_runs && (self.chibi || self.sounding(channel)) {
            let state = &mut self.channels[channel];
            let volume = state.volume + state.slide_step;
            state.volume = volume.clamp(0, 64);
            state.slide_runs = volume == state.volume || matches!(state.fx, Fx::VibratoVol(_));
        }
    }

    /// What Impulse Tracker does as a glide takes up another instrument:
    /// its envelopes and fade start over, as for a note.
    fn start_instrument(&mut self, module: &Module, channel: usize, number: usize) {
        let Some(definition) = module.instruments.get(number.wrapping_sub(1)) else { return };
        let voice = &mut self.voices[channel];
        if !definition.volume_envelope.carry {
            voice.volume_envelope = EnvelopeCursor::default();
        }
        if !definition.panning_envelope.carry {
            voice.panning_envelope = EnvelopeCursor::default();
        }
        if !definition.pitch_envelope.carry {
            voice.pitch_envelope = EnvelopeCursor::default();
        }
        let state = &mut self.channels[channel];
        state.cutoff = definition.cutoff.unwrap_or(state.cutoff);
        state.resonance = definition.resonance.unwrap_or(state.resonance);
        voice.volume_envelope_on = definition.volume_envelope.enabled;
        voice.panning_envelope_on = definition.panning_envelope.enabled;
        voice.pitch_envelope_on = definition.pitch_envelope.enabled;
        voice.new_note_action = definition.new_note_action;
        state.varies = true;
        state.panbrello_hold = 0;
        voice.key_off = false;
        voice.was_key_off = false;
        voice.fading = false;
        voice.fade = 65536;
    }

    /// Points a glide at the last note asked for.
    fn aim_at_note(&mut self, module: &Module, channel: usize) {
        let state = &self.channels[channel];
        let (asked, c5_speed, finetune) = (state.asked_note, state.c5_speed, state.finetune);
        if !is_note(asked) {
            return;
        }
        let Some(definition) = self.instrument_named(module, state.instrument) else { return };
        let Some(sample) = module.samples.get(state.sample) else { return };
        let play = definition.keymap[asked as usize - 1].0;
        if let Some(period) = self.note_period(module, play, sample, c5_speed, finetune) {
            let period = self.clamp_period(module, period);
            let state = &mut self.channels[channel];
            state.target_period = period;
            state.has_target = true;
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
        let chibi = self.chibi;
        let state = &mut self.channels[channel];
        let cell = state.cell;
        // `Nxy` leaves its parameter for the offset, and the note beside it
        // starts there; `N00` starts it at the offset before.
        let slid = chibi && matches!(state.fx, Fx::ChannelVolSlide(_) | Fx::HighOffset(_));
        if slid && cell.param != 0 && !matches!(state.fx, Fx::HighOffset(_)) {
            state.mem_offset = cell.param;
        }
        let state = &self.channels[channel];
        let note = if cell.instrument != 0 { state.asked_note } else { cell.note };
        let ending = cell.note > NOTE_MAX && self.quirks.has(Quirk::ImpulseTracker214);
        let note = if ending { state.last_note } else { note };
        if !is_note(note) || (cell.note == NOTE_NONE && self.quirks.has(Quirk::OffsetNeedsNote)) {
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
            _ if slid => state.high_offset + ((state.mem_offset as u32) << 8) + column,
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
        if chibi && wanted >= length {
            // ChibiTracker hands the mixer the offset as it is. It takes
            // one length of a loop off a place past its end; further on
            // than that, or past the end of a sample with no loop, there
            // is no note.
            match loop_.kind {
                LoopKind::Forward if loop_.is_active() && wanted - loop_.end <= loop_.end - loop_.start => {
                    let over = (wanted - loop_.end) % (loop_.end - loop_.start);
                    voice.cursor.position = ((loop_.start + over) as u64) << FRAC_BITS;
                }
                // (Which way a ping-pong loop goes from there is not
                // followed.)
                LoopKind::PingPong if wanted - loop_.end <= loop_.end - loop_.start => {}
                _ => voice.active = false,
            }
        } else if wanted < length {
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

/// The pitch at which a note slid ever higher stops.
pub(super) const TOP_HERTZ: f64 = (1u32 << 30) as f64;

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
/// (`early`: see [`Quirk::ImpulseTracker214`].)
pub(super) fn slide_memories(state: &mut super::Channel, fx: Fx, compatible_gxx: bool, early: bool) -> Fx {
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
            state.mem_porta_up = cell.vol.saturating_mul(if early { 16 } else { 4 });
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
