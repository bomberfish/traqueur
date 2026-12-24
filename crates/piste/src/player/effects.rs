//! Effects: decoding each format's own effect numbers into one shared set,
//! and what they do on the first tick of a row and on the ticks after.

use super::{Player, recall};
use crate::module::{Arpeggio, FirstTick, Format, GlideCarry, NewNoteAction, Oscillator, VolCmd};
use crate::quirks::Quirk;
use crate::song::{Song, TEMPO_UNIT};
use crate::wave::Layout;
use crate::tables::{IT_VOLUME_PORTA, hertz_linear_slide, hertz_slide, modplug_slide, retrigger_volume, waveform};

/// An effect, whichever format wrote it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Fx {
    #[default]
    None,
    Arpeggio(u8),
    PortaUp(u8),
    PortaDown(u8),
    TonePorta(u8),
    Vibrato(u8),
    FineVibrato(u8),
    TonePortaVol(u8),
    VibratoVol(u8),
    Tremolo(u8),
    /// 0..=255.
    SetPan(u8),
    Offset(u8),
    VolSlide(u8),
    Jump(u8),
    SetVolume(u8),
    /// The row to continue from in the next order.
    Break(u8),
    Speed(u8),
    Tempo(u8),
    FinePortaUp(u8),
    FinePortaDown(u8),
    ExtraFinePortaUp(u8),
    ExtraFinePortaDown(u8),
    Glissando(u8),
    VibratoWave(u8),
    TremoloWave(u8),
    PanbrelloWave(u8),
    SetFinetune(u8),
    PatternLoop(u8),
    /// Restart the sample every so many ticks.
    Retrigger(u8),
    /// Restart the sample with a change of volume.
    MultiRetrigger(u8),
    FineVolUp(u8),
    FineVolDown(u8),
    NoteCut(u8),
    NoteDelay(u8),
    PatternDelay(u8),
    /// Extra ticks on this row.
    FineDelay(u8),
    /// 0..=128; anything above is ignored.
    GlobalVolume(u8),
    GlobalVolSlide(u8),
    KeyOff(u8),
    EnvelopePosition(u8),
    PanSlide(u8),
    Tremor(u8),
    ChannelVolume(u8),
    ChannelVolSlide(u8),
    Panbrello(u8),
    HighOffset(u8),
    Surround(bool),
    /// Act on the notes this channel left ringing: 0 cut, 1 off, 2 fade.
    PastNotes(u8),
    /// 0 cut, 1 continue, 2 off, 3 fade.
    SetNewNoteAction(u8),
    /// IT `S77`..`S7C`: envelopes off and on.
    EnvelopeSwitch(u8),
    /// IT `Zxx`.
    Filter(u8),
    /// OpenMPT's `\xx`: `Zxx`, reached by the end of the row.
    SmoothFilter(u8),
    /// IT `SFx`: which macro `Zxx` runs.
    SetMacro(u8),
    /// The Amiga's LED filter: `E00` on, `E01` off.
    LedFilter(bool),
    /// Future Composer's portamento, which runs on over the rows after
    /// it: see [`EFFECT_SYNTH_PORTA`](crate::module::EFFECT_SYNTH_PORTA).
    SynthPorta(u8),
    /// The note beside it moves the sounding note to its pitch at once:
    /// see [`EFFECT_RETUNE`](crate::module::EFFECT_RETUNE).
    Retune(u8),
    /// His Master's NoiseTracker's mega arpeggio: see
    /// [`EFFECT_MEGA_ARPEGGIO`](crate::module::EFFECT_MEGA_ARPEGGIO).
    MegaArpeggio(u8),
    /// MED's old vibrato: see [`crate::module::EFFECT_MED_VIBRATO`].
    MedVibrato(u8),
    /// A tempo of any size: see [`EFFECT_TEMPO`](crate::module::EFFECT_TEMPO).
    WideTempo(u8),
    /// A slide by whole semitones, up or down, starting the sample over
    /// at each step or not: see
    /// [`EFFECT_NOTE_SLIDE_UP`](crate::module::EFFECT_NOTE_SLIDE_UP).
    NoteSlide { parameter: u8, up: bool, retrigger: bool },
    /// See [`EFFECT_PLAY_BACKWARDS`](crate::module::EFFECT_PLAY_BACKWARDS).
    PlayBackwards(bool),
    /// See [`EFFECT_REVERSE_OFFSET`](crate::module::EFFECT_REVERSE_OFFSET).
    ReverseOffset(u8),
    /// See [`EFFECT_REVERSE_SAMPLE`](crate::module::EFFECT_REVERSE_SAMPLE).
    ReverseSample(u8),
    /// See [`EFFECT_ECHO_SWITCH`](crate::module::EFFECT_ECHO_SWITCH).
    EchoSwitch(u8),
    /// See [`EFFECT_ECHO_SETTING`](crate::module::EFFECT_ECHO_SETTING).
    EchoSetting(u8),
}

/// The fastest tempo an effect can ask for.
const MAX_TEMPO: u32 = 1000;

/// Scream Tracker and Impulse Tracker's `Sxy`.
fn decode_special(parameter: u8) -> Fx {
    let value = parameter & 15;
    match parameter >> 4 {
        1 => Fx::Glissando(value),
        2 => Fx::SetFinetune(value),
        3 => Fx::VibratoWave(value),
        4 => Fx::TremoloWave(value),
        5 => Fx::PanbrelloWave(value),
        6 => Fx::FineDelay(value),
        7 => match value {
            0..=2 => Fx::PastNotes(value),
            3..=6 => Fx::SetNewNoteAction(value - 3),
            7..=12 => Fx::EnvelopeSwitch(value),
            _ => Fx::None,
        },
        8 => Fx::SetPan(value * 17),
        9 => match value {
            0 => Fx::Surround(false),
            1 => Fx::Surround(true),
            _ => Fx::None,
        },
        10 => Fx::HighOffset(value),
        11 => Fx::PatternLoop(value),
        12 => Fx::NoteCut(value),
        13 => Fx::NoteDelay(value),
        14 => Fx::PatternDelay(value),
        15 => Fx::SetMacro(value),
        _ => Fx::None,
    }
}

/// Turns a format's effect number and parameter into an [`Fx`].
pub(super) fn decode(format: Format, effect: u8, parameter: u8) -> Fx {
    let bcd = (parameter >> 4) * 10 + (parameter & 15);
    if format != Format::Xm {
        use crate::module::{
            EFFECT_NOTE_SLIDE_DOWN, EFFECT_NOTE_SLIDE_DOWN_RETRIGGER, EFFECT_NOTE_SLIDE_UP, EFFECT_NOTE_SLIDE_UP_RETRIGGER,
        };
        let (up, retrigger) = match effect {
            EFFECT_NOTE_SLIDE_UP => (true, false),
            EFFECT_NOTE_SLIDE_DOWN => (false, false),
            EFFECT_NOTE_SLIDE_UP_RETRIGGER => (true, true),
            EFFECT_NOTE_SLIDE_DOWN_RETRIGGER => (false, true),
            _ => (false, false),
        };
        if (EFFECT_NOTE_SLIDE_UP..=EFFECT_NOTE_SLIDE_DOWN_RETRIGGER).contains(&effect) {
            return Fx::NoteSlide { parameter, up, retrigger };
        }
        match effect {
            crate::module::EFFECT_KEY_OFF => return Fx::KeyOff(0),
            crate::module::EFFECT_MED_SHALLOW_VIBRATO if format == Format::Mod => return Fx::FineVibrato(parameter),
            crate::module::EFFECT_MED_VIBRATO if format == Format::Mod => return Fx::MedVibrato(parameter),
            crate::module::EFFECT_PLAY_BACKWARDS => return Fx::PlayBackwards(parameter != 0),
            crate::module::EFFECT_REVERSE_OFFSET => return Fx::ReverseOffset(parameter),
            crate::module::EFFECT_REVERSE_SAMPLE => return Fx::ReverseSample(parameter),
            crate::module::EFFECT_ECHO_SWITCH if format == Format::It => return Fx::EchoSwitch(parameter),
            crate::module::EFFECT_ECHO_SETTING if format == Format::It => return Fx::EchoSetting(parameter),
            _ => {}
        }
    }
    match format {
        Format::Mod | Format::Xm => {
            let extended = format == Format::Xm;
            match effect {
                0 if parameter != 0 => Fx::Arpeggio(parameter),
                1 => Fx::PortaUp(parameter),
                2 => Fx::PortaDown(parameter),
                3 => Fx::TonePorta(parameter),
                4 => Fx::Vibrato(parameter),
                5 => Fx::TonePortaVol(parameter),
                6 => Fx::VibratoVol(parameter),
                7 => Fx::Tremolo(parameter),
                8 => Fx::SetPan(parameter),
                9 => Fx::Offset(parameter),
                10 => Fx::VolSlide(parameter),
                11 => Fx::Jump(parameter),
                12 => Fx::SetVolume(parameter),
                13 => Fx::Break(bcd),
                14 => {
                    let value = parameter & 15;
                    match parameter >> 4 {
                        0 => Fx::LedFilter(value & 1 == 0),
                        1 => Fx::FinePortaUp(value),
                        2 => Fx::FinePortaDown(value),
                        3 => Fx::Glissando(value),
                        4 => Fx::VibratoWave(value),
                        5 => Fx::SetFinetune(value),
                        6 => Fx::PatternLoop(value),
                        7 => Fx::TremoloWave(value),
                        8 => Fx::SetPan(value * 17),
                        9 => Fx::Retrigger(value),
                        10 => Fx::FineVolUp(value),
                        11 => Fx::FineVolDown(value),
                        12 => Fx::NoteCut(value),
                        13 => Fx::NoteDelay(value),
                        14 => Fx::PatternDelay(value),
                        _ => Fx::None,
                    }
                }
                15 if parameter == 0 => Fx::None,
                15 if parameter < 32 => Fx::Speed(parameter),
                15 => Fx::Tempo(parameter),
                crate::module::EFFECT_SYNTH_PORTA if !extended => Fx::SynthPorta(parameter),
                crate::module::EFFECT_RETUNE if !extended => Fx::Retune(parameter),
                crate::module::EFFECT_TEMPO if !extended => Fx::WideTempo(parameter),
                crate::module::EFFECT_MEGA_ARPEGGIO if !extended => Fx::MegaArpeggio(parameter),
                16 if extended => Fx::GlobalVolume(parameter.min(64) * 2),
                17 if extended => Fx::GlobalVolSlide(parameter),
                20 if extended => Fx::KeyOff(parameter),
                21 if extended => Fx::EnvelopePosition(parameter),
                25 if extended => Fx::PanSlide(parameter),
                27 if extended => Fx::MultiRetrigger(parameter),
                29 if extended => Fx::Tremor(parameter),
                33 if extended => match parameter >> 4 {
                    1 => Fx::ExtraFinePortaUp(parameter & 15),
                    2 => Fx::ExtraFinePortaDown(parameter & 15),
                    _ => Fx::None,
                },
                _ => Fx::None,
            }
        }
        Format::S3m | Format::It => {
            let impulse = format == Format::It;
            match effect {
                1 => Fx::Speed(parameter),
                2 => Fx::Jump(parameter),
                3 => Fx::Break(if impulse { parameter } else { bcd }),
                4 => Fx::VolSlide(parameter),
                5 => Fx::PortaDown(parameter),
                6 => Fx::PortaUp(parameter),
                7 => Fx::TonePorta(parameter),
                8 => Fx::Vibrato(parameter),
                9 => Fx::Tremor(parameter),
                10 => Fx::Arpeggio(parameter),
                11 => Fx::VibratoVol(parameter),
                12 => Fx::TonePortaVol(parameter),
                13 => Fx::ChannelVolume(parameter),
                14 => Fx::ChannelVolSlide(parameter),
                15 => Fx::Offset(parameter),
                16 => Fx::PanSlide(parameter),
                17 => Fx::MultiRetrigger(parameter),
                18 => Fx::Tremolo(parameter),
                19 => decode_special(parameter),
                20 => Fx::Tempo(parameter),
                21 => Fx::FineVibrato(parameter),
                22 => Fx::GlobalVolume(if impulse { parameter } else { parameter.min(64) * 2 }),
                23 => Fx::GlobalVolSlide(parameter),
                24 if impulse => Fx::SetPan(parameter),
                24 if parameter == 0xA4 => Fx::Surround(true),
                24 => Fx::SetPan((parameter.min(0x80) as u32 * 255 / 0x80) as u8),
                25 => Fx::Panbrello(parameter),
                26 => Fx::Filter(parameter),
                28 if impulse => Fx::SmoothFilter(parameter),
                _ => Fx::None,
            }
        }
    }
}

/// Scream Tracker reads a volume slide with both halves set as a slide
/// down (Impulse Tracker ignores it, ProTracker slides up).
fn st3_priority(format: Format, parameter: u8) -> u8 {
    let (up, down) = (parameter >> 4, parameter & 15);
    if format == Format::S3m && up != 0 && down != 0 && up != 15 && down != 15 { down } else { parameter }
}

/// How far a slide moves on this tick.
///
/// The classic style (MOD, XM) slides on every tick but the first: up by
/// the high nibble, else down by the low. The Scream Tracker style adds
/// fine slides, `xF` up and `Fy` down, that act once on the first tick.
fn slide(parameter: u8, first_tick: bool, scream: bool, fast: bool) -> i32 {
    let (up, down) = ((parameter >> 4) as i32, (parameter & 15) as i32);
    if scream {
        if down == 15 && up != 0 {
            if first_tick { up } else { 0 }
        } else if up == 15 && down != 0 {
            if first_tick { -down } else { 0 }
        } else if first_tick && !fast {
            0
        } else if down == 0 {
            up
        } else if up == 0 {
            -down
        } else {
            0
        }
    } else if first_tick && !fast {
        0
    } else if up != 0 {
        up
    } else {
        -down
    }
}

impl Player {
    /// Takes a channel's cell at the start of a row.
    pub(super) fn channel_row(&mut self, song: &Song, channel: usize, cell: crate::module::Cell) {
        let chibi = self.chibi;
        let module = &song.module;
        let format = module.format;
        let scream = matches!(format, Format::S3m | Format::It);
        let quirks = self.quirks;
        if format == Format::Xm {
            return self.fasttracker_row(song, channel, cell);
        }
        if super::screamtracker::made(module) {
            return self.scream_row(song, channel, cell);
        }
        if super::multitracker::made(module) {
            return self.multi_row(song, channel, cell);
        }
        if super::screamtracker2::made(module) {
            return self.st2_row(song, channel, cell);
        }
        if super::xtracker::made(module) {
            return self.xt_row(song, channel, cell);
        }
        if super::polytracker::made(module) {
            return self.poly_row(song, channel, cell);
        }
        if super::ultratracker::made(module) {
            return self.ultra_row(channel, cell);
        }
        if super::farandole::made(module) {
            // (The row is read elsewhere: this is for show.)
            self.channels[channel].cell = cell;
            return;
        }
        if super::orpheus::made(module) {
            // (So is this one's.)
            self.channels[channel].cell = cell;
            return;
        }
        if super::composer669::made(module) {
            return self.composer_row(song, channel, cell);
        }
        if super::unis669::made(module) {
            return self.unis_row(song, channel, cell);
        }
        if super::digitrakker::made(module) {
            return self.dt_row(song, channel, cell);
        }
        if super::digibooster::made(module) {
            return self.digi_row(song, channel, cell, false);
        }
        if super::protracker::by_register(module, quirks) {
            return self.protracker_row(song, channel, cell);
        }
        let rule = self.slides(module);
        // ChibiTracker reads an instrument number only beside a note.
        let cell = if chibi && !(1..=120).contains(&cell.note) { crate::module::Cell { instrument: 0, ..cell } } else { cell };
        let cell = if format == Format::It { self.impulse_cell(module, channel, cell) } else { cell };
        let state = &mut self.channels[channel];
        state.after_blank = (state.cell.note, state.cell.effect, state.cell.param) == (0, 0, 0);
        state.cell = cell;
        if chibi && cell.note == crate::module::NOTE_CUT {
            state.volume = 0;
        }
        if chibi && (matches!(cell.effect, 7 | 12) || cell.vol_cmd == VolCmd::TonePorta) {
            // ChibiTracker's glide sets out from the pitch last heard, and
            // so keeps what a vibrato had bent it by.
            state.period = bend(state.period, -state.vibrato_delta, rule);
        }
        state.tremolo_bent &= matches!(state.fx, Fx::Tremolo(_));
        state.vibrato_delta = 0;
        state.vibrato_split = 0;
        state.tremolo_delta = 0;
        state.panbrello_delta = 0;
        state.arpeggio_semitones = 0;
        state.delay = 0;

        let mut parameter = cell.param;
        // Scream Tracker remembers one parameter for all of these, and
        // takes note of any parameter byte, with an effect beside it or not.
        if quirks.has(Quirk::SharedEffectMemory) {
            if matches!(cell.effect, 4..=6 | 9..=12 | 17..=19) {
                parameter = recall(&mut state.mem_shared, parameter);
            } else if parameter != 0 {
                state.mem_shared = parameter;
            }
        }
        if scream && cell.effect == 19 {
            parameter = recall(&mut state.mem_special, parameter);
        }
        let fx = if super::soundfx::has_own(module, cell.effect) {
            Fx::None
        } else if cell.effect == crate::module::EFFECT_MED_TRIPLET {
            Fx::NoteDelay((self.speed / 3 * cell.param as u32).min(255) as u8)
        } else {
            decode(format, cell.effect, parameter)
        };
        // Scream Tracker's arpeggio plays over the channel's period without
        // changing it. A row with no effect (or a volume slide, a vibrato or
        // a tone portamento, which work from that period) puts it back; a
        // slide carries on from what the arpeggio left.
        if let Some(original) = state.st3_original {
            let note = (1..=120).contains(&cell.note);
            state.st3_restore_due = false;
            match cell.effect {
                0 | 4 => {
                    state.period = original;
                    state.st3_original = None;
                }
                // (A tone portamento's note leaves the period alone; any
                // other sets it afresh.)
                7 | 12 => state.st3_restore_due = true,
                8 | 11 | 21 if !note => state.st3_restore_due = true,
                _ if note => state.st3_original = None,
                5 | 6 => state.st3_original = None,
                _ => {}
            }
        }

        // Whether Impulse Tracker's `Gxx` has a memory of its own.
        let parted = module.compatible_gxx || (module.old_effects && quirks.has(Quirk::OldEffectsPartMemories));
        // Each effect's own memory.
        let classic_no_memory = quirks.has(Quirk::NoSlideMemory);
        let fx = match fx {
            // Impulse Tracker's portamentos share memories across both
            // columns, in an order of their own.
            Fx::PortaUp(_) | Fx::PortaDown(_) | Fx::TonePorta(_) | Fx::TonePortaVol(_) if format == Format::It => {
                super::impulse::slide_memories(state, fx, parted, quirks.has(Quirk::ImpulseTracker214))
            }
            Fx::PortaUp(p) if !classic_no_memory => Fx::PortaUp(recall(&mut state.mem_porta_up, p)),
            Fx::PortaDown(p) if !classic_no_memory => Fx::PortaDown(recall(&mut state.mem_porta_down, p)),
            Fx::TonePorta(p) => Fx::TonePorta(recall(&mut state.mem_tone_porta, p)),
            Fx::Vibrato(p) | Fx::FineVibrato(p) => {
                if p >> 4 != 0 {
                    state.vibrato_speed = p >> 4;
                }
                if p & 15 != 0 {
                    state.vibrato_depth = p & 15;
                }
                fx
            }
            Fx::Tremolo(p) => {
                if p >> 4 != 0 {
                    state.tremolo_speed = p >> 4;
                }
                if p & 15 != 0 {
                    state.tremolo_depth = p & 15;
                }
                fx
            }
            Fx::Panbrello(p) => {
                if p >> 4 != 0 {
                    state.panbrello_speed = p >> 4;
                }
                if p & 15 != 0 {
                    state.panbrello_depth = p & 15;
                }
                fx
            }
            Fx::VolSlide(p) if !classic_no_memory => Fx::VolSlide(recall(&mut state.mem_vol_slide, p)),
            Fx::TonePortaVol(p) if !classic_no_memory => Fx::TonePortaVol(recall(&mut state.mem_vol_slide, p)),
            Fx::VibratoVol(p) if !classic_no_memory => Fx::VibratoVol(recall(&mut state.mem_vol_slide, p)),
            Fx::Offset(p) => Fx::Offset(recall(&mut state.mem_offset, p)),
            Fx::MultiRetrigger(p) => Fx::MultiRetrigger(recall(&mut state.mem_retrigger, p)),
            Fx::Tremor(p) => Fx::Tremor(recall(&mut state.mem_tremor, p)),
            Fx::Arpeggio(p) if scream => Fx::Arpeggio(recall(&mut state.mem_arpeggio, p)),
            Fx::GlobalVolSlide(p) => Fx::GlobalVolSlide(recall(&mut state.mem_global_slide, p)),
            Fx::PanSlide(p) => Fx::PanSlide(recall(&mut state.mem_pan_slide, p)),
            Fx::ChannelVolSlide(p) => Fx::ChannelVolSlide(recall(&mut state.mem_channel_slide, p)),
            Fx::FinePortaUp(p) if format == Format::Xm => Fx::FinePortaUp(recall(&mut state.mem_fine_up, p)),
            Fx::FinePortaDown(p) if format == Format::Xm => Fx::FinePortaDown(recall(&mut state.mem_fine_down, p)),
            Fx::ExtraFinePortaUp(p) => Fx::ExtraFinePortaUp(recall(&mut state.mem_extra_fine_up, p)),
            Fx::ExtraFinePortaDown(p) => Fx::ExtraFinePortaDown(recall(&mut state.mem_extra_fine_down, p)),
            Fx::FineVolUp(p) if format == Format::Xm => Fx::FineVolUp(recall(&mut state.mem_fine_vol_up, p)),
            Fx::FineVolDown(p) if format == Format::Xm => Fx::FineVolDown(recall(&mut state.mem_fine_vol_down, p)),
            Fx::Tempo(p) if quirks.has(Quirk::NoTempoSlides) => if p > 0x20 { fx } else { Fx::None },
            Fx::Tempo(p) if format == Format::It => Fx::Tempo(recall(&mut state.mem_tempo, p)),
            other => other,
        };
        let fx = match fx {
            // The volume slide half of Impulse Tracker's `Lxy`, whose
            // portamento half was seen to above.
            Fx::TonePortaVol(p) if format == Format::It => Fx::TonePortaVol(recall(&mut state.mem_vol_slide, p)),
            other => other,
        };
        let held = state.cell.note > crate::module::NOTE_MAX && quirks.has(Quirk::NoteOffHoldsGlide);
        let fx = match fx {
            Fx::TonePorta(_) if held => Fx::None,
            Fx::TonePortaVol(p) if held => Fx::VolSlide(p),
            other => other,
        };
        if format == Format::It && !held && !matches!(fx, Fx::PortaUp(_) | Fx::PortaDown(_) | Fx::TonePorta(_) | Fx::TonePortaVol(_)) {
            super::impulse::slide_memories(state, fx, parted, quirks.has(Quirk::ImpulseTracker214));
        }
        if format == Format::It {
            // Impulse Tracker keeps one depth for `Hxy` and the four times
            // finer `Uxy`, and the volume column's depth overrules both.
            if let Fx::Vibrato(p) = fx {
                if p & 15 != 0 {
                    state.vibrato_depth = (p & 15) * 4;
                }
            }
            // (ChibiTracker's `Uxy` sets the same depth as its `Hxy`,
            // and it is the command playing that makes it fine.)
            if let Fx::FineVibrato(p) = fx {
                if chibi && p & 15 != 0 {
                    state.vibrato_depth = (p & 15) * 4;
                }
            }
            if let Fx::Vibrato(p) | Fx::FineVibrato(p) = fx {
                if p & 15 != 0 && module.old_effects && super::impulse::exactly(module) && !chibi {
                    state.vibrato_depth *= 2;
                }
            }
            if cell.vol_cmd == VolCmd::VibratoDepth && cell.vol != 0 {
                state.vibrato_depth = cell.vol.saturating_mul(4);
            }
        }
        state.fx = fx;

        // A delayed note waits, with the rest of its cell, for its tick.
        if let Fx::NoteDelay(ticks) = fx {
            // Impulse Tracker has no delay of nothing: `SD0` is `SD1`. A
            // delay the row is too short for never plays its note, but
            // the instrument number is remembered.
            let ticks = if format == Format::It { ticks.max(1) } else { ticks };
            if ticks > 0 {
                state.delay = ticks as u32;
                // ProTracker takes up the instrument's volume and finetune
                // at once, and its loop, which the sounding note swaps to;
                // only the note waits.
                let mut swap = None;
                if format == Format::Mod && self.quirks.has(Quirk::UnplayedDelaySetsPeriod) && cell.instrument != 0 {
                    let index = cell.instrument as usize - 1;
                    if let Some(sample) = song.module.samples.get(index) {
                        state.volume = sample.volume as i32;
                        state.finetune = sample.finetune;
                        swap = self.quirks.has(Quirk::SampleSwap).then_some(index);
                    }
                }
                if format == Format::Mod
                    && self.quirks.has(Quirk::UnplayedDelaySetsPeriod)
                    && state.delay >= self.speed + self.fine_delay
                    && (1..=120).contains(&cell.note)
                {
                    let finetune = match cell.instrument {
                        0 => state.finetune,
                        number => song.module.samples.get(number as usize - 1).map_or(state.finetune, |sample| sample.finetune),
                    };
                    let own = song.module.type_name == "mod";
                    state.latent_period = Some(super::protracker_period(cell.note as i32 - 1, finetune, own));
                }
                if format == Format::It && state.delay >= self.speed + self.fine_delay && cell.instrument != 0 {
                    state.waiting_instrument = cell.instrument as usize;
                }
                if let Some(index) = swap {
                    self.protracker_swap(song, channel, index);
                }
                return;
            }
        }
        if (1..=120).contains(&cell.note) {
            // A note turns a sample reversed to the end forwards again, on
            // its channel and the other of the pair.
            for which in [channel, channel ^ 1] {
                if self.channels.get(which).is_some_and(|state| state.reversed_until_note) {
                    self.play_backwards(song, which, false);
                }
            }
        }
        // ChibiTracker's glide never starts a sample: onto a note that
        // has stopped, it plays nothing.
        let dead = chibi
            && (matches!(cell.effect, 7 | 12) || cell.vol_cmd == VolCmd::TonePorta)
            && self.channels[channel].last_note != 0
            && !self.sounding(channel);
        self.trigger(song, channel);
        if dead {
            self.voices[channel].active = false;
        }
        self.first_tick(song, channel);
    }

    /// What a channel's effect does on the first tick of its row.
    pub(super) fn first_tick(&mut self, song: &Song, channel: usize) {
        if self.quirks.has(Quirk::UnplayedDelaySetsPeriod) {
            self.protracker_latent_period(channel, true);
        }
        let module = &song.module;
        let format = module.format;
        let scream = matches!(format, Format::S3m | Format::It);
        let speed_one = module.slides_at_speed_one && self.speed == 1;
        let fast = (module.fast_volume_slides && self.own_ways(module)) || speed_one;
        // Impulse Tracker's oscillators run on the first tick too; what
        // "old effects" changes about that is in their own code.
        let every_tick = format == Format::It;
        let impulse_waves = format == Format::It && !self.quirks.has(Quirk::ModPlugOscillators);
        let rule = self.slides(module);
        let row = self.row;
        let fx = self.channels[channel].fx;
        let protracker = super::protracker::orders(module, self.quirks);
        let stopped = self.st3_stopped(module, channel);
        let state = &mut self.channels[channel];

        match fx {
            // Scream Tracker 2's tempo byte: ticks per row and tick length.
            Fx::Speed(p) if module.st2_tempo => {
                if p > 0 {
                    self.speed = (p as u32 >> 4).max(1);
                    let tempo = crate::tables::st2_tempo(p);
                    (self.tempo, self.tempo_fraction) = (tempo / TEMPO_UNIT, tempo % TEMPO_UNIT);
                }
            }
            Fx::Speed(p) => {
                if p > 0 {
                    self.speed = p as u32;
                }
            }
            Fx::Tempo(p) => {
                if p >= 0x20 {
                    // ProTracker changes tempo one tick late.
                    if self.quirks.has(Quirk::VblankTiming) {
                        self.speed = p as u32;
                    } else if self.quirks.has(Quirk::TempoOnSecondTick) {
                        self.pending_tempo = Some(p as u32);
                    } else {
                        self.tempo = p as u32;
                        self.tempo_fraction = 0;
                    }
                }
            }
            Fx::WideTempo(p) => {
                // The row below may hold the low byte of a larger tempo.
                let low = module
                    .cell(self.pattern, row + 1, channel)
                    .filter(|below| below.effect == crate::module::EFFECT_PARAMETER_LOW);
                let tempo = low.map_or(p as u32, |below| (p as u32) << 8 | below.param as u32);
                if tempo != 0 {
                    self.tempo = tempo.min(MAX_TEMPO);
                    self.tempo_fraction = 0;
                }
            }
            // (A row delay's repeats leave these out.)
            Fx::Jump(_) | Fx::Break(_) if protracker && self.pass > 0 => {}
            Fx::Jump(p) if protracker => self.protracker_flow.jump(p),
            Fx::Break(p) if protracker => self.protracker_flow.row_break(p),
            Fx::Jump(p) => {
                self.jump_order = Some(p as usize);
                self.next_start_row = 0;
                // FastTracker and ProTracker: a jump to the right of a break
                // takes the break's row away.
                if matches!(format, Format::Mod | Format::Xm) && self.break_row.is_some() {
                    self.break_row = Some(0);
                }
            }
            // Scream Tracker ignores a break to a row it cannot have.
            Fx::Break(p) if format == Format::S3m && p >= 64 => {}
            Fx::Break(p) => {
                self.break_row = Some(p as usize);
                if self.quirks.has(Quirk::BreakBeatsLoop) {
                    self.loop_jump = None;
                }
                self.next_start_row = 0;
            }
            Fx::SetVolume(p) => state.volume = (p as i32).min(64),
            Fx::SetPan(_) if module.fixed_panning => {}
            Fx::SetPan(p) if module.ultrasound.is_some() => {
                state.pan = p as i32;
                self.ultrasound_again(channel);
            }
            Fx::SetPan(p) => {
                state.pan = p as i32;
                if super::impulse::exactly(module) && !self.chibi {
                    // To the nearest sixty-fourth.
                    state.pan = (((p as i32 + 2) >> 2) * 4).min(255);
                }
                // (ChibiTracker's `S80` to `S88` are steps of sixteen.)
                // (The value comes spread over seventeens, from this row's
                // `S8x` or the one an `S00` repeats.)
                if self.chibi && state.cell.effect == 19 && p <= 8 * 17 {
                    state.pan = i32::from(p / 17) * 16;
                }
                state.surround = false;
                state.restore_pan = None;
                state.pan_base = None;
                state.panbrello_hold = 0;
            }
            // The Sound Blaster Pro's sides are fixed, but for `SAx`: as
            // they are, swapped, or both.
            Fx::HighOffset(p) if module.fixed_panning && p < 8 => {
                state.pan = match (p, module.channel_settings.get(channel).map_or(128, |setting| setting.pan)) {
                    (0 | 2, pan) => pan as i32,
                    (1 | 3, pan @ (0 | 255)) => 255 - pan as i32,
                    _ => 128,
                };
            }
            // (ChibiTracker takes any `S9x` for surround on, and it is the
            // channel's panning from then, until something else gives one.)
            _ if self.chibi && state.cell.effect == 19 && state.cell.param >> 4 == 9 => {
                state.surround = true;
                state.restore_pan = None;
            }
            Fx::Surround(on) => state.surround = on,
            Fx::LedFilter(on) => self.led_filter = on,
            Fx::SetFinetune(value) if format == Format::Mod && self.quirks.has(Quirk::ChannelFinetune) => {
                state.finetune = if value > 7 { value as i8 - 16 } else { value as i8 };
            }
            Fx::MegaArpeggio(p) => state.mega_arpeggio(p),
            Fx::Arpeggio(p) if p != 0 && format == Format::Mod => state.mega_position = p,
            // Scream Tracker's arpeggio plays the note itself on the first
            // tick, whatever a slide had done.
            Fx::Arpeggio(_) if format == Format::S3m && module.arpeggio == Arpeggio::Family && self.quirks.has(Quirk::St3PeriodLimits) => {
                if let Some(period) = super::st3_arpeggio(module, state) {
                    state.st3_original.get_or_insert(state.period);
                    state.period = period;
                }
            }
            // Impulse Tracker ignores a global volume above the maximum.
            // (ChibiTracker takes a number past 128 for 128.)
            Fx::GlobalVolume(p) if p <= 128 || self.chibi => self.global_volume = (p as i32).min(128),
            Fx::ChannelVolume(p) => {
                // (ChibiTracker takes a number past 64 for 64.)
                if p <= 64 || self.chibi {
                    state.channel_volume = (p as i32).min(64);
                }
            }
            // (ChibiTracker keeps the last one named: `SA0` changes nothing.)
            Fx::HighOffset(p) if p != 0 || !self.chibi => state.high_offset = (p as u32) << 16,
            Fx::FinePortaUp(p) => state.period = bend(state.period, p as i32 * 4, rule),
            Fx::FinePortaDown(p) => state.period = bend(state.period, -(p as i32 * 4), rule),
            Fx::ExtraFinePortaUp(p) => state.period = bend(state.period, p as i32, rule),
            Fx::ExtraFinePortaDown(p) => state.period = bend(state.period, -(p as i32), rule),
            Fx::PortaUp(_) | Fx::PortaDown(_) if stopped => {}
            Fx::PortaUp(p) if scream => match p >> 4 {
                0xF => state.period = bend(state.period, (p & 15) as i32 * 4, rule),
                0xE => state.period = bend(state.period, (p & 15) as i32, rule),
                _ => {}
            },
            Fx::PortaDown(p) if scream => match p >> 4 {
                0xF => state.period = bend(state.period, -((p & 15) as i32 * 4), rule),
                0xE => state.period = bend(state.period, -((p & 15) as i32), rule),
                _ => {}
            },
            Fx::FineVolUp(p) => state.volume = (state.volume + p as i32).min(64),
            Fx::FineVolDown(p) => state.volume = (state.volume - p as i32).max(0),
            Fx::TonePortaVol(_) | Fx::VibratoVol(_) if self.quirks.has(Quirk::NoCombinedSlidesOnFirstTick) => {}
            Fx::VolSlide(_) | Fx::TonePortaVol(_) | Fx::VibratoVol(_) if format == Format::It && super::impulse::exactly(module) => {
                self.start_slide(channel, fx);
            }
            Fx::VolSlide(p) | Fx::TonePortaVol(p) | Fx::VibratoVol(p) => {
                let step = match (format, p) {
                    // Impulse Tracker's slides by fifteen run on every
                    // tick, the first included.
                    (Format::It, 0x0F) => -15,
                    (Format::It, 0xF0) => 15,
                    // Scream Tracker's do so too, unless slides are fast
                    // anyway.
                    (Format::S3m, 0x0F) if !fast => -15,
                    (Format::S3m, 0xF0) if !fast => 15,
                    _ => slide(st3_priority(format, p), true, scream, fast),
                };
                state.volume = (state.volume + step).clamp(0, 64);
            }
            Fx::GlobalVolSlide(p) if scream => {
                self.global_volume = (self.global_volume + slide(p, true, true, false)).clamp(0, 128);
            }
            Fx::ChannelVolSlide(p) => {
                let step = if self.chibi { super::chibi::channel_slide(p, true) } else { slide(p, true, true, false) };
                state.channel_volume = (state.channel_volume + step).clamp(0, 64);
            }
            Fx::PanSlide(p) if self.chibi => self.pan_slide_chibi(channel, p, true),
            Fx::PanSlide(p) if scream => {
                // The high nibble slides left in Impulse Tracker.
                let step = slide(p, true, true, false);
                if step != 0 {
                    state.pan = state.pan_base.take().unwrap_or(state.pan);
                    if super::impulse::exactly(module) {
                        // Set anew, what a panbrello left is gone.
                        state.panbrello_hold = 0;
                    }
                }
                state.pan = (super::impulse::whole_pan(state.pan) - step * 4).clamp(0, 255);
            }
            // Impulse Tracker has four waveforms and takes any other
            // number for the first.
            Fx::VibratoWave(p) if impulse_waves => state.vibrato_wave = if p < 4 { p } else { 0 },
            Fx::TremoloWave(p) if impulse_waves => state.tremolo_wave = if p < 4 { p } else { 0 },
            Fx::PanbrelloWave(p) if impulse_waves => {
                state.panbrello_wave = if p < 4 { p } else { 0 };
                state.panbrello_position = 0;
            }
            Fx::VibratoWave(p) => state.vibrato_wave = p,
            Fx::TremoloWave(p) => state.tremolo_wave = p,
            Fx::PanbrelloWave(p) => state.panbrello_wave = p,
            Fx::PatternLoop(count) if protracker => {
                self.protracker_flow.pattern_loop(count, &mut state.loop_row, &mut state.loop_count);
            }
            Fx::PatternLoop(count) => {
                // Scream Tracker keeps one loop for the whole song, not one
                // a channel.
                let modplug_loops = self.quirks.has(Quirk::ModPlugLoops);
                let chibi = self.chibi;
                let waits = (self.quirks.has(Quirk::OneLoopAtATime) || module.one_loop_at_a_time)
                    && self.channels.iter().enumerate().any(|(other, state)| other != channel && state.loop_count != 0);
                let shared = format == Format::S3m || self.quirks.has(Quirk::SharedLoop);
                let state = if shared { &mut self.channels[0] } else { &mut self.channels[channel] };
                let mut jump = false;
                if count == 0 {
                    state.loop_row = row;
                } else if state.loop_count == 0 {
                    if !waits {
                        state.loop_count = count as u32;
                        jump = true;
                    }
                } else {
                    state.loop_count -= 1;
                    if state.loop_count > 0 {
                        jump = true;
                    } else if scream && !modplug_loops && !chibi && !self.quirks.has(Quirk::ImpulseTracker209) {
                        // Done: a second loop command starts from here.
                        state.loop_row = row + 1;
                    }
                }
                if jump {
                    let target = state.loop_row;
                    self.next_start_row = target;
                    self.loop_jump = Some(target);
                    match format {
                        // FastTracker: the loop takes over the row of a
                        // break or jump to its left, which then goes to
                        // the loop's row in the pattern it leads to.
                        // (ModPlug Tracker's own XMs keep the jump's row.)
                        Format::Xm if self.break_row.is_some() || (self.jump_order.is_some() && !self.quirks.has(Quirk::ModPlugLevels)) => {
                            self.break_row = Some(target)
                        }
                        // Impulse Tracker: and cancels a jump to its left.
                        Format::It if !modplug_loops => self.jump_order = None,
                        _ => {}
                    }
                }
            }
            // (ChibiTracker reads both delays and then does nothing with
            // them.)
            Fx::PatternDelay(_) | Fx::FineDelay(_) if self.chibi => {}
            Fx::PatternDelay(p) => match format {
                // The first delay on the row counts; Scream Tracker does not
                // count an empty one, Impulse Tracker does.
                Format::S3m => {
                    if self.pattern_delay == 0 && p != 0 {
                        self.pattern_delay = 1 + p as u32;
                    }
                }
                Format::It => {
                    if self.pattern_delay == 0 {
                        self.pattern_delay = 1 + p as u32;
                    }
                }
                _ => self.pattern_delay = 1 + p as u32,
            },
            Fx::FineDelay(p) => {
                if self.pass == 0 {
                    self.fine_delay += p as u32;
                }
            }
            // (Scream Tracker counts down from it, and 0 is no count.)
            // (ChibiTracker's `SC0` cuts as the row starts.)
            Fx::NoteCut(0) if self.chibi => state.volume = 0,
            Fx::NoteCut(0) if format == Format::S3m => {}
            Fx::NoteCut(0) if format != Format::It => state.volume = 0,
            Fx::SetMacro(p) if format == Format::It => state.active_macro = p,
            Fx::Filter(p) | Fx::SmoothFilter(p) if format == Format::It => self.run_macro(song, channel, p, fx),
            Fx::Filter(p) => {
                if p < 0x80 {
                    state.cutoff = p;
                } else if p < 0x90 {
                    state.resonance = (p & 15) * 8;
                }
            }
            _ => {}
        }

        // Effects that need more than the channel's own state.
        match fx {
            Fx::KeyOff(0) => self.key_off(song, channel),
            Fx::Retrigger(every)
                if every != 0
                    && self.quirks.has(Quirk::RetriggerWithoutNote)
                    && !(1..=120).contains(&self.channels[channel].cell.note) =>
            {
                self.retrigger(song, channel)
            }
            Fx::PlayBackwards(on) => self.play_backwards(song, channel, on),
            Fx::ReverseOffset(p) => self.reverse_offset(song, channel, p),
            Fx::ReverseSample(p) => {
                let layout = if p == 0 { Layout::Whole } else { Layout::Bouncing };
                self.reverse_whole(song, channel, layout, 0);
                self.channels[channel].reversed_until_note = true;
            }
            Fx::EchoSwitch(p) => {
                if let Some(echo) = self.echo.as_mut() {
                    let (every, off) = (p >> 4, p & 15);
                    if every <= 2 && off <= 1 {
                        let range = if every == 1 { 0..echo.on.len() } else { channel..channel + 1 };
                        for on in echo.on.iter_mut().take(range.end).skip(range.start) {
                            *on = off == 0;
                        }
                    }
                }
            }
            Fx::EchoSetting(p) => {
                if let Some(echo) = self.echo.as_mut().filter(|echo| p >= 0x80 && echo.on.get(channel) == Some(&true)) {
                    // A step of 32 on a scale of 127, then on one of 255.
                    let step = ((p & 31) as u32 * 127 / 32) as f32;
                    echo.set(((p >> 5) & 3) as usize, (step / 127.0 * 255.0).round() as u8);
                }
            }
            Fx::EnvelopePosition(p) => {
                let voice = &mut self.voices[channel];
                voice.volume_envelope.tick = p as u16;
                voice.volume_envelope.ended = false;
                voice.panning_envelope.tick = p as u16;
                voice.panning_envelope.ended = false;
            }
            // (ChibiTracker has no `S70`..`S72`.)
            Fx::PastNotes(_) if self.chibi => {}
            Fx::PastNotes(action) => {
                let first = self.channels.len();
                for voice in self.voices.iter_mut().skip(first).filter(|voice| voice.active && voice.channel == channel) {
                    match action {
                        0 => voice.dying = true,
                        1 => voice.release(song, module),
                        _ => voice.fading = true,
                    }
                }
            }
            Fx::SetNewNoteAction(action) => {
                self.voices[channel].new_note_action = match action {
                    0 => NewNoteAction::Cut,
                    1 => NewNoteAction::Continue,
                    2 => NewNoteAction::Off,
                    _ => NewNoteAction::Fade,
                };
            }
            // (ChibiTracker switches them on the voice, then writes the
            // channel's own switches over that before it is heard.)
            Fx::EnvelopeSwitch(_) if self.chibi => {}
            Fx::EnvelopeSwitch(which) => {
                let voice = &mut self.voices[channel];
                match which {
                    7 => voice.volume_envelope_on = false,
                    8 => voice.volume_envelope_on = true,
                    9 => voice.panning_envelope_on = false,
                    10 => voice.panning_envelope_on = true,
                    11 => voice.pitch_envelope_on = false,
                    _ => voice.pitch_envelope_on = true,
                }
            }
            // Impulse Tracker's oscillators and counters run on every tick.
            Fx::Vibrato(_) | Fx::VibratoVol(_) if every_tick => self.vibrato(song, channel, false),
            Fx::FineVibrato(_) if every_tick => self.vibrato(song, channel, true),
            Fx::Tremolo(_) if every_tick => self.tremolo(song, channel),
            Fx::Panbrello(_) if self.chibi => self.panbrello_chibi(channel),
            Fx::Panbrello(_) if every_tick => {
                self.panbrello_base(channel);
                if !super::impulse::exactly(module) || self.sounding(channel) {
                    self.panbrello_impulse(channel);
                }
            }
            Fx::MultiRetrigger(p) if scream => self.multi_retrigger(song, channel, p, 0),
            Fx::Tremor(p) if format == Format::It => self.tremor_impulse(song, channel, p, true),
            Fx::Tremor(p) if scream => self.tremor(song, channel, p),
            _ => {}
        }
        if self.channels[channel].cell.vol_cmd == VolCmd::VibratoDepth {
            let depth = self.channels[channel].cell.vol;
            if depth != 0 {
                self.channels[channel].vibrato_depth = if format == Format::It { depth.saturating_mul(4) } else { depth };
            }
            if every_tick {
                self.vibrato(song, channel, false);
            }
        }
        if format == Format::It {
            self.panbrello_offset(channel);
            self.aim_glide(channel, super::impulse::exactly(module));
        }
        match fx {
            // MED plays its effects from the first tick.
            Fx::Arpeggio(parameter) if matches!(module.arpeggio, Arpeggio::Med | Arpeggio::OctaMed) => {
                self.channels[channel].arpeggio_semitones = med_arpeggio(module.arpeggio, parameter, 0);
            }
            Fx::Arpeggio(parameter) if module.arpeggio != Arpeggio::Family => {
                self.held_arpeggio(song, channel, parameter);
            }
            Fx::MedVibrato(parameter) => self.channels[channel].med_vibrato(parameter, 0),
            _ => {}
        }
        if let Fx::NoteSlide { parameter, up, retrigger } = fx {
            let state = &mut self.channels[channel];
            if parameter & 0xF0 != 0 {
                state.mem_note_slide = parameter & 0xF0 | state.mem_note_slide & 0x0F;
            }
            if parameter & 0x0F != 0 {
                state.mem_note_slide = state.mem_note_slide & 0xF0 | parameter & 0x0F;
            }
            state.note_slide_countdown = state.mem_note_slide >> 4;
            if module.note_slides_on_first_tick {
                self.note_slide_step(song, channel, up, retrigger);
            }
        }
        if module.glide_carry != GlideCarry::None {
            self.carry_glide(module, channel);
        }
        if module.fast_portamentos || speed_one {
            self.first_tick_portamento(module, channel);
        } else if module.first_tick_glide {
            self.first_tick_glide(module, channel);
        }
        if module.first_tick_vibrato != FirstTick::Family && format != Format::It {
            self.first_tick_vibrato(song, channel);
        }

        self.hold_in_range(module, channel);
    }

    /// Whether a Scream Tracker note has been slid up to a period of 0,
    /// where it stops sounding and slides no longer move it.
    pub(super) fn st3_stopped(&self, module: &crate::module::Module, channel: usize) -> bool {
        module.format == Format::S3m
            && !module.amiga_limits
            && self.quirks.has(Quirk::St3PeriodLimits)
            && self.channels[channel].period == 0
    }

    /// The first tick of a row in a song whose portamentos run on it as
    /// on any other: what the later ticks do, once more.
    fn first_tick_portamento(&mut self, module: &crate::module::Module, channel: usize) {
        let format = module.format;
        let scream = matches!(format, Format::S3m | Format::It);
        let rule = self.slides(module);
        let glide = if format == Format::It { super::impulse::glide } else { tone_porta };
        let state = &mut self.channels[channel];
        match state.fx {
            // (Scream Tracker's fine slides have had their turn.)
            Fx::PortaUp(p) if !scream || p < 0xE0 => state.period = bend(state.period, p as i32 * 4, rule),
            Fx::PortaDown(p) if !scream || p < 0xE0 => state.period = bend(state.period, -(p as i32 * 4), rule),
            Fx::TonePorta(p) => glide(state, p, rule),
            Fx::TonePortaVol(_) => glide(state, state.mem_tone_porta, rule),
            _ => {}
        }
        if format == Format::It && state.cell.vol_cmd == VolCmd::TonePorta {
            glide(state, state.mem_tone_porta, rule);
        }
    }

    /// The first tick of a row in a song whose portamentos to a note run
    /// on it: the step a later tick would take.
    fn first_tick_glide(&mut self, module: &crate::module::Module, channel: usize) {
        let rule = self.slides(module);
        let glide = if module.format == Format::It { super::impulse::glide } else { tone_porta };
        let state = &mut self.channels[channel];
        match state.fx {
            Fx::TonePorta(p) => glide(state, p, rule),
            Fx::TonePortaVol(_) => glide(state, state.mem_tone_porta, rule),
            _ if module.format == Format::It && state.cell.vol_cmd == VolCmd::TonePorta => glide(state, state.mem_tone_porta, rule),
            _ => {}
        }
    }

    /// A row's first tick, in a song whose slides go on after their rows:
    /// which one goes on from here, and its first step if slides move on
    /// this tick.
    fn carry_glide(&mut self, module: &crate::module::Module, channel: usize) {
        let state = &mut self.channels[channel];
        let cell = state.cell;
        let every_slide = module.glide_carry == GlideCarry::UntilNoteOrEffect;
        if (1..=120).contains(&cell.note) || (every_slide && cell.effect != 0) {
            state.carried = None;
        }
        match state.fx {
            _ if gliding(state) => state.carried = Some(Fx::TonePorta(0)),
            fx @ (Fx::PortaUp(_) | Fx::PortaDown(_)) if every_slide => state.carried = Some(fx),
            _ if state.carried.is_some() && module.fast_portamentos => self.carried_glide_step(module, channel),
            _ => {}
        }
    }

    /// A step of a slide carried on from an earlier row.
    fn carried_glide_step(&mut self, module: &crate::module::Module, channel: usize) {
        let rule = self.slides(module);
        let glide = if module.format == Format::It { super::impulse::glide } else { tone_porta };
        let state = &mut self.channels[channel];
        match state.carried {
            Some(Fx::PortaUp(p)) => state.period = bend(state.period, p as i32 * 4, rule),
            Some(Fx::PortaDown(p)) => state.period = bend(state.period, -(p as i32 * 4), rule),
            Some(_) => glide(state, state.mem_tone_porta, rule),
            None => {}
        }
    }

    /// The first tick of a row in a song whose vibrato sounds on it: from
    /// where it stood, and then moving on or not as the module says.
    fn first_tick_vibrato(&mut self, song: &Song, channel: usize) {
        let state = &self.channels[channel];
        let fine = match state.fx {
            Fx::Vibrato(_) | Fx::VibratoVol(_) => false,
            Fx::FineVibrato(_) => true,
            _ if state.cell.vol_cmd == VolCmd::VibratoDepth => false,
            _ => return,
        };
        let position = state.vibrato_position;
        self.vibrato(song, channel, fine);
        if song.module.first_tick_vibrato == FirstTick::Hold {
            self.channels[channel].vibrato_position = position;
        }
    }

    /// A row delay playing the row again: the first tick's effects, but no
    /// new note unless it was a delayed one, which waits for its tick again.
    pub(super) fn channel_again(&mut self, song: &Song, channel: usize) {
        if super::screamtracker::made(&song.module) {
            return self.scream_first_tick(song, channel);
        }
        if super::digibooster::made(&song.module) {
            let cell = self.channels[channel].cell;
            return self.digi_row(song, channel, cell, true);
        }
        if super::protracker::by_register(&song.module, self.quirks) {
            return self.protracker_tick(song, channel);
        }
        let state = &mut self.channels[channel];
        if state.delay != 0 {
            return;
        }
        state.vibrato_delta = 0;
        state.vibrato_split = 0;
        state.tremolo_delta = 0;
        state.panbrello_delta = 0;
        if song.module.format == Format::It {
            // Impulse Tracker's arpeggio counts its ticks from the start
            // of each playing of the row.
            state.arpeggio_semitones = 0;
        }
        self.first_tick(song, channel);
    }

    /// What a channel's cell does on every tick after the first.
    pub(super) fn channel_tick(&mut self, song: &Song, channel: usize) {
        if super::screamtracker::made(&song.module) {
            return self.scream_tick(song, channel);
        }
        if super::digibooster::made(&song.module) {
            return self.digi_tick(song, channel);
        }
        if super::protracker::by_register(&song.module, self.quirks) {
            return self.protracker_tick(song, channel);
        }
        let state = &mut self.channels[channel];
        if std::mem::take(&mut state.st3_restore_due) {
            if let Some(original) = state.st3_original.take() {
                state.period = original;
            }
        }
        if self.quirks.has(Quirk::UnplayedDelaySetsPeriod) {
            self.protracker_latent_period(channel, false);
        }
        let module = &song.module;
        let format = module.format;
        let scream = matches!(format, Format::S3m | Format::It);
        let fast = module.fast_volume_slides && self.own_ways(module);
        let rule = self.slides(module);
        let tick = self.tick;
        let glide = if format == Format::It {
            super::impulse::glide
        } else if self.quirks.has(Quirk::GlideTargetSticks) {
            protracker_glide
        } else {
            tone_porta
        };
        if format == Format::Xm {
            return self.fasttracker_tick(song, channel);
        }

        let delay = self.channels[channel].delay;
        if delay != 0 {
            if tick == delay {
                self.trigger(song, channel);
                if format == Format::It {
                    self.aim_glide(channel, super::impulse::exactly(module));
                }
                // To Impulse Tracker the delayed tick is the cell's first:
                // a volume-column vibrato starts on it.
                if format == Format::It && self.channels[channel].cell.vol_cmd == VolCmd::VibratoDepth {
                    let depth = self.channels[channel].cell.vol;
                    if depth != 0 {
                        self.channels[channel].vibrato_depth = depth.saturating_mul(4);
                    }
                    self.vibrato(song, channel, false);
                }
            }
            // ...and the ticks after it are its later ones, on which the
            // volume column's slides run. Elsewhere the cell is spent.
            if format != Format::It || tick <= delay {
                return;
            }
        }

        let state = &mut self.channels[channel];
        state.vibrato_delta = 0;
        state.vibrato_split = 0;
        state.tremolo_delta = 0;
        state.panbrello_delta = 0;
        let cell = state.cell;
        let fx = state.fx;

        // The volume column's running effects.
        match cell.vol_cmd {
            VolCmd::SlideUp | VolCmd::SlideDown => {
                let amount = if format == Format::Xm {
                    cell.vol as i32
                } else {
                    recall(&mut state.mem_volcol_slide, cell.vol) as i32
                };
                let delta = if cell.vol_cmd == VolCmd::SlideUp { amount } else { -amount };
                if format == Format::It && super::impulse::exactly(module) {
                    state.slide_column(delta);
                } else {
                    state.volume = (state.volume + delta).clamp(0, 64);
                }
            }
            VolCmd::PanSlideLeft => state.pan = (state.pan - cell.vol as i32).max(0),
            VolCmd::PanSlideRight => state.pan = (state.pan + cell.vol as i32).min(255),
            VolCmd::PortaUp | VolCmd::PortaDown => {
                // Impulse Tracker settled the row's slide memory at its
                // start, and both columns slide by what it settled on.
                let amount = if format == Format::It {
                    state.mem_porta_up as i32 * if self.quirks.has(Quirk::ImpulseTracker214) { 1 } else { 4 }
                } else {
                    recall(&mut state.mem_porta_up, cell.vol.saturating_mul(4)) as i32 * 4
                };
                let amount = if cell.vol_cmd == VolCmd::PortaUp { amount } else { -amount };
                state.period = bend(state.period, amount, rule);
            }
            VolCmd::TonePorta if format == Format::It && super::impulse::exactly(module) => {
                if state.mem_tone_porta != 0 {
                    state.glide_exactly(state.mem_tone_porta, rule);
                }
            }
            VolCmd::TonePorta if format == Format::It => glide(state, state.mem_tone_porta, rule),
            VolCmd::TonePorta => {
                let amount = if format == Format::Xm {
                    cell.vol.saturating_mul(16)
                } else {
                    IT_VOLUME_PORTA[(cell.vol as usize).min(9)]
                };
                let amount = recall(&mut state.mem_tone_porta, amount);
                glide(state, amount, rule);
            }
            _ => {}
        }
        if cell.vol_cmd == VolCmd::VibratoDepth {
            self.vibrato(song, channel, false);
        }

        let slides = match fx {
            Fx::PortaUp(p) | Fx::PortaDown(p) => p != 0 && p < 0xE0,
            // (Only where the glide takes a step on this tick.)
            Fx::TonePorta(_) if format == Format::It && super::impulse::exactly(module) => {
                self.channels[channel].has_target && self.channels[channel].glide_runs
            }
            Fx::TonePortaVol(_) if format == Format::It && super::impulse::exactly(module) => {
                self.channels[channel].has_target && self.channels[channel].slide_runs
            }
            Fx::TonePorta(_) | Fx::TonePortaVol(_) => self.channels[channel].has_target,
            _ => false,
        };
        if slides && format == Format::It {
            self.keep_bend(module, channel);
        }

        // Scream Tracker's note slid down to nothing stays there.
        let stopped = self.st3_stopped(module, channel);
        let state = &mut self.channels[channel];
        match fx {
            Fx::PortaUp(_) | Fx::PortaDown(_) if stopped => {}
            Fx::PortaUp(p) => {
                if !scream || p < 0xE0 {
                    state.period = bend(state.period, p as i32 * 4, rule);
                }
            }
            Fx::PortaDown(p) => {
                if !scream || p < 0xE0 {
                    state.period = bend(state.period, -(p as i32 * 4), rule);
                }
            }
            // (ChibiTracker's glide is the plain one: with no speed it
            // stays where it is.)
            Fx::TonePorta(p) if format == Format::It && super::impulse::exactly(module) && !self.chibi => {
                if state.glide_runs {
                    state.glide_exactly(p, rule);
                }
            }
            Fx::TonePorta(p) => glide(state, p, rule),
            Fx::TonePortaVol(p) => {
                let amount = state.mem_tone_porta;
                if format == Format::It && super::impulse::exactly(module) {
                    if self.chibi {
                        glide(state, amount, rule);
                    } else if state.slide_runs {
                        state.glide_exactly(amount, rule);
                    }
                    self.continue_slide(channel);
                } else {
                    glide(state, amount, rule);
                    state.volume = (state.volume + slide(st3_priority(format, p), false, scream, fast)).clamp(0, 64);
                }
            }
            Fx::VolSlide(_) | Fx::VibratoVol(_) if format == Format::It && super::impulse::exactly(module) => self.continue_slide(channel),
            Fx::VolSlide(p) | Fx::VibratoVol(p) => {
                state.volume = (state.volume + slide(st3_priority(format, p), false, scream, fast)).clamp(0, 64);
            }
            Fx::GlobalVolSlide(p) => {
                let p = if self.quirks.has(Quirk::ImpulseTracker211) && (1..15).contains(&(p & 15)) && p >> 4 != 15 { p & 15 } else { p };
                // FastTracker's global volume runs 0..=64.
                let step = slide(p, false, scream, false) * if scream { 1 } else { 2 };
                self.global_volume = (self.global_volume + step).clamp(0, 128);
            }
            Fx::ChannelVolSlide(p) => {
                let step = if self.chibi { super::chibi::channel_slide(p, false) } else { slide(p, false, true, false) };
                state.channel_volume = (state.channel_volume + step).clamp(0, 64);
            }
            Fx::PanSlide(p) if self.chibi => self.pan_slide_chibi(channel, p, false),
            Fx::PanSlide(p) => {
                let step = if scream { -slide(p, false, true, false) * 4 } else { slide(p, false, false, false) };
                if p & 15 == 0 || p >> 4 == 0 {
                    state.pan = state.pan_base.take().unwrap_or(state.pan);
                    if super::impulse::exactly(module) {
                        state.panbrello_hold = 0;
                    }
                }
                state.pan = (if format == Format::It { super::impulse::whole_pan(state.pan) } else { state.pan } + step).clamp(0, 255);
            }
            Fx::MegaArpeggio(p) => state.mega_arpeggio(p),
            Fx::Arpeggio(p) if matches!(module.arpeggio, Arpeggio::Med | Arpeggio::OctaMed) => {
                state.arpeggio_semitones = med_arpeggio(module.arpeggio, p, tick);
            }
            Fx::MedVibrato(p) => state.med_vibrato(p, tick),
            Fx::Arpeggio(p) if module.arpeggio != Arpeggio::Family => self.held_arpeggio(song, channel, p),
            Fx::Arpeggio(p) => {
                state.mega_position = p;
                // FastTracker counts its ticks down, which turns the usual
                // base, x, y cycle around.
                let step = if format == Format::Xm { self.speed.saturating_sub(tick) % 3 } else { tick % 3 };
                state.arpeggio_semitones = match step {
                    1 => (p >> 4) as i32,
                    2 => (p & 15) as i32,
                    _ => 0,
                };
                if format == Format::S3m && self.quirks.has(Quirk::St3PeriodLimits) {
                    // Scream Tracker sets the period outright from the
                    // note, base ticks too, and leaves it there for a slide
                    // to carry on from.
                    if let Some(period) = super::st3_arpeggio(module, state) {
                        state.st3_original.get_or_insert(state.period);
                        state.period = period;
                        state.arpeggio_semitones = 0;
                    }
                }
            }
            // (Scream Tracker takes no notice of it.)
            Fx::NoteCut(0) if format == Format::S3m => {}
            Fx::NoteCut(at) => {
                // Impulse Tracker treats a cut on tick 0 as one on tick 1,
                // and stops the note for good: a volume command after it
                // has nothing to bring back.
                if tick == (at as u32).max(1) {
                    // ChibiTracker's cut takes the channel's volume too:
                    // a note with no instrument stays silent after it.
                    if self.chibi {
                        state.volume = 0;
                    }
                    if format == Format::It {
                        self.voices[channel].cut();
                    } else {
                        state.volume = 0;
                    }
                }
            }
            Fx::SmoothFilter(p) if format == Format::It => self.run_macro(song, channel, p, fx),
            Fx::Tempo(p) if p < 0x20 && format == Format::It => {
                // Impulse Tracker: T0x slides the tempo down, T1x up.
                let step = (p & 15) as i32;
                let tempo = self.tempo as i32 + if p & 0x10 != 0 { step } else { -step };
                self.tempo = tempo.clamp(32, 255) as u32;
                self.tempo_fraction = 0;
            }
            _ => {}
        }

        match fx {
            Fx::Vibrato(_) | Fx::VibratoVol(_) => self.vibrato(song, channel, false),
            Fx::FineVibrato(_) => self.vibrato(song, channel, true),
            Fx::Tremolo(_) => self.tremolo(song, channel),
            Fx::Panbrello(_) if self.chibi => self.panbrello_chibi(channel),
            Fx::Panbrello(_) if format == Format::It => {
                if !super::impulse::exactly(module) || self.sounding(channel) {
                    self.panbrello_impulse(channel);
                }
            }
            Fx::Panbrello(_) => self.panbrello(channel),
            Fx::Retrigger(every) => {
                if every != 0 && tick % every as u32 == 0 {
                    self.retrigger(song, channel);
                }
            }
            Fx::MultiRetrigger(p) => self.multi_retrigger(song, channel, p, tick),
            Fx::Tremor(p) if format == Format::It => self.tremor_impulse(song, channel, p, false),
            Fx::Tremor(p) => self.tremor(song, channel, p),
            Fx::KeyOff(at) => {
                if tick == at as u32 {
                    self.key_off(song, channel);
                }
            }
            Fx::ReverseOffset(p) => self.reverse_offset(song, channel, p),
            Fx::NoteSlide { up, retrigger, .. } => {
                let state = &mut self.channels[channel];
                let due = if module.note_slides_on_first_tick {
                    state.mem_note_slide >> 4 == 1
                } else {
                    state.note_slide_countdown = state.note_slide_countdown.wrapping_sub(1);
                    state.note_slide_countdown == 0
                };
                if due {
                    self.note_slide_step(song, channel, up, retrigger);
                }
            }
            _ => {}
        }
        if format == Format::It {
            self.panbrello_offset(channel);
            self.stop_beyond_top(module, channel);
        }
        let state = &self.channels[channel];
        if state.carried.is_some() && !gliding(state) && !matches!(fx, Fx::PortaUp(_) | Fx::PortaDown(_)) {
            self.carried_glide_step(module, channel);
        }

        self.hold_in_range(module, channel);
    }

    /// Keeps the channel's pitch to what the format's player allows.
    fn hold_in_range(&mut self, module: &crate::module::Module, channel: usize) {
        let state = &self.channels[channel];
        // OctaMED does so where a slide goes, and leaves a note alone that a
        // finetune puts just outside.
        if module.med_clock.is_some() && !matches!(state.fx, Fx::PortaUp(_) | Fx::PortaDown(_)) {
            return;
        }
        let period = self.clamp_period(module, state.period);
        self.channels[channel].period = period;
    }

    /// Turns a channel's sounding note backwards or forwards.
    pub(super) fn play_backwards(&mut self, song: &Song, channel: usize, on: bool) {
        self.channels[channel].reversed_until_note = false;
        let voice = &mut self.voices[channel];
        let Some(prepared) = song.waves.get(voice.sample).filter(|prepared| prepared.has_reversed()) else { return };
        if !voice.active {
            return;
        }
        if on && voice.layout == Layout::Forwards {
            start_backwards(song, voice);
        } else if !on && voice.layout != Layout::Forwards {
            voice.cursor.position = prepared.turn_around(voice.cursor.position, voice.layout, Layout::Forwards);
            voice.layout = Layout::Forwards;
        }
    }

    /// Polytracker's reversed offset: the whole sample backwards from so
    /// far before its end.
    fn reverse_offset(&mut self, song: &Song, channel: usize, parameter: u8) {
        self.channels[channel].reversed_until_note = false;
        self.reverse_whole(song, channel, Layout::Whole, (parameter as u64) << 8);
    }

    /// The sounding note plays its whole sample backwards from `from`
    /// frames before its end.
    pub(super) fn reverse_whole(&mut self, song: &Song, channel: usize, layout: Layout, from: u64) {
        let voice = &mut self.voices[channel];
        let Some(prepared) = song.waves.get(voice.sample).filter(|prepared| prepared.has_reversed()) else { return };
        if !voice.active || prepared.frames == 0 {
            return;
        }
        voice.layout = layout;
        voice.in_sustain = false;
        voice.cursor.position = from.min(prepared.frames as u64 - 1) << crate::mixer::FRAC_BITS;
    }

    /// A tick of an arpeggio that plays its notes outright, in a format
    /// whose arpeggio is not its family's.
    fn held_arpeggio(&mut self, song: &Song, channel: usize, parameter: u8) {
        let module = &song.module;
        let tick = self.tick;
        let step = match module.arpeggio {
            Arpeggio::HeldFromSecond => (tick + 2) % 3,
            _ => tick % 3,
        };
        let offset = match step {
            1 => parameter >> 4,
            2 => parameter & 15,
            _ => 0,
        };
        let state = &self.channels[channel];
        let Some(sample) = module.samples.get(state.sample) else { return };
        let note = state.note.saturating_add(offset).min(120);
        if let Some(period) = self.note_period(module, note, sample, state.c5_speed, state.finetune) {
            let period = self.clamp_period(module, period);
            self.channels[channel].period = period;
        }
    }

    /// One step of a note slide: the pitch moves to the note so many
    /// semitones from the one nearest below it.
    fn note_slide_step(&mut self, song: &Song, channel: usize, up: bool, retrigger: bool) {
        let module = &song.module;
        let state = &self.channels[channel];
        let Some(sample) = module.samples.get(state.sample) else { return };
        let (c5_speed, finetune, period) = (state.c5_speed, state.finetune, state.period);
        let period_of = |note: i32| self.note_period(module, note as u8, sample, c5_speed, finetune);
        // The lowest note whose period is no longer than the channel's.
        let (mut low, mut high) = (1i32, 121i32);
        while low < high {
            let middle = (low + high) / 2;
            match period_of(middle) {
                Some(at) if at <= period => high = middle,
                _ => low = middle + 1,
            }
        }
        let steps = (state.mem_note_slide & 0x0F) as i32;
        let note = (low + if up { steps } else { -steps }).clamp(1, 120);
        let Some(period) = period_of(note) else { return };
        let period = self.clamp_period(module, period);
        let state = &mut self.channels[channel];
        state.period = period;
        state.note_slide_countdown = state.mem_note_slide >> 4;
        if retrigger {
            self.retrigger(song, channel);
        }
    }

    fn vibrato(&mut self, song: &Song, channel: usize, fine: bool) {
        let module = &song.module;
        if module.format == Format::It {
            return self.vibrato_impulse(song, channel);
        }
        if module.type_name == "med" {
            let state = &mut self.channels[channel];
            state.vibrato_delta = med_vibrato(state.vibrato_position, state.vibrato_depth, fine) * 4;
            state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed.wrapping_mul(4));
            return;
        }
        if self.quirks.has(Quirk::ProTrackerOscillators) && !fine && module.oscillator == Oscillator::Family {
            let state = &mut self.channels[channel];
            let position = state.vibrato_position;
            let size = (protracker_wave(state.vibrato_wave, position, position) * state.vibrato_depth as i32) >> 7;
            state.vibrato_delta = if position < 128 { size } else { -size } * 4;
            state.vibrato_position = position.wrapping_add(state.vibrato_speed.wrapping_mul(4));
            return;
        }
        let state = &mut self.channels[channel];
        let wave = waveform(state.vibrato_wave, state.vibrato_position, &mut self.random);
        let depth = state.vibrato_depth as i32;
        state.vibrato_delta = if module.format == Format::It {
            // Half as deep unless the song asks for "old effects".
            let shift = if module.old_effects { 7 } else { 8 };
            -((wave * depth * if fine { 1 } else { 4 }) >> shift)
        } else {
            wave * depth / if fine { 64 } else { 16 }
        };
        state.vibrato_position = state.vibrato_position.wrapping_add(state.vibrato_speed.wrapping_mul(4));
    }

    fn tremolo(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        if module.format == Format::It {
            return self.tremolo_impulse(song, channel);
        }
        if self.quirks.has(Quirk::ProTrackerOscillators) && module.oscillator == Oscillator::Family {
            let state = &mut self.channels[channel];
            let position = state.tremolo_position;
            let size = (protracker_wave(state.tremolo_wave, position, state.vibrato_position) * state.tremolo_depth as i32) >> 6;
            state.tremolo_delta = if position < 128 { size } else { -size };
            state.tremolo_position = position.wrapping_add(state.tremolo_speed.wrapping_mul(4));
            return;
        }
        let state = &mut self.channels[channel];
        let wave = waveform(state.tremolo_wave, state.tremolo_position, &mut self.random);
        let divisor = if module.format == Format::It && !module.old_effects { 64 } else { 32 };
        state.tremolo_delta = wave * state.tremolo_depth as i32 / divisor;
        state.tremolo_position = state.tremolo_position.wrapping_add(state.tremolo_speed.wrapping_mul(4));
    }

    fn panbrello(&mut self, channel: usize) {
        let state = &mut self.channels[channel];
        let wave = waveform(state.panbrello_wave, state.panbrello_position, &mut self.random);
        state.panbrello_delta = wave * state.panbrello_depth as i32 / 16;
        state.panbrello_position = state.panbrello_position.wrapping_add(state.panbrello_speed.wrapping_mul(4));
    }

    /// Starts the channel's sample again from the top.
    fn retrigger(&mut self, song: &Song, channel: usize) {
        // ProTracker: a retrigger beside a lone instrument number makes the
        // pending sample swap at once.
        if self.quirks.has(Quirk::SampleSwap) && self.channels[channel].cell.instrument != 0 {
            if let Some(next) = self.voices[channel].swap.take() {
                self.voices[channel].sample = next;
                self.channels[channel].sample = next;
            }
        }
        if !self.voices[channel].active && self.quirks.has(Quirk::RetriggerWithoutNote) {
            // ProTracker plays a stopped sample again from the top.
            self.restart_stopped(song, channel);
            return;
        }
        let voice = &mut self.voices[channel];
        if !voice.active {
            // A note that played to its end, where that is no obstacle.
            let ended = voice.foreground && !voice.dying && song.waves.get(voice.sample).is_some();
            if !(ended && song.module.retrigger_restarts_ended_notes) {
                return;
            }
            voice.active = true;
        }
        voice.cursor.position = 0;
        voice.in_sustain = !voice.key_off && song.waves.get(voice.sample).is_some_and(|wave| wave.sustain.is_some());
        voice.fresh = true;
        // A synthetic instrument's scripts start over with the note.
        voice.synth = Default::default();
    }

    fn multi_retrigger(&mut self, song: &Song, channel: usize, parameter: u8, tick: u32) {
        if song.module.format == Format::It {
            return self.retrigger_impulse(song, channel, parameter);
        }
        let interval = (parameter & 15) as u32;
        let scream = matches!(song.module.format, Format::S3m | Format::It);
        let state = &mut self.channels[channel];
        // Scream Tracker counts ticks since the note; FastTracker counts
        // within the row.
        let due = if scream {
            let due = interval != 0 && state.retrigger_count >= interval;
            state.retrigger_count = if due { 1 } else { state.retrigger_count + 1 };
            due
        } else {
            interval != 0 && tick % interval == 0
        };
        if due {
            state.volume = retrigger_volume(parameter >> 4, state.volume);
            self.retrigger(song, channel);
        }
    }

    fn tremor(&mut self, song: &Song, channel: usize, parameter: u8) {
        let module = &song.module;
        let extra = if module.format == Format::It && !module.old_effects { 0 } else { 1 };
        let on = ((parameter >> 4) as u32 + extra).max(1);
        let off = ((parameter & 15) as u32 + extra).max(1);
        let state = &mut self.channels[channel];
        state.tremor_muted = state.tremor_count >= on;
        state.tremor_count = (state.tremor_count + 1) % (on + off);
    }
}

/// How a song's pitch slides are worked out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slides {
    /// On periods, by subtraction: Amiga periods, or the linear kind that
    /// count sixty-fourths of a semitone.
    Periods,
    /// ModPlug Tracker's linear slides on whole Amiga periods.
    ModPlug,
    /// Impulse Tracker's Amiga slides on a whole number of hertz, held as
    /// minus the frequency so that, as with periods, larger is lower.
    Hertz,
    /// Impulse Tracker's linear slides, on hertz held the same way.
    HertzLinear,
    /// So many hertz to a unit of slide, numerator over denominator, on
    /// hertz held the same way.
    HertzSteps(u32, u32),
}

/// A period after a pitch slide of `amount` (positive raises the pitch).
pub(super) fn bend(period: i32, amount: i32, rule: Slides) -> i32 {
    match rule {
        Slides::Periods => period - amount,
        Slides::HertzSteps(numerator, denominator) => {
            let hertz = amount as i64 * numerator as i64 / denominator.max(1) as i64;
            (period as i64 - hertz).clamp(-(i32::MAX as i64), -1) as i32
        }
        Slides::ModPlug => modplug_slide(period, amount),
        Slides::Hertz => hertz_slide(period, amount),
        Slides::HertzLinear => hertz_linear_slide(period, amount),
    }
}

/// OctaMED's vibrato, in Paula's periods: by its command `4`, or half as deep
/// by `14`.
pub(super) fn med_vibrato(position: u8, depth: u8, shallow: bool) -> i32 {
    const SINE: [i32; 17] = [0, 25, 49, 71, 90, 106, 117, 125, 127, 125, 117, 106, 90, 71, 49, 25, 0];
    let at = (position >> 3) as usize & 31;
    let wave = if at <= 16 { SINE[at] } else { -SINE[at - 16] };
    wave * depth as i32 >> if shallow { 6 } else { 5 }
}

/// How far up MED's arpeggio, or OctaMED's, is on a tick.
pub(super) fn med_arpeggio(kind: Arpeggio, parameter: u8, tick: u32) -> i32 {
    let (high, low) = ((parameter >> 4) as i32, (parameter & 15) as i32);
    match (tick % 3, kind) {
        (2, _) => 0,
        (0, Arpeggio::Med) | (1, Arpeggio::OctaMed) => low,
        _ => high,
    }
}

impl super::Channel {
    /// A tick of MED's old vibrato. (Periods here are four to Paula's one.)
    fn med_vibrato(&mut self, depth: u8, tick: u32) {
        self.vibrato_delta = if tick < 3 { depth as i32 * -4 } else { 0 };
    }

    /// One tick of His Master's NoiseTracker's mega arpeggio. Its place in
    /// the pattern is shared with the plain arpeggio's last parameter, as
    /// it was in the tracker.
    fn mega_arpeggio(&mut self, parameter: u8) {
        self.arpeggio_semitones = MEGA_ARPEGGIO[(parameter & 15) as usize][(self.mega_position & 15) as usize] as i32;
        self.mega_position = self.mega_position.wrapping_add(1);
    }
}

/// His Master's NoiseTracker's sixteen mega-arpeggio patterns, in semitones.
const MEGA_ARPEGGIO: [[u8; 16]; 16] = [
    [0, 3, 7, 12, 15, 12, 7, 3, 0, 3, 7, 12, 15, 12, 7, 3],
    [0, 4, 7, 12, 16, 12, 7, 4, 0, 4, 7, 12, 16, 12, 7, 4],
    [0, 3, 8, 12, 15, 12, 8, 3, 0, 3, 8, 12, 15, 12, 8, 3],
    [0, 4, 8, 12, 16, 12, 8, 4, 0, 4, 8, 12, 16, 12, 8, 4],
    [0, 5, 8, 12, 17, 12, 8, 5, 0, 5, 8, 12, 17, 12, 8, 5],
    [0, 5, 9, 12, 17, 12, 9, 5, 0, 5, 9, 12, 17, 12, 9, 5],
    [12, 0, 7, 0, 3, 0, 7, 0, 12, 0, 7, 0, 3, 0, 7, 0],
    [12, 0, 7, 0, 4, 0, 7, 0, 12, 0, 7, 0, 4, 0, 7, 0],
    [0, 3, 7, 3, 7, 12, 7, 12, 15, 12, 7, 12, 7, 3, 7, 3],
    [0, 4, 7, 4, 7, 12, 7, 12, 16, 12, 7, 12, 7, 4, 7, 4],
    [31, 27, 24, 19, 15, 12, 7, 3, 0, 3, 7, 12, 15, 19, 24, 27],
    [31, 28, 24, 19, 16, 12, 7, 4, 0, 4, 7, 12, 16, 19, 24, 28],
    [0, 12, 0, 12, 0, 12, 0, 12, 0, 12, 0, 12, 0, 12, 0, 12],
    [0, 12, 24, 12, 0, 12, 24, 12, 0, 12, 24, 12, 0, 12, 24, 12],
    [0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3, 0, 3],
    [0, 4, 0, 4, 0, 4, 0, 4, 0, 4, 0, 4, 0, 4, 0, 4],
];

/// Turns a voice playing forwards round to play backwards, where it is;
/// from its first frame, from the end of its sample, or of its loop.
fn start_backwards(song: &Song, voice: &mut super::voice::Voice) {
    let Some(prepared) = song.waves.get(voice.sample).filter(|prepared| prepared.has_reversed()) else { return };
    let position = voice.cursor.position;
    voice.cursor.position = if position == 0 {
        (prepared.wave(false, Layout::Backwards).loop_start as u64) << crate::mixer::FRAC_BITS
    } else {
        prepared.turn_around(position, voice.layout, Layout::Backwards)
    };
    voice.layout = Layout::Backwards;
    voice.in_sustain = false;
}

/// The channel's row has a tone portamento, in either column.
fn gliding(state: &super::Channel) -> bool {
    matches!(state.fx, Fx::TonePorta(_) | Fx::TonePortaVol(_)) || state.cell.vol_cmd == VolCmd::TonePorta
}

/// ProTracker's oscillator: the size of the swing (0..=255) at `position`,
/// its sign left to the caller. The ramp turns by `turn`, which for
/// tremolo is the vibrato's position.
fn protracker_wave(wave: u8, position: u8, turn: u8) -> i32 {
    const TABLE: [u8; 32] = [
        0x00, 0x18, 0x31, 0x4A, 0x61, 0x78, 0x8D, 0xA1, 0xB4, 0xC5, 0xD4, 0xE0, 0xEB, 0xF4, 0xFA, 0xFD, 0xFF, 0xFD,
        0xFA, 0xF4, 0xEB, 0xE0, 0xD4, 0xC5, 0xB4, 0xA1, 0x8D, 0x78, 0x61, 0x4A, 0x31, 0x18,
    ];
    let step = (position >> 2) & 31;
    match wave & 3 {
        0 => TABLE[step as usize] as i32,
        1 if turn < 128 => (step as i32) << 3,
        1 => 255 - ((step as i32) << 3),
        _ => 255,
    }
}

/// ProTracker's glide: none without a target, and the target forgotten
/// once reached.
fn protracker_glide(state: &mut super::Channel, amount: u8, rule: Slides) {
    if state.target_period == 0 {
        return;
    }
    tone_porta(state, amount, rule);
    if state.period == state.target_period {
        state.target_period = 0;
    }
}

/// Moves a channel's pitch towards the note it is gliding to.
pub(super) fn tone_porta(state: &mut super::Channel, amount: u8, rule: Slides) {
    let step = amount as i32 * 4;
    if state.period < state.target_period {
        state.period = bend(state.period, -step, rule).min(state.target_period);
    } else if state.period > state.target_period {
        state.period = bend(state.period, step, rule).max(state.target_period);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn octamed_vibrato_reads_its_own_wave() {
        // Speed 11, depth 8, as one of Modland's songs has it.
        let ticks = [0u8, 44, 88, 132, 176, 220].map(|position| med_vibrato(position, 8, false));
        assert_eq!(ticks, [0, 26, 26, 0, -30, -27]);
        assert_eq!((med_vibrato(64, 15, false), med_vibrato(64, 15, true)), (59, 29));
    }

    #[test]
    fn med_and_octamed_arpeggios_start_away_from_the_note() {
        let ticks = |kind| [0, 1, 2, 3].map(|tick| med_arpeggio(kind, 0x37, tick));
        assert_eq!(ticks(Arpeggio::Med), [7, 3, 0, 7]);
        assert_eq!(ticks(Arpeggio::OctaMed), [3, 7, 0, 3]);
    }

    #[test]
    fn classic_slides() {
        assert_eq!(slide(0x30, false, false, false), 3);
        assert_eq!(slide(0x05, false, false, false), -5);
        assert_eq!(slide(0x35, false, false, false), 3);
        assert_eq!(slide(0x30, true, false, false), 0);
    }

    #[test]
    fn slides_that_add_hertz() {
        // 36318/1024 Hz a unit: a slide up of 4 units from 8363 Hz adds
        // 141 Hz (held negated); down, it takes as much away.
        let rule = Slides::HertzSteps(36318, 1024);
        assert_eq!(bend(-8363, 4, rule), -8504);
        assert_eq!(bend(-8363, -4, rule), -8222);
        // Never through zero.
        assert_eq!(bend(-100, -40, rule), -1);
    }

    #[test]
    fn scream_tracker_slides() {
        assert_eq!(slide(0x3F, true, true, false), 3);
        assert_eq!(slide(0x3F, false, true, false), 0);
        assert_eq!(slide(0xF4, true, true, false), -4);
        assert_eq!(slide(0x04, true, true, false), 0);
        assert_eq!(slide(0x04, true, true, true), -4);
        assert_eq!(slide(0x04, false, true, false), -4);
        assert_eq!(slide(0x0F, false, true, false), -15);
        assert_eq!(slide(0xFF, true, true, false), 15);
    }

    #[test]
    fn effects_decode_per_format() {
        assert_eq!(decode(Format::Mod, 13, 0x32), Fx::Break(32));
        assert_eq!(decode(Format::It, 3, 0x20), Fx::Break(0x20));
        assert_eq!(decode(Format::Mod, 15, 0x06), Fx::Speed(6));
        assert_eq!(decode(Format::Mod, 15, 0x7D), Fx::Tempo(125));
        assert_eq!(decode(Format::Mod, 16, 0x40), Fx::None);
        assert_eq!(decode(Format::Xm, 16, 0x40), Fx::GlobalVolume(128));
        assert_eq!(decode(Format::S3m, 19, 0xB3), Fx::PatternLoop(3));
        assert_eq!(decode(Format::It, 19, 0x91), Fx::Surround(true));
        assert_eq!(decode(Format::Xm, 14, 0xC2), Fx::NoteCut(2));
        assert_eq!(decode(Format::Mod, 0, 0), Fx::None);
        assert_eq!(decode(Format::Mod, 0, 0x37), Fx::Arpeggio(0x37));
    }
}

