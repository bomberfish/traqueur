//! The player: walks the order list row by row and tick by tick, runs the
//! effects, and mixes the voices that result.
//!
//! One core plays every format. Patterns keep each format's own effect
//! numbers; [`decode`] turns a cell's effect into the shared [`Fx`] set, and
//! the places where trackers disagree branch on [`Format`] and the
//! module's flags.

mod adlib;
mod chibi;
mod echo;
mod effects;
mod farandole;
mod fasttracker;
mod impulse;
mod composer669;
mod digibooster;
mod digitrakker;
mod polytracker;
mod protracker;
mod screamtracker;
mod soundblaster;
mod screamtracker2;
mod oktalyzer;
mod soundfx;
mod soundstudio;
mod synth;
mod ultratracker;
mod unis669;
mod xtracker;
pub(crate) mod multitracker;
mod orpheus;
mod ultrasound;
mod voice;

use std::sync::Arc;

use effects::{Fx, Slides};
use voice::{EnvelopeCursor, Voice};

use crate::mixer::{self, FRAC_BITS, Interpolation, Tap};
use crate::module::{
    Cell, DuplicateAction, DuplicateCheck, EFFECT_HOLD, Format, MedClock, Module, NOTE_CUT, NOTE_FADE, NOTE_OFF, NewNoteAction,
    ORDER_END, ORDER_SKIP, PanLaw, Pitch, Sample, VolCmd,
};
use crate::paula::Amiga;
use crate::quirks::{Quirk, Quirks};
use crate::song::{Song, TEMPO_UNIT};
use crate::upsample::Upsampler;
use crate::tables::{
    OCTAVE_PERIODS, PAL_CLOCK, PERIOD_CLOCK, PROTRACKER_FINETUNED, PROTRACKER_NOTES, PROTRACKER_PERIODS, fasttracker_period,
    hertz_note,
};

/// How many bytes Scream Tracker mixes at a time for a Sound Blaster, and how
/// a song's first tick falls among them: both measured from the program.
const BLASTER_BLOCK: i32 = 64;
const BLASTER_START: i32 = -54;

/// Song seconds between the states kept to seek from, to begin with, and
/// how many are kept before every other one is dropped.
const CHECKPOINT_SPACING: f64 = 2.0;
const CHECKPOINTS: usize = 128;
/// How much of a song its AdLib chip plays before the place sought, in
/// seconds.
const ADLIB_RUN_UP: f64 = 4.0;
/// What the random numbers start from, for every playing to be the same.
const RANDOM_SEED: u32 = 0x1234_5678;
/// Voices kept beyond one per channel, for notes still ringing after their
/// channel has moved on (new-note actions, fade-outs).
const BACKGROUND_VOICES: usize = 128;
/// Frames mixed at a time; the scratch buffer's size.
const CHUNK: usize = 512;
/// libopenmpt numbers XM notes an octave above FastTracker's own.
const XM_NOTE_OFFSET: i32 = 12;

/// OctaMED's hold and decay on a channel.
#[derive(Clone, Copy, Default)]
struct MedHold {
    /// What the last instrument number, or command `08`, gave.
    hold: u8,
    decay: u8,
    /// Ticks the sounding note is still held, if it is.
    left: Option<u32>,
    /// What it decays by, once held no longer, and what it loses a tick
    /// while it does.
    then: u8,
    fading: u8,
    /// In the five to eight channel mode: on each of the first four
    /// channels, the volume of the Paula channel it shares, and on every
    /// channel the volume its slides start from.
    paula: i32,
    slides_from: i32,
}

/// Per-channel sequencer state: what the pattern has asked of the channel.
#[derive(Clone, Default)]
struct Channel {
    med: MedHold,
    soundfx: soundfx::State,
    oktalyzer: oktalyzer::State,
    mixed: soundstudio::State,
    /// The cell on the current row and its decoded effect.
    cell: Cell,
    fx: Fx,
    /// Last instrument number seen (one-based, 0 for none yet).
    instrument: usize,
    /// The note sounding, as played (after any instrument note map).
    note: u8,
    /// The note as written in the pattern, for duplicate checks.
    pattern_note: u8,
    /// Index of the sample sounding.
    sample: usize,
    c5_speed: u32,
    finetune: i8,
    /// 0..=64.
    volume: i32,
    /// 0..=255.
    pan: i32,
    surround: bool,
    /// IT channel volume, 0..=64.
    channel_volume: i32,
    /// Pitch as a period, before vibrato and arpeggio, and where a tone
    /// portamento is heading.
    period: i32,
    target_period: i32,

    // Effect memories.
    mem_porta_up: u8,
    mem_porta_down: u8,
    mem_tone_porta: u8,
    mem_vol_slide: u8,
    mem_offset: u8,
    mem_retrigger: u8,
    mem_tremor: u8,
    mem_arpeggio: u8,
    mem_global_slide: u8,
    mem_pan_slide: u8,
    mem_channel_slide: u8,
    mem_special: u8,
    mem_tempo: u8,
    mem_fine_up: u8,
    mem_fine_down: u8,
    mem_extra_fine_up: u8,
    mem_extra_fine_down: u8,
    mem_fine_vol_up: u8,
    mem_fine_vol_down: u8,
    mem_volcol_slide: u8,
    /// The slide that goes on after its row (see `GlideCarry`): a tone
    /// portamento, or a portamento with its parameter.
    carried: Option<Fx>,
    /// Its note was reversed by an effect that a note on the channel or
    /// its partner undoes.
    reversed_until_note: bool,
    /// A note slide's speed and step, and the ticks to its next step.
    mem_note_slide: u8,
    note_slide_countdown: u8,
    /// Scream Tracker keeps one memory for nearly every effect.
    mem_shared: u8,
    high_offset: u32,
    /// Where the channel's notes start (ProTracker's moved start, Scream
    /// Tracker's remembered offset), in frames.
    note_offset: u32,
    /// ProTracker: an offset reached past the sample's end, which cuts it
    /// to a word, silent until an instrument number comes.
    offset_gone: bool,
    /// ProTracker's own registers, for its own songs.
    protracker: protracker::Registers,
    /// ProTracker: the period an unplayed delayed note left, not yet
    /// written out to the sounding note.
    latent_period: Option<i32>,
    /// ProTracker: nothing writes the period out on this tick, so the
    /// voice stays at the pitch it was last given, vibrato and all.
    unwritten: bool,
    /// ProTracker: the row before had no note and no effect, for which it
    /// writes the period out at the start of this one.
    after_blank: bool,
    /// Scream Tracker: the AdLib note on this channel was keyed off.
    adlib_off: bool,
    /// His Master's NoiseTracker: where the mega arpeggio is in its
    /// pattern (shared with the plain arpeggio's parameter).
    mega_position: u8,

    // Oscillators.
    vibrato_speed: u8,
    vibrato_depth: u8,
    vibrato_position: u8,
    vibrato_wave: u8,
    tremolo_speed: u8,
    tremolo_depth: u8,
    tremolo_position: u8,
    tremolo_wave: u8,
    panbrello_speed: u8,
    panbrello_depth: u8,
    panbrello_position: u8,
    panbrello_wave: u8,
    /// This tick's contributions.
    vibrato_delta: i32,
    /// The part of this tick's vibrato from a first one, when a second
    /// came after it: Impulse Tracker slides by each in turn.
    vibrato_split: i32,
    /// The vibrato wave's last reading, held through "old effects" first
    /// ticks.
    vibrato_last: i32,
    /// Impulse Tracker: the last value tremolo read, the step of the last
    /// volume slide that had one, and whether a slide runs on this row.
    tremolo_last: i32,
    slide_step: i32,
    slide_runs: bool,
    /// The volume column's has run past an end.
    column_stopped: bool,
    /// The volume the last row left, for a note this one lets go of.
    left_volume: i32,
    /// Impulse Tracker: the last glide with a speed went up.
    glide_up: bool,
    /// ...and one runs on this row.
    glide_runs: bool,
    /// Impulse Tracker: an instrument has started, and the next cell read
    /// varies its volume and panning at random.
    varies: bool,
    /// Impulse Tracker: the note that sounds as it is remembered, after a
    /// glide the one the instrument's keymap gave.
    sounding_note: u8,
    /// ...and its instrument number, which "compatible Gxx" leaves.
    sounding_instrument: usize,
    /// Impulse Tracker: the last note in the pattern, a note-off or cut
    /// included.
    written_note: u8,
    /// Impulse Tracker: this row's glide goes to another instrument or
    /// sample, whose panning and envelopes it takes up.
    glide_changes: bool,
    /// Impulse Tracker: the last tick's tremolo changed the volume.
    tremolo_bent: bool,
    /// Impulse Tracker, without instruments: the panning that `Pxy` and
    /// `Yxy` count from, where a note brought its sample's.
    pan_base: Option<i32>,
    tremolo_delta: i32,
    panbrello_delta: i32,
    arpeggio_semitones: i32,
    /// Scream Tracker: the channel's own period while an arpeggio plays
    /// over it, put back by a row with no effect.
    st3_original: Option<i32>,
    /// What Scream Tracker keeps for the channel, in a song it saved.
    st3: screamtracker::State,
    /// ...and MultiTracker in its own.
    multi: multitracker::State,
    /// ...and Scream Tracker 2.
    st2: screamtracker2::State,
    /// ...and X-Tracker.
    xt: xtracker::State,
    /// ...and PolyTracker.
    poly: polytracker::State,
    /// ...and Composer 669.
    composer: composer669::State,
    digi: digibooster::State,
    /// ...and UNIS 669.
    unis: unis669::State,
    /// ...and DigiTrakker.
    dt: digitrakker::State,
    /// ...and UltraTracker.
    ultra: ultratracker::State,
    /// ...and Farandole Composer.
    far: farandole::State,
    /// ...and Imago Orpheus.
    orph: orpheus::State,
    /// ...which a vibrato or a tone portamento takes up from its second
    /// tick, the first still playing the arpeggio's.
    st3_restore_due: bool,

    /// The tick a delayed note waits for; 0 when the row has none.
    delay: u32,
    retrigger_count: u32,
    tremor_count: u32,
    tremor_muted: bool,
    loop_row: usize,
    loop_count: u32,
    /// IT filter settings from `Zxx`, 0..=127.
    cutoff: u8,
    resonance: u8,

    // Impulse Tracker's memories of what the channel was asked to play;
    // `pattern_note` is its memory of the note last played.
    /// The note last asked for, played or not (0 after a note-off or cut).
    asked_note: u8,
    /// The last note in the pattern, whatever came after.
    last_note: u8,
    /// An instrument number waiting for a note to take it up.
    waiting_instrument: usize,
    /// The instrument number last seen in the pattern, existing or not.
    seen_instrument: usize,
    /// The sample in use: one-based, 0 for none.
    sample_number: usize,
    /// A tone portamento has somewhere to go.
    has_target: bool,
    /// The note is the first the channel has had a pitch for.
    first_pitch: bool,
    /// The panning and surround to return to at the next note, when an
    /// instrument's or sample's own panning has taken their place.
    restore_pan: Option<(i32, bool)>,
    /// The last panbrello offset, which holds until a note or a panning.
    panbrello_hold: i32,
    /// The macro `Zxx` runs, of the sixteen (`SFx`).
    active_macro: u8,
    /// A slide that carries on from row to row (synthetic formats).
    auto_slide: synth::AutoSlide,
    /// What FastTracker keeps for the channel.
    ft: fasttracker::State,
    /// Level for the interface's meters.
    level: [f32; 2],
}

/// Whether the song's tracker has a player of its own here, which hands its
/// voices their pitches and levels.
fn own_way(module: &Module) -> bool {
    multitracker::made(module)
        || screamtracker2::made(module)
        || polytracker::made(module)
        || composer669::made(module)
        || unis669::made(module)
        || digitrakker::made(module)
        || ultratracker::made(module)
        || farandole::made(module)
        || orpheus::made(module)
}

/// What a sample that has run out leaves in the output until the next note.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rests {
    Never,
    /// Its last value.
    OnLast,
    /// The first of the sample after it in the card's memory.
    OnNext,
}

/// A Gravis Ultrasound adds in every voice, playing or not, and some programs
/// leave theirs where they end.
pub(crate) fn rests(module: &Module) -> Rests {
    if ultratracker::made(module) || polytracker::made(module) || digitrakker::made(module) || unis669::made(module) {
        Rests::OnLast
    } else if multitracker::made(module) && multitracker::for_ultrasound(module) {
        Rests::OnNext
    } else {
        Rests::Never
    }
}

/// Whether any of a module's effects play samples backwards, so that its
/// samples need backwards layouts.
pub(crate) fn plays_backwards(module: &Module) -> bool {
    use crate::module::{EFFECT_PLAY_BACKWARDS, EFFECT_REVERSE_SAMPLE};
    module.xtracker.as_ref().is_some_and(|song| xtracker::uses(song, xtracker::INVERT))
        || module.ultratracker.as_ref().is_some_and(|song| ultratracker::turns(song))
        || module.format != Format::Xm && module.patterns.iter().any(|pattern| {
            pattern.cells.iter().any(|cell| (EFFECT_PLAY_BACKWARDS..=EFFECT_REVERSE_SAMPLE).contains(&cell.effect))
        })
}

/// A voice as it sounds at the moment, for working out what a song plays.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Sounding {
    /// The pattern channel it belongs to (past the last for an audition).
    pub channel: usize,
    /// Index into the module's samples.
    pub sample: usize,
    /// Sample frames played a second, tuning, slides and the pitch factor
    /// included: the sample's own speed at C-5 is a C.
    pub rate: f64,
    /// Its gain, left and right together: for comparing voices.
    pub level: f32,
    /// The note as the pattern wrote it (see [`Cell::note`]), 0 if none.
    pub note: u8,
    /// Index into the module's instruments, if it has any.
    pub instrument: Option<usize>,
    /// The note's own volume, tremolo included, 0.0..=1.0: before
    /// envelopes and the channel's and song's volumes.
    pub volume: f32,
    /// The note's own panning, before envelopes and the stereo separation:
    /// -1.0 is left, 0.0 the centre, 1.0 right.
    pub pan: f32,
    /// The pattern still controls it: false for a note left ringing by a
    /// new-note action.
    pub foreground: bool,
    /// The note began, or was started over, on this tick.
    pub started: bool,
}

/// Plays a [`Song`].
pub struct Player {
    song: Arc<Song>,
    /// The rate it mixes at.
    rate: u32,
    /// The rate it is heard at.
    output_rate: u32,
    /// Whether to mix at the tracker's own rate, where it is known...
    native_rate: bool,
    /// Whether to mix in a Sound Blaster's eight bits, where that is so too...
    eight_bit: bool,
    /// Whether to filter as a Sound Blaster Pro did, where that applies, and
    /// the filter while it does.
    card_filter: bool,
    filtering: Option<soundblaster::ProFilter>,
    /// ...and how, for a song it applies to.
    sound_blaster: Option<soundblaster::SoundBlaster>,
    /// ...and from there to the output's.
    upsampler: Option<Box<Upsampler>>,
    interpolation: Interpolation,
    ramping: bool,
    /// The song is ChibiTracker's: see [`chibi`].
    chibi: bool,
    /// Stereo separation, 0.0 (mono) ..= 2.0.
    separation: f32,
    tempo_factor: f64,
    pitch_factor: f64,
    repeat: bool,
    /// The quirks in force: the module's, or none when switched off.
    quirks: Quirks,
    amiga: Amiga,
    amiga_output: crate::paula::Output,
    /// The time on the Amiga's own clock: see [`crate::paula::Requests`].
    amiga_clock: u64,
    /// The Amiga's LED filter, which `E0x` switches.
    led_filter: bool,
    /// The song was heard with Impulse Tracker's Sound Blaster 16 MMX driver.
    mmx: bool,
    muted: Vec<bool>,
    /// Ticks run since the song's start, and whether this one is one of
    /// Future Composer's every other ticks (synthetic formats).
    script_ticks: u64,
    other_tick: bool,

    order: usize,
    row: usize,
    pattern: usize,
    /// The tick to play next, and the one last played.
    tick: u32,
    tick_heard: u32,
    speed: u32,
    tempo: u32,
    /// What the tempo has beyond its whole number, in ten-thousandths.
    tempo_fraction: u32,
    /// The part of a frame ProTracker's timer has run past the last tick.
    tick_carry: f64,
    /// When the tick was due on Scream Tracker's Sound Blaster, in bytes from
    /// when it began: 0 or less.
    blaster_due: i32,
    global_volume: i32,
    /// A tempo waiting for the next tick (ProTracker).
    pending_tempo: Option<u32>,
    /// Times the current row is played in all, when a row delay (`EEx`,
    /// `SEx`) asks: one more than its parameter. 0 with no delay.
    pattern_delay: u32,
    /// Extra ticks on each playing of the current row (`S6x`).
    fine_delay: u32,
    /// How many times the current row has been played through.
    pass: u32,
    /// What this row's effects ask of the sequencer.
    jump_order: Option<usize>,
    break_row: Option<usize>,
    loop_jump: Option<usize>,
    /// The rows up to this one are being played again by a loop that is over
    /// already (see [`finish_row`](Self::finish_row)).
    again_to: Option<usize>,
    /// Where a song Scream Tracker saved goes next.
    scream_flow: screamtracker::Flow,
    /// The same for one that plays as ProTracker does.
    protracker_flow: protracker::Flow,
    /// Digi Booster's.
    digi_flow: digibooster::Flow,
    /// MultiTracker's time, for its songs.
    multi: multitracker::Clock,
    /// Scream Tracker 2's place in one of its own.
    st2: screamtracker2::Clock,
    /// X-Tracker's time, for its songs.
    xt: xtracker::Clock,
    /// PolyTracker's in another.
    poly: polytracker::Clock,
    /// Composer 669's in another.
    composer: composer669::Clock,
    /// UNIS 669's in another.
    unis: unis669::Clock,
    /// DigiTrakker's in another.
    dt: digitrakker::Clock,
    /// UltraTracker's in another.
    ultra: ultratracker::Clock,
    /// Farandole Composer's in another.
    far: farandole::Clock,
    /// Imago Orpheus's in another.
    orph: orpheus::Clock,
    /// Samples ProTracker's `EFx` has changed, as they now are.
    inverted: Vec<(usize, Vec<i16>)>,
    /// Where the row after this one is, as things stand.
    next_order: usize,
    next_row: usize,
    /// A jump or break decided the next row.
    broke: bool,
    /// FastTracker: the row the next pattern starts on, after `E60`.
    next_start_row: usize,
    /// Rows already played, a bit per row and a word list per order.
    visited: Vec<Vec<u64>>,
    /// The pattern-loop states in which rows inside loops were played.
    loop_states: std::collections::HashMap<(usize, usize), Vec<u64>>,
    ended: bool,
    /// The row at `order`, `row` has been started.
    row_started: bool,
    /// Its last tick has been processed; the next tick moves on.
    row_done: bool,

    channels: Vec<Channel>,
    /// One foreground voice per channel, then the background pool.
    voices: Vec<Voice>,
    scratch: Vec<f32>,
    /// The right channel of a stereo sample being mixed.
    scratch_right: Vec<f32>,
    frames_left: u32,
    /// Rows begun since the last seek, and frames played of the latest.
    rows_begun: u64,
    row_frames: u64,
    /// Song time in seconds: nominal, so unaffected by the tempo factor.
    seconds: f64,
    random: u32,
    /// Scream Tracker's, which its random waves share.
    scream_random: u16,
    /// Impulse Tracker's own random numbers, for IT files.
    impulse_seed: u32,
    audition: Option<usize>,
    /// The song's echo, if it has one.
    echo: Option<echo::Echo>,
    /// ...or OctaMED Soundstudio's.
    med_mix: Option<soundstudio::Effects>,
    /// Scream Tracker's AdLib chip, for songs with AdLib channels.
    adlib: Option<Box<adlib::Adlib>>,
    /// States passed while seeking, in order of time, to seek from again.
    checkpoints: Vec<Player>,
    checkpoint_spacing: f64,
}

/// Puts a voice's pending sample in place, `past` (in fixed-point frames)
/// beyond where the old one's loop or data ended: the new sample plays
/// from its own loop, or not at all if it has none.
fn swap_in(song: &Song, voice: &mut Voice, past: u64) {
    let Some(next) = voice.swap.take() else { return };
    voice.sample = next;
    voice.swap_due = 0;
    match song.waves.get(next).map(|prepared| &prepared.main) {
        Some(new) if new.loops() => {
            let length = ((new.loop_end - new.loop_start) as u64) << FRAC_BITS;
            voice.cursor.position = ((new.loop_start as u64) << FRAC_BITS) + past % length.max(1);
            voice.active = true;
        }
        _ => voice.active = false,
    }
}

/// Scream Tracker's arpeggio: the period of the note so many above the
/// channel's last, from its table at the sample's speed.
fn st3_arpeggio(module: &Module, state: &Channel) -> Option<i32> {
    let key = state.note as i32 - 1 + state.arpeggio_semitones;
    if state.note == 0 || !(0..120).contains(&key) {
        return None;
    }
    Some(screamtracker::period(module, key, state.c5_speed))
}

/// How far ProTracker lets a sample offset reach: the loop's end when
/// the loop starts past the top (the rest is never played), else the
/// sample's end.
fn protracker_length(sample: &Sample, frames: u32) -> u32 {
    let loop_ = sample.loop_;
    if loop_.kind != crate::module::LoopKind::None && loop_.start > 0 && loop_.end > loop_.start {
        loop_.end.min(frames)
    } else {
        frames
    }
}

/// ProTracker's sample offset: moves the channel's start along by
/// `amount`, unless that reaches the end, which leaves the start and cuts
/// the sample to a word.
fn protracker_offset(state: &mut Channel, amount: u32, limit: u32) {
    if state.offset_gone {
        return;
    }
    if state.note_offset.saturating_add(amount) < limit {
        state.note_offset += amount;
    } else {
        state.offset_gone = true;
    }
}

/// ProTracker's arpeggio: the period `semitones` above the note whose
/// period `period` is (the first at or above it in pitch). Past the top of
/// the table ProTracker reads on into the next finetune's, playing period 0
/// (the chip's longest) on the step where it lands on the padding.
fn protracker_arpeggio(period: i32, semitones: i32, finetune: i8, wraparound: bool, own: bool) -> i32 {
    let key = (0..120).find(|&key| protracker_period(key, finetune, own) <= period).unwrap_or(119);
    let target = key + semitones;
    // Pattern notes C-5 + 24 and above, as ProTracker's table counts.
    if wraparound && target >= 84 {
        // The padding, then the next finetune's table (past the last,
        // more padding).
        let next = (finetune & 15) + 1;
        if target == 84 || next == 16 {
            return 65536 * 4;
        }
        return protracker_period((target - 37).clamp(0, 119), next, own);
    }
    protracker_period(target.clamp(0, 119), finetune, own)
}

/// ProTracker's period for a key (semitones up from C-0): its own table
/// where it reaches, else the finetuned octave shifted into place. With
/// `own` unset (other trackers under MOD rules), finetuned notes always
/// come from the one octave shifted, as those trackers worked them out.
fn protracker_period(key: i32, finetune: i8, own: bool) -> i32 {
    if finetune == 0 && (36..108).contains(&key) {
        PROTRACKER_NOTES[(key - 36) as usize] as i32 * 4
    } else if own && (48..84).contains(&key) {
        PROTRACKER_FINETUNED[(finetune & 15) as usize][(key - 48) as usize] as i32 * 4
    } else {
        let base = PROTRACKER_PERIODS[(finetune & 15) as usize][(key % 12) as usize] as u64;
        (((base << 5) >> (key / 12)) as i32).max(1)
    }
}

pub(crate) use impulse::heard_with_mmx;
pub(crate) use orpheus::needs_awe32;
pub(crate) use protracker::Block;

/// Whether the song's own tracker plays an order naming a pattern the file
/// lacks as an empty one. (OpenMPT and ModPlug Tracker pass over it.)
pub(crate) fn plays_missing_patterns(module: &Module) -> bool {
    fasttracker::exactly(module) || impulse::exactly(module) || screamtracker::made(module) || digitrakker::made(module)
}

/// Whether a song of X-Tracker's lets a sample play on past its loop.
pub(crate) fn leaves_loops(song: &crate::module::XTracker) -> bool {
    xtracker::uses(song, xtracker::LEAVE_LOOP)
}

/// Whether a song of DigiTrakker's takes a sample out of its loop.
pub(crate) fn unloops(song: &crate::module::DigiTrakker) -> bool {
    digitrakker::unloops(song)
}

/// The rate the song's own tracker mixed at, or its card did, if that is
/// known.
fn native_rate(module: &Module) -> Option<u32> {
    // The voices an Ultrasound plays share out its time.
    let card = |voices: u32| Some((617_400.0 / voices as f64).round() as u32);
    if module.echo.is_some() {
        return None;
    }
    if multitracker::made(module) {
        return Some(multitracker::native_rate(module));
    }
    if ultratracker::made(module) {
        return card((module.channels as u32).clamp(14, 32));
    }
    if digitrakker::made(module) {
        return Some(digitrakker::card_rate(module).round() as u32);
    }
    if farandole::made(module) {
        return card(17);
    }
    if xtracker::made(module) {
        return Some(xtracker::card_rate(module).round() as u32);
    }
    if polytracker::made(module) {
        return card((module.channels as u32).clamp(14, 32));
    }
    if composer669::made(module) {
        return Some(21_739);
    }
    if unis669::made(module) {
        return card(14);
    }
    if let Some(ultrasound) = module.ultrasound {
        return card(ultrasound.voices as u32);
    }
    // Its drivers for the Sound Blaster 16 give a sample each 22 millionths
    // of a second.
    if impulse::exactly(module) && module.tracker.starts_with("Impulse Tracker") {
        return Some(45_454);
    }
    // (Scream Tracker 3 gives a Sound Blaster a byte each 23 millionths of a
    // second, and in stereo two of them make a frame.)
    module.mix_rate.map(|rate| if rate == 22_000 { 21_739 } else { rate })
}

/// Whether FastTracker 2 itself saved the song.
pub(crate) fn fasttrackers_own(module: &Module) -> bool {
    fasttracker::own(module)
}

impl Player {
    /// ProTracker writes the channel's period out on most ticks: not on
    /// an `E` command's, nor on a first tick's `9`, `B`, `C`, `D` or `F`, nor
    /// on a later tick with no effect at all. An unplayed delayed note's
    /// period waits for one that does.
    fn protracker_latent_period(&mut self, channel: usize, first: bool) {
        let state = &mut self.channels[channel];
        let (effect, param) = (state.cell.effect, state.cell.param);
        let writes = effect != 0xE
            && if first { !matches!(effect, 0x9 | 0xB | 0xC | 0xD | 0xF) } else { effect != 0 || param != 0 };
        let slides = first && effect == 0xE && matches!(param >> 4, 1 | 2);
        state.unwritten = !(writes || slides || (first && state.after_blank));
        if writes {
            if let Some(period) = state.latent_period.take() {
                state.period = period;
            }
        }
    }

    pub fn new(song: Arc<Song>, rate: u32) -> Player {
        let channels = song.module.channels;
        let mut player = Player {
            rate: rate.max(1000),
            output_rate: rate.max(1000),
            native_rate: false,
            eight_bit: false,
            card_filter: false,
            filtering: None,
            sound_blaster: None,
            upsampler: None,
            interpolation: Interpolation::default(),
            ramping: true,
            chibi: false,
            separation: 1.0,
            tempo_factor: 1.0,
            pitch_factor: 1.0,
            repeat: false,
            quirks: song.module.quirks,
            amiga: Amiga::default(),
            amiga_output: Default::default(),
            amiga_clock: 0,
            led_filter: false,
            mmx: false,
            muted: vec![false; channels],
            order: 0,
            row: 0,
            pattern: 0,
            tick: 0,
            speed: 6,
            tempo: 125,
            tempo_fraction: 0,
            tick_carry: 0.0,
            blaster_due: BLASTER_START,
            global_volume: 128,
            pending_tempo: None,
            pattern_delay: 0,
            script_ticks: 0,
            other_tick: false,
            fine_delay: 0,
            pass: 0,
            jump_order: None,
            break_row: None,
            loop_jump: None,
            again_to: None,
            scream_flow: Default::default(),
            protracker_flow: Default::default(),
            digi_flow: Default::default(),
            multi: Default::default(),
            st2: Default::default(),
            xt: Default::default(),
            poly: Default::default(),
            ultra: Default::default(),
            far: Default::default(),
            orph: Default::default(),
            composer: Default::default(),
            unis: Default::default(),
            dt: Default::default(),
            inverted: Vec::new(),
            next_order: 0,
            next_row: 0,
            broke: false,
            next_start_row: 0,
            visited: Vec::new(),
            loop_states: Default::default(),
            tick_heard: 0,
            ended: false,
            row_started: false,
            row_done: false,
            channels: Vec::new(),
            voices: Vec::new(),
            scratch: vec![0.0; CHUNK],
            scratch_right: vec![0.0; CHUNK],
            frames_left: 0,
            rows_begun: 0,
            row_frames: 0,
            seconds: 0.0,
            random: RANDOM_SEED,
            scream_random: 0,
            impulse_seed: crate::tables::IMPULSE_SEED,
            audition: None,
            echo: None,
            med_mix: None,
            adlib: None,
            checkpoints: Vec::new(),
            checkpoint_spacing: CHECKPOINT_SPACING,
            song,
        };
        player.reset(0, 0);
        player
    }

    pub fn song(&self) -> &Arc<Song> {
        &self.song
    }

    /// The output rate, in frames a second.
    pub fn rate(&self) -> u32 {
        self.output_rate
    }

    // ---- settings ---------------------------------------------------------

    /// Changes the output rate; takes effect from the next tick.
    pub fn set_rate(&mut self, rate: u32) {
        self.output_rate = rate.max(1000);
        self.settle_rate();
    }

    /// Whether to mix at the rate the song's tracker did, where that is known
    /// and below the output's, and bring that up to the output's in straight
    /// lines: some of the treble is folded down, as its author heard it. Off
    /// by default. Takes effect from the next tick.
    pub fn set_native_rate(&mut self, native: bool) {
        self.native_rate = native;
        self.settle_rate();
    }

    /// Whether to mix in the eight bits a Sound Blaster took, as the
    /// trackers written for one did (Scream Tracker 2 and 3, MultiTracker,
    /// Composer 669), with the rough hiss that brings. It goes with their
    /// own rate and a sample held until the next, so it does nothing without
    /// [`set_native_rate`](Self::set_native_rate) and
    /// [`Interpolation::Nearest`]; nor for songs with AdLib instruments. Off
    /// by default.
    pub fn set_eight_bit(&mut self, eight_bit: bool) {
        self.eight_bit = eight_bit;
        self.settle_rate();
    }

    /// Whether to put songs through a Sound Blaster Pro's filter, which took
    /// off the treble from 3.2 kHz up. The card starts with it on, and of the
    /// trackers that knew the card only MultiTracker left it so: for others'
    /// songs, or without [`set_native_rate`](Self::set_native_rate), this does
    /// nothing. No file says whether its author's card had one, as other models
    /// did not. Off by default.
    pub fn set_card_filter(&mut self, filtered: bool) {
        self.card_filter = filtered;
        self.settle_rate();
    }

    fn settle_rate(&mut self) {
        let module = &self.song.module;
        let filtered = self.card_filter && self.native_rate && multitracker::made(module) && !multitracker::for_ultrasound(module);
        if !filtered {
            self.filtering = None;
        } else if self.filtering.is_none_or(|filter| filter.rate != self.output_rate) {
            self.filtering = Some(soundblaster::ProFilter::new(self.output_rate));
        }
        // (The AdLib chip has an output of its own, which this would dull.)
        let native = if self.native_rate && self.adlib.is_none() { native_rate(&self.song.module) } else { None };
        let native = native.filter(|&rate| rate < self.output_rate);
        let rate = native.unwrap_or(self.output_rate);
        if native.is_none() {
            self.upsampler = None;
        } else if self.upsampler.is_none() || rate != self.rate || !self.upsampler.as_ref().is_some_and(|up| up.leads_to(self.output_rate)) {
            self.upsampler = Some(Box::new(Upsampler::new(rate, self.output_rate)));
        }
        let eight_bit = self.eight_bit && native.is_some() && self.interpolation == Interpolation::Nearest;
        let sound_blaster = if eight_bit { soundblaster::SoundBlaster::of(&self.song.module) } else { None };
        if sound_blaster != self.sound_blaster {
            // (The voices kept there have no places in the tables.)
            self.forget_checkpoints();
            self.sound_blaster = sound_blaster;
        }
        if rate == self.rate {
            return;
        }
        self.forget_checkpoints();
        self.rate = rate;
        if let Some(adlib) = &mut self.adlib {
            adlib.set_rate(self.rate);
        }
    }

    pub fn set_interpolation(&mut self, interpolation: Interpolation) {
        self.interpolation = interpolation;
        self.settle_rate();
    }

    /// Smooths volume changes over a millisecond or so, which removes the
    /// clicks hard steps make.
    pub fn set_ramping(&mut self, ramping: bool) {
        if ramping != self.ramping {
            self.forget_checkpoints();
        }
        self.ramping = ramping;
    }

    /// 100 is the song's own panning, 0 is mono, up to 200.
    pub fn set_stereo_separation(&mut self, percent: u32) {
        let separation = percent.min(200) as f32 / 100.0;
        if separation != self.separation {
            self.forget_checkpoints();
        }
        self.separation = separation;
    }

    pub fn set_tempo_factor(&mut self, factor: f64) {
        let factor = factor.clamp(0.05, 16.0);
        if factor != self.tempo_factor {
            self.forget_checkpoints();
        }
        self.tempo_factor = factor;
    }

    pub fn set_pitch_factor(&mut self, factor: f64) {
        let factor = factor.clamp(0.05, 16.0);
        if factor != self.pitch_factor {
            self.forget_checkpoints();
        }
        self.pitch_factor = factor;
    }

    /// Whether the song starts over when it ends instead of stopping.
    pub fn set_repeat(&mut self, repeat: bool) {
        if repeat != self.repeat {
            self.forget_checkpoints();
        }
        self.repeat = repeat;
    }

    /// Whether to imitate the original trackers' oddities (shared effect
    /// memory, period limits and the like). On by default; off gives every
    /// format the same idealised behaviour.
    pub fn set_quirks(&mut self, quirks: bool) {
        let quirks = if quirks { self.song.module.quirks } else { Quirks::none() };
        if quirks != self.quirks {
            self.forget_checkpoints();
        }
        let by_register = protracker::by_register(&self.song.module, self.quirks);
        self.quirks = quirks;
        if by_register != protracker::by_register(&self.song.module, quirks) && self.rows_begun > 0 && !self.ended {
            // What one way of playing keeps track of, the other does not:
            // it plays up to here for itself.
            let left = self.frames_left as f64 / self.rate as f64 * self.tempo_factor;
            self.seek_exact(self.seconds - left);
        }
    }

    /// Which Amiga's sound chip and filters to imitate for MOD files, if
    /// any. With one chosen, MODs ignore the interpolation setting: Paula
    /// did not interpolate.
    pub fn set_amiga(&mut self, amiga: Amiga) {
        if amiga != self.amiga {
            self.forget_checkpoints();
        }
        if amiga == Amiga::Off {
            // The chip's channels go on for ever, silent once their samples
            // are over; without it those would be heard again.
            for voice in self.voices.iter_mut().filter(|voice| voice.resting()) {
                voice.active = false;
            }
        }
        self.amiga = amiga;
    }

    pub fn set_muted(&mut self, channel: usize, muted: bool) {
        if self.muted.get(channel).is_some_and(|&was| was != muted) {
            self.forget_checkpoints();
            self.muted[channel] = muted;
        }
    }

    // ---- state ----------------------------------------------------------------

    pub fn order(&self) -> usize {
        self.order
    }

    pub fn pattern(&self) -> usize {
        self.pattern
    }

    pub fn row(&self) -> usize {
        self.row
    }

    /// The tick within the row, from 0. A row delay plays the row's ticks
    /// over again.
    pub fn tick(&self) -> u32 {
        self.tick_heard
    }

    /// The song's global volume now, 0.0..=1.0.
    pub fn global_volume(&self) -> f32 {
        self.global_volume as f32 / 128.0
    }

    /// Ticks per row.
    pub fn speed(&self) -> u32 {
        self.speed
    }

    /// Beats per minute as the song sets it, to the nearest whole number.
    pub fn tempo(&self) -> u32 {
        self.tempo + (self.tempo_fraction + TEMPO_UNIT / 2) / TEMPO_UNIT
    }

    /// Song time in seconds.
    pub fn position_seconds(&self) -> f64 {
        self.seconds
    }

    /// True once the song has played to its end (never, when repeating).
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// Whether a voice's sample has run out, though the voice goes on.
    fn is_over(&self, voice: &Voice) -> bool {
        let wave = self.song.waves.get(voice.sample).map(|prepared| prepared.wave(voice.in_sustain, voice.layout));
        voice.resting() || wave.is_some_and(|wave| wave.rests && wave.is_past((voice.cursor.position >> FRAC_BITS) as u32))
    }

    /// Voices sounding now.
    pub fn active_voices(&self) -> usize {
        self.voices.iter().filter(|voice| voice.active && !self.is_over(voice) && !voice.gains.is_silent()).count()
    }

    /// A channel's current left and right level, 0.0..=1.0.
    pub fn channel_level(&self, channel: usize) -> [f32; 2] {
        self.channels.get(channel).map_or([0.0; 2], |channel| channel.level)
    }

    /// The sample voices sounding now, as of the latest tick. (Not the
    /// AdLib chip's.)
    pub fn voices_sounding(&self) -> impl Iterator<Item = Sounding> + '_ {
        let rate = self.rate as f64 / (1u64 << FRAC_BITS) as f64;
        self.voices.iter().filter(|voice| voice.active && !voice.dying && !self.is_over(voice)).filter_map(move |voice| {
            let level = voice.gains.target_left.abs() + voice.gains.target_right.abs();
            (level > 0.0 && voice.cursor.increment > 0).then_some(Sounding {
                channel: voice.channel,
                sample: voice.sample,
                rate: voice.cursor.increment as f64 * rate,
                level,
                note: voice.pattern_note,
                instrument: voice.instrument.checked_sub(1),
                volume: (voice.volume as f32 / 64.0).clamp(0.0, 1.0),
                pan: ((voice.pan as f32 - 128.0) / 128.0).clamp(-1.0, 1.0),
                foreground: voice.foreground,
                started: voice.started,
            })
        })
    }

    /// The voice a channel's pattern controls, if it is sounding.
    pub fn channel_voice(&self, channel: usize) -> Option<Sounding> {
        self.voices_sounding().find(|voice| voice.channel == channel && voice.foreground)
    }

    /// Rows begun since the player started or last moved: a row played
    /// again by a row delay counts once. Together with
    /// [`frames_into_row`](Self::frames_into_row), a clock for keeping
    /// time with the music, exact to the frame.
    pub fn rows_begun(&self) -> u64 {
        self.rows_begun
    }

    /// Frames rendered (or skipped) since the latest row began.
    pub fn frames_into_row(&self) -> u64 {
        self.heard_frames(self.row_frames)
    }

    /// Frames of the mix as frames of the output.
    fn heard_frames(&self, frames: u64) -> u64 {
        self.upsampler.as_ref().map_or(frames, |upsampler| upsampler.scaled(frames))
    }

    // ---- positioning --------------------------------------------------------------

    /// Starts afresh at a row. Notes that would still be ringing from
    /// earlier rows are not reconstructed.
    pub fn seek(&mut self, order: usize, row: usize) {
        self.reset(order, row);
    }

    /// Moves to a time in the song by playing up to it with the mixer off,
    /// so that long notes and loops are where they should be. Lands on the
    /// first tick to start at that time or after.
    pub fn seek_seconds(&mut self, seconds: f64) {
        let seconds = seconds.max(0.0);
        self.rewind(seconds);
        while !self.ended && self.seconds < seconds {
            self.keep_checkpoint();
            let before = self.seconds;
            let frames = self.skip_tick();
            self.skip_adlib(frames, seconds - before);
        }
    }

    /// [`seek_seconds`](Self::seek_seconds) to the frame: what is rendered
    /// next is what sounds at that time, part of the way into a tick.
    pub fn seek_exact(&mut self, seconds: f64) {
        let seconds = seconds.max(0.0);
        self.rewind(seconds);
        let song = self.song.clone();
        // (Nearer a tick's end than this is the start of the next.)
        let half = 0.5 / self.rate as f64 * self.tempo_factor;
        while !self.ended && self.seconds + half < seconds {
            self.keep_checkpoint();
            let frames = self.next_tick();
            if self.ended {
                break;
            }
            let past = (self.seconds - seconds) / self.tempo_factor * self.rate as f64;
            self.frames_left = (past.round().max(0.0) as u32).min(frames);
            self.skip_frames(&song, (frames - self.frames_left) as usize);
            self.skip_adlib(frames - self.frames_left, seconds - self.seconds);
        }
    }

    /// Has the AdLib chip play what is being skipped, unheard, once the place
    /// sought is only `left` seconds of the song away: its notes swell and
    /// die away by its own clock. (All of the way there would take long, and
    /// by then a note has settled.)
    fn skip_adlib(&mut self, frames: u32, left: f64) {
        let Some(adlib) = self.adlib.as_deref_mut().filter(|adlib| adlib.used && left < ADLIB_RUN_UP) else { return };
        let mut frames = frames as usize;
        while frames > 0 {
            let count = frames.min(CHUNK);
            adlib.render(&mut self.scratch[..count], &mut self.scratch_right[..count]);
            frames -= count;
        }
    }

    /// Goes back to the latest state kept from no later than `seconds`, or
    /// to the top.
    fn rewind(&mut self, seconds: f64) {
        let Some(index) = self.checkpoints.partition_point(|state| state.seconds <= seconds).checked_sub(1) else {
            self.reset(0, 0);
            return;
        };
        let mut state = self.checkpoints[index].duplicate();
        // What no tick changes stays as it is now.
        state.interpolation = self.interpolation;
        state.amiga_output = self.amiga_output;
        state.output_rate = self.output_rate;
        state.native_rate = self.native_rate;
        (state.eight_bit, state.sound_blaster) = (self.eight_bit, self.sound_blaster);
        (state.card_filter, state.filtering) = (self.card_filter, self.filtering);
        state.upsampler = self.upsampler.take();
        if let Some(upsampler) = &mut state.upsampler {
            upsampler.clear();
        }
        state.checkpoints = std::mem::take(&mut self.checkpoints);
        state.checkpoint_spacing = self.checkpoint_spacing;
        *self = state;
    }

    /// Called between ticks, on the way from the top. (The echo and the
    /// AdLib chip cannot be copied: their songs are always replayed.)
    fn keep_checkpoint(&mut self) {
        let due = self.checkpoints.last().map_or(0.0, |state| state.seconds) + self.checkpoint_spacing;
        if self.seconds < due || self.echo.is_some() || self.med_mix.is_some() || self.adlib.is_some() {
            return;
        }
        if self.checkpoints.len() == CHECKPOINTS {
            let mut index = 0;
            self.checkpoints.retain(|_| {
                index += 1;
                index % 2 == 0
            });
            self.checkpoint_spacing *= 2.0;
        }
        let state = self.duplicate();
        self.checkpoints.push(state);
    }

    fn forget_checkpoints(&mut self) {
        self.checkpoints.clear();
        self.checkpoint_spacing = CHECKPOINT_SPACING;
    }

    /// The state between ticks, without the echo, the AdLib chip or the
    /// states kept. (Every field is named, so that a new one is not missed.)
    fn duplicate(&self) -> Player {
        Player {
            song: self.song.clone(),
            rate: self.rate,
            output_rate: self.output_rate,
            native_rate: self.native_rate,
            eight_bit: self.eight_bit,
            card_filter: self.card_filter,
            filtering: self.filtering,
            sound_blaster: self.sound_blaster,
            upsampler: None,
            interpolation: self.interpolation,
            ramping: self.ramping,
            separation: self.separation,
            tempo_factor: self.tempo_factor,
            pitch_factor: self.pitch_factor,
            repeat: self.repeat,
            quirks: self.quirks,
            amiga: self.amiga,
            amiga_output: self.amiga_output,
            amiga_clock: self.amiga_clock,
            led_filter: self.led_filter,
            mmx: self.mmx,
            chibi: self.chibi,
            muted: self.muted.clone(),
            script_ticks: self.script_ticks,
            other_tick: self.other_tick,
            order: self.order,
            row: self.row,
            pattern: self.pattern,
            tick: self.tick,
            tick_heard: self.tick_heard,
            speed: self.speed,
            tempo: self.tempo,
            tempo_fraction: self.tempo_fraction,
            tick_carry: self.tick_carry,
            global_volume: self.global_volume,
            pending_tempo: self.pending_tempo,
            pattern_delay: self.pattern_delay,
            fine_delay: self.fine_delay,
            pass: self.pass,
            jump_order: self.jump_order,
            break_row: self.break_row,
            loop_jump: self.loop_jump,
            again_to: self.again_to,
            scream_flow: self.scream_flow.clone(),
            protracker_flow: self.protracker_flow.clone(),
            digi_flow: self.digi_flow,
            multi: self.multi.clone(),
            st2: self.st2.clone(),
            xt: self.xt.clone(),
            poly: self.poly.clone(),
            ultra: self.ultra.clone(),
            far: self.far.clone(),
            orph: self.orph.clone(),
            composer: self.composer.clone(),
            unis: self.unis.clone(),
            dt: self.dt.clone(),
            inverted: self.inverted.clone(),
            next_order: self.next_order,
            next_row: self.next_row,
            broke: self.broke,
            next_start_row: self.next_start_row,
            visited: self.visited.clone(),
            loop_states: self.loop_states.clone(),
            ended: self.ended,
            row_started: self.row_started,
            row_done: self.row_done,
            channels: self.channels.clone(),
            voices: self.voices.clone(),
            scratch: vec![0.0; CHUNK],
            scratch_right: vec![0.0; CHUNK],
            frames_left: self.frames_left,
            blaster_due: self.blaster_due,
            rows_begun: self.rows_begun,
            row_frames: self.row_frames,
            seconds: self.seconds,
            random: self.random,
            scream_random: self.scream_random,
            impulse_seed: self.impulse_seed,
            audition: self.audition,
            echo: None,
            med_mix: None,
            adlib: None,
            checkpoints: Vec::new(),
            checkpoint_spacing: CHECKPOINT_SPACING,
        }
    }

    /// Plays the next tick with the mixer off, as seeking does, and returns
    /// how many frames it lasts: 0 once the song has ended. What is left
    /// of a tick that was being rendered is passed over first. For reading
    /// a song through quickly, with [`voices_sounding`](Self::voices_sounding).
    pub fn skip_tick(&mut self) -> u32 {
        let song = self.song.clone();
        if self.frames_left > 0 {
            let rest = std::mem::take(&mut self.frames_left);
            self.skip_frames(&song, rest as usize);
        }
        if self.ended {
            return 0;
        }
        let frames = self.next_tick();
        self.skip_frames(&song, frames as usize);
        self.heard_frames(frames as u64) as u32
    }

    /// Moves the voices on by `frames` without mixing them.
    fn skip_frames(&mut self, song: &Song, mut frames: usize) {
        self.row_frames += frames as u64;
        // (In steps, where synthetic voices change waveform.)
        loop {
            self.clock_paula(song, 0);
            let count = self.frames_to_wave_change(song, frames);
            let count = self.frames_to_swap(song, count);
            let count = self.frames_to_turn(count);
            self.advance_voices(count as u64);
            self.swap_samples(song, count);
            self.change_waves(song, count);
            self.clock_paula(song, count as u64);
            frames -= count;
            if frames == 0 {
                break;
            }
        }
    }

    /// Runs the sequencer to the end of the song with no voices at all and
    /// returns the time it took, or `limit` if it never ends.
    pub(crate) fn skip_to_end(&mut self, limit: f64) -> f64 {
        while !self.ended && self.seconds < limit {
            self.next_tick();
            for voice in &mut self.voices {
                voice.active = false;
            }
        }
        self.seconds.min(limit)
    }

    fn reset(&mut self, order: usize, row: usize) {
        let song = self.song.clone();
        let module = &song.module;
        self.speed = module.initial_speed;
        self.tempo = module.initial_tempo;
        self.tempo_fraction = module.initial_tempo_fraction;
        self.global_volume = module.global_volume as i32;
        self.pending_tempo = None;
        self.led_filter = false;
        self.mmx = impulse::heard_with_mmx(module);
        self.chibi = chibi::made(module);
        self.inverted.clear();
        self.tick = 0;
        self.script_ticks = 0;
        self.pattern_delay = 0;
        self.fine_delay = 0;
        self.pass = 0;
        self.jump_order = None;
        self.break_row = None;
        self.loop_jump = None;
        self.again_to = None;
        self.scream_flow = Default::default();
        self.protracker_flow = Default::default();
        self.digi_flow = Default::default();
        self.multi = multitracker::Clock::new(module);
        self.st2 = screamtracker2::Clock::new(module);
        self.xt = xtracker::Clock::default();
        self.tick_carry = 0.0;
        self.broke = false;
        self.next_start_row = 0;
        self.loop_states.clear();
        self.ended = false;
        self.tick_heard = 0;
        self.row_started = false;
        self.row_done = false;
        self.frames_left = 0;
        if let Some(upsampler) = &mut self.upsampler {
            upsampler.clear();
        }
        self.blaster_due = BLASTER_START;
        self.rows_begun = 0;
        self.row_frames = 0;
        self.seconds = 0.0;
        self.amiga_clock = 0;
        self.audition = None;
        (self.random, self.scream_random, self.impulse_seed) = (RANDOM_SEED, 0, crate::tables::IMPULSE_SEED);
        // A fresh chip, as Scream Tracker sets it up to play.
        let adlib = module.format == Format::S3m
            && module.channel_settings.iter().any(|channel| channel.adlib.is_some())
            && module.samples.iter().any(|sample| sample.adlib.is_some());
        self.adlib = adlib.then(|| Box::new(adlib::Adlib::new(self.rate)));
        self.med_mix = module.med_mix.as_ref().map(soundstudio::Effects::new).filter(|effects| !effects.idle());
        self.echo = module.echo.as_ref().map(|settings| {
            let mut echo = echo::Echo::new(settings, module.channels, CHUNK);
            echo.clear(self.rate);
            echo
        });
        self.visited = module.orders.iter().map(|_| Vec::new()).collect();
        self.channels = module
            .channel_settings
            .iter()
            .map(|setting| Channel {
                volume: 64,
                pan: setting.pan as i32,
                surround: setting.surround,
                channel_volume: setting.volume as i32,
                cutoff: 127,
                c5_speed: 8363,
                ..Channel::default()
            })
            .collect();
        let fasttracker = module.format == Format::Xm && !module.by_modplug();
        if module.format == Format::It || fasttracker {
            // An Impulse Tracker or FastTracker 2 channel is silent until
            // an instrument number gives it a volume.
            for channel in &mut self.channels {
                channel.volume = 0;
            }
        }
        if self.quirks.has(Quirk::FirstNoteMemory) {
            for channel in &mut self.channels {
                channel.pattern_note = 1;
                channel.asked_note = 1;
            }
        }
        if polytracker::made(module) {
            self.poly_reset(module);
        }
        self.ultra_reset(module);
        self.far_reset(module);
        self.orph_reset(module);
        self.composer = Default::default();
        self.unis_reset(module);
        self.dt_reset(module);
        self.voices = (0..module.channels + BACKGROUND_VOICES).map(|_| Voice::default()).collect();
        if module.format == Format::Xm {
            // A FastTracker channel's voice is the channel's for good.
            for voice in self.voices.iter_mut().take(module.channels) {
                voice.prime_fasttracker(module);
            }
        }
        self.order = order.min(module.orders.len().saturating_sub(1));
        self.row = row;
        self.settle_order(module);
    }

    /// Makes `self.order` a playable order, skipping markers. Returns false
    /// when the song has run off its end.
    fn settle_order(&mut self, module: &Module) -> bool {
        for _ in 0..=module.orders.len() {
            match module.orders.get(self.order).copied() {
                Some(ORDER_SKIP) => self.order += 1,
                Some(ORDER_END) | None => return false,
                Some(pattern) if (pattern as usize) < module.patterns.len() => {
                    self.pattern = pattern as usize;
                    // (Scream Tracker can break to a row past the end.)
                    if self.row >= module.patterns[self.pattern].rows && !screamtracker::made(module) && !polytracker::made(module) {
                        self.row = 0;
                    }
                    return true;
                }
                // An order naming a pattern the file lacks plays as empty.
                Some(_) => self.order += 1,
            }
        }
        false
    }

    // ---- rendering ------------------------------------------------------------------

    /// Fills `out` with interleaved stereo (left, right, left, ...), as most
    /// audio interfaces take it, and returns the frames rendered. What lies
    /// past the song's end is silence. Nothing is clipped: loud songs can
    /// go beyond -1.0..=1.0.
    pub fn render_interleaved(&mut self, out: &mut [f32]) -> usize {
        self.render_pairs(out, |value| value)
    }

    /// [`render_interleaved`](Self::render_interleaved) in 16-bit samples,
    /// clipped.
    pub fn render_interleaved_i16(&mut self, out: &mut [i16]) -> usize {
        self.render_pairs(out, |value| (value * 32768.0) as i16)
    }

    fn render_pairs<T: Default + Copy>(&mut self, out: &mut [T], convert: impl Fn(f32) -> T) -> usize {
        const BLOCK: usize = 256;
        let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
        out.fill(T::default());
        let mut total = 0;
        for block in out.chunks_mut(BLOCK * 2) {
            let frames = block.len() / 2;
            let done = self.render(&mut left[..frames], &mut right[..frames], None);
            for (pair, (&left, &right)) in block.chunks_exact_mut(2).zip(left[..done].iter().zip(&right)) {
                (pair[0], pair[1]) = (convert(left), convert(right));
            }
            total += done;
            if done < frames {
                break;
            }
        }
        total
    }

    /// Renders up to `left.len()` frames into `left` and `right`. With
    /// `taps`, also writes each channel's own signal, in planes of
    /// `left.len()` frames: with one for each channel, in mono; with two
    /// for each, its left and then its right as they go into the mix (see
    /// [`Song::has_stereo_samples`]). Returns the frames rendered, which
    /// falls short only when the song ends.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32], taps: Option<&mut [f32]>) -> usize {
        let count = match self.upsampler.take() {
            None => self.render_mix(left, right, taps),
            Some(mut upsampler) => {
                let count = upsampler.render(left, right, taps, |left, right, taps| self.render_mix(left, right, taps));
                self.upsampler = Some(upsampler);
                count
            }
        };
        if let Some(filter) = &mut self.filtering {
            filter.process(&mut left[..count], &mut right[..count]);
        }
        count
    }

    /// [`render`](Self::render) at the rate it mixes at.
    fn render_mix(&mut self, left: &mut [f32], right: &mut [f32], mut taps: Option<&mut [f32]>) -> usize {
        let frames = left.len().min(right.len());
        left[..frames].fill(0.0);
        right[..frames].fill(0.0);
        if let Some(taps) = taps.as_deref_mut() {
            taps.fill(0.0);
        }
        let song = self.song.clone();
        let mut produced = 0;
        while produced < frames {
            if self.frames_left == 0 {
                if self.ended {
                    break;
                }
                self.frames_left = self.next_tick();
                if self.ended {
                    break;
                }
            }
            let count = (self.frames_left as usize).min(frames - produced).min(CHUNK);
            // A synthetic voice changing waveform ends the chunk there.
            self.clock_paula(&song, 0);
            let count = self.frames_to_wave_change(&song, count);
            let count = self.frames_to_swap(&song, count);
            let count = self.frames_to_turn(count);
            self.mix(&song, &mut left[produced..produced + count], &mut right[produced..produced + count], taps.as_deref_mut(), produced, frames);
            if let Some(adlib) = self.adlib.as_deref_mut().filter(|adlib| adlib.used) {
                // Scream Tracker mixes the samples lower to make room for
                // the chip.
                let (left, right) = (&mut left[produced..produced + count], &mut right[produced..produced + count]);
                // (An Ultrasound's loudest is 496 / 1024, whatever the song's
                // own mixing volume.)
                let room = match song.module.ultrasound {
                    Some(_) => 2.0 / 3.0 * (496.0 / 1024.0) / (song.module.mix_volume.max(1) as f32 / 128.0),
                    None => 2.0 / 3.0,
                };
                for value in left.iter_mut().chain(right.iter_mut()) {
                    *value *= room;
                }
                adlib.render(left, right);
            }
            self.change_waves(&song, count);
            self.swap_samples(&song, count);
            self.clock_paula(&song, count as u64);
            if self.amiga != Amiga::Off && song.module.amiga {
                self.amiga_output.process(
                    self.amiga,
                    self.led_filter,
                    self.rate,
                    &mut left[produced..produced + count],
                    &mut right[produced..produced + count],
                );
            }
            produced += count;
            self.frames_left -= count as u32;
            self.row_frames += count as u64;
        }
        produced
    }

    fn mix(
        &mut self,
        song: &Song,
        left: &mut [f32],
        right: &mut [f32],
        mut taps: Option<&mut [f32]>,
        offset: usize,
        stride: usize,
    ) {
        let count = left.len();
        let channels = song.module.channels;
        let paula = self.amiga != Amiga::Off && song.module.amiga;
        let separation = self.separation * song.module.pan_separation as f32 / 128.0;
        let scratch = &mut self.scratch[..count];
        for voice in self.voices.iter_mut().filter(|voice| voice.active) {
            voice.turn_for(count);
            let held = voice.wait_for(count).then_some(voice.gains);
            if held.is_some() && !voice.dying {
                continue;
            }
            if held.is_some() {
                voice.gains.ramp = 0;
                (voice.gains.target_left, voice.gains.target_right) = (voice.gains.left, voice.gains.right);
            }
            let Some(prepared) = song.waves.get(voice.sample) else {
                voice.active = false;
                continue;
            };
            let wave = prepared.wave(voice.in_sustain, voice.layout);
            let wait = (voice.late as usize).min(count);
            voice.late -= wait as u32;
            let (count, scratch) = (count - wait, &mut scratch[wait..]);
            if count == 0 {
                continue;
            }
            let blocks = voice.block.filter(|_| paula);
            // A silent voice still moves, but need not be mixed.
            let settled = !paula || wave.is_stereo() || voice.paula.settled();
            if voice.gains.is_silent() && blocks.is_none() && settled {
                let heard = voice.foreground && !voice.dying && self.muted.get(voice.channel) != Some(&true);
                let pan = song.module.channel_settings.get(voice.channel).map_or(128, |setting| setting.pan);
                if let Some(pushed) = self.sound_blaster.filter(|_| heard).and_then(|mixing| mixing.at_rest(pan, separation)) {
                    left[wait..].iter_mut().for_each(|value| *value += pushed.0);
                    right[wait..].iter_mut().for_each(|value| *value += pushed.1);
                }
                // Impulse Tracker's foreground notes run on to the end of
                // the tick, where the next tick finds them (the position
                // matters if the channel takes the sample up again).
                let lingers = voice.foreground && song.module.format == Format::It;
                if voice.dying && lingers && !voice.stopping {
                    // Ramped down to silence: Impulse Tracker's mixer
                    // leaves such a note back at its top.
                    voice.cursor.position = 0;
                    voice.active = false;
                } else {
                    let left = if paula && !wave.is_stereo() {
                        voice.paula.advance(wave, &mut voice.cursor, count as u64)
                    } else {
                        mixer::advance(wave, &mut voice.cursor, count as u64)
                    };
                    if (voice.dying && !lingers) || !left {
                        voice.active = false;
                    }
                }
                continue;
            }
            let tap = match taps.as_deref_mut() {
                Some(taps) if voice.channel < channels => {
                    let part = offset + wait..offset + wait + count;
                    if taps.len() == channels * 2 * stride {
                        let planes = &mut taps[voice.channel * 2 * stride..][..2 * stride];
                        let (left, right) = planes.split_at_mut(stride);
                        Tap::Stereo(&mut left[part.clone()], &mut right[part])
                    } else {
                        let start = voice.channel * stride;
                        taps.get_mut(start + part.start..start + part.end).map_or(Tap::None, Tap::Mono)
                    }
                }
                _ => Tap::None,
            };
            // A voice sent through the echo goes there, not to the output.
            let (left, right) = match self.echo.as_mut() {
                Some(echo) if echo.on.get(voice.channel) == Some(&true) => {
                    echo.fed = true;
                    (&mut echo.send_left[wait..wait + count], &mut echo.send_right[wait..wait + count])
                }
                _ => (&mut left[wait..], &mut right[wait..]),
            };
            let produced = if paula && !wave.is_stereo() {
                // Paula multiplies each value by the volume as it fetches
                // it, so a change of level is a step there, not a ramp; the
                // voice's gains only place it in the stereo field.
                let level = voice.gains.target_left + voice.gains.target_right;
                if level > 0.0 {
                    voice.paula_pan = (voice.gains.target_left / level, voice.gains.target_right / level);
                }
                let produced = match blocks {
                    Some(mut block) => {
                        let inverted = &self.inverted;
                        let data = |sample: usize| match inverted.iter().find(|(index, _)| *index == sample) {
                            Some((_, data)) => data.as_slice(),
                            None => song.waves.get(sample).map_or(&[][..], |prepared| prepared.main.data.as_slice()),
                        };
                        voice.paula.render_blocks(data, &mut block, voice.next_block, &mut voice.cursor, level, scratch);
                        voice.block = Some(block);
                        voice.sample = block.sample.unwrap_or(voice.sample);
                        count
                    }
                    None => voice.paula.render(wave, &mut voice.cursor, level, scratch),
                };
                let mut pan = mixer::Gains {
                    left: voice.paula_pan.0,
                    right: voice.paula_pan.1,
                    target_left: voice.paula_pan.0,
                    target_right: voice.paula_pan.1,
                    ramp: 0,
                    ..Default::default()
                };
                mixer::accumulate(scratch, &mut pan, left, right, tap);
                voice.gains.left = voice.gains.target_left;
                voice.gains.right = voice.gains.target_right;
                voice.gains.ramp = 0;
                produced
            } else if wave.is_stereo() {
                let other = &mut self.scratch_right[..count];
                let produced = mixer::resample_stereo(wave, &mut voice.cursor, self.interpolation, scratch, other);
                if voice.filter.enabled {
                    voice.filter.process(scratch);
                    voice.filter.process_right(other);
                }
                if self.separation < 1.0 {
                    mixer::narrow(scratch, other, self.separation);
                }
                mixer::accumulate_stereo(scratch, other, &mut voice.gains, left, right, tap);
                produced
            } else {
                let produced = mixer::resample(wave, &mut voice.cursor, self.interpolation, scratch);
                if voice.filter.enabled {
                    voice.filter.process(scratch);
                }
                if let Some(mixing) = &self.sound_blaster {
                    mixing.look_up(voice.quiet, &mut scratch[..produced]);
                }
                mixer::accumulate(scratch, &mut voice.gains, left, right, tap);
                produced
            };
            if produced < count {
                voice.active = false;
            }
            voice.gains = held.unwrap_or(voice.gains);
        }
        if let Some(echo) = self.echo.as_mut() {
            echo.process(self.rate, left, right);
        }
        if let Some(effects) = self.med_mix.as_mut() {
            effects.process(self.rate, left, right);
        }
        if let Some(mixing) = &self.sound_blaster {
            mixing.bring_down(separation, left, right);
        }
    }

    /// Whether the voices are Paula's own channels, which wait for their
    /// data. (More than four were mixed by the program, not the chip.)
    fn asks_for_words(&self, module: &Module) -> bool {
        self.amiga != Amiga::Off && module.amiga && module.channels <= 4
    }

    /// Moves the Amiga's clock on by `frames`, and tells its channels.
    fn clock_paula(&mut self, song: &Song, frames: u64) {
        if self.amiga == Amiga::Off || !song.module.amiga {
            return;
        }
        let clock = |now, channel| crate::paula::Requests::new(now, self.rate, self.pitch_factor, channel);
        self.amiga_clock += clock(0, 0).step * frames;
        let own = self.asks_for_words(&song.module);
        for voice in self.voices.iter_mut().filter(|voice| voice.active) {
            voice.paula.requests = if own { clock(self.amiga_clock, voice.channel) } else { Default::default() };
        }
    }

    /// How many of the next `frames` there are before a voice starts or takes
    /// up a new pitch part of the way into a tick, as on a sound card told of
    /// one voice after another.
    fn frames_to_turn(&self, frames: usize) -> usize {
        let voices = self.voices.iter().filter(|voice| voice.active);
        let waits = voices.flat_map(|voice| [voice.wait, voice.turn]).filter(|&wait| wait > 0);
        waits.min().map_or(frames, |wait| frames.min(wait as usize))
    }

    /// Moves every voice on without mixing, for seeking.
    fn advance_voices(&mut self, frames: u64) {
        let song = self.song.clone();
        let paula = self.amiga != Amiga::Off && song.module.amiga;
        for voice in self.voices.iter_mut().filter(|voice| voice.active) {
            voice.turn_for(frames as usize);
            if voice.wait_for(frames as usize) && !voice.dying {
                continue;
            }
            if let Some(block) = voice.block.as_mut().filter(|_| paula) {
                voice.paula.advance_blocks(block, voice.next_block, &mut voice.cursor, frames);
                voice.sample = block.sample.unwrap_or(voice.sample);
                continue;
            }
            let Some(prepared) = song.waves.get(voice.sample) else {
                voice.active = false;
                continue;
            };
            let wave = prepared.wave(voice.in_sustain, voice.layout);
            let wait = (voice.late as u64).min(frames);
            voice.late -= wait as u32;
            let frames = frames - wait;
            // Gains jump straight to where they were heading.
            voice.gains.left = voice.gains.target_left;
            voice.gains.right = voice.gains.target_right;
            voice.gains.ramp = 0;
            let left = if paula && !wave.is_stereo() {
                voice.paula.advance(wave, &mut voice.cursor, frames)
            } else {
                mixer::advance(wave, &mut voice.cursor, frames)
            };
            if (voice.dying && voice.gains.is_silent()) || !left {
                if voice.dying && voice.foreground && !voice.stopping && song.module.format == Format::It {
                    // (As in the mix.)
                    voice.cursor.position = 0;
                }
                voice.active = false;
            }
        }
    }

    // ---- sequencing -------------------------------------------------------------------

    /// Processes one tick and returns how many frames it lasts.
    fn next_tick(&mut self) -> u32 {
        let song = self.song.clone();
        let module = &song.module;

        // ProTracker's tempo changes take hold on the tick after the one
        // that asked for them.
        if let Some(tempo) = self.pending_tempo.take() {
            self.tempo = tempo;
            self.tempo_fraction = 0;
        }

        if std::mem::take(&mut self.row_done) {
            self.finish_row(module);
        }
        if multitracker::made(module) {
            return self.multi_tick(&song);
        }
        if screamtracker2::made(module) {
            return self.st2_tick(&song);
        }
        if xtracker::made(module) {
            return self.xt_tick(&song);
        }
        if polytracker::made(module) {
            return self.poly_tick(&song);
        }
        if composer669::made(module) {
            return self.composer_tick(&song);
        }
        if unis669::made(module) {
            return self.unis_tick(&song);
        }
        if digitrakker::made(module) {
            return self.dt_tick(&song);
        }
        if ultratracker::made(module) {
            return self.ultra_tick(&song);
        }
        if farandole::made(module) {
            return self.far_tick(&song);
        }
        if orpheus::made(module) {
            return self.orph_tick(&song);
        }
        self.scream_random = ((self.scream_random as u32 * 0xCDEF) >> 16).wrapping_add(0x1727) as u16;
        if !self.row_started {
            let last = (self.order, self.row, self.pattern);
            if !self.begin_row(module) {
                // Stay on the last row played rather than point past the end.
                (self.order, self.row, self.pattern) = last;
                self.ended = true;
                return 0;
            }
        } else if self.tick == 0 && module.format != Format::Xm {
            // A row delay plays the row again, first-tick effects and all;
            // only FastTracker carries straight on.
            self.jump_order = None;
            self.break_row = None;
            self.loop_jump = None;
            // (Early versions of Scream Tracker went back to the row only
            // once its effects were done.)
            let late = self.quirks.has(Quirk::ScreamTracker303);
            if !late {
                self.scream_flow.repeat();
            }
            for channel in 0..self.channels.len() {
                self.channel_again(&song, channel);
            }
            if late {
                self.scream_flow.repeat();
            }
            self.decide_next(module);
        } else {
            let mut latch = GlobalLatch::new(self.latches_global(module));
            for channel in 0..self.channels.len() {
                let before = self.global_volume;
                self.channel_tick(&song, channel);
                let set = matches!(self.channels[channel].fx, Fx::GlobalVolSlide(_));
                latch.after(self, &song, channel, before, set);
            }
            latch.finish(self);
        }
        if module.type_name == "med" {
            for channel in 0..self.channels.len() {
                self.med_hold(&song, channel);
            }
            if module.med_clock == Some(MedClock::EightChannel) {
                self.med_pairs(module);
            }
        }
        if soundstudio::made(module) {
            for channel in 0..self.channels.len() {
                self.soundstudio_tick(module, channel);
            }
        }
        if soundfx::made(module) {
            for channel in 0..self.channels.len() {
                self.soundfx_tick(module, channel);
            }
        }
        if oktalyzer::made(module) {
            for channel in 0..self.channels.len() {
                self.oktalyzer_tick(module, channel);
            }
        }
        self.update_voices(&song);
        if module.mixed_pairs != 0 {
            self.oktalyzer_mix(module);
        }

        // Tempo is beats per minute at 24 ticks per beat. A tick is a whole
        // number of frames, as it is in the trackers themselves; an Amiga's
        // timer runs on its own clock, the part frames left over carried
        // into the next tick.
        let frames = match self.amiga_tick() {
            Some(exact) => {
                let total = exact + self.tick_carry;
                let whole = total.floor().max(1.0);
                self.tick_carry = total - whole;
                whole
            }
            None => self.tick_frames() as f64,
        };
        self.blaster_due += self.blaster_tick() - self.blaster_blocks() * BLASTER_BLOCK;
        self.seconds += frames / self.rate as f64 * self.tempo_factor;

        self.tick_heard = self.tick;
        self.tick += 1;
        if self.tick >= self.speed + self.fine_delay {
            self.tick = 0;
            self.pass += 1;
            // The row is left only when its last tick has been heard, so the
            // position reported meanwhile is still this row's.
            self.row_done = self.pass >= self.pattern_delay.max(1);
        }
        frames as u32
    }

    /// An Amiga song's tick in frames, fractions and all: its CIA timer counts
    /// 709379 Hz down from a number and fires on the count after zero; with
    /// VBlank timing it is the PAL screen's 49.92 Hz. For an Amiga MOD the
    /// number is ProTracker's, 1773447 / tempo (truncated), as Digi
    /// Booster's is.
    fn amiga_tick(&self) -> Option<f64> {
        let module = &self.song.module;
        // Scream Tracker's own files on a Sound Blaster, which is sent a
        // million over 23 bytes a second, in mono and in stereo.
        if module.format == Format::S3m && module.mix_rate.is_some() {
            if !self.quirks.has(Quirk::St3PeriodLimits) {
                return None;
            }
            let bytes = self.blaster_blocks() * BLASTER_BLOCK;
            return Some(self.rate as f64 * bytes as f64 * 23e-6 / self.tempo_factor);
        }
        // On a Gravis Ultrasound the PC's own timer, at 1193182 Hz, counts
        // the ticks: Scream Tracker asks it for a whole number a second.
        if module.ultrasound.is_some() && self.quirks.has(Quirk::St3PeriodLimits) {
            let hertz = (self.tempo * 50 / 125).max(19);
            let count = 1_193_180 / hertz;
            return Some(self.rate as f64 * count as f64 * 132.0 / 157_500_000.0 / self.tempo_factor);
        }
        const VBLANK: f64 = 28_375_160.0 / 8.0 / (313.0 * 227.0);
        let cia = |count: u32| count as f64 + 1.0;
        let tempo = self.tempo as f64 + self.tempo_fraction as f64 / TEMPO_UNIT as f64;
        // How many of the CIA's counts a tick lasts.
        let counts = match module.type_name.as_str() {
            // Amiga MODs: ProTracker's own, or any four-channel one, as an
            // Amiga played them all. (Not other formats under MOD rules, nor
            // the PC's many-channel MODs.)
            "mod" if module.format == Format::Mod
                && module.pitch == Pitch::Family
                && (module.channels == 4 || self.quirks.has(Quirk::TempoOnSecondTick)) =>
            {
                if self.quirks.has(Quirk::VblankTiming) {
                    CIA_CLOCK / VBLANK
                } else if self.tempo_fraction != 0 {
                    // Soundtracker's own tempo, which set the timer to a
                    // number the fraction was worked out from.
                    cia((CIA_CLOCK * 2.5 / tempo).round() as u32)
                } else {
                    cia(1_773_447 / self.tempo.max(1))
                }
            }
            "digi" => cia(1_773_447 / self.tempo.max(1)),
            // Oktalyzer keeps the screen's time.
            "okt" => CIA_CLOCK / VBLANK * 125.0 / tempo.max(1.0),
            // A SoundFX file holds the number itself; the tempo was made
            // from it.
            "sfx" | "sfx2" => cia((14_565.0 * 122.0 / tempo.max(1.0)).round() as u32),
            "med" => med_counts(module.med_clock?, tempo),
            _ => return None,
        };
        Some(self.rate as f64 * counts / (CIA_CLOCK * self.tempo_factor))
    }

    /// How many bytes Scream Tracker counts to a tick on a Sound Blaster.
    fn blaster_tick(&self) -> i32 {
        (43_478 * 125 / (self.tempo.max(1) * 50)).max(1) as i32
    }

    /// How many blocks the tick lasts there. It mixes a block at a time, so
    /// a tick starts with the first block after it is due.
    fn blaster_blocks(&self) -> i32 {
        ((self.blaster_due + self.blaster_tick() + BLASTER_BLOCK - 1) / BLASTER_BLOCK).max(1)
    }

    /// How many frames the coming tick lasts.
    fn tick_frames(&self) -> u32 {
        if let Some(exact) = self.amiga_tick() {
            return exact.floor().max(1.0) as u32;
        }
        let tempo = (self.tempo as f64 + self.tempo_fraction as f64 / TEMPO_UNIT as f64).max(1.0 / TEMPO_UNIT as f64);
        let tempo = tempo * self.tempo_factor;
        (self.rate as f64 * 2.5 / tempo).floor().max(1.0) as u32
    }

    /// The pattern-loop state a row is being played in: 0 outside any loop.
    fn loop_state(&self) -> u64 {
        let mut hash = 0xCBF2_9CE4_8422_2325u64;
        let mut looping = false;
        let mut feed = |byte: u64| hash = (hash ^ byte).wrapping_mul(0x0000_0100_0000_01B3);
        for (index, channel) in self.channels.iter().enumerate() {
            if channel.loop_count != 0 {
                looping = true;
                feed(index as u64);
                feed(channel.loop_count as u64);
            }
        }
        if let Some(last) = self.again_to {
            looping = true;
            feed(0x100 + last as u64);
        }
        if let Some(state) = self.scream_flow.state() {
            looping = true;
            hash = (hash ^ state).wrapping_mul(0x0000_0100_0000_01B3);
        }
        if looping { hash | 1 } else { 0 }
    }

    /// Notes that the row at the current position is being played. Returns
    /// true when it has been played before in the same state: the song has
    /// come round.
    fn visit(&mut self) -> bool {
        let word = self.row / 64;
        let bit = 1u64 << (self.row % 64);
        let seen = self.visited[self.order].get(word).is_some_and(|bits| bits & bit != 0);
        let state = self.loop_state();
        let key = (self.order, self.row);
        let states = self.loop_states.get(&key);
        let had_loops = states.is_some_and(|states| !states.is_empty());
        if !had_loops && state == 0 && seen {
            return true;
        }
        if states.is_some_and(|states| states.contains(&state)) {
            return true;
        }
        if had_loops || state != 0 {
            let states = self.loop_states.entry(key).or_default();
            if !had_loops && seen {
                states.push(0);
            }
            // A song that loops for ever in new states is cut off here.
            if states.len() >= 4096 {
                return true;
            }
            states.push(state);
        }
        if self.visited[self.order].len() <= word {
            self.visited[self.order].resize(word + 1, 0);
        }
        self.visited[self.order][word] |= bit;
        false
    }

    fn forget_visits(&mut self) {
        for bits in &mut self.visited {
            bits.clear();
        }
        self.loop_states.clear();
    }

    /// Starts the row at the current position: the first tick's work.
    /// Returns false when the song is over.
    fn begin_row(&mut self, module: &Module) -> bool {
        let song = self.song.clone();
        // Off the end of the order list the song starts over; having
        // been there before is what ends it.
        if !self.settle_order(module) && !self.song_end(module) {
            return false;
        }
        if self.visit() {
            if !self.repeat {
                return false;
            }
            self.forget_visits();
            self.visit();
        }

        // Where the song goes from here unless an effect says otherwise.
        self.next_order = self.order;
        self.next_row = self.row + 1;
        if self.next_row >= module.patterns[self.pattern].rows {
            self.next_order = self.order + 1;
            self.next_row = 0;
            // FastTracker starts the next pattern on the row of the last
            // `E60`, unless a jump or break came between.
            if self.quirks.has(Quirk::LoopRestartsNextPattern) {
                self.next_row = std::mem::take(&mut self.next_start_row);
            }
        }
        self.broke = false;
        self.tick = 0;
        self.pass = 0;
        self.pattern_delay = 0;
        self.fine_delay = 0;
        self.jump_order = None;
        self.break_row = None;
        self.loop_jump = None;
        self.scream_flow.enter(self.order, self.row);
        self.protracker_flow = protracker::Flow::enter(self.order, self.row);
        self.digi_enter();

        let pattern = &module.patterns[self.pattern];
        self.row_started = true;
        self.rows_begun += 1;
        self.row_frames = 0;
        let mut latch = GlobalLatch::new(self.latches_global(module));
        for channel in 0..self.channels.len() {
            let cell = pattern.cells.get(self.row * module.channels + channel).copied().unwrap_or_default();
            let before = self.global_volume;
            self.channel_row(&song, channel, cell);
            let set = matches!(self.channels[channel].fx, Fx::GlobalVolume(_));
            latch.after(self, &song, channel, before, set);
        }
        latch.finish(self);
        self.decide_next(module);
        true
    }

    /// The song ran off the end of the order list. Returns true when it
    /// starts over.
    fn song_end(&mut self, module: &Module) -> bool {
        // In a Future Composer song an end marker closes the first time
        // through, and what follows it sounds different the next.
        let future = matches!(module.type_name.as_str(), "smod" | "fc");
        if future && module.orders.get(self.order) == Some(&ORDER_END) {
            if !self.repeat {
                return false;
            }
            self.order += 1;
            return self.settle_order(module);
        }
        let mut restart = module.restart;
        if restart == 0 && !future {
            // A file of several songs, divided by end markers: start this
            // one over, not the first.
            let before = self.order.min(module.orders.len());
            if let Some(marker) = module.orders[..before].iter().rposition(|order| *order == ORDER_END) {
                restart = marker + 1;
            }
        }
        self.order = restart;
        self.settle_order(module)
    }

    /// Settles which row follows this one from the jumps, breaks and loops
    /// its effects asked for. Trackers disagree on who wins.
    fn decide_next(&mut self, module: &Module) {
        if screamtracker::made(module) {
            return self.scream_next(module);
        }
        if multitracker::made(module) {
            return self.multi_next();
        }
        if screamtracker2::made(module) {
            return self.st2_next();
        }
        if xtracker::made(module) || digitrakker::made(module) || ultratracker::made(module) || farandole::made(module) || orpheus::made(module) {
            return;
        }
        if digibooster::made(module) {
            return self.digi_next(module);
        }
        if protracker::orders(module, self.quirks) {
            return self.protracker_next(module);
        }
        let format = module.format;
        let (looping, breaking, jumping) =
            (self.loop_jump.is_some(), self.break_row.is_some(), self.jump_order.is_some());
        // A jump or break gives way to a pattern loop, except in FastTracker
        // always (not ModPlug Tracker's XMs), and in Impulse Tracker when it
        // is a jump.
        let modplug_loops = self.quirks.has(Quirk::ModPlugLoops);
        let fasttracker = format == Format::Xm && !module.by_modplug();
        let jump_wins = !looping || fasttracker || (format == Format::It && jumping && !modplug_loops);
        if (breaking || jumping) && jump_wins {
            let mut order = self.jump_order.unwrap_or(self.order + 1);
            if order >= module.orders.len() {
                order = module.restart;
            }
            self.broke = true;
            // Scream Tracker forgets its loops on leaving the pattern.
            if order != self.order && (format == Format::S3m || modplug_loops) {
                for channel in &mut self.channels {
                    channel.loop_count = 0;
                }
            }
            self.next_order = order;
            self.next_row = self.break_row.unwrap_or(0);
            // FastTracker is there while the delay lasts, and on the row after
            // by the end of it.
            if self.pattern_delay > 1 && fasttracker::exactly(module) {
                self.next_row += 1;
                let pattern = module.orders.get(order).and_then(|&pattern| module.patterns.get(pattern as usize));
                if self.next_row >= pattern.map_or(64, |pattern| pattern.rows) {
                    (self.next_order, self.next_row) = (order + 1, 0);
                }
            }
        } else if let Some(row) = self.loop_jump {
            self.next_order = self.order;
            self.next_row = row;
            // With a row delay beside it, the loop comes back a row late.
            if self.pattern_delay > 1 && self.quirks.has(Quirk::LoopAfterDelaySkipsRow) {
                self.next_row += 1;
            }
            // A loop start carried over from a longer pattern.
            if self.next_row >= module.patterns[self.pattern].rows {
                self.next_order = self.order + 1;
                self.next_row = 0;
            }
        }
    }

    /// Leaves the row for the one decided on.
    fn finish_row(&mut self, module: &Module) {
        self.row_started = false;
        self.tick = 0;
        // A row delay may have an Impulse Tracker loop counted out as well as
        // begun, on one row: it goes back all the same, with nothing left to
        // tell the rows played again from the first time.
        let back = !self.broke && self.next_order == self.order && self.next_row <= self.row;
        if back && module.format == Format::It && self.channels.iter().any(|state| state.loop_row == self.row + 1) && self.loop_state() == 0 {
            self.again_to = Some(self.row);
        } else if self.next_order != self.order || self.again_to.is_some_and(|last| self.next_row > last) {
            self.again_to = None;
        }
        if (self.next_row == 0 || self.broke) && module.format == Format::S3m {
            for channel in &mut self.channels {
                channel.loop_row = 0;
            }
        }
        // (Scream Tracker's random numbers start over with each pattern.)
        if self.broke || self.next_order != self.order {
            self.scream_random = 0;
        }
        self.order = self.next_order;
        self.row = self.next_row;
    }

    // ---- pitch ---------------------------------------------------------------------------

    /// Pitch is in the linear periods that count sixty-fourths of a
    /// semitone: FastTracker's linear table. (Impulse Tracker's linear
    /// slides work on hertz, ModPlug Tracker's on Amiga periods.)
    fn linear(&self, module: &Module) -> bool {
        if self.chibi {
            return module.linear_slides;
        }
        module.linear_slides && module.format == Format::Xm
    }

    /// ModPlug Tracker's way with a linear-slide Impulse Tracker song is in
    /// force: periods are whole Amiga periods at 8363 Hz, whatever the
    /// sample's own rate, and slides multiply them.
    /// FastTracker 2's voices keep the global volume of the last tick that
    /// touched them.
    fn latches_global(&self, module: &Module) -> bool {
        module.format == Format::Xm && !module.by_modplug()
    }

    fn modplug_periods(&self, module: &Module) -> bool {
        module.format == Format::It && module.linear_slides && self.quirks.has(Quirk::ModPlugPeriods)
    }

    /// Impulse Tracker's own way with pitch is in force: a whole number of
    /// hertz, kept negated in the channels' periods so that larger is
    /// still lower. (ModPlug Tracker used periods: Scream Tracker's for a
    /// song with Amiga slides, its own for linear ones.)
    fn hertz(&self, module: &Module) -> bool {
        module.format == Format::It && module.pitch == Pitch::Family && !self.quirks.has(Quirk::ModPlugPeriods)
            // (ChibiTracker counts in periods, though it writes the files.)
            && !self.chibi
    }

    fn slides(&self, module: &Module) -> Slides {
        if let (Some((numerator, denominator)), true) = (module.slide_hertz, self.hertz(module)) {
            Slides::HertzSteps(numerator, denominator)
        } else if self.modplug_periods(module) {
            Slides::ModPlug
        } else if self.hertz(module) {
            if module.linear_slides { Slides::HertzLinear } else { Slides::Hertz }
        } else {
            Slides::Periods
        }
    }

    /// The period at which `note` plays `sample`, or `None` when the note
    /// is out of the format's range.
    fn note_period(&self, module: &Module, note: u8, sample: &Sample, c5_speed: u32, finetune: i8) -> Option<i32> {
        let key = note as i32 - 1;
        if !(0..120).contains(&key) {
            return None;
        }
        let fine = (finetune & 15) as usize;
        match module.pitch {
            Pitch::Family => {}
            Pitch::ProTracker => return Some(protracker_period(key, finetune, false)),
            Pitch::TunedPeriods => {
                let base = PROTRACKER_PERIODS[fine][(key % 12) as usize] as u64;
                return Some((((base << 5) >> (key / 12)) as i32).max(1));
            }
            Pitch::OctavePeriods => {
                let base = OCTAVE_PERIODS[(key % 12) as usize] as u64;
                return Some((((base << 4) >> (key / 12)) as i32).max(1));
            }
        }
        match module.format {
            Format::Xm => {
                let real = key - XM_NOTE_OFFSET + sample.relative_note as i32;
                if !(0..=118).contains(&real) {
                    return None;
                }
                // FastTracker resolves finetune to a sixteenth of a semitone.
                let fine = (finetune >> 3) as i32;
                if module.linear_slides {
                    Some(7680 - real * 64 - fine * 4)
                } else {
                    Some(fasttracker_period(real, fine * 8).max(1))
                }
            }
            Format::It if self.modplug_periods(module) => {
                Some((((OCTAVE_PERIODS[(key % 12) as usize] << 5) >> (key / 12)) as i32).max(1))
            }
            Format::It if self.hertz(module) => Some(-hertz_note(key, c5_speed)),
            Format::It if self.chibi => Some(chibi::note_period(key, c5_speed, module.linear_slides)),
            Format::Mod => Some(protracker_period(key, finetune, module.type_name == "mod")),
            Format::S3m => Some(screamtracker::period(module, key, c5_speed)),
            _ => {
                // Scream Tracker's whole-number arithmetic, remainder dropped.
                let base = (OCTAVE_PERIODS[(key % 12) as usize] as u64) << 5;
                let divisor = (c5_speed.max(1) as u64) << (key / 12);
                Some((8363 * base / divisor).clamp(1, 1 << 30) as i32)
            }
        }
    }

    /// Playback rate in Hz for a period.
    fn frequency(&self, module: &Module, period: f64, c5_speed: u32) -> f64 {
        if period < 0.0 && soundstudio::made(module) {
            return -period * soundstudio::PAL;
        }
        match module.pitch {
            Pitch::Family => {}
            _ if period <= 0.0 => return 0.0,
            Pitch::ProTracker => return PAL_CLOCK / period,
            Pitch::TunedPeriods => return c5_speed as f64 * 1712.0 / period,
            Pitch::OctavePeriods => return c5_speed as f64 * 856.0 / period,
        }
        if let Some(frequency) = fasttracker::frequency(module, period, self.quirks, self.rate) {
            return frequency;
        }
        match module.format {
            Format::Xm if module.linear_slides => 8363.0 * 2f64.powf((4608.0 - period) / 768.0),
            Format::It if self.chibi => chibi::frequency(period, c5_speed, module.linear_slides),
            Format::It if self.modplug_periods(module) => {
                if period <= 0.0 { 0.0 } else { c5_speed as f64 * 1712.0 / period }
            }
            Format::It if self.hertz(module) => {
                let frequency = (-period).max(0.0);
                if self.quirks.has(Quirk::WholeHertz) { frequency.floor() } else { frequency }
            }
            _ if period <= 0.0 => 0.0,
            Format::Mod => PAL_CLOCK / period,
            _ => PERIOD_CLOCK / period,
        }
    }

    /// A period moved by a number of semitones (up is positive).
    fn transpose(&self, module: &Module, period: f64, semitones: f64) -> f64 {
        if self.linear(module) {
            period - semitones * 64.0
        } else if self.hertz(module) {
            period * 2f64.powf(semitones / 12.0)
        } else {
            period * 2f64.powf(-semitones / 12.0)
        }
    }

    /// The module's own ways with slides and limits are in force: always
    /// for a format that borrows its rules and so has no quirks, and for
    /// the others until the listener switches quirks off.
    fn own_ways(&self, module: &Module) -> bool {
        !self.quirks.is_empty() || module.quirks.is_empty()
    }

    fn clamp_period(&self, module: &Module, period: i32) -> i32 {
        if self.chibi && module.linear_slides {
            // (The channel's own period is not held in bounds.)
            return period;
        }
        if self.linear(module) {
            return period.clamp(-32768, 32767);
        }
        if self.hertz(module) {
            return period.clamp(-i32::MAX, -1);
        }
        if let Some((lowest, highest)) = module.period_limits {
            return period.clamp(lowest.clamp(1, 1 << 24) as i32, highest.clamp(lowest.max(1), 1 << 24) as i32);
        }
        if module.format == Format::S3m && !module.amiga_limits && self.quirks.has(Quirk::St3PeriodLimits) {
            // (A note slid up to 0 stops: see `st3_stopped`.)
            return period.clamp(0, 32767);
        }
        if self.own_ways(module) && module.amiga_limits {
            // The Amiga's hardware range, in quarter periods (Scream
            // Tracker's own idea of it: B-5 down to C-3).
            match module.format {
                Format::Mod => period.clamp(113 * 4, 856 * 4),
                Format::S3m => period.clamp(453, 3424),
                _ => period.clamp(64 * 4, 32767),
            }
        } else {
            period.clamp(1, 1 << 24)
        }
    }

    // ---- notes ----------------------------------------------------------------------------

    /// The sample and note an instrument number and pattern note lead to.
    fn resolve(&self, module: &Module, instrument: usize, note: u8) -> Option<(usize, u8)> {
        if instrument == 0 || !(1..=120).contains(&note) {
            return None;
        }
        let (sample, play) = if module.use_instruments {
            let (play, sample) = *module.instruments.get(instrument - 1)?.keymap.get(note as usize - 1)?;
            (sample as usize, play)
        } else {
            (instrument, note)
        };
        if sample == 0 || sample > module.samples.len() {
            return None;
        }
        // (An AdLib instrument has no sample data but still plays.)
        let playable = self.song.waves.get(sample - 1).is_some_and(|wave| !wave.main.is_empty())
            || module.samples[sample - 1].adlib.is_some();
        playable.then_some((sample - 1, play))
    }

    /// A free background voice, or the quietest if all are busy.
    fn background_slot(&self) -> usize {
        let first = self.channels.len();
        let mut quietest = first;
        let mut level = f32::MAX;
        for (index, voice) in self.voices.iter().enumerate().skip(first) {
            if !voice.active {
                return index;
            }
            let loudness = voice.gains.target_left.abs() + voice.gains.target_right.abs();
            if loudness < level && Some(index) != self.audition {
                level = loudness;
                quietest = index;
            }
        }
        quietest
    }

    /// Panning a note that sounds, on a Gravis Ultrasound: Scream Tracker
    /// starts it over on another of the card's voices, from where it last
    /// saw it, a tick ago.
    fn ultrasound_again(&mut self, channel: usize) {
        let voice = &self.voices[channel];
        if !voice.active || voice.fresh || voice.dying || voice.halted.is_some() {
            return;
        }
        let slot = self.background_slot();
        let mut old = self.voices[channel].clone();
        (old.foreground, old.dying) = (false, true);
        self.voices[slot] = old;
        let voice = &mut self.voices[channel];
        voice.cursor.position = voice.reached;
        voice.gains = Default::default();
        voice.fresh = true;
    }

    /// Moves a channel's sounding note out of the way of a new one,
    /// according to its new-note action.
    fn displace(&mut self, module: &Module, channel: usize) {
        if !self.voices[channel].active {
            return;
        }
        let action = if module.format == Format::It && module.use_instruments {
            self.voices[channel].new_note_action
        } else {
            NewNoteAction::Cut
        };
        let slot = self.background_slot();
        let mut voice = std::mem::take(&mut self.voices[channel]);
        voice.foreground = false;
        match action {
            NewNoteAction::Cut => voice.dying = true,
            NewNoteAction::Continue => {}
            NewNoteAction::Off => voice.release(&self.song, module),
            NewNoteAction::Fade => voice.fading = true,
        }
        self.voices[slot] = voice;
    }

    /// Applies the duplicate checks of the notes a channel has sounding or
    /// left ringing, now that it plays another: each earlier note is judged
    /// by its own instrument's check, against a new note of that same
    /// instrument.
    fn check_duplicates(&mut self, module: &Module, channel: usize, instrument: usize, sample: usize, note: u8) {
        let song = self.song.clone();
        for index in 0..self.voices.len() {
            let voice = &mut self.voices[index];
            if !voice.active || voice.channel != channel || voice.instrument != instrument {
                continue;
            }
            let Some(definition) = module.instruments.get(instrument.wrapping_sub(1)) else { return };
            let duplicate = match definition.duplicate_check {
                DuplicateCheck::Note => voice.pattern_note == note,
                DuplicateCheck::Sample => voice.sample == sample,
                DuplicateCheck::Instrument => true,
                DuplicateCheck::Off => false,
            };
            if duplicate {
                match definition.duplicate_action {
                    DuplicateAction::Cut => voice.dying = true,
                    DuplicateAction::Off => voice.release(&song, module),
                    DuplicateAction::Fade => voice.fading = true,
                }
            }
        }
    }

    /// Starts `sample` playing `note` on a channel.
    fn start_note(&mut self, song: &Song, channel: usize, sample_index: usize, note: u8, pattern_note: u8) {
        let module = &song.module;
        let sample = &module.samples[sample_index];
        let state = &self.channels[channel];
        let (c5_speed, finetune) = match (module.format, state.fx) {
            // "Set finetune" retunes the note it sits beside.
            (Format::Mod, Fx::SetFinetune(value)) => {
                let finetune = if value > 7 { value as i8 - 16 } else { value as i8 };
                ((8363.0 * 2f64.powf(finetune as f64 / 96.0)).round() as u32, finetune)
            }
            (Format::Xm, Fx::SetFinetune(value)) => (sample.c5_speed, (value as i8 - 8) * 16),
            // ProTracker: a note with no instrument number plays at the
            // channel's finetune.
            (Format::Mod, _) if self.quirks.has(Quirk::ChannelFinetune) && state.cell.instrument == 0 => {
                ((8363.0 * 2f64.powf(state.finetune as f64 / 96.0)).round() as u32, state.finetune)
            }
            _ => (sample.c5_speed, sample.finetune),
        };
        let Some(period) = self.note_period(module, note, sample, c5_speed, finetune) else { return };
        // (OctaMED holds slides alone to the range: a tuned note may pass it.)
        let period = if module.med_clock.is_some() { period } else { self.clamp_period(module, period) };

        // Sample offset, when the row asks for one.
        self.channels[channel].latent_period = None;
        let state = &self.channels[channel];
        let mut offset = 0u32;
        let stacked = self.quirks.has(Quirk::StackedOffset);
        let remembered = stacked || self.quirks.has(Quirk::OffsetWithoutInstrument);
        let frames = song.sample_frames(sample_index);
        let column = (state.cell.vol_cmd == VolCmd::Offset).then(|| (state.cell.vol as u32) << 16);
        if matches!(state.fx, Fx::Offset(_)) || column.is_some() {
            let mut wanted = match state.fx {
                Fx::Offset(_) => state.high_offset + ((state.mem_offset as u32) << 8) + column.unwrap_or(0),
                _ => column.unwrap_or(0),
            };
            let state = &mut self.channels[channel];
            if stacked {
                // ProTracker adds the amount once as the note starts, and
                // once more after.
                let amount = wanted;
                let limit = protracker_length(&module.samples[sample_index], frames);
                protracker_offset(state, amount, limit);
                if state.offset_gone {
                    self.displace(module, channel);
                    return;
                }
                wanted = state.note_offset;
                protracker_offset(state, amount, limit);
            } else if remembered {
                state.note_offset = wanted;
            }
            let loop_ = module.samples[sample_index].loop_;
            let looped = loop_.kind != crate::module::LoopKind::None && loop_.end > loop_.start;
            if wanted < frames && !(looped && wanted >= loop_.end) {
                offset = wanted;
            } else {
                match module.format {
                    // FastTracker: an offset past the end plays nothing.
                    Format::Xm => {
                        self.displace(module, channel);
                        return;
                    }
                    // ProTracker goes to the loop, or off the sample's end.
                    Format::Mod if looped => offset = loop_.start,
                    Format::Mod => {
                        self.displace(module, channel);
                        return;
                    }
                    // Scream Tracker wraps an offset round the loop, and
                    // plays nothing past the end of an unlooped sample.
                    Format::S3m if looped => offset = (wanted - loop_.start) % (loop_.end - loop_.start) + loop_.start,
                    Format::S3m => {
                        self.displace(module, channel);
                        return;
                    }
                    _ => {}
                }
            }
        } else if remembered && state.cell.instrument == 0 {
            if stacked && state.offset_gone {
                self.displace(module, channel);
                return;
            }
            offset = state.note_offset.min(frames.saturating_sub(1));
        } else {
            self.channels[channel].note_offset = 0;
        }

        let instrument = if module.use_instruments { self.channels[channel].instrument } else { 0 };
        if instrument != 0 {
            self.check_duplicates(module, channel, instrument, sample_index, pattern_note);
        }
        // (What a scripted note leaves to the next.)
        let scripted = song.scripted.then(|| self.voices[channel].synth.clone());
        // Envelopes that carry continue from where the last note left them.
        let carried = self.voices[channel].active.then(|| {
            let voice = &self.voices[channel];
            (voice.volume_envelope, voice.panning_envelope, voice.pitch_envelope)
        });
        self.displace(module, channel);

        let definition = instrument.checked_sub(1).and_then(|index| module.instruments.get(index));
        let state = &mut self.channels[channel];
        state.note = note;
        state.pattern_note = pattern_note;
        state.sample = sample_index;
        state.c5_speed = c5_speed;
        state.finetune = finetune;
        state.period = period;
        if soundstudio::made(module) {
            state.mixed.start(note, finetune);
        }
        // (ProTracker keeps the glide's target from before.)
        if !self.quirks.has(Quirk::GlideTargetSticks) {
            state.target_period = period;
        }
        state.retrigger_count = 0;
        // (ChibiTracker's tremor starts over only with an instrument number.)
        if !self.chibi || state.cell.instrument != 0 {
            state.tremor_count = 0;
        }
        state.tremor_muted = false;
        // (DigiBooster leaves the vibrato where it was.)
        if state.vibrato_wave < 4 && song.module.oscillator != crate::module::Oscillator::DigiBooster && !self.chibi {
            state.vibrato_position = 0;
        }
        if state.tremolo_wave < 4 {
            state.tremolo_position = 0;
        }

        let mut voice = Voice {
            active: true,
            foreground: true,
            channel,
            sample: sample_index,
            instrument,
            pattern_note,
            in_sustain: song.waves[sample_index].sustain.is_some(),
            fade: 65536,
            fresh: true,
            cutoff: state.cutoff,
            resonance: state.resonance,
            volume_envelope_on: true,
            panning_envelope_on: true,
            pitch_envelope_on: true,
            ..Voice::default()
        };
        voice.cursor.position = (offset as u64) << FRAC_BITS;

        if let Some(definition) = definition {
            voice.new_note_action = definition.new_note_action;
            if let Some(pan) = definition.default_pan {
                state.pan = pan as i32;
                state.surround = false;
            }
            if let Some(cutoff) = definition.cutoff {
                state.cutoff = cutoff;
                voice.cutoff = cutoff;
            }
            if let Some(resonance) = definition.resonance {
                state.resonance = resonance;
                voice.resonance = resonance;
            }
            if let Some((volume, panning, pitch)) = carried {
                if definition.volume_envelope.carry {
                    voice.volume_envelope = volume;
                }
                if definition.panning_envelope.carry {
                    voice.panning_envelope = panning;
                }
                if definition.pitch_envelope.carry {
                    voice.pitch_envelope = pitch;
                }
            }
            // Pitch-pan separation spreads notes across the stereo field.
            if definition.pitch_pan_separation != 0 {
                let distance = note as i32 - 1 - definition.pitch_pan_centre as i32;
                voice.pan_offset = distance * definition.pitch_pan_separation as i32 / 8;
            }
            // Random variation of volume and panning.
            if definition.volume_swing != 0 || definition.pan_swing != 0 {
                let mut next = || {
                    self.random ^= self.random << 13;
                    self.random ^= self.random >> 17;
                    self.random ^= self.random << 5;
                    (self.random & 0xFF) as i32 - 128
                };
                voice.volume_swing = next() * definition.volume_swing as i32 / 128;
                voice.pan_offset += next() * definition.pan_swing as i32 / 128;
            }
        }
        if let Some(before) = scripted {
            self.carry_synth(song, &mut voice, before);
        }
        if self.chibi {
            // Its automatic vibrato runs on where the voice had got to.
            voice.vibrato_position = self.voices[channel].vibrato_position;
        }
        self.voices[channel] = voice;
        self.adlib_note(module, channel, sample_index);
    }

    /// A note on one of Scream Tracker's AdLib channels plays on the chip,
    /// not as a sample; beside an instrument number that is not an AdLib
    /// one, not at all.
    fn adlib_note(&mut self, module: &Module, channel: usize, sample_index: usize) {
        let Some(adlib) = self.adlib.as_deref_mut() else { return };
        let Some(opl_channel) = module.channel_settings.get(channel).and_then(|setting| setting.adlib) else { return };
        self.voices[channel].active = false;
        let state = &mut self.channels[channel];
        state.adlib_off = false;
        let glide = matches!(state.fx, Fx::TonePorta(_) | Fx::TonePortaVol(_));
        let refused = state.cell.instrument != 0 && module.samples.get(sample_index).is_none_or(|sample| sample.adlib.is_none());
        if !glide && !refused {
            adlib.note(opl_channel as usize);
        }
    }

    /// The tick's AdLib update: each AdLib channel's pitch and volume out
    /// to the chip.
    fn update_adlib(&mut self, module: &Module) {
        let Some(mut adlib) = self.adlib.take() else { return };
        for (index, state) in self.channels.iter().enumerate() {
            let Some(opl_channel) = module.channel_settings.get(index).and_then(|setting| setting.adlib) else { continue };
            let opl_channel = opl_channel as usize;
            adlib.mute(opl_channel, self.muted.get(index).copied().unwrap_or(false));
            if screamtracker::made(module) {
                let settings = adlib.instrument_of(opl_channel).and_then(|index| module.samples.get(index)).and_then(|sample| sample.adlib.as_ref());
                let volume = state.volume.clamp(0, 63) as u8;
                adlib.flush(opl_channel, volume, settings);
                continue;
            }
            if self.tick == 0 && state.cell.vol_cmd == VolCmd::Volume {
                adlib.volume_changed(opl_channel);
            }
            if matches!(state.fx, Fx::VolSlide(_) | Fx::VibratoVol(_) | Fx::TonePortaVol(_)) {
                adlib.volume_changed(opl_channel);
            }
            let period = if state.adlib_off || state.period <= 0 {
                0
            } else {
                let period = effects::bend(state.period, -state.vibrato_delta, Slides::Periods) as f64;
                let period = if state.arpeggio_semitones != 0 {
                    match st3_arpeggio(module, state) {
                        Some(period) => period as f64,
                        None => self.transpose(module, period, state.arpeggio_semitones as f64),
                    }
                } else {
                    period
                };
                period.max(1.0) as u32
            };
            let volume = state.volume.clamp(0, 63) as u8;
            let settings = adlib.instrument_of(opl_channel).and_then(|index| module.samples.get(index)).and_then(|sample| sample.adlib.as_ref());
            adlib.update(opl_channel, period, volume, settings);
        }
        self.adlib = Some(adlib);
    }

    /// ProTracker: an instrument number with no note to start, or beside
    /// a glide. A sounding sample plays its loop out and the new one takes
    /// over from its own loop; a stopped channel whose new sample loops
    /// starts it afresh, at the pitch it was left at.
    fn protracker_swap(&mut self, song: &Song, channel: usize, sample: usize) {
        let voice = &mut self.voices[channel];
        if voice.active && !voice.dying {
            voice.swap = (voice.sample != sample).then_some(sample);
        } else if song.waves.get(sample).is_some_and(|wave| wave.main.loops()) {
            // A stopped note still loops its silent word, so the swap
            // comes at once, at the pitch it was left at (and a glide's
            // note glides on from there).
            self.channels[channel].sample = sample;
            self.restart_stopped(song, channel);
            // From the new sample's loop, as Paula takes it up.
            if let Some(wave) = song.waves.get(sample) {
                self.voices[channel].cursor.position = (wave.main.loop_start as u64) << FRAC_BITS;
            }
        }
    }

    /// Scream Tracker takes up an instrument named without a note (or
    /// with a glide's) at once: the sounding note goes on from where it
    /// is in the new sample's data, at the same pitch, and a glide's
    /// note is found at the new sample's speed.
    fn scream_tracker_swap(&mut self, song: &Song, channel: usize, sample: usize) {
        let Some(wave) = song.waves.get(sample) else { return };
        let new = &song.module.samples[sample];
        if new.adlib.is_some() {
            return;
        }
        let state = &mut self.channels[channel];
        state.sample = sample;
        state.c5_speed = new.c5_speed;
        let voice = &mut self.voices[channel];
        if !voice.active || voice.dying || voice.sample == sample {
            return;
        }
        voice.sample = sample;
        let wave = &wave.main;
        let position = voice.cursor.position >> FRAC_BITS;
        if wave.loops() {
            if position >= wave.loop_end as u64 {
                let length = ((wave.loop_end - wave.loop_start) as u64) << FRAC_BITS;
                let past = voice.cursor.position - ((wave.loop_end as u64) << FRAC_BITS);
                voice.cursor.position = ((wave.loop_start as u64) << FRAC_BITS) + past % length.max(1);
            }
        } else if position >= wave.end as u64 {
            voice.active = false;
        }
    }

    /// Starts the channel's sample again from the top at the pitch the
    /// channel was left at, as when it last played.
    fn restart_stopped(&mut self, song: &Song, channel: usize) {
        let state = &self.channels[channel];
        let (sample, period, target, note, pattern_note) =
            (state.sample, state.period, state.target_period, state.note, state.pattern_note);
        if note == 0 || period == 0 || sample >= song.module.samples.len() {
            return;
        }
        let volume = state.volume;
        self.start_note(song, channel, sample, note, pattern_note);
        let state = &mut self.channels[channel];
        state.period = period;
        state.target_period = target;
        state.volume = volume;
    }

    /// Frames until the first pending ProTracker sample swap falls due,
    /// at most `frames`. Each voice with a swap notes how many frames it
    /// has to go and where past its end it will then be.
    fn frames_to_swap(&mut self, song: &Song, frames: usize) -> usize {
        if !self.quirks.has(Quirk::SampleSwap) {
            return frames;
        }
        let paula = self.amiga != Amiga::Off && song.module.amiga;
        let mut frames = frames;
        for index in 0..self.voices.len() {
            let voice = &mut self.voices[index];
            voice.swap_due = 0;
            if voice.swap.is_none() || voice.dying {
                continue;
            }
            let Some(wave) = song.waves.get(voice.sample).map(|prepared| &prepared.main) else { continue };
            let end = (if wave.loops() { wave.loop_end } else { wave.end } as u64) << FRAC_BITS;
            let (position, increment) = (voice.cursor.position, voice.cursor.increment);
            if position >= end {
                // It ran out as the last chunk ended: swap now.
                swap_in(song, voice, position - end);
                continue;
            }
            if !voice.active || increment == 0 {
                continue;
            }
            let (left, reached) = if paula && !wave.is_stereo() {
                let Some(ahead) = voice.paula.frames_to(&voice.cursor, end, frames as u64) else { continue };
                ahead
            } else {
                let left = (end - position - 1) / increment + 1;
                (left, position + left * increment)
            };
            if left as usize <= frames {
                frames = left as usize;
                voice.swap_due = left as u32;
                voice.swap_past = reached - end;
            }
        }
        frames
    }

    /// Carries out the ProTracker sample swaps that fell due at the end of
    /// a chunk of `frames` frames.
    fn swap_samples(&mut self, song: &Song, frames: usize) {
        if !self.quirks.has(Quirk::SampleSwap) {
            return;
        }
        for voice in self.voices.iter_mut() {
            if voice.swap_due != 0 && voice.swap_due as usize == frames {
                let past = voice.swap_past;
                swap_in(song, voice, past);
            }
            voice.swap_due = 0;
        }
    }

    /// Handles the note, instrument and volume columns of a channel's cell.
    fn trigger(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let cell = self.channels[channel].cell;
        let fx = self.channels[channel].fx;
        if module.format == Format::It {
            return self.trigger_impulse(song, channel);
        }
        let has_note = (1..=120).contains(&cell.note);
        let glide =
            matches!(fx, Fx::TonePorta(_) | Fx::TonePortaVol(_) | Fx::Retune(_)) || cell.vol_cmd == VolCmd::TonePorta;
        let sounding = self.voices[channel].active && !self.voices[channel].dying;

        if cell.instrument != 0 {
            let state = &mut self.channels[channel];
            state.instrument = cell.instrument as usize;
            // An instrument number puts ProTracker's moved start back.
            if self.quirks.has(Quirk::StackedOffset) {
                state.note_offset = 0;
                state.offset_gone = false;
            }
            let note = if has_note { cell.note } else { state.pattern_note };
            let instrument = state.instrument;
            let found = self.resolve(module, instrument, note).or_else(|| {
                // With no note to look up, a plain sample number still
                // names its sample.
                (!module.use_instruments && instrument <= module.samples.len()).then_some((instrument - 1, note))
            });
            if let Some((sample_index, _)) = found {
                let sample = &module.samples[sample_index];
                let state = &mut self.channels[channel];
                state.volume = sample.volume as i32;
                if self.quirks.has(Quirk::ChannelFinetune) && module.format == Format::Mod {
                    state.finetune = sample.finetune;
                }
                if let Some(pan) = sample.panning {
                    state.pan = pan as i32;
                    state.surround = false;
                }
            }
            if let (Some((sample_index, _)), Some(adlib)) = (found, self.adlib.as_deref_mut()) {
                if let Some(opl_channel) = module.channel_settings.get(channel).and_then(|setting| setting.adlib) {
                    adlib.instrument(opl_channel as usize, sample_index, module.samples[sample_index].adlib.as_ref());
                }
            }
            if let Some((sample_index, _)) = found {
                if self.quirks.has(Quirk::SampleSwap) && (!has_note || glide) {
                    self.protracker_swap(song, channel, sample_index);
                }
                if module.format == Format::S3m && module.pitch == Pitch::Family && (!has_note || glide) {
                    self.scream_tracker_swap(song, channel, sample_index);
                }
            }
            if module.lone_instrument_restarts_envelopes && module.use_instruments && (!has_note || glide) {
                self.lone_instrument(module, channel, !has_note);
            }
            // An instrument number beside a sounding note starts its
            // envelopes over (FastTracker's "ghost" instruments).
            if (!has_note || glide) && sounding && module.format == Format::Xm {
                let voice = &mut self.voices[channel];
                voice.volume_envelope = EnvelopeCursor::default();
                voice.panning_envelope = EnvelopeCursor::default();
                voice.key_off = false;
                voice.fading = false;
                voice.fade = 65536;
            }
        }

        // (A ProTracker swap may have brought a stopped note back.)
        let sounding = if self.quirks.has(Quirk::SampleSwap) {
            self.voices[channel].active && !self.voices[channel].dying
        } else {
            sounding
        };

        // ProTracker moves the start along on a row with no note to start
        // (or a glide's), as on any other.
        if self.quirks.has(Quirk::StackedOffset) && matches!(fx, Fx::Offset(_)) && (!has_note || (glide && sounding)) {
            let index = if cell.instrument != 0 { cell.instrument as usize - 1 } else { self.channels[channel].sample };
            if let Some(sample) = module.samples.get(index) {
                let limit = protracker_length(sample, song.sample_frames(index));
                let state = &mut self.channels[channel];
                let amount = state.high_offset + ((state.mem_offset as u32) << 8);
                protracker_offset(state, amount, limit);
            }
        }

        // Scream Tracker's glide never moves the sample along: one that ran
        // to its end stays there, silent, until a note without a glide
        // (a note-off leaves it at the top instead).
        let ran_out = glide
            && module.format == Format::S3m
            && self.quirks.has(Quirk::St3PeriodLimits)
            && !self.voices[channel].active
            && !self.voices[channel].dying
            && self.channels[channel].period != 0;
        // One a note-off parked at its top plays again from there, but at
        // the pitch it had, gliding on to the note.
        let parked = glide
            && module.format == Format::S3m
            && self.quirks.has(Quirk::St3PeriodLimits)
            && !sounding
            && self.voices[channel].dying
            && self.channels[channel].period != 0;
        if has_note {
            let instrument = self.channels[channel].instrument;
            match self.resolve(module, instrument, cell.note) {
                Some((sample_index, note)) if glide && (sounding || ran_out) => {
                    // Glide to the note on the sample already playing.
                    let state = &self.channels[channel];
                    let sample = &module.samples[state.sample.min(module.samples.len() - 1)];
                    let _ = sample_index;
                    if let Some(period) = self.note_period(module, note, sample, state.c5_speed, state.finetune) {
                        let period = self.clamp_period(module, period);
                        let state = &mut self.channels[channel];
                        state.target_period = period;
                        state.pattern_note = cell.note;
                    }
                }
                Some((sample_index, note)) if parked => {
                    let period = self.channels[channel].period;
                    self.start_note(song, channel, sample_index, note, cell.note);
                    let state = &mut self.channels[channel];
                    state.target_period = state.period;
                    state.period = period;
                }
                Some((sample_index, note)) => self.start_note(song, channel, sample_index, note, cell.note),
                None => {
                    // A note with nothing to play it silences the channel.
                    if !glide {
                        self.voices[channel].dying = true;
                    }
                }
            }
        } else {
            if matches!(cell.note, NOTE_OFF | NOTE_CUT) {
                self.channels[channel].adlib_off = true;
            }
            match cell.note {
                // Scream Tracker's note-off parks even a finished sample
                // at its top, where a glide takes it up again.
                NOTE_OFF if module.format == Format::S3m && !self.voices[channel].active => {
                    self.voices[channel].dying = true;
                }
                NOTE_OFF => self.key_off(song, channel),
                NOTE_CUT => self.voices[channel].dying = true,
                NOTE_FADE => self.voices[channel].fading = true,
                _ => {}
            }
        }

        let state = &mut self.channels[channel];
        match cell.vol_cmd {
            VolCmd::Volume => {
                state.volume = (cell.vol as i32).min(64);
            }
            VolCmd::Panning => {
                state.pan = (cell.vol as i32 * 4).min(255);
                state.surround = false;
            }
            VolCmd::FineUp | VolCmd::FineDown => {
                let amount = recall(&mut state.mem_volcol_slide, cell.vol) as i32;
                let amount = if module.format == Format::Xm { cell.vol as i32 } else { amount };
                let delta = if cell.vol_cmd == VolCmd::FineUp { amount } else { -amount };
                state.volume = (state.volume + delta).clamp(0, 64);
            }
            VolCmd::VibratoSpeed => state.vibrato_speed = cell.vol,
            _ => {}
        }
    }

    /// An instrument number with no note (or with one glided to), in a
    /// song where that starts the sounding note's envelopes and fade
    /// over: the note keeps its sample, whose default volume returns when
    /// there is no note.
    fn lone_instrument(&mut self, module: &Module, channel: usize, default_volume: bool) {
        let state = &mut self.channels[channel];
        if let Some(sample) = module.samples.get(state.sample).filter(|_| default_volume) {
            state.volume = sample.volume as i32;
        }
        let voice = &mut self.voices[channel];
        voice.reset_envelopes();
        voice.fading = false;
        voice.fade = 65536;
    }

    /// A tick of OctaMED's hold and decay, which its player counts itself: a
    /// note is held for so many ticks, and on into each row that has an
    /// instrument number and no note, or a note to slide to; then it loses
    /// its decay in volume every tick, or with no decay is cut. (A synthetic
    /// one goes on where the decay says in its level's script.) A note started
    /// over on a later tick is held for longer by as many ticks as went by, or
    /// as if new if its time was up.
    fn med_hold(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        let cell = self.channels[channel].cell;
        let delay = self.channels[channel].delay;
        let has_note = (1..=120).contains(&cell.note);
        let glide = matches!(self.channels[channel].fx, Fx::TonePorta(_) | Fx::TonePortaVol(_))
            || cell.vol_cmd == VolCmd::TonePorta;
        let begins = self.tick == 0 && self.pass == 0;
        let next = if begins { self.next_cell(module, channel) } else { None };
        let state = &mut self.channels[channel];
        if begins {
            if cell.instrument != 0 {
                (state.med.hold, state.med.decay) =
                    module.med_holds.get(cell.instrument as usize - 1).copied().unwrap_or_default();
            }
            if cell.effect == EFFECT_HOLD {
                (state.med.hold, state.med.decay) = (cell.param & 0x0F, cell.param >> 4);
            }
        }
        // (The player keeps the count in a signed byte.)
        let held = |hold: u8| (1..128).contains(&hold).then_some(hold as u32);
        let starts = has_note && !glide && self.pass == 0;
        if starts && self.tick == 0 {
            // Before a late note, the count is the last one's.
            state.med.left = held(state.med.hold);
        }
        let goes_on = next.is_some_and(|next| {
            let slides = next.effect == 3 || next.vol_cmd == VolCmd::TonePorta;
            if next.note == 0 { next.instrument != 0 } else { slides }
        });
        let again = self.tick > 0 && self.voices[channel].fresh;
        if let Some(left) = &mut state.med.left {
            if goes_on {
                *left += self.speed;
            }
            if *left > 0 {
                *left -= 1;
            } else {
                state.med.left = None;
                let voice = &mut self.voices[channel];
                let synthetic = module.instruments.get(voice.instrument.wrapping_sub(1)).is_some_and(|instrument| instrument.synth.is_some());
                if again {
                    // Started over on this very tick.
                } else if synthetic {
                    synth::synth_decay(song, voice, state.med.then);
                } else {
                    state.med.fading = state.med.then;
                    if state.med.then == 0 {
                        voice.active = false;
                    }
                }
            }
        }
        if again {
            state.med.left = state.med.left.map_or(held(state.med.hold), |left| Some(left + self.tick));
        }
        if again || (starts && self.tick == delay) {
            (state.med.then, state.med.fading) = (state.med.decay, 0);
        }
        if state.med.fading != 0 {
            state.volume = (state.volume - state.med.fading as i32).max(0);
            if state.volume == 0 {
                state.med.fading = 0;
            }
        }
    }

    /// Channels 1 and 5, 2 and 6 and so on are mixed into one of Paula's
    /// channels in the five to eight channel mode, and have its volume: the
    /// last one either of them wrote there. Instrument numbers write first,
    /// then volume commands, then slides. Only an instrument number, or a
    /// note cut, sets what a channel's slides start from, so that a slide
    /// writes the same volume on every tick.
    fn med_pairs(&mut self, module: &Module) {
        let begins = self.tick == 0;
        let new_row = begins && self.pass == 0;
        let mut paula = [0; 4];
        for (volume, state) in paula.iter_mut().zip(&self.channels) {
            *volume = state.med.paula;
        }
        if new_row {
            for (index, state) in self.channels.iter_mut().enumerate() {
                if state.cell.instrument != 0 {
                    (paula[index % 4], state.med.slides_from) = (64, 64);
                }
            }
            for (index, state) in self.channels.iter().enumerate() {
                match (state.fx, state.cell.vol_cmd) {
                    (Fx::SetVolume(volume), _) => paula[index % 4] = volume.min(64) as i32,
                    (_, VolCmd::Volume) => paula[index % 4] = state.cell.vol.min(64) as i32,
                    _ => {}
                }
            }
        }
        let slides = !begins || module.fast_volume_slides;
        for (index, state) in self.channels.iter_mut().enumerate() {
            let from = state.med.slides_from;
            let beside = match state.cell.vol_cmd {
                VolCmd::SlideUp if slides => Some(state.cell.vol as i32),
                VolCmd::SlideDown if slides => Some(-(state.cell.vol as i32)),
                VolCmd::FineUp if begins => Some(state.cell.vol as i32),
                VolCmd::FineDown if begins => Some(-(state.cell.vol as i32)),
                _ => None,
            };
            let by = match state.fx {
                Fx::VolSlide(by) | Fx::TonePortaVol(by) | Fx::VibratoVol(by) if slides => {
                    Some(if by >= 16 { (by >> 4) as i32 } else { -(by as i32) })
                }
                Fx::FineVolUp(by) if begins => Some(by as i32),
                Fx::FineVolDown(by) if begins => Some(-(by as i32)),
                _ => beside,
            };
            if let Some(by) = by {
                paula[index % 4] = (from + by).clamp(0, 64);
            }
            if state.fx == Fx::NoteCut(self.tick as u8) {
                state.med.slides_from = 0;
            }
        }
        for (index, state) in self.channels.iter_mut().enumerate() {
            (state.med.paula, state.volume) = (paula[index % 4], paula[index % 4]);
        }
    }

    /// The cell a channel is to play on the row after this one, once that is
    /// decided. After the song's last it is the first again.
    fn next_cell(&self, module: &Module, channel: usize) -> Option<Cell> {
        let mut rest = module.orders.iter().skip(self.next_order).chain(&module.orders);
        let next = rest.find(|&&entry| entry != ORDER_SKIP && entry != ORDER_END)?;
        module.cell(*next as usize, self.next_row, channel).copied()
    }

    /// Releases a channel's key.
    fn key_off(&mut self, song: &Song, channel: usize) {
        let module = &song.module;
        if !self.voices[channel].active {
            return;
        }
        self.voices[channel].release(song, module);
        // FastTracker: without a volume envelope, key-off is a cut.
        if module.format == Format::Xm {
            let has_envelope = module
                .instruments
                .get(self.voices[channel].instrument.wrapping_sub(1))
                .is_some_and(|instrument| instrument.volume_envelope.enabled);
            if !has_envelope {
                self.channels[channel].volume = 0;
            }
        }
    }

    // ---- voices, once per tick --------------------------------------------------------------

    /// Brings every voice's pitch, level and filter up to date.
    fn update_voices(&mut self, song: &Song) {
        let module = &song.module;
        let linear = self.linear(module);
        let rule = self.slides(module);
        let master = module.mix_volume as f32 / 128.0 * if self.quirks.has(Quirk::ModPlugLevels) {
            // ModPlug turned the level down as channels were added.
            const PRE_AMP: [u8; 16] =
                [0x60, 0x60, 0x60, 0x70, 0x80, 0x88, 0x90, 0x98, 0xA0, 0xA4, 0xA8, 0xAC, 0xB0, 0xB4, 0xB8, 0xBC];
            64.0 / PRE_AMP[module.channels.clamp(1, 31) / 2] as f32
        } else {
            1.0
        };
        // FastTracker ramps every change of volume over 5 ms.
        let (normal, fresh) = if module.format == Format::Xm { (200, 200) } else { (700, 2500) };
        let ramp_normal = if self.ramping { (self.rate / normal).max(1) } else { 0 };
        let ramp_fresh = if self.ramping { (self.rate / fresh).max(1) } else { 0 };
        let tick_frames = self.tick_frames();
        // Words sent to an Ultrasound so far, and the voices it is to start.
        let (mut card_busy, mut card_starts) = (0u32, 0u64);

        // Slides that carry on from row to row (synthetic formats).
        self.auto_slides();

        let impulse = impulse::exactly(module) && (self.hertz(module) || self.chibi);

        // Channels pass their state on to the notes they still control.
        for (index, state) in self.channels.iter_mut().enumerate() {
            let voice = &mut self.voices[index];
            if !voice.active || !voice.foreground {
                state.level = [0.0; 2];
                continue;
            }
            let unwritten = std::mem::take(&mut state.unwritten) && !voice.fresh;
            let last = (voice.period, voice.arpeggio);
            voice.period = if state.vibrato_split != 0 {
                let first = effects::bend(state.period, -state.vibrato_split, rule);
                effects::bend(first, state.vibrato_split - state.vibrato_delta, rule)
            } else {
                effects::bend(state.period, -state.vibrato_delta, rule)
            };
            voice.arpeggio = state.arpeggio_semitones;
            if voice.halted.is_some_and(|pitch| pitch != (state.period, state.vibrato_delta, state.arpeggio_semitones)) {
                voice.halted = None;
            }
            if voice.arpeggio != 0 && module.format == Format::Mod && module.pitch == Pitch::Family {
                // ProTracker finds the note its period is in the table, and
                // plays the table's period for the note so many above.
                voice.period = protracker_arpeggio(
                    voice.period,
                    voice.arpeggio,
                    state.finetune,
                    self.quirks.has(Quirk::ArpeggioWraparound),
                    module.type_name == "mod",
                );
                voice.arpeggio = 0;
            }
            if unwritten {
                (voice.period, voice.arpeggio) = last;
            }
            if voice.arpeggio != 0 && module.format == Format::S3m && module.pitch == Pitch::Family {
                // Scream Tracker plays the note so many above the channel's
                // last, straight from its table.
                if let Some(period) = st3_arpeggio(module, state) {
                    voice.period = period;
                    voice.arpeggio = 0;
                }
            }
            voice.c5_speed = state.c5_speed;
            voice.volume = if state.tremor_muted { 0 } else { (state.volume + state.tremolo_delta).clamp(0, 64) };
            voice.channel_volume = state.channel_volume;
            if state.ft.held_pan.is_some()
                && fasttracker::definition(module, voice.instrument).is_some_and(|instrument| instrument.panning_envelope.enabled)
            {
                state.ft.held_pan = None;
            }
            voice.pan = state.ft.held_pan.unwrap_or(state.pan) + state.panbrello_delta;
            if impulse {
                voice.pan = (impulse::whole_pan(state.pan) + state.panbrello_delta).clamp(0, 256);
            }
            voice.surround = state.surround;
            voice.cutoff = state.cutoff;
            voice.resonance = state.resonance;
        }
        self.update_adlib(module);

        let muted = &self.muted;
        let global = self.global_volume as f32 / 128.0;
        let latching = self.latches_global(module);
        let separation = self.separation * module.pan_separation as f32 / 128.0;
        for index in 0..self.voices.len() {
            if !self.voices[index].active {
                if module.format == Format::Xm && index < self.channels.len() {
                    self.voices[index].fasttracker_idle(module, self.quirks);
                }
                continue;
            }
            {
                let voice = &mut self.voices[index];
                // (A muted one's volume is still up on an Ultrasound, and takes
                // the time to be let go.)
                let up = module.ultrasound.is_some() && voice.volume_set != ultrasound::CLOSED;
                if voice.dying && voice.gains.is_silent() && !up && (voice.stopping || !voice.foreground) {
                    voice.active = false;
                    continue;
                }
            }
            let mut voice = std::mem::take(&mut self.voices[index]);
            // A synthetic instrument's scripts take their turn, which may
            // change the voice's sample.
            self.run_synth(song, &mut voice);
            let sample = &module.samples[voice.sample.min(module.samples.len().saturating_sub(1))];
            let instrument = voice.instrument.checked_sub(1).and_then(|at| module.instruments.get(at));

            // Envelopes and fade-out.
            let mut envelope_volume = 1.0f32;
            let mut envelope_pan = 0i32;
            // FastTracker 2's panning envelope, in 8.8 fixed point.
            let mut ft2_pan: Option<i32> = None;
            let mut pitch_semitones = 0.0f64;
            let mut pitch_slide = 0;
            let mut filter_scale = 1.0f32;
            // ChibiTracker takes its step of the fade once the tick's
            // level is worked out: that level, before it.
            let mut faded_after: Option<i32> = None;
            // Where envelopes stand still on a row's first tick, they are
            // read all the same, and put back where they were.
            let resting = (module.envelopes_skip_first_tick && self.tick == 0 && self.pass == 0)
                .then(|| (voice.volume_envelope, voice.panning_envelope, voice.pitch_envelope));
            if let Some(instrument) = instrument {
                let fasttracker = module.format == Format::Xm;
                // Impulse Tracker's envelopes learn of a key-off a tick
                // late, and its envelope switches (`S77`..`S7C`) overrule
                // the instrument's own.
                // (ChibiTracker's learn of it at once.)
                let chibi = self.chibi;
                let released = if fasttracker || chibi { voice.key_off } else { voice.was_key_off };
                // (FastTracker's envelopes and fade are worked out apart.)
                if fasttracker {
                    let sounding = !voice.dying || !voice.foreground;
                    let exact = latching;
                    (envelope_volume, envelope_pan) =
                        voice.fasttracker_envelopes(instrument, sounding, self.quirks, exact);
                    if exact {
                        ft2_pan = Some(envelope_pan);
                        envelope_pan = 0;
                    }
                }
                let runs = |envelope: &crate::module::Envelope, switched_on: bool| {
                    switched_on && !fasttracker && !envelope.points.is_empty()
                };
                // Switched off, an Impulse Tracker envelope does not go
                // away: it stops where it is and goes on being applied
                // (unless it never started).
                let paused = |envelope: &crate::module::Envelope, cursor: &EnvelopeCursor| {
                    // (ChibiTracker's does go away.)
                    if fasttracker || chibi || !envelope.enabled { None } else { cursor.held(envelope) }
                };
                let skips = self.quirks.has(Quirk::EnvelopesSkipTicks);
                let step = |cursor: &mut EnvelopeCursor, envelope: &crate::module::Envelope| {
                    if chibi {
                        chibi::step_envelope(cursor, envelope, released)
                    } else {
                        cursor.step(envelope, released, fasttracker, skips)
                    }
                };
                if runs(&instrument.volume_envelope, voice.volume_envelope_on) {
                    let (value, ended) = step(&mut voice.volume_envelope, &instrument.volume_envelope);
                    envelope_volume = value / 64.0;
                    if ended && module.format == Format::It {
                        // The envelope's end starts the fade; ending on
                        // silence ends the note.
                        voice.fading = true;
                        if value <= 0.0 {
                            voice.dying = true;
                            voice.fade = 0;
                        }
                    }
                } else if let Some(value) = paused(&instrument.volume_envelope, &voice.volume_envelope) {
                    envelope_volume = value / 64.0;
                }
                if runs(&instrument.panning_envelope, voice.panning_envelope_on) {
                    let (value, _) = step(&mut voice.panning_envelope, &instrument.panning_envelope);
                    envelope_pan = if impulse { (value - 32.0).floor() as i32 } else { (value - 32.0) as i32 };
                } else if let Some(value) = paused(&instrument.panning_envelope, &voice.panning_envelope) {
                    envelope_pan = if impulse { (value - 32.0).floor() as i32 } else { (value - 32.0) as i32 };
                }
                let pitch = if runs(&instrument.pitch_envelope, voice.pitch_envelope_on) {
                    Some(step(&mut voice.pitch_envelope, &instrument.pitch_envelope).0)
                } else {
                    paused(&instrument.pitch_envelope, &voice.pitch_envelope)
                };
                if let Some(value) = pitch {
                    if instrument.pitch_envelope.filter {
                        filter_scale = value / 64.0;
                    } else {
                        pitch_semitones = (value as f64 - 32.0) * 0.5;
                        // In sixty-fourths of a semitone, rounded down.
                        pitch_slide = (((value - 32.0) * 256.0) as i32) >> 3;
                    }
                }
                if voice.fading && !fasttracker {
                    faded_after = chibi.then_some(voice.fade);
                    voice.fade -= instrument.fadeout as i32;
                }
            }
            if let Some((volume, panning, pitch)) = resting {
                (voice.volume_envelope, voice.panning_envelope, voice.pitch_envelope) = (volume, panning, pitch);
            }
            voice.fade -= voice.audition_fade;
            // Impulse Tracker's fade level counts only while fading: a
            // note taken out of its fade is back at full level. The same
            // goes for a FastTracker channel, whose faded note also plays
            // on unheard, for a later row to bring back.
            let lasting = module.format == Format::Xm && voice.foreground;
            let lasts = lasting && !fasttracker::exactly(module);
            let held = !voice.fading && voice.audition_fade == 0;
            let fade = if (module.format == Format::It || lasts) && held { 65536 } else { voice.fade };
            let fade = faded_after.unwrap_or(fade);
            if fade <= 0 {
                voice.fade = 0;
                voice.dying |= !lasting;
            }
            voice.was_key_off = voice.key_off;

            // Pitch: period, arpeggio, envelope, automatic vibrato.
            let mut period = voice.synth.retune(voice.period as f64);
            if voice.arpeggio != 0 {
                period = self.transpose(module, period, voice.arpeggio as f64);
            }
            if self.chibi {
                // The envelope and the automatic vibrato are both amounts
                // taken off the period.
                let slid = period - f64::from(pitch_slide);
                let vibrato = chibi::auto_vibrato(&mut voice, sample);
                period = slid - f64::from(vibrato);
                // ChibiTracker writes a channel's pitch to its note anew
                // each tick, but a note left behind keeps what its vibrato
                // did to it, tick upon tick.
                if !voice.foreground {
                    voice.period -= vibrato;
                }
            } else if impulse {
                // The envelope and the automatic vibrato are both slides, by
                // Impulse Tracker's own tables and on whole hertz.
                let mut pitch = period.ceil().clamp(-i32::MAX as f64, -1.0) as i32;
                pitch = crate::tables::hertz_linear_slide(pitch, pitch_slide);
                let vibrato = voice.auto_vibrato_impulse(sample, &mut self.impulse_seed);
                pitch = crate::tables::hertz_linear_slide(pitch, vibrato);
                period = pitch as f64;
            } else if pitch_semitones != 0.0 {
                period = self.transpose(module, period, pitch_semitones);
            }
            // Automatic vibrato bends by a musical interval whichever way
            // the song counts its periods.
            let source = voice.vibrato_sample.map_or(sample, |index| &module.samples[index]);
            let vibrato = if impulse { 0.0 } else { voice.auto_vibrato(module.format, source) };
            if vibrato != 0.0 || (module.format == Format::Xm && source.vibrato.depth != 0) {
                // (FastTracker's is a plain addition to the period.)
                period = if module.format == Format::Xm { period + vibrato } else { self.transpose(module, period, -vibrato / 64.0) };
                // (And past its longest period FastTracker 2 stops the note.)
                if module.in_fasttracker() && module.type_name != "mo3" && !module.by_modplug() && (period as i64 as u16) >= 32000 {
                    period = 0.0;
                }
            }
            let in_hertz = self.hertz(module) || period < 0.0 && soundstudio::made(module);
            let period = if linear || in_hertz || module.format == Format::Xm { period } else { period.max(1.0) };
            // Scream Tracker limits only the pitch heard, not the channel's.
            let period = if module.format == Format::S3m && self.quirks.has(Quirk::St3PeriodLimits) {
                // As a sixteen-bit speed: 0 stops the note, and below 0 is
                // read as far beyond the top.
                let (lowest, highest) = if module.amiga_limits { (453.0, 3424.0) } else { (64.0, 32767.0) };
                match voice.period {
                    0 => 0.0,
                    ..0 => highest,
                    _ => period.clamp(lowest, highest),
                }
            } else {
                period
            };
            let frequency = self.frequency(module, period, voice.c5_speed) * self.pitch_factor;
            let step = (frequency / self.rate as f64).clamp(0.0, 1024.0);
            let scream = module.format == Format::S3m && module.pitch == Pitch::Family && self.quirks.has(Quirk::St3PeriodLimits);
            let own = voice.foreground && voice.channel < self.channels.len();
            let (multi, st2) = (own && multitracker::made(module), own && screamtracker2::made(module));
            let xt = xtracker::made(module) && (voice.channel < self.channels.len());
            let (poly, composer) = (own && polytracker::made(module), own && composer669::made(module));
            let digi = digitrakker::made(module) && voice.channel < self.channels.len();
            let (ultra, far) = (ultratracker::made(module), farandole::made(module));
            let orph = own && orpheus::made(module);
            let unis = own && unis669::made(module);
            let card_before = voice.coming.unwrap_or(voice.cursor.increment);
            voice.cursor.increment = if voice.halted.is_some() {
                0
            } else if xt {
                self.xt_increment(&voice)
            } else if multi {
                self.multi_increment(song, &voice)
            } else if st2 {
                self.st2_increment(song, &voice)
            } else if poly {
                self.poly_increment(&voice)
            } else if composer {
                self.composer_increment(song, &voice)
            } else if unis {
                self.unis_increment(&voice)
            } else if digi && own {
                self.dt_increment(&voice)
            } else if own && ultra {
                self.ultra_increment(&voice)
            } else if own && far {
                self.far_increment(&voice)
            } else if orph {
                self.orph_increment(song, &voice)
            } else if voice.dying && !voice.foreground && (fasttracker::own(module) || own_way(module)) {
                // FastTracker 2 lets a note it has stopped fade out at the
                // pitch it had. (The trackers with a way of their own have
                // given it no other.)
                voice.cursor.increment
            } else if let (true, Some(mix_rate)) = (scream && period >= 1.0, module.mix_rate) {
                // Scream Tracker's from a frequency in whole hertz, its
                // clock over a whole period, then in sixteenths of sixteen
                // bits at its own mixing rate: the pitch that comes out.
                let hertz = crate::tables::PERIOD_CLOCK as u64 / period as u64;
                let speed = (hertz << 16) / mix_rate as u64;
                // The Sound Blaster then plays them at its own rate, a
                // million over 256 less its time constant, which in stereo
                // falls short of the 22000 Hz Scream Tracker counts on.
                let constant: u64 = if mix_rate == 22000 { 210 } else { 233 };
                repitched(((speed * 1_000_000) << (FRAC_BITS - 16)) / ((256 - constant) * self.rate as u64), self.pitch_factor)
            } else if let (true, Some(card)) = (scream && period >= 1.0, module.ultrasound) {
                repitched(ultrasound::increment(card, period as u32, voice.fresh, self.rate), self.pitch_factor)
            } else if module.in_fasttracker()
                && !self.quirks.has(Quirk::ModPlugPeriods)
                && self.pitch_factor == 1.0
            {
                // FastTracker's mixer steps in sixteenths of sixteen bits.
                // (The hair more is for a step that came from there whole.)
                ((frequency.max(0.0) * 65536.0 / self.rate as f64 * (1.0 + 1e-12)) as u64) << (FRAC_BITS - 16)
            } else if module.format == Format::It && !self.quirks.has(Quirk::ModPlugPeriods) && !self.chibi {
                // Impulse Tracker's mixers step through a sample in
                // sixteenths of sixteen bits, from a frequency in whole
                // hertz: over a long note the small shortfall adds up.
                let highest = if impulse { impulse::TOP_HERTZ } else { self.rate as f64 * 1024.0 };
                let hertz = frequency.clamp(0.0, highest) as u64;
                ((hertz << 16) / self.rate as u64) << (FRAC_BITS - 16)
            } else {
                (step * (1u64 << FRAC_BITS) as f64) as u64
            };

            // Level.
            let level_instrument = match voice.level_instrument {
                Some(number) => number.checked_sub(1).and_then(|at| module.instruments.get(at)),
                None => instrument,
            };
            let instrument_volume = level_instrument.map_or(1.0, |instrument| instrument.global_volume as f32 / 128.0);
            // (Impulse Tracker makes one whole number of the two volumes.)
            let own_volume = if impulse && level_instrument.is_some() {
                let both = sample.global_volume as i32 * (instrument_volume * 128.0) as i32;
                voice.varied_volume.unwrap_or(both >> 6) as f32 / 128.0
            } else {
                sample.global_volume as f32 / 64.0 * instrument_volume
            };
            let swing = (64 + voice.volume_swing).clamp(0, 128) as f32 / 64.0;
            // Impulse Tracker's swing may also raise a note, as far as the
            // sample's and instrument's own volumes leave room.
            let room = if module.format == Format::It {
                1.0 / (sample.global_volume as f32 / 64.0 * instrument_volume).max(1.0 / 128.0)
            } else {
                1.0
            };
            let swing = swing.min(room);
            let level = voice.volume as f32 / 64.0
                * voice.channel_volume as f32 / 64.0
                * envelope_volume
                * (fade.max(0) as f32 / 65536.0)
                * own_volume
                * swing
                * voice.synth.gain()
                * self
                    .channels
                    .get(voice.channel)
                    .and_then(|state| state.ft.global)
                    .filter(|_| voice.foreground && latching)
                    .map_or(global, |global| global as f32 / 128.0);
            let level = match module.med_clock {
                // OctaMED too, on the Amiga: the volume Paula is given.
                Some(_) if voice.synth.gain() == 1.0 && voice.foreground => {
                    let track = (voice.channel_volume * self.global_volume / 2) >> 4;
                    level.min((voice.volume as i32 * track >> 8) as f32 / 64.0)
                }
                _ => level,
            };
            // FastTracker 2 works the level out in whole numbers: envelope,
            // volume and fade (each to 64, 64 and 32768) over 2^18, then
            // the global volume over 128, out of 256; its mixer then takes
            // one off.
            let level = if latching && voice.synth.gain() == 1.0 {
                let envelope = (envelope_volume * 64.0).round() as i64;
                let global = self
                    .channels
                    .get(voice.channel)
                    .and_then(|state| state.ft.global)
                    .filter(|_| voice.foreground)
                    .map_or((global * 64.0).round() as i64, |global| global as i64 / 2);
                let held = self.channels.get(voice.channel).and_then(|state| state.ft.held).filter(|_| voice.foreground);
                let volume = held.unwrap_or(voice.volume as i32).clamp(0, 64);
                let level = (envelope * volume as i64 * (fade.max(0) as i64 / 2)) >> 18;
                let level = (level * global) >> 7;
                (level - 1).max(0) as f32 / 256.0
            } else if voice.foreground && voice.channel < self.channels.len() && screamtracker::made(module) {
                self.channels[voice.channel].st3.heard as f32 / 64.0
            } else if multi {
                self.multi_level(voice.channel)
            } else if st2 {
                self.st2_level(voice.channel)
            } else if xt && own {
                self.xt_level(voice.channel)
            } else if poly {
                self.poly_level(voice.channel)
            } else if composer {
                self.composer_level(voice.channel)
            } else if unis {
                self.unis_level(voice.channel)
            } else if digi && own {
                self.dt_level(voice.channel)
            } else if own && ultra {
                self.ultra_level(voice.channel)
            } else if own && far {
                self.far_level(voice.channel)
            } else if orph {
                self.orph_level(voice.channel)
            } else {
                level
            };
            // ChibiTracker's volumes are whole numbers out of 512.
            let level = if self.chibi && master > 0.0 { (level * master * 512.0).floor() / (master * 512.0) } else { level };
            // A note cut keeps the last it had.
            if !voice.dying {
                voice.final_volume = (level * 128.0).clamp(0.0, 128.0) as u8;
            }
            // (An Ultrasound plays a muted channel all the same, or the time
            // its volumes take would move the other channels' notes.)
            let hushed = muted.get(voice.channel).copied().unwrap_or(false);
            let carded = module.ultrasound.is_some() && sample.adlib.is_none();
            let silenced = voice.dying
                || (hushed && !carded)
                || module.channel_settings.get(voice.channel).is_some_and(|setting| setting.muted);
            // (A Scream Tracker note slid up to a period of 0 stops.)
            // (Nor does one that has been cut, until its pitch changes.)
            let stopped = module.format == Format::S3m
                && self.quirks.has(Quirk::St3PeriodLimits)
                && (voice.period == 0 || voice.halted.is_some());
            let level = if silenced || stopped { 0.0 } else { level };

            if let Some(quiet) = self.sound_blaster.and_then(|mixing| mixing.quiet(level)) {
                voice.quiet = quiet;
            }

            // Panning, with the envelope pulling towards either side.
            let mut pan = (voice.pan + voice.pan_offset).clamp(0, if impulse { 256 } else { 255 });
            if let Some(envelope) = ft2_pan {
                // FastTracker 2: the envelope's swing scaled to the room
                // on the nearer side, wrapping as its bytes do.
                let room = 128 - (pan - 128).abs();
                let add = ((envelope * (room << 3)) >> 16) as i8 as i32;
                pan = (pan + add) as u8 as i32;
            }
            if envelope_pan != 0 && impulse && !self.chibi {
                // In sixty-fourths, rounded down.
                let room = 32 - (pan / 4 - 32).abs();
                pan = (pan + ((room * envelope_pan) >> 5) * 4).clamp(0, 256);
            } else if envelope_pan != 0 {
                let room = if pan >= 128 { 256 - pan } else { pan };
                pan = (pan + envelope_pan * room / 32).clamp(0, 255);
            }
            // (All the way to a side is all the way.)
            let pan = if (module.fixed_panning || poly || composer) && pan == 255 { 256 } else { pan };
            let position = (0.5 + (pan as f32 - 128.0) / 256.0 * separation).clamp(0.0, 1.0);
            let (pan_left, pan_right) = match module.pan_law {
                // FastTracker keeps power constant across the field.
                PanLaw::EqualPower => ((1.0 - position).sqrt(), position.sqrt()),
                PanLaw::Balance => ((2.0 - 2.0 * position).min(1.0), (2.0 * position).min(1.0)),
                PanLaw::Linear => (1.0 - position, position),
            };
            let amplitude = level * master / 32768.0;
            let (mut left, mut right) = (amplitude * pan_left, amplitude * pan_right);
            // Surround is one side against the other, which come together as
            // the listener narrows the sound: in mono it is in the middle.
            let opposite = 1.0 - 2.0 * self.separation.min(1.0);
            if voice.surround {
                left = amplitude * 0.5;
                right = amplitude * 0.5 * opposite;
            }
            if module.format == Format::It && !own_way(module) && !self.quirks.has(Quirk::ModPlugLevels) && module.mix_volume > 0 && level > 0.0 {
                // Impulse Tracker works out each side's volume in whole
                // steps, (pan * mix volume * volume) >> 14 out of 16384, so a
                // voice faded almost to nothing falls silent on a side.
                let mix = module.mix_volume as i64;
                let volume = (level * 32768.0).min(32768.0) as i64;
                let full = (128 * mix) as f32;
                let scale = master / 32768.0;
                if voice.surround {
                    let side = ((volume * mix) >> 9) as f32 / full * scale;
                    (left, right) = (side, side * opposite);
                } else {
                    let pan = (position * 64.0).round() as i64;
                    left = (((64 - pan) * mix * volume) >> 14) as f32 / full * scale;
                    right = ((pan * mix * volume) >> 14) as f32 / full * scale;
                }
            }
            if let (Some(card), None) = (module.ultrasound, &sample.adlib) {
                // The card takes a new balance only as a note starts.
                let balance = match voice.balance {
                    Some(balance) if !voice.fresh => balance,
                    _ => if card.stereo { (pan >> 4) as u8 } else { 7 },
                };
                voice.balance = Some(balance);
                voice.reached = voice.cursor.position >> FRAC_BITS << FRAC_BITS;
                let volume = if silenced || stopped { ultrasound::CLOSED } else { (level * 64.0) as u8 };
                let gains = |volume: u8| {
                    let gains = if volume == ultrasound::CLOSED { (0.0, 0.0) } else { ultrasound::gains(volume as u32, balance) };
                    (gains.0 * master / 32768.0, gains.1 * master / 32768.0)
                };
                (left, right) = gains(volume);
                // A note comes in from the quietest volumes.
                let from = if voice.fresh { if volume == 1 { 2 } else { 1 } } else { voice.volume_set };
                let slides = from != volume;
                if voice.fresh && own && index < 64 {
                    card_busy += ultrasound::SET_UP;
                    card_starts |= 1 << index;
                    voice.late = card_busy;
                } else if !voice.dying {
                    // It is told its pitch when its turn comes, which is also
                    // when the driver looks where it has got to.
                    let turn = (card_busy + ultrasound::KEEP_UP / 2) as f64 * ultrasound::WORD * self.rate as f64;
                    voice.reached = (voice.cursor.position + (turn * card_before as f64) as u64) >> FRAC_BITS << FRAC_BITS;
                    voice.turn_after(turn.round() as u32, card_before);
                    card_busy += ultrasound::KEEP_UP;
                } else if slides {
                    card_busy += ultrasound::LET_GO;
                }
                card_busy += if slides { ultrasound::RAMP } else { 0 };
                if self.ramping && slides && !hushed {
                    let (ratio, frames) = ultrasound::slide(card, from, volume, self.rate);
                    let start = ultrasound::gains(from as u32, balance);
                    let start = (start.0 * master / 32768.0, start.1 * master / 32768.0);
                    voice.gains.slide(start, (left, right), ratio, frames);
                }
                voice.volume_set = volume;
                if hushed {
                    (left, right) = (0.0, 0.0);
                }
            }
            if xt {
                (left, right) = self.xt_gains(&mut voice, silenced, separation, master / 32768.0);
            }
            if digi {
                (left, right) = self.dt_gains(&mut voice, silenced, separation, master / 32768.0);
            }
            if ultra {
                (left, right) = self.ultra_gains(&mut voice, silenced, separation, master / 32768.0);
            }
            if far {
                (left, right) = self.far_gains(&mut voice, silenced, separation, master / 32768.0);
            }
            if orph && !silenced {
                (left, right) = self.orph_gains(voice.channel, separation, master / 32768.0);
            }
            if self.ramping && polytracker::made(module) {
                self.poly_ramp(&mut voice, silenced, (left, right));
            }
            let mut ramp = if voice.fresh { ramp_fresh } else { ramp_normal };
            // FastTracker: a change from one level to another, as an
            // envelope or a slide makes, is spread over the whole tick.
            let sounding = voice.gains.target_left != 0.0 || voice.gains.target_right != 0.0;
            let quick = voice.foreground && self.channels.get(voice.channel).is_some_and(|state| state.ft.quick);
            // (FastTracker 2 spreads a fall to silence, or a rise from it,
            // over the tick too.)
            let aimed = left != 0.0 || right != 0.0 || (latching && !voice.dying && voice.foreground);
            if module.format == Format::Xm && self.ramping && !voice.fresh && !quick && (sounding || latching) && aimed {
                ramp = ramp.max(tick_frames);
            }
            // ChibiTracker too spreads every change over the tick.
            if self.chibi && self.ramping && !voice.fresh && !voice.dying {
                ramp = ramp.max(tick_frames);
            }
            let started = voice.fresh;
            voice.fresh = false;
            voice.started = started;
            if voice.dying && voice.gains.is_silent() {
                voice.stopping = true;
            }
            if self.ramping && self.mmx {
                voice.gains.close_in(left, right);
            } else {
                voice.gains.aim(left, right, ramp);
            }
            if voice.foreground {
                if let Some(state) = self.channels.get_mut(voice.channel) {
                    let wave = song.waves.get(voice.sample).map(|prepared| prepared.wave(voice.in_sustain, voice.layout));
                    let over = wave.is_some_and(|wave| wave.rests && wave.is_past((voice.cursor.position >> FRAC_BITS) as u32));
                    state.level = if over { [0.0; 2] } else { [level * pan_left, level * pan_right] };
                }
            }

            // Filter.
            if self.chibi {
                let envelope = instrument
                    .filter(|instrument| instrument.pitch_envelope.filter && instrument.pitch_envelope.enabled)
                    .filter(|_| voice.pitch_envelope_on)
                    .map(|_| (filter_scale * 64.0) as u32);
                let asked = instrument.is_some_and(|instrument| instrument.cutoff == Some(127));
                match chibi::cutoff(voice.cutoff, asked, envelope) {
                    Some(cutoff) => voice.filter.set(f32::from(cutoff), voice.resonance, self.rate),
                    None => voice.filter.disable(),
                }
            } else if orpheus::made(module) {
                self.orph_filter(module, &mut voice);
            } else if module.format == Format::It {
                // Impulse Tracker's mixer multiplies the cutoff by the filter
                // envelope as a byte, 0 to 255 out of 256: wide open is 255.
                let level = (filter_scale * 256.0).min(255.0);
                let cutoff = voice.cutoff as f32 * level / 256.0;
                if voice.cutoff < 127 || voice.resonance > 0 || level < 255.0 {
                    if self.mmx {
                        voice.filter.set_whole(voice.cutoff as u32 * level as u32, voice.resonance, self.rate);
                    } else {
                        voice.filter.set(cutoff, voice.resonance, self.rate);
                    }
                } else if started {
                    // Wide open and without resonance, a note starts with
                    // no filter at all...
                    voice.filter.disable();
                }
                // ...but a filter that opens that far while the note
                // sounds stays as it last was: Impulse Tracker only looks
                // at whether to filter when a note begins.
                if started && self.mmx {
                    voice.filter.remember(impulse::filter_left_over(frequency as u32, self.rate));
                }
            }

            self.voices[index] = voice;
        }
        if module.ultrasound.is_some() {
            self.poly_wait();
        }
        // The Ultrasound's new notes start together, once every channel has
        // been seen to. Their volumes were already on their way.
        while card_starts != 0 {
            let voice = &mut self.voices[card_starts.trailing_zeros() as usize];
            card_starts &= card_starts - 1;
            card_busy += ultrasound::START;
            let frames = |words: u32| words as f64 * ultrasound::WORD * self.rate as f64;
            let late = frames(card_busy);
            voice.gains.skip(frames(card_busy - voice.late) as u32);
            voice.late = late.ceil() as u32;
            voice.cursor.position += ((late.ceil() - late) * voice.cursor.increment as f64) as u64;
        }
    }

    // ---- auditioning ---------------------------------------------------------------------------

    /// Plays one note of an instrument (or sample, where the module has no
    /// instruments) alongside the song, for trying sounds out.
    pub fn play_note(&mut self, instrument: usize, note: u8) {
        let song = self.song.clone();
        let module = &song.module;
        if let Some(slot) = self.audition.take() {
            // (If it is still there: a note of the song's may have taken the
            // place since.)
            if let Some(voice) = self.voices.get_mut(slot).filter(|voice| voice.channel == self.channels.len()) {
                voice.dying = true;
            }
        }
        // (The note as asked for: a synthetic instrument's scripts count from it.)
        let pattern_note = note;
        let Some((sample_index, note)) = self.resolve(module, instrument, note) else { return };
        let sample = &module.samples[sample_index];
        let Some(period) = self.note_period(module, note, sample, sample.c5_speed, sample.finetune) else {
            return;
        };
        let slot = self.background_slot();
        let mut voice = Voice {
            active: true,
            foreground: false,
            // Past the last channel: heard, but in no channel's scope.
            channel: self.channels.len(),
            sample: sample_index,
            instrument: if module.use_instruments { instrument } else { 0 },
            pattern_note,
            in_sustain: song.waves[sample_index].sustain.is_some(),
            fade: 65536,
            fresh: true,
            cutoff: 127,
            volume: sample.volume as i32,
            channel_volume: 64,
            pan: sample.panning.map_or(128, |pan| pan as i32),
            period,
            c5_speed: sample.c5_speed,
            volume_envelope_on: true,
            panning_envelope_on: true,
            pitch_envelope_on: true,
            ..Voice::default()
        };
        if module.format == Format::Xm {
            voice.restart_envelopes(module.instruments.get(instrument.wrapping_sub(1)));
        }
        // Looped sounds would ring for ever: let them fade.
        if song.waves[sample_index].main.loops() || voice.in_sustain {
            voice.audition_fade = 600;
        }
        self.voices[slot] = voice;
        self.audition = Some(slot);
    }
}

/// A voice's step through its sample, at the listener's own pitch.
fn repitched(increment: u64, factor: f64) -> u64 {
    if factor == 1.0 { increment } else { (increment as f64 * factor) as u64 }
}

/// Stores a non-zero parameter and returns the one in effect.
fn recall(memory: &mut u8, parameter: u8) -> u8 {
    if parameter != 0 {
        *memory = parameter;
    }
    *memory
}

/// FastTracker 2's way with global volume over one tick, channel by
/// channel. Each voice is handed the volume its channel works out, with the
/// global volume of that moment, only on a tick that touched it; a change
/// of global volume touches every voice, so those whose channels came
/// before it are handed what they had just worked out, with the old.
struct GlobalLatch {
    on: bool,
    seen: Vec<i32>,
    changed_at: Option<usize>,
}

impl GlobalLatch {
    fn new(on: bool) -> Self {
        GlobalLatch { on, seen: Vec::new(), changed_at: None }
    }

    fn after(&mut self, player: &mut Player, song: &Song, channel: usize, before: i32, set: bool) {
        if !self.on {
            return;
        }
        if self.changed_at.is_none() && (set || player.global_volume != before) {
            self.changed_at = Some(channel);
        }
        self.seen.push(player.global_volume);
        let state = &player.channels[channel];
        if self.changed_at.is_some() || state.ft.global.is_none() || player.fasttracker_touched(song, channel) {
            player.channels[channel].ft.global = Some(player.global_volume);
            player.channels[channel].ft.held = None;
        }
    }

    fn finish(self, player: &mut Player) {
        if let Some(changed_at) = self.changed_at {
            for (channel, global) in self.seen.into_iter().enumerate().take(changed_at) {
                player.channels[channel].ft.global = Some(global);
            }
        }
    }
}

/// How often an Amiga's CIA timer counts in a second.
const CIA_CLOCK: f64 = 28_375_160.0 / 40.0;

/// The CIA counts in one of OctaMED's ticks, from the tempo the loader made of
/// the song's own number: the number is found again, and the player's
/// arithmetic done with it.
fn med_counts(clock: MedClock, tempo: f64) -> f64 {
    /// What its player sets the timer to for Soundtracker's tempos, 1 to 10.
    const OLD: [u32; 10] = [2417, 4833, 7250, 9666, 12083, 14500, 16916, 19332, 21436, 24163];
    let tempo = tempo.max(1.0);
    match clock {
        MedClock::Timer => {
            // (Where an old tempo and a new one make the same beats per
            // minute, their timer counts are all but the same too.)
            let old = (1..=10u32).find(|&old| (6.0 * 1_773_447.0 / 14_500.0 / old as f64 - tempo).abs() <= 0.5);
            let count = match old {
                Some(old) => OLD[old as usize - 1],
                None => 470_000 / ((tempo * 0.264).round() as u32).max(11),
            };
            count as f64 + 1.0
        }
        MedClock::Beats(lines) => {
            let lines = lines.max(1) as u32;
            let number = (tempo * 4.0 / lines as f64).round() as u32;
            // The player runs on every fourth interrupt.
            4.0 * ((1_773_447 / (number * lines).max(1)) as f64 + 1.0)
        }
        MedClock::Microseconds => {
            let number = (tempo / 4.0).round().max(1.0) as u32;
            (625_000 / number) as f64 * 0.709379
        }
        // Of 709376 a second; by beats, ten seconds over beats and lines.
        MedClock::Mixed(None) => (470_000 / ((tempo * 0.264).round() as u32).max(8)) as f64 * CIA_CLOCK / 709_376.0 / soundstudio::PAL,
        MedClock::Mixed(Some(_)) => CIA_CLOCK * 2.5 / tempo / soundstudio::PAL,
        MedClock::EightChannel => {
            // The tempos the loader names them by, and the mix buffer of each
            // in bytes, played at period 227.
            const TEMPOS: [u32; 10] = [179, 164, 152, 141, 131, 123, 116, 110, 104, 99];
            let at = TEMPOS.iter().position(|&beats| tempo.round() as u32 >= beats).unwrap_or(9);
            (220 + 20 * at) as f64 * 227.0 / 5.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::{Loop, LoopKind, Pattern};

    /// A one-channel module with a looped sine for sample 1 and the given
    /// cells down a single pattern.
    fn module(format: Format, cells: Vec<Cell>) -> Module {
        let mut module = Module::new(format);
        module.channels = 1;
        module.channel_settings = vec![Default::default()];
        let sine: Vec<i16> =
            (0..64).map(|i| ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 20000.0) as i16).collect();
        module.samples.push(Sample {
            data: sine,
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 64 },
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            ..Sample::default()
        });
        module.patterns.push(Pattern { rows: cells.len(), cells });
        module.orders = vec![0];
        module
    }

    #[test]
    fn interleaved_output_is_the_same_music() {
        let song = Song::new(module(Format::It, vec![note(61); 4]));
        let (left, produced) = render(&mut Player::new(song.clone(), 48_000), 30_000);
        let mut pairs = vec![1.0; 60_001];
        let mut player = Player::new(song.clone(), 48_000);
        assert_eq!(player.render_interleaved(&mut pairs), produced);
        assert!(produced > 0 && produced < 30_000);
        assert!(left.iter().zip(pairs.chunks(2)).all(|(left, pair)| *left == pair[0]));
        assert_eq!(pairs[60_000], 0.0);
        let mut player = Player::new(song, 48_000);
        player.render_interleaved_i16(&mut [0; 600]);
        let voice = player.channel_voice(0).unwrap();
        assert_eq!((player.row(), player.tick()), (0, 0));
        assert_eq!((voice.note, voice.sample, voice.volume, voice.pan), (61, 0, 1.0, 0.0));
        assert!((voice.rate - 8363.0).abs() < 1.0 && player.channel_voice(1).is_none());
    }

    #[test]
    fn songs_and_players_cross_threads() {
        fn crosses<T: Send + Sync>() {}
        crosses::<Arc<Song>>();
        crosses::<Player>();
    }

    fn note(note: u8) -> Cell {
        Cell { note, instrument: 1, ..Cell::default() }
    }

    fn effect(effect: u8, param: u8) -> Cell {
        Cell { effect, param, ..Cell::default() }
    }

    fn render(player: &mut Player, frames: usize) -> (Vec<f32>, usize) {
        let mut left = vec![0.0; frames];
        let mut right = vec![0.0; frames];
        let produced = player.render(&mut left, &mut right, None);
        (left, produced)
    }

    fn crossings(samples: &[f32]) -> usize {
        samples.windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count()
    }

    #[test]
    fn channels_play_through_the_echo_until_switched_off() {
        use crate::module::{EFFECT_ECHO_SETTING, EFFECT_ECHO_SWITCH, Echo};
        let with_echo = |cells: Vec<Cell>| {
            let mut module = module(Format::It, cells);
            // 100 ms, no feedback, all but a 256th wet.
            module.echo = Some(Echo { delay: 50, feedback: 0, mix: 255, cross: 0, channels: vec![true] });
            let mut player = Player::new(Song::new(module), 48_000);
            render(&mut player, 9_600).0
        };
        let level = |samples: &[f32]| samples.iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        let mut cells = vec![note(61)];
        cells.resize(16, Cell::default());
        let plain = render(&mut Player::new(Song::new(module(Format::It, cells.clone())), 48_000), 9_600).0;

        // The note comes out a delay late.
        let echoed = with_echo(cells.clone());
        assert!(level(&echoed[..4_700]) < level(&plain) / 200.0);
        assert!(level(&echoed[4_900..]) > level(&plain) * 0.9);

        // Switched off on the first row, the channel goes straight out.
        cells[0].effect = EFFECT_ECHO_SWITCH;
        cells[0].param = 0x01;
        assert_eq!(with_echo(cells.clone()), plain);

        // A setting is changed only through a channel that feeds the echo:
        // the mix down to nothing passes the note through dry.
        cells[0] = Cell { effect: EFFECT_ECHO_SETTING, param: 0x80 | 0x40, ..note(61) };
        let dry = with_echo(cells.clone());
        assert!(level(&dry[..4_700]) > level(&plain) * 0.9);
        cells[1] = effect(EFFECT_ECHO_SETTING, 0x80 | 0x5F);
        cells[0].param = 0x01;
        cells[0].effect = EFFECT_ECHO_SWITCH;
        assert_eq!(with_echo(cells), plain);
    }

    #[test]
    fn a_song_can_be_mixed_at_its_tracker_s_own_rate() {
        // A tone of 8000 Hz a frame, on a Sound Blaster in stereo.
        let song = |mix_rate| {
            let mut module = module(Format::S3m, vec![note(61)]);
            module.mix_rate = mix_rate;
            Song::new(module)
        };
        let play = |song: Arc<Song>, native, at: f64| {
            let mut player = Player::new(song, 48_000);
            player.set_interpolation(Interpolation::Nearest);
            player.set_native_rate(native);
            player.seek_exact(at);
            assert_eq!(player.rate(), 48_000);
            let left = render(&mut player, 4_800).0;
            (left, player.frames_into_row())
        };
        // Impulse Tracker's own songs have its driver's rate, and others'
        // none.
        let mut impulse = module(Format::It, vec![note(61)]);
        impulse.type_name = "it".into();
        for (tracker, rate) in [("Impulse Tracker 2.14", Some(45_454)), ("OpenMPT 1.30", None)] {
            impulse.tracker = tracker.into();
            assert_eq!(super::native_rate(&impulse), rate);
        }
        // Where the rate is not known nothing changes.
        assert_eq!(play(song(None), true, 0.0), play(song(None), false, 0.0));
        let (dull, dull_frames) = play(song(Some(22_000)), true, 0.0);
        let (bright, bright_frames) = play(song(Some(22_000)), false, 0.0);
        assert_ne!(dull, bright);
        // In step, but for a frame of the lower rate read ahead.
        assert!(dull_frames.abs_diff(bright_frames) <= 5, "{dull_frames} {bright_frames}");
        // Seeking lands on the same sound.
        let (later, _) = play(song(Some(22_000)), true, 1_000.0 / 21_739.0);
        let start = 1_000 * 48_000 / 21_739;
        for (frame, value) in later[..1_000].iter().enumerate() {
            assert!((value - dull[start + frame]).abs() < 0.05, "{frame}");
        }
    }

    #[test]
    fn the_row_clock_counts_rows_and_frames_exactly() {
        // Speed 6 at 125: rows of 6 ticks of 960 frames at 48 kHz.
        let mut cells = vec![note(61)];
        cells.resize(8, Cell::default());
        let mut player = Player::new(Song::new(module(Format::It, cells.clone())), 48_000);
        assert_eq!((player.rows_begun(), player.frames_into_row()), (0, 0));
        render(&mut player, 5_760 + 100);
        assert_eq!((player.rows_begun(), player.frames_into_row()), (2, 100));
        // In odd pieces, the same.
        let mut player = Player::new(Song::new(module(Format::It, cells.clone())), 48_000);
        for piece in [1, 777, 4_000, 1_082] {
            render(&mut player, piece);
        }
        assert_eq!((player.rows_begun(), player.frames_into_row()), (2, 100));
        // Skipping counts as rendering does, leftovers of a tick included.
        let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
        render(&mut player, 500);
        assert_eq!(player.skip_tick(), 960);
        assert_eq!((player.rows_begun(), player.frames_into_row()), (1, 1_920));
        player.seek(0, 3);
        assert_eq!((player.rows_begun(), player.frames_into_row()), (0, 0));
    }

    #[test]
    fn skipping_a_song_through_matches_its_duration_and_reports_its_voices() {
        let mut cells = vec![note(61), Cell::default(), note(68)];
        cells.resize(16, Cell::default());
        let song = Song::new(module(Format::It, cells));
        let mut player = Player::new(song.clone(), 48_000);
        let mut rates = Vec::new();
        let mut frames = 0u64;
        loop {
            let tick = player.skip_tick();
            if tick == 0 {
                break;
            }
            frames += tick as u64;
            if player.tick == 1 {
                rates.push(player.voices_sounding().map(|voice| (voice.sample, voice.rate.round())).collect::<Vec<_>>());
            }
        }
        assert!((frames as f64 / 48_000.0 - song.duration()).abs() < 1e-6);
        assert_eq!(player.rows_begun(), 16);
        // C-5 plays the sample at its own speed; G-5 a fifth above.
        assert_eq!(rates[0], [(0, 8363.0)]);
        assert_eq!(rates[2], [(0, (8363.0 * 2f64.powf(7.0 / 12.0)).round())]);
        // The pitch factor shows.
        let mut player = Player::new(song, 48_000);
        player.set_pitch_factor(2.0);
        player.skip_tick();
        assert_eq!(player.voices_sounding().next().map(|voice| voice.rate.round()), Some(16_726.0));
    }

    #[test]
    fn a_note_plays_at_its_pitch() {
        let mut cells = vec![note(61)];
        cells.resize(64, Cell::default());
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        // Count cycles on the interpolated wave; Paula's staircase rings
        // around zero.
        player.set_amiga(Amiga::Off);
        let (left, produced) = render(&mut player, 48_000);
        assert_eq!(produced, 48_000);
        // C-5 on a PAL Amiga is 8287 Hz; over a 64-frame cycle, 129.5 Hz.
        let count = crossings(&left);
        assert!((128..=131).contains(&count), "{count} cycles");
        assert!(left.iter().any(|sample| sample.abs() > 0.05));
    }

    #[test]
    fn an_octave_up_doubles_the_pitch_in_every_format() {
        for format in [Format::Mod, Format::S3m, Format::Xm, Format::It] {
            for linear in [false, true] {
                let pitch = |key: u8| {
                    let mut cells = vec![note(key)];
                    cells.resize(64, Cell::default());
                    let mut module = module(format, cells);
                    module.linear_slides = linear;
                    if format == Format::Xm {
                        // FastTracker plays samples only through instruments.
                        module.use_instruments = true;
                        let mut instrument = crate::module::Instrument::default();
                        for (index, entry) in instrument.keymap.iter_mut().enumerate() {
                            *entry = (index as u8 + 1, 1);
                        }
                        module.instruments.push(instrument);
                    }
                    let mut player = Player::new(Song::new(module), 48_000);
                    player.set_amiga(Amiga::Off);
                    crossings(&render(&mut player, 48_000).0) as f64
                };
                let ratio = pitch(73) / pitch(61);
                assert!((ratio - 2.0).abs() < 0.03, "{format:?} linear={linear}: {ratio}");
            }
        }
    }

    #[test]
    fn protracker_glides_swap_onto_a_stopped_note() {
        // A short unlooped C-6 runs out; C-5 with a looped sample and 301
        // brings the new sample in at once, gliding down from C-6.
        let mut cells = vec![note(73), Cell::default(), Cell { instrument: 2, effect: 3, param: 0x01, ..note(61) }];
        cells.resize(8, Cell::default());
        let mut module = module(Format::Mod, cells);
        module.samples[0].data = vec![10_000; 32];
        module.samples[0].loop_ = Loop::default();
        module.samples.push(Sample {
            data: vec![10_000; 32],
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 32 },
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            ..Sample::default()
        });
        let mut player = Player::new(Song::new(module), 48_000);
        let (mut left, mut right) = (vec![0.0; 960 * 11], vec![0.0; 960 * 11]);
        player.render(&mut left, &mut right, None);
        assert!(!player.voices[0].active);
        let high = player.channels[0].period;
        run(&mut player, 4);
        assert!(player.voices[0].active);
        assert_eq!(player.voices[0].sample, 1);
        assert_eq!(player.channels[0].period, high + 2 * 4);
    }

    #[test]
    fn protracker_swaps_samples_where_the_old_loop_ends() {
        // Row 0 plays sample 1; row 1 names sample 2 with no note.
        let mut cells = vec![note(61), Cell { instrument: 2, ..Cell::default() }];
        cells.resize(64, Cell::default());
        let mut module = module(Format::Mod, cells);
        module.samples.push(Sample {
            data: vec![10_000; 32],
            loop_: Loop { kind: LoopKind::Forward, start: 16, end: 32 },
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            ..Sample::default()
        });
        let mut player = Player::new(Song::new(module), 48_000);
        player.set_amiga(Amiga::Off);
        // Just into row 1 (0.12 s): the swap waits for the loop.
        render(&mut player, 5_770);
        assert_eq!(player.voices[0].sample, 0);
        assert_eq!(player.voices[0].swap, Some(1));
        // A 64-frame loop at about 8 kHz comes round within 8 ms.
        render(&mut player, 480);
        assert_eq!(player.voices[0].sample, 1);
        assert!(player.voices[0].swap.is_none());
        // And the new sample plays from its own loop.
        let position = player.voices[0].cursor.position >> FRAC_BITS;
        assert!((16..32).contains(&position), "{position}");
    }

    #[test]
    fn formats_with_their_own_periods_keep_them() {
        // Under Impulse Tracker's effects, three pitch rules: ProTracker's
        // table, ProTracker's periods with the rate applied after, and
        // Scream Tracker's an octave down with the rate applied after.
        use crate::module::Pitch;
        let frequency = |pitch: Pitch, c5_speed: u32| {
            let mut module = module(Format::It, vec![note(61)]);
            module.pitch = pitch;
            module.samples[0].c5_speed = c5_speed;
            let player = Player::new(Song::new(module), 48_000);
            let sample = &player.song.module.samples[0];
            let period = player.note_period(&player.song.module, 61, sample, c5_speed, 0).unwrap();
            player.frequency(&player.song.module, period as f64, c5_speed)
        };
        // C-5 is ProTracker's C-3: 8287 Hz on a PAL Amiga, whatever the rate.
        assert!((frequency(Pitch::ProTracker, 22050) - 8287.0).abs() < 1.0);
        // The other two play C-5 at the sample's own rate.
        assert!((frequency(Pitch::TunedPeriods, 22050) - 22050.0).abs() < 1.0);
        assert!((frequency(Pitch::OctavePeriods, 16726) - 16726.0).abs() < 1.0);
    }

    #[test]
    fn paula_plays_the_same_note_as_a_staircase() {
        let mut cells = vec![note(61)];
        cells.resize(64, Cell::default());
        let mut module = module(Format::Mod, cells);
        module.amiga = true;
        let song = Song::new(module);
        let render_with = |amiga: Amiga| {
            let mut player = Player::new(song.clone(), 48_000);
            player.set_amiga(amiga);
            player.set_interpolation(Interpolation::Linear);
            render(&mut player, 48_000).0
        };
        let (smooth, stepped) = (render_with(Amiga::Off), render_with(Amiga::A1200));
        // Same level, and the same wave once Paula's eight-frame lag is
        // allowed for...
        let energy = |samples: &[f32]| samples.iter().map(|s| (s * s) as f64).sum::<f64>();
        let ratio = energy(&stepped) / energy(&smooth);
        assert!((0.9..1.15).contains(&ratio), "{ratio}");
        let dot: f64 = smooth[..40_000].iter().zip(&stepped[8..40_008]).map(|(a, b)| (a * b) as f64).sum();
        let correlation = dot / (energy(&smooth[..40_000]) * energy(&stepped[8..40_008])).sqrt();
        assert!(correlation > 0.97, "{correlation}");
        // ...but with the staircase's edges: far more change from one
        // frame to the next.
        let roughness = |samples: &[f32]| samples.windows(2).map(|pair| (pair[1] - pair[0]).abs() as f64).sum::<f64>();
        assert!(roughness(&stepped) > roughness(&smooth) * 1.3);
    }

    #[test]
    fn rows_take_speed_ticks_at_the_tempo() {
        let mut player = Player::new(Song::new(module(Format::Mod, vec![Cell::default(); 64])), 48_000);
        // Speed 6 at 125 BPM: 0.12 s a row.
        render(&mut player, 48_000 / 2);
        assert_eq!(player.row(), 4);
        assert!((player.position_seconds() - 0.5).abs() < 0.021);
    }

    #[test]
    fn protracker_periods_come_from_its_own_table() {
        // C-1 and C-3 at finetune +1: 850 and 213, where halving twice
        // would give 212.5.
        assert_eq!(protracker_period(48, 1, true), 850 * 4);
        assert_eq!(protracker_period(72, 1, true), 213 * 4);
        // Other trackers halve the octave: 212.5, rounded down.
        assert_eq!(protracker_period(72, 1, false), 850);
        // Finetune 0 keeps the six-octave table.
        assert_eq!(protracker_period(48, 0, true), 856 * 4);
        // An arpeggio off the top of finetune 0's table reads on into
        // finetune 1's; off the last finetune's, into padding.
        assert_eq!(protracker_arpeggio(113 * 4, 1, 0, true, true), 65536 * 4);
        assert_eq!(protracker_arpeggio(113 * 4, 2, 0, true, true), 850 * 4);
        assert_eq!(protracker_arpeggio(113 * 4, 3, 0, true, true), 802 * 4);
        assert_eq!(protracker_arpeggio(protracker_period(83, -1, true), 2, -1, true, true), 65536 * 4);
    }

    #[test]
    fn an_amiga_tick_lasts_as_long_as_its_timer_says() {
        // The timer counts of a tick, at the CIA's 709379 Hz.
        let counts = |type_name: &str, tempo: f64, clock: Option<MedClock>| {
            let mut module = module(Format::Mod, vec![Cell::default(); 4]);
            module.channels = 4;
            module.channel_settings = vec![Default::default(); 4];
            module.type_name = type_name.to_string();
            module.med_clock = clock;
            module.set_initial_tempo(tempo);
            let mut player = Player::new(Song::new(module), 709_379);
            player.next_tick() as f64
        };
        let near = |a: f64, b: f64| (a - b).abs() <= 1.0;
        assert!(near(counts("digi", 146.0, None), 12_147.0));
        // Soundtracker's tempo 184 sets the timer to (240 - 184) * 122.
        assert!(near(counts("mod", 709_379.0 * 2.5 / 6_832.0, None), 6_833.0));
        // SoundFX's file says 5257.
        assert!(near(counts("sfx", 14_565.0 * 122.0 / 5_257.0, None), 5_258.0));
        // The screen's frame.
        assert!(near(counts("okt", 125.0, None), 14_209.0));
        // OctaMED: 470000 over tempo 33, Soundtracker's tempo 6, 100 beats
        // a minute of 8 lines, and the eighth of the 8-channel tempos.
        assert!(near(counts("med", 33.0 / 0.264, Some(MedClock::Timer)), 14_243.0));
        assert!(near(counts("med", 6.0 * 1_773_447.0 / 14_500.0 / 6.0, Some(MedClock::Timer)), 14_501.0));
        assert!(near(counts("med", 200.0, Some(MedClock::Beats(8))), 4.0 * 2_217.0));
        assert!(near(counts("med", 110.0, Some(MedClock::EightChannel)), 360.0 * 227.0 / 5.0));
        // Mixed: 470000 / 33 of 709376ths of a second, and 130 beats of 4.
        assert!(near(counts("med", 33.0 / 0.264, Some(MedClock::Mixed(None))), 14_242.0 / soundstudio::PAL));
        assert!(near(counts("med", 130.0, Some(MedClock::Mixed(Some(4)))), 28_375_160.0 / 40.0 / 52.0 / soundstudio::PAL));
    }

    #[test]
    fn octamed_holds_a_note_and_lets_it_decay() {
        // Speed 3, one channel: a note held for 4 ticks that then loses
        // 16 a tick, and on the third row a second one, which command 08
        // gives 2 ticks and no decay.
        let mut cells = vec![Cell::default(); 6];
        cells[0] = Cell { note: 61, instrument: 1, ..Cell::default() };
        cells[3] = Cell { note: 61, instrument: 1, effect: EFFECT_HOLD, param: 0x02, ..Cell::default() };
        let play = |second: Cell| {
            let mut module = module(Format::Mod, cells.clone());
            module.type_name = "med".to_string();
            module.med_holds = vec![(4, 16)];
            module.patterns[0].cells[1] = second;
            module.initial_speed = 3;
            let mut player = Player::new(Song::new(module), 48_000);
            (0..15)
                .map(|_| {
                    player.next_tick();
                    player.channel_voice(0).map_or(-1, |voice| (voice.volume * 64.0).round() as i32)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(play(Cell::default())[..9], [64, 64, 64, 64, 48, 32, 16, -1, -1]);
        // An instrument number with no note holds on for the row.
        let held = play(Cell { instrument: 1, ..Cell::default() });
        assert_eq!(held[..9], [64, 64, 64, 64, 64, 64, 64, 48, 32]);
        assert_eq!(held[9..12], [64, 64, -1]);
    }

    #[test]
    fn octamed_shares_a_volume_between_the_channels_it_mixes() {
        let mut pairs = module(Format::Mod, vec![Cell::default(); 2 * 5]);
        pairs.channels = 5;
        pairs.channel_settings = vec![Default::default(); 5];
        pairs.type_name = "med".to_string();
        pairs.med_clock = Some(MedClock::EightChannel);
        pairs.patterns[0].rows = 2;
        let note = note(61);
        pairs.patterns[0].cells[0] = note;
        pairs.patterns[0].cells[4] = note;
        // The fifth channel's volume is the first's too.
        pairs.patterns[0].cells[9] = Cell { effect: 0xC, param: 16, ..Cell::default() };
        pairs.initial_speed = 1;
        let mut player = Player::new(Song::new(pairs), 48_000);
        let mut levels = |_| {
            player.next_tick();
            [0, 4].map(|channel| player.channel_voice(channel).unwrap().volume)
        };
        assert_eq!([levels(0), levels(1)], [[1.0, 1.0], [0.25, 0.25]]);
    }

    #[test]
    fn octamed_s_pairs_have_the_last_volume_written() {
        // The first channel's cells, then the fifth's, a row each.
        let play = |fast: bool, rows: Vec<[Cell; 2]>, ticks: usize| {
            let mut module = module(Format::Mod, vec![Cell::default(); 5 * rows.len()]);
            (module.channels, module.channel_settings) = (5, vec![Default::default(); 5]);
            (module.type_name, module.med_clock) = ("med".to_string(), Some(MedClock::EightChannel));
            module.fast_volume_slides = fast;
            module.patterns[0].rows = rows.len();
            for (row, [first, fifth]) in rows.into_iter().enumerate() {
                (module.patterns[0].cells[row * 5], module.patterns[0].cells[row * 5 + 4]) = (first, fifth);
            }
            module.initial_speed = 3;
            let mut player = Player::new(Song::new(module), 48_000);
            let mut tick = || {
                player.skip_tick();
                assert_eq!(player.channels[0].volume, player.channels[4].volume);
                player.channels[0].volume
            };
            (0..ticks).map(|_| tick()).collect::<Vec<_>>()
        };
        let with = |effect: u8, param: u8| Cell { effect, param, ..note(61) };
        // A command comes after both instrument numbers.
        assert_eq!(play(false, vec![[with(0xC, 20), note(61)]], 1), [20]);
        // A slide is the same on every tick, and from the instrument's 64,
        // not from what a command set.
        assert_eq!(play(false, vec![[with(0xA, 5), note(61)]], 3), [64, 59, 59]);
        assert_eq!(play(true, vec![[with(0xA, 5), note(61)]], 3), [59, 59, 59]);
        assert_eq!(play(false, vec![[with(0xC, 20), note(61)], [effect(0xA, 5), Cell::default()]], 6), [20, 20, 20, 20, 59, 59]);
        // A note cut is not heard, but a slide after it starts from nothing.
        assert_eq!(play(false, vec![[with(0xE, 0xC1), note(61)], [effect(0xA, 0x70), Cell::default()]], 6), [64, 64, 64, 64, 7, 7]);
    }

    #[test]
    fn a_tempo_may_have_a_fraction() {
        // 122.547 beats per minute: 979 frames a tick at 48 kHz, where
        // 122 gives 983 and 123 gives 975.
        let mut fractional = module(Format::Mod, vec![Cell::default(); 4]);
        fractional.set_initial_tempo(122.547);
        assert_eq!((fractional.initial_tempo, fractional.initial_tempo_fraction), (122, 5470));
        let mut player = Player::new(Song::new(fractional), 48_000);
        assert_eq!(player.next_tick(), 979);
        assert_eq!(player.tempo(), 123);
        // A tempo effect leaves no fraction behind.
        let mut with_effect = self::module(Format::S3m, vec![effect(20, 125); 4]);
        with_effect.set_initial_tempo(122.547);
        let mut player = Player::new(Song::new(with_effect), 48_000);
        assert_eq!(player.next_tick(), 960);
    }

    #[test]
    fn scream_tracker_2_speeds_set_the_tempo_too() {
        // Byte 0x45: four ticks a row at 118.37 beats per minute.
        let mut scream = module(Format::S3m, vec![effect(1, 0x45), Cell::default()]);
        scream.st2_tempo = true;
        let mut player = Player::new(Song::new(scream), 48_000);
        let frames = player.next_tick();
        assert_eq!((player.speed(), player.tempo()), (4, 118));
        assert_eq!(frames, (48_000.0 * 2.5 / (crate::tables::st2_tempo(0x45) as f64 / 1e4)) as u32);
        // Without the flag it is the plain speed 0x45.
        let plain = module(Format::S3m, vec![effect(1, 0x45), Cell::default()]);
        let mut player = Player::new(Song::new(plain), 48_000);
        player.next_tick();
        assert_eq!((player.speed(), player.tempo()), (0x45, 125));
    }

    #[test]
    fn the_song_ends_and_its_length_is_known() {
        let song = Song::new(module(Format::Mod, vec![Cell::default(); 4]));
        assert!((song.duration() - 0.48).abs() < 1e-9, "{}", song.duration());
        let mut player = Player::new(song.clone(), 48_000);
        let (_, produced) = render(&mut player, 48_000);
        assert_eq!(produced, (0.48f64 * 48_000.0) as usize);
        assert!(player.ended());

        let mut looping = Player::new(song, 48_000);
        looping.set_repeat(true);
        assert_eq!(render(&mut looping, 48_000).1, 48_000);
        assert!(!looping.ended());
    }

    #[test]
    fn speed_tempo_break_and_loop_effects_steer_the_sequencer() {
        // F03 (speed 3), then a pattern loop of rows 1..=2 played three
        // times, then a break.
        let mut cells = vec![Cell::default(); 8];
        cells[0] = effect(15, 3);
        cells[1] = effect(14, 0x60);
        cells[2] = effect(14, 0x62);
        cells[3] = effect(13, 0);
        let song = Song::new(module(Format::Mod, cells));
        // Rows: 0, (1, 2) x3, 3 = 8 rows of 3 ticks of 0.02 s.
        assert!((song.duration() - 8.0 * 3.0 * 0.02).abs() < 1e-9, "{}", song.duration());
    }

    #[test]
    fn volume_slides_and_cuts() {
        let mut cells = vec![note(61), effect(10, 0x0F), effect(10, 0x0F), effect(10, 0x0F)];
        cells.resize(16, Cell::default());
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        let (left, _) = render(&mut player, 48_000);
        let peak = |from: usize, to: usize| left[from..to].iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        let loud = peak(0, 5000);
        // Three rows of A0F take the volume from 64 to 0.
        let quiet = peak(24_000, 30_000);
        assert!(loud > 0.05 && quiet < loud * 0.01, "loud {loud}, quiet {quiet}");
    }

    #[test]
    fn taps_carry_each_channel() {
        let mut cells = vec![note(61)];
        cells.resize(8, Cell::default());
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        let frames = 4096;
        let (mut left, mut right, mut taps) = (vec![0.0; frames], vec![0.0; frames], vec![0.0; frames]);
        player.render(&mut left, &mut right, Some(&mut taps));
        for index in 0..frames {
            assert!((taps[index] - (left[index] + right[index]) * 0.5).abs() < 1e-6);
        }
        assert!(taps.iter().any(|sample| sample.abs() > 0.01));
    }

    /// The loudest of what comes next, `frames` of it.
    fn loudest(player: &mut Player, frames: usize) -> f32 {
        let (left, _) = render(player, frames);
        left.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    #[test]
    fn a_fasttracker_instrument_with_an_envelope_can_be_heard_by_itself() {
        let mut quiet = module(Format::Xm, vec![Cell::default(); 64]);
        quiet.use_instruments = true;
        let points = [(0, 64), (10, 64)].map(|(tick, value)| crate::module::EnvelopePoint { tick, value }).to_vec();
        let envelope = crate::module::Envelope { enabled: true, points, ..crate::module::Envelope::default() };
        quiet.instruments.push(crate::module::Instrument { volume_envelope: envelope, keymap: vec![(61, 1); 120], ..crate::module::Instrument::default() });
        let mut player = Player::new(Song::new(quiet), 48_000);
        player.play_note(1, 61);
        assert!(loudest(&mut player, 4800) > 0.01);
    }

    #[test]
    fn a_looped_sound_heard_by_itself_fades() {
        for format in [Format::It, Format::S3m] {
            let mut player = Player::new(Song::new(module(format, vec![Cell::default(); 64])), 48_000);
            player.play_note(1, 61);
            assert!(loudest(&mut player, 4800) > 0.01, "{format:?}");
            render(&mut player, 48_000 * 3);
            assert_eq!(loudest(&mut player, 4800), 0.0, "{format:?}");
        }
    }

    #[test]
    fn the_pitch_control_raises_every_song_as_much() {
        for (mix_rate, card) in [(Some(22000), false), (Some(43478), false), (None, true), (None, false)] {
            let mut scream = module(Format::S3m, vec![note(61); 64]);
            scream.mix_rate = mix_rate;
            scream.ultrasound = card.then_some(crate::module::Ultrasound { voices: 24, stereo: true });
            let song = Song::new(scream);
            let rate = |factor: f64| {
                let mut player = Player::new(song.clone(), 48_000);
                player.set_pitch_factor(factor);
                render(&mut player, 100);
                player.channel_voice(0).unwrap().rate
            };
            assert!((rate(1.5) / rate(1.0) - 1.5).abs() < 0.002, "{mix_rate:?}: {} {}", rate(1.0), rate(1.5));
        }
    }

    #[test]
    fn a_sample_that_is_over_stays_so_without_the_amiga() {
        let mut once = module(Format::Mod, vec![note(61)]);
        (once.channels, once.channel_settings) = (4, vec![Default::default(); 4]);
        once.patterns[0].cells.resize(64 * 4, Cell::default());
        once.patterns[0].rows = 64;
        once.samples[0].loop_ = Loop::default();
        once.amiga = true;
        (once.type_name, once.tracker, once.amiga_limits) = ("mod".into(), "NoiseTracker".into(), true);
        once.quirks = Quirks::of(Format::Mod);
        once.samples.resize(31, Sample::default());
        assert!(protracker::by_register(&once, once.quirks));
        let mut player = Player::new(Song::new(once), 48_000);
        player.set_amiga(Amiga::A1200);
        assert!(loudest(&mut player, 4800) > 0.01);
        render(&mut player, 9600);
        player.set_amiga(Amiga::Off);
        assert!(loudest(&mut player, 4800) < 1e-3);
    }

    #[test]
    fn a_cut_after_no_ticks_is_no_cut_in_scream_trackers_format() {
        let mut cells = vec![Cell { effect: 0, ..note(61) }];
        cells.resize(64, Cell::default());
        cells[0].effect = 19;
        cells[0].param = 0xC0;
        let level = |tracker: &str| {
            let mut scream = module(Format::S3m, cells.clone());
            scream.tracker = tracker.into();
            let mut player = Player::new(Song::new(scream), 48_000);
            render(&mut player, 9600);
            loudest(&mut player, 4800)
        };
        assert!(level("OpenMPT 1.30") > 0.01 && level("Scream Tracker 3.21") > 0.01);
    }

    #[test]
    fn a_loop_and_a_delay_together_do_not_end_the_song() {
        // SB1 in one channel beside SE1 in another on row 4: the delay counts
        // the loop out, and it goes back once.
        let mut looped = module(Format::It, vec![Cell::default(); 32]);
        (looped.channels, looped.channel_settings) = (2, vec![Default::default(); 2]);
        looped.patterns[0].rows = 16;
        for (at, param) in [(8, 0xB1), (9, 0xE1)] {
            looped.patterns[0].cells[at] = effect(19, param);
        }
        let mut endless = looped.clone();
        endless.patterns[0].cells[0] = effect(19, 0xB0);
        let rows = |module: Module| {
            let mut player = Player::new(Song::new(module), 48_000);
            player.set_repeat(false);
            let mut rows = Vec::new();
            while !player.ended() && rows.len() < 200 {
                player.skip_tick();
                if rows.last() != Some(&player.row()) && !player.ended() {
                    rows.push(player.row());
                }
            }
            rows
        };
        assert_eq!(rows(looped), [0, 1, 2, 3, 4, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        // With SB0 on row 0 it begins again each time round, for ever, which
        // is an end.
        assert!(rows(endless).len() < 20);
    }

    #[test]
    fn an_adlib_note_is_where_it_should_be_after_a_seek() {
        let mut scream = module(Format::S3m, vec![note(61)]);
        scream.patterns[0].cells.resize(64, Cell::default());
        scream.patterns[0].rows = 64;
        scream.channel_settings[0].adlib = Some(0);
        // A note that swells slowly.
        scream.samples[0] = Sample {
            adlib: Some([0x21, 0x21, 0x3F, 0x00, 0x30, 0x30, 0x00, 0x00, 0, 0, 0, 0]),
            volume: 64,
            c5_speed: 8363,
            ..Sample::default()
        };
        let song = Song::new(scream);
        let mut through = Player::new(song.clone(), 48_000);
        render(&mut through, 48_000);
        let (played, _) = render(&mut through, 9600);
        assert!(played.iter().any(|sample| sample.abs() > 0.01));
        for exact in [true, false] {
            let mut sought = Player::new(song.clone(), 48_000);
            if exact { sought.seek_exact(1.0) } else { sought.seek_seconds(1.0) }
            let (heard, _) = render(&mut sought, 9600);
            assert!(heard.iter().zip(&played).all(|(heard, played)| (heard - played).abs() < 1e-4));
        }
        // Nor does another output rate silence it.
        through.set_rate(44_100);
        assert!(loudest(&mut through, 4800) > 0.01);
    }

    #[test]
    fn no_separation_is_mono() {
        let mut wide = module(Format::It, vec![note(61); 64]);
        wide.samples[0].right = wide.samples[0].data.iter().map(|value| value / 3).collect();
        let mut around = module(Format::It, vec![note(61); 64]);
        around.channel_settings[0].surround = true;
        for song in [wide, around].map(Song::new) {
            let mut player = Player::new(song, 48_000);
            let sides = |player: &mut Player| {
                let (mut left, mut right, mut taps) = (vec![0.0; 4800], vec![0.0; 4800], vec![0.0; 4800]);
                player.render(&mut left, &mut right, Some(&mut taps));
                assert!(left.iter().any(|sample| sample.abs() > 0.01));
                // Either way it shows in the channel's scope.
                assert!(taps.iter().any(|sample| sample.abs() > 0.01));
                left.iter().zip(&right).map(|(left, right)| (left - right).abs()).fold(0.0, f32::max)
            };
            assert!(sides(&mut player) > 0.01);
            player.set_stereo_separation(0);
            player.seek(0, 0);
            assert!(sides(&mut player) < 1e-6);
        }
    }

    #[test]
    fn a_song_plays_the_same_again_from_the_top() {
        let mut swung = module(Format::It, vec![note(61); 64]);
        swung.use_instruments = true;
        swung.instruments.push(crate::module::Instrument { volume_swing: 60, pan_swing: 30, keymap: vec![(61, 1); 120], ..crate::module::Instrument::default() });
        let mut player = Player::new(Song::new(swung), 48_000);
        let first = render(&mut player, 48_000);
        player.seek(0, 0);
        assert!(first == render(&mut player, 48_000));
    }

    #[test]
    fn taps_come_in_stereo_too() {
        let mut stereo = module(Format::It, vec![note(61), note(61)]);
        (stereo.channels, stereo.channel_settings) = (2, vec![Default::default(); 2]);
        stereo.patterns[0].cells = [note(61), Cell::default()].repeat(stereo.patterns[0].rows);
        let sample = &mut stereo.samples[0];
        sample.right = sample.data.iter().map(|value| value / -2).collect();
        let song = Song::new(stereo);
        assert!(song.has_stereo_samples());
        // At the song's own rate too, through the upsampler.
        for native in [false, true] {
            let frames = 4096;
            let render = |planes: usize| {
                let mut player = Player::new(song.clone(), 48_000);
                player.set_native_rate(native);
                let (mut left, mut right, mut taps) = (vec![0.0; frames], vec![0.0; frames], vec![0.0; planes * frames]);
                player.render(&mut left, &mut right, Some(&mut taps));
                (left, right, taps)
            };
            let (left, right, taps) = render(4);
            assert_eq!((&taps[..frames], &taps[frames..frames * 2]), (&left[..], &right[..]));
            assert!(taps[frames * 2..].iter().all(|&sample| sample == 0.0), "the second channel is silent");
            assert!(left.iter().any(|sample| sample.abs() > 0.01) && left != right);
            let (_, _, mono) = render(2);
            for index in 0..frames {
                assert!((mono[index] - (left[index] + right[index]) * 0.5).abs() < 1e-6);
            }
        }
        assert!(!Song::new(module(Format::It, vec![note(61)])).has_stereo_samples());
    }

    #[test]
    fn seeking_lands_where_playing_would() {
        let mut cells = vec![note(61)];
        cells.resize(64, Cell::default());
        let song = Song::new(module(Format::Mod, cells));
        let mut played = Player::new(song.clone(), 48_000);
        render(&mut played, 48_000);
        let mut sought = Player::new(song, 48_000);
        sought.seek_seconds(1.0);
        assert_eq!((sought.order(), sought.row()), (played.order(), played.row()));
        assert!(sought.active_voices() <= 1);
    }

    /// A looped note, its volume sliding: something to hear at every time.
    fn sliding() -> Arc<Song> {
        let mut cells = vec![note(61)];
        cells.resize(64, Cell::default());
        for (row, cell) in cells.iter_mut().enumerate().skip(1) {
            (cell.effect, cell.param) = (0xA, if row % 8 < 4 { 0x02 } else { 0x20 });
        }
        Song::new(module(Format::Mod, cells))
    }

    #[test]
    fn exact_seeking_renders_what_playing_would() {
        let song = sliding();
        let fresh = || {
            let mut player = Player::new(song.clone(), 48_000);
            player.set_ramping(false);
            player.set_amiga(Amiga::Off);
            player
        };
        let mut played = fresh();
        let (mut left, mut right) = (vec![0.0; 200_000], vec![0.0; 200_000]);
        played.render(&mut left, &mut right, None);
        // Part of the way into ticks, on their edges, and at the top.
        for frame in [0, 1, 959, 960, 961, 48_123, 100_000, 190_001] {
            let mut sought = fresh();
            sought.seek_exact(frame as f64 / 48_000.0);
            let (mut after, mut other) = (vec![0.0; 2000], vec![0.0; 2000]);
            sought.render(&mut after, &mut other, None);
            assert_eq!(after, left[frame..frame + 2000], "frame {frame}");
            assert_eq!(other, right[frame..frame + 2000], "frame {frame}");
        }
    }

    #[test]
    fn seeking_from_a_kept_state_is_seeking_from_the_top() {
        let mut module = sliding().module.clone();
        module.orders = vec![0; 4];
        let song = Song::new(module);
        let mut reused = Player::new(song.clone(), 48_000);
        reused.seek_exact(25.0);
        assert!(reused.checkpoints.len() > 5);
        for seconds in [24.0, 3.217, 17.0, 1.0, 29.9] {
            let mut fresh = Player::new(song.clone(), 48_000);
            fresh.seek_exact(seconds);
            reused.seek_exact(seconds);
            assert_eq!((reused.order, reused.row, reused.tick), (fresh.order, fresh.row, fresh.tick));
            assert_eq!((reused.seconds, reused.rows_begun, reused.row_frames), (fresh.seconds, fresh.rows_begun, fresh.row_frames));
            assert_eq!(render(&mut reused, 3000), render(&mut fresh, 3000), "at {seconds}");
        }
        // A setting that moves things drops what was kept.
        reused.set_tempo_factor(1.5);
        assert!(reused.checkpoints.is_empty());
    }

    /// Gives a module one instrument that plays sample 1 on every key.
    fn with_instrument(mut module: Module, instrument: crate::module::Instrument) -> Module {
        let mut instrument = instrument;
        instrument.keymap = (1..=120u8).map(|note| (note, 1)).collect();
        module.instruments.push(instrument);
        module.use_instruments = true;
        module
    }

    /// Plays `ticks` ticks without mixing.
    fn run(player: &mut Player, ticks: usize) {
        for _ in 0..ticks {
            player.next_tick();
        }
    }

    fn sounding(player: &Player) -> usize {
        player.voices.iter().filter(|voice| voice.active && !voice.dying).count()
    }

    /// An Impulse Tracker file of ChibiTracker's, with a sample long enough
    /// to start partway into.
    fn chibi(cells: Vec<Cell>) -> Player {
        let mut module = module(Format::It, cells);
        module.tracker = "ChibiTracker".into();
        module.samples[0].data = vec![0; 4096];
        module.samples[0].loop_ = Loop::default();
        Player::new(Song::new(module), 48_000)
    }

    #[test]
    fn chibitracker_channel_slides_run_on_into_its_offset() {
        let offset = |param| {
            let mut player = chibi(vec![Cell { effect: 14, param, ..note(61) }]);
            run(&mut player, 1);
            player.voices[0].cursor.position >> FRAC_BITS
        };
        assert_eq!((offset(0x01), offset(0x00)), (256, 0));
    }

    #[test]
    fn chibitracker_does_not_start_a_stopped_note_by_gliding() {
        let cut = Cell { note: NOTE_CUT, ..Cell::default() };
        let glide = Cell { effect: 7, param: 0x10, ..note(65) };
        let mut player = chibi(vec![note(61), cut, glide]);
        run(&mut player, 13);
        assert_eq!(sounding(&player), 0);
    }

    #[test]
    fn chibitracker_ignores_a_lone_instrument_number() {
        let lone = Cell { instrument: 1, ..Cell::default() };
        let quiet = Cell { vol_cmd: VolCmd::Volume, vol: 10, ..Cell::default() };
        let mut player = chibi(vec![note(61), quiet, lone]);
        run(&mut player, 13);
        assert_eq!(player.channels[0].volume, 10);
    }

    #[test]
    fn chibitracker_cuts_the_channel_s_volume_with_the_note() {
        // A note with no number takes the channel's volume, and after a
        // cut there is none.
        let again = Cell { instrument: 0, ..note(61) };
        for cut in [Cell { note: NOTE_CUT, ..Cell::default() }, Cell { effect: 19, param: 0xC0, ..Cell::default() }] {
            let mut player = chibi(vec![note(61), cut, again]);
            run(&mut player, 13);
            assert_eq!(player.channels[0].volume, 0, "{cut:?}");
        }
    }

    #[test]
    fn chibitracker_slides_a_volume_that_nothing_sounds_at() {
        let cut = Cell { note: NOTE_CUT, ..Cell::default() };
        let up = Cell { effect: 4, param: 0x30, ..Cell::default() };
        let mut player = chibi(vec![note(61), cut, up]);
        run(&mut player, 18);
        assert_eq!(player.channels[0].volume, 15);
    }

    #[test]
    fn chibitracker_glides_to_another_instrument_on_the_old_sample() {
        use crate::module::Instrument;
        let glide = Cell { instrument: 2, effect: 7, param: 0x01, ..note(65) };
        let mut module = module(Format::It, vec![note(61), glide]);
        module.tracker = "ChibiTracker".into();
        module.compatible_gxx = true;
        module.samples.push(Sample { volume: 20, global_volume: 32, ..module.samples[0].clone() });
        let instrument = |sample: u8| Instrument { keymap: (0..120).map(|key| (key, sample)).collect(), ..Instrument::default() };
        module.instruments = vec![instrument(1), instrument(2)];
        module.use_instruments = true;
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 7);
        // The first sample sounds on, at the second's volumes, not yet far
        // from its old pitch.
        assert_eq!((player.voices[0].sample, player.channels[0].volume), (0, 20));
        assert_eq!(player.voices[0].varied_volume, Some(64));
    }

    #[test]
    fn chibitracker_glides_with_no_speed_go_nowhere() {
        // `L00` where no `Gxx` has set a speed.
        let held = Cell { effect: 12, ..note(73) };
        let mut player = chibi(vec![note(61), held]);
        run(&mut player, 1);
        let period = player.channels[0].period;
        run(&mut player, 11);
        assert_eq!(player.channels[0].period, period);
    }

    #[test]
    fn chibitracker_has_no_note_past_the_end_of_a_sample() {
        // (The sample is 4096 frames and has no loop.)
        let mut player = chibi(vec![Cell { effect: 15, param: 0x20, ..note(61) }]);
        run(&mut player, 1);
        assert_eq!(sounding(&player), 0);
    }

    #[test]
    fn chibitracker_does_not_delay_the_pattern() {
        for param in [0xE2, 0x62] {
            let mut player = chibi(vec![Cell { effect: 19, param, ..Cell::default() }, note(61)]);
            // Six ticks a row, so the seventh reads the note.
            run(&mut player, 7);
            assert_eq!(sounding(&player), 1, "S{param:02X}");
        }
    }

    #[test]
    fn chibitracker_reads_panning_its_own_way() {
        let pan = |effect: u8, param: u8| {
            let mut player = chibi(vec![Cell { effect, param, ..note(61) }]);
            run(&mut player, 1);
            (player.channels[0].pan, player.channels[0].surround)
        };
        // `S81` is sixteen 256ths, not seventeen, and `S9F` is surround.
        assert_eq!(pan(19, 0x81).0, 16);
        assert!(pan(19, 0x9F).1);
    }

    #[test]
    fn chibitracker_slides_the_panning_from_the_left_until_a_note_gives_one() {
        let slide = Cell { effect: 16, param: 0x01, ..Cell::default() };
        let mut player = chibi(vec![slide]);
        run(&mut player, 6);
        assert_eq!(player.channels[0].pan, 24);
    }

    #[test]
    fn chibitracker_takes_a_global_volume_past_the_top_for_the_top() {
        let mut player = chibi(vec![Cell { effect: 22, param: 0x90, ..Cell::default() }]);
        player.global_volume = 10;
        run(&mut player, 1);
        assert_eq!(player.global_volume, 128);
    }

    #[test]
    fn chibitracker_retriggers_a_sample_that_has_run_out() {
        let again = Cell { effect: 17, param: 0x03, ..Cell::default() };
        let mut player = chibi(vec![note(61), again]);
        run(&mut player, 6);
        player.voices[0].active = false;
        run(&mut player, 1);
        assert_eq!(sounding(&player), 1);
        assert_eq!(player.voices[0].cursor.position, 0);
    }

    #[test]
    fn chibitracker_plays_the_note_beside_an_lxy_on_a_silent_channel() {
        let mut player = chibi(vec![Cell { effect: 12, param: 0x01, ..note(61) }]);
        run(&mut player, 1);
        assert_eq!(sounding(&player), 1);
    }

    /// ChibiTracker's file with two instruments on sample 1.
    fn chibi_instruments(cells: Vec<Cell>, instrument: crate::module::Instrument) -> Player {
        let mut module = module(Format::It, cells);
        module.tracker = "ChibiTracker".into();
        let keymap: Vec<(u8, u8)> = (1..=120u8).map(|note| (note, 1)).collect();
        let instrument = crate::module::Instrument { keymap, ..instrument };
        module.instruments = vec![instrument.clone(), instrument];
        module.use_instruments = true;
        Player::new(Song::new(module), 48_000)
    }

    #[test]
    fn chibitracker_checks_duplicates_by_the_new_note_s_instrument() {
        use crate::module::{DuplicateAction, DuplicateCheck, Instrument, NewNoteAction};
        let instrument = Instrument {
            new_note_action: NewNoteAction::Continue,
            duplicate_check: DuplicateCheck::Instrument,
            duplicate_action: DuplicateAction::Fade,
            ..Instrument::default()
        };
        let mut player = chibi_instruments(vec![note(61), note(63)], instrument);
        run(&mut player, 7);
        assert!(player.voices.iter().skip(player.channels.len()).any(|voice| voice.active && voice.fading));
    }

    #[test]
    fn chibitracker_switches_an_envelope_off_only_on_the_note_let_go() {
        use crate::module::{Envelope, EnvelopePoint, Instrument, NewNoteAction};
        let envelope = Envelope { enabled: true, points: vec![EnvelopePoint { tick: 0, value: 32 }], ..Envelope::default() };
        let instrument = Instrument { new_note_action: NewNoteAction::Continue, volume_envelope: envelope, ..Instrument::default() };
        let off = Cell { effect: 19, param: 0x77, ..note(63) };
        let mut player = chibi_instruments(vec![note(61), off], instrument);
        run(&mut player, 7);
        let background = player.voices.iter().skip(player.channels.len()).find(|voice| voice.active).unwrap();
        assert!(!background.volume_envelope_on);
        assert!(player.voices[0].volume_envelope_on);
    }

    #[test]
    fn a_duplicate_check_reaches_the_note_being_replaced() {
        use crate::module::{DuplicateAction, DuplicateCheck, Instrument, NewNoteAction};
        let play = |second: u8, check: DuplicateCheck| {
            let mut cells = vec![note(61), note(second)];
            cells.resize(8, Cell::default());
            let instrument = Instrument {
                new_note_action: NewNoteAction::Continue,
                duplicate_check: check,
                duplicate_action: DuplicateAction::Cut,
                ..Instrument::default()
            };
            let module = with_instrument(module(Format::It, cells), instrument);
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 8);
            sounding(&player)
        };
        // The same note again cuts the first; another note leaves it be.
        assert_eq!(play(61, DuplicateCheck::Note), 1);
        assert_eq!(play(64, DuplicateCheck::Note), 2);
        assert_eq!(play(64, DuplicateCheck::Instrument), 1);
        assert_eq!(play(61, DuplicateCheck::Off), 2);
    }

    #[test]
    fn modplug_plays_linear_slides_on_whole_periods() {
        // G-8: Impulse Tracker plays the exact pitch; ModPlug Tracker the
        // period 142, a little sharp of the true 142.5.
        let play = |modplug: bool, cell: Cell| {
            let mut cells = vec![note(104), cell];
            cells.resize(4, Cell::default());
            let mut module = module(Format::It, cells);
            module.linear_slides = true;
            if modplug {
                module.quirks.set(Quirk::ModPlugPeriods);
            }
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 12);
            let state = &player.channels[0];
            (state.period, player.frequency(&player.song.module, state.period as f64, state.c5_speed))
        };
        let (period, frequency) = play(true, Cell::default());
        assert_eq!(period, 142);
        assert!((frequency - 8363.0 * 1712.0 / 142.0).abs() < 1e-6);
        let (_, exact) = play(false, Cell::default());
        assert!((exact / (8363.0 * 2f64.powf(43.0 / 12.0)) - 1.0).abs() < 1e-4);
        // An extra-fine slide down (EE1) is too fine for so short a period,
        // and moves it by a whole one all the same.
        assert_eq!(play(true, effect(5, 0xE1)).0, 143);
    }

    /// A module like `module`, but its sample plays once and is over
    /// within a row.
    fn one_shot(format: Format, cells: Vec<Cell>) -> Module {
        let mut module = module(format, cells);
        module.samples[0].loop_ = Loop::default();
        module
    }

    #[test]
    fn impulse_tracker_replays_the_last_note_for_a_lone_instrument_number() {
        let lone = Cell { instrument: 1, ..Cell::default() };
        // While the note sounds, its number alone changes nothing...
        let mut cells = vec![note(61), lone];
        cells.resize(8, Cell::default());
        let mut player = Player::new(Song::new(module(Format::It, cells.clone())), 48_000);
        render(&mut player, 48_000 / 4);
        assert!(player.voices[0].cursor.position >> FRAC_BITS > 0 && sounding(&player) == 1);
        // ...but once the sample has run out, it plays the note again.
        let mut player = Player::new(Song::new(one_shot(Format::It, cells.clone())), 48_000);
        render(&mut player, 5 * 960);
        assert_eq!(sounding(&player), 0);
        run(&mut player, 2);
        assert_eq!((player.row(), sounding(&player)), (1, 1));
        // A note-off makes the channel forget its note.
        cells[1] = Cell { note: NOTE_OFF, ..Cell::default() };
        cells[2] = lone;
        let mut player = Player::new(Song::new(one_shot(Format::It, cells)), 48_000);
        render(&mut player, 48_000 / 3);
        assert_eq!(sounding(&player), 0);
    }

    #[test]
    fn impulse_tracker_carries_envelopes_from_note_to_note() {
        use crate::module::{Envelope, EnvelopePoint, Instrument};
        let position_after_two_notes = |carry: bool| {
            let mut cells = vec![note(61), note(64)];
            cells.resize(8, Cell::default());
            let envelope = Envelope {
                enabled: true,
                carry,
                points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 100, value: 32 }],
                ..Envelope::default()
            };
            let instrument = Instrument { volume_envelope: envelope, ..Instrument::default() };
            let mut player = Player::new(Song::new(with_instrument(module(Format::It, cells), instrument)), 48_000);
            run(&mut player, 8);
            player.voices[0].volume_envelope.tick
        };
        assert_eq!(position_after_two_notes(false), 2);
        assert_eq!(position_after_two_notes(true), 8);
    }

    #[test]
    fn impulse_tracker_tremor_counts_on_and_off_ticks() {
        // I21 from the second row: two ticks on, one off, carried from row
        // to row.
        let mut cells = vec![note(61), effect(9, 0x21), effect(9, 0)];
        cells.resize(4, Cell::default());
        let mut module = module(Format::It, cells);
        module.initial_speed = 4;
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 4);
        let muted: Vec<bool> = (0..8)
            .map(|_| {
                player.next_tick();
                player.channels[0].tremor_muted
            })
            .collect();
        assert_eq!(muted, [false, false, true, false, false, true, false, false]);
        // A row without the effect sounds throughout.
        player.next_tick();
        assert!(!player.channels[0].tremor_muted);
    }

    #[test]
    fn an_empty_key_swallows_the_whole_cell() {
        use crate::module::Instrument;
        let rows_played = |quirks: bool| {
            // A note of an instrument with no sample for it, beside a
            // pattern break.
            let mut cells = vec![Cell { effect: 3, ..note(61) }];
            cells.resize(4, Cell::default());
            let mut module = with_instrument(module(Format::It, cells), Instrument::default());
            module.instruments[0].keymap = (1..=120u8).map(|note| (note, 0)).collect();
            let song = Song::new(module);
            let mut player = Player::new(song, 48_000);
            player.set_quirks(quirks);
            player.skip_to_end(60.0)
        };
        // The break is lost with the note: all four rows play.
        assert!((rows_played(true) - 4.0 * 0.12).abs() < 1e-9);
        assert!((rows_played(false) - 0.12).abs() < 1e-9);
    }

    #[test]
    fn impulse_tracker_keeps_amiga_slide_pitch_in_whole_hertz() {
        // C-3 of a sample tuned to 11158 Hz is 2789 Hz, whatever a period
        // table would say, and a fine slide down (EF1) moves it as four
        // period units would, the remainder dropped.
        let mut cells = vec![note(37), effect(5, 0xF1)];
        cells.resize(4, Cell::default());
        let mut module = module(Format::It, cells);
        module.samples[0].c5_speed = 11158;
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 1);
        let pitch = |player: &Player| {
            let state = &player.channels[0];
            player.frequency(&player.song.module, state.period as f64, state.c5_speed)
        };
        assert_eq!(pitch(&player), 2789.0);
        run(&mut player, 6);
        assert_eq!(pitch(&player), 2786.0);
    }

    #[test]
    fn note_slides_step_by_semitones() {
        use crate::module::{EFFECT_NOTE_SLIDE_DOWN, EFFECT_NOTE_SLIDE_UP, EFFECT_NOTE_SLIDE_UP_RETRIGGER};
        // The note the channel's pitch stands at after the first row of
        // C-5 beside a note slide, with or without Oktalyzer's rule.
        let after = |format: Format, effect: u8, param: u8, first_tick: bool| {
            let cells = vec![Cell { effect, param, ..note(61) }, Cell::default()];
            let mut module = module(format, cells);
            module.note_slides_on_first_tick = first_tick;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 6);
            let state = &player.channels[0];
            let sample = &player.song.module.samples[0];
            (1..=120u8).find(|&key| player.note_period(&player.song.module, key, sample, 8363, 0) == Some(state.period))
        };
        for format in [Format::Mod, Format::S3m, Format::It] {
            // Every third tick, two semitones: once in a row of six ticks.
            assert_eq!(after(format, EFFECT_NOTE_SLIDE_UP, 0x32, false), Some(63), "{format:?}");
            // Every tick but the first.
            assert_eq!(after(format, EFFECT_NOTE_SLIDE_DOWN, 0x11, false), Some(56), "{format:?}");
        }
        // Oktalyzer: at speed 1, on every tick; otherwise once, at once.
        assert_eq!(after(Format::It, EFFECT_NOTE_SLIDE_UP, 0x11, true), Some(67));
        assert_eq!(after(Format::It, EFFECT_NOTE_SLIDE_DOWN, 0x53, true), Some(58));

        // A step with retrigger starts the sample over.
        let cells = vec![Cell { effect: EFFECT_NOTE_SLIDE_UP_RETRIGGER, param: 0x21, ..note(61) }, Cell::default()];
        let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
        run(&mut player, 1);
        // (Rendering plays the second tick.)
        render(&mut player, 100);
        assert!(player.voices[0].cursor.position > 0);
        player.next_tick();
        assert_eq!(player.voices[0].cursor.position, 0);
    }

    #[test]
    fn a_retrigger_may_bring_back_a_note_that_has_ended() {
        // A one-shot sample far shorter than a tick, retriggered every
        // other tick (E92).
        let play = |revive: bool| {
            let cells = vec![Cell { effect: 14, param: 0x92, ..note(61) }, Cell::default()];
            let mut module = module(Format::Mod, cells);
            module.samples[0].loop_ = Loop::default();
            module.samples[0].data.truncate(16);
            module.retrigger_restarts_ended_notes = revive;
            let mut player = Player::new(Song::new(module), 48_000);
            player.set_amiga(Amiga::Off);
            // (ProTracker's own habit would bring it back regardless.)
            player.set_quirks(false);
            // The first tick plays the sample out; the second has nothing.
            render(&mut player, 1920);
            let sounding = player.voices[0].active;
            // The third retriggers it.
            let (left, _) = render(&mut player, 960);
            (sounding, left.iter().any(|sample| sample.abs() > 0.01))
        };
        assert_eq!(play(false), (false, false));
        assert_eq!(play(true), (false, true));
    }

    #[test]
    fn an_instrument_number_beside_a_glide_may_start_envelopes_over() {
        use crate::module::{Envelope, EnvelopePoint, Instrument};
        // An envelope that falls silent in two ticks; a second note,
        // glided to with the instrument number beside it, a row later.
        let level_after = |restart: bool| {
            let cells = vec![note(49), Cell { effect: 3, param: 0xFF, ..note(54) }, Cell::default()];
            let envelope = Envelope {
                enabled: true,
                points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 2, value: 0 }],
                ..Envelope::default()
            };
            let mut module = with_instrument(module(Format::Mod, cells), Instrument { volume_envelope: envelope, ..Instrument::default() });
            module.lone_instrument_restarts_envelopes = restart;
            let mut player = Player::new(Song::new(module), 48_000);
            player.set_amiga(Amiga::Off);
            render(&mut player, 960 * 7);
            let (left, _) = render(&mut player, 960);
            left.iter().fold(0f32, |peak, sample| peak.max(sample.abs()))
        };
        assert_eq!(level_after(false), 0.0);
        assert!(level_after(true) > 0.05);
    }

    #[test]
    fn a_tone_portamento_may_go_on_after_its_row() {
        use crate::module::GlideCarry;
        // C-5, then a slow glide to C-6, then rows with no glide of their
        // own: a volume, and then a note of its own or another effect.
        let glide = Cell { effect: 7, param: 0x01, ..note(73) };
        let volume = Cell { vol_cmd: VolCmd::Volume, vol: 40, ..Cell::default() };
        let period_after = |carry: GlideCarry, last: Cell| {
            let cells = vec![note(61), glide, volume, last, Cell::default()];
            let mut module = module(Format::It, cells);
            module.glide_carry = carry;
            let mut player = Player::new(Song::new(module), 48_000);
            let mut periods = Vec::new();
            for _ in 0..5 {
                run(&mut player, 6);
                periods.push(player.channels[0].period);
            }
            periods
        };
        let speed = Cell { effect: 1, param: 6, ..Cell::default() };
        // Without carrying, the pitch rests once the glide's row is over.
        let held = period_after(GlideCarry::None, Cell::default());
        assert!(held[1] < held[0] && held[2] == held[1] && held[4] == held[1], "{held:?}");
        // Carried on through rows without a note...
        let carried = period_after(GlideCarry::UntilNote, speed);
        assert!(carried[2] < carried[1] && carried[3] < carried[2] && carried[4] < carried[3], "{carried:?}");
        // ...until a note.
        let stopped = period_after(GlideCarry::UntilNote, note(61));
        assert_eq!(stopped[4], stopped[3]);
        // Composer 669: an effect stops it too.
        let stopped = period_after(GlideCarry::UntilNoteOrEffect, speed);
        assert!(stopped[2] < stopped[1] && stopped[4] == stopped[2], "{stopped:?}");
    }

    #[test]
    fn a_key_off_effect_releases_the_note_beside_it_at_once() {
        use crate::module::EFFECT_KEY_OFF;
        for format in [Format::Mod, Format::S3m, Format::It] {
            // Whatever its parameter, on the first tick, after the note.
            let cells = vec![Cell { effect: EFFECT_KEY_OFF, param: 3, ..note(61) }, Cell::default()];
            let mut module = module(format, cells);
            module.samples[0].sustain = Loop { kind: LoopKind::Forward, start: 0, end: 64 };
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 1);
            let voice = &player.voices[0];
            assert!(voice.active && voice.key_off && !voice.in_sustain, "{format:?}");
        }
    }

    #[test]
    fn scream_tracker_slides_on_from_an_arpeggio_and_otherwise_returns() {
        // C-5 with J0C (an octave up on the third tick of each three), then
        // a row of F04 or an empty one.
        let periods = |next: Cell| {
            let cells = vec![Cell { effect: 10, param: 0xCC, ..note(61) }, next, Cell::default()];
            let mut player = Player::new(Song::new(module(Format::S3m, cells)), 48_000);
            (0..18).map(|_| { player.next_tick(); player.channels[0].period }).collect::<Vec<_>>()
        };
        let slid = periods(effect(6, 0x04));
        let (base, octave) = (slid[0], slid[1]);
        assert_eq!(octave * 2, base);
        // The slide starts from the octave the arpeggio left, and stays.
        assert_eq!(&slid[6..12], &[octave, octave - 16, octave - 32, octave - 48, octave - 64, octave - 80]);
        assert_eq!(slid[17], octave - 80);
        // A row with no effect puts the channel's own period back.
        let back = periods(Cell::default());
        assert!(back[6..].iter().all(|&period| period == base));
        // A tone portamento plays the arpeggio's on its first tick, and goes
        // on from the channel's own.
        let glide = periods(effect(7, 0x04));
        assert_eq!(glide[6], octave);
        assert!(glide[7..].iter().all(|&period| period == base));
    }

    #[test]
    fn arpeggios_that_play_their_notes_outright() {
        use crate::module::Arpeggio;
        // C-5 with arpeggio 0x47, tick by tick: the note each tick's
        // pitch stands at, and where the next row's starts.
        let notes = |style: Arpeggio, format: Format| {
            let effect = if format == Format::Mod { 0 } else { 10 };
            let cells = vec![Cell { effect, param: 0x47, ..note(61) }, Cell::default()];
            let mut module = module(format, cells);
            module.arpeggio = style;
            let mut player = Player::new(Song::new(module), 48_000);
            let sample = player.song.module.samples[0].clone();
            let mut notes = Vec::new();
            for _ in 0..7 {
                player.next_tick();
                let period = player.channels[0].period;
                let module = &player.song.module;
                notes.push((1..=120u8).find(|&key| player.note_period(module, key, &sample, 8363, 0) == Some(period)));
            }
            notes.into_iter().map(|note| note.unwrap_or(0)).collect::<Vec<_>>()
        };
        assert_eq!(notes(Arpeggio::Held, Format::S3m), [61, 65, 68, 61, 65, 68, 68]);
        assert_eq!(notes(Arpeggio::HeldFromSecond, Format::It), [68, 61, 65, 68, 61, 65, 65]);
        assert_eq!(notes(Arpeggio::HeldFromSecond, Format::Mod), [68, 61, 65, 68, 61, 65, 65]);
    }

    #[test]
    fn effects_that_play_backwards() {
        use crate::module::{EFFECT_PLAY_BACKWARDS, EFFECT_REVERSE_OFFSET, EFFECT_REVERSE_SAMPLE};
        use crate::wave::Layout;
        let fixed = |frames: u64| frames << FRAC_BITS;
        // An unlooped sample of 1024 frames: backwards beside its note,
        // from its end; forwards again on the next row, where it is; the
        // next note forwards.
        for format in [Format::Mod, Format::S3m, Format::It] {
            let cells = vec![
                Cell { effect: EFFECT_PLAY_BACKWARDS, param: 1, ..note(61) },
                effect(EFFECT_PLAY_BACKWARDS, 0),
                note(61),
            ];
            let mut module = module(format, cells);
            module.samples[0].data = vec![1000; 1024];
            module.samples[0].loop_ = Loop::default();
            let song = Song::new(module);
            assert!(song.waves[0].has_reversed());
            let mut player = Player::new(song, 48_000);
            run(&mut player, 1);
            assert_eq!((player.voices[0].layout, player.voices[0].cursor.position), (Layout::Backwards, 0));
            render(&mut player, 960 * 5);
            let played = player.voices[0].cursor.position;
            assert!(played > 0);
            player.next_tick();
            let voice = &player.voices[0];
            assert_eq!(voice.layout, Layout::Forwards, "{format:?}");
            assert_eq!(voice.cursor.position, fixed(1023) - played);
            run(&mut player, 6);
            assert_eq!((player.voices[0].layout, player.voices[0].cursor.position), (Layout::Forwards, 0));
        }

        // Polytracker's offset from the end, the whole sample, loop or not.
        let cells = vec![Cell { effect: EFFECT_REVERSE_OFFSET, param: 2, ..note(61) }];
        let mut offset = module(Format::It, cells);
        offset.samples[0].data = vec![1000; 1024];
        offset.samples[0].loop_ = Loop { kind: LoopKind::Forward, start: 512, end: 1024 };
        let mut player = Player::new(Song::new(offset), 48_000);
        run(&mut player, 1);
        assert_eq!((player.voices[0].layout, player.voices[0].cursor.position), (Layout::Whole, fixed(512)));

        // DigiBooster's: to and fro, until a note on the other channel of
        // the pair turns it forwards again.
        let mut pair = module(Format::Mod, vec![Cell::default()]);
        pair.channels = 2;
        pair.channel_settings = vec![Default::default(); 2];
        let silent = Cell::default();
        let cells = vec![Cell { effect: EFFECT_REVERSE_SAMPLE, param: 1, ..note(61) }, silent, silent, note(61)];
        pair.patterns = vec![Pattern { rows: 2, cells }];
        let mut player = Player::new(Song::new(pair), 48_000);
        run(&mut player, 1);
        assert_eq!(player.voices[0].layout, Layout::Bouncing);
        run(&mut player, 6);
        assert_eq!(player.voices[0].layout, Layout::Forwards);
    }

    #[test]
    fn the_volume_column_offset_counts_in_steps_of_65536_frames() {
        let start = |format: Format, effect: u8, param: u8| {
            let cells = vec![Cell { vol_cmd: VolCmd::Offset, vol: 1, effect, param, ..note(61) }];
            let mut module = module(format, cells);
            module.samples[0].data = vec![1000; 100_000];
            module.samples[0].loop_ = Loop::default();
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 1);
            player.voices[0].cursor.position >> FRAC_BITS
        };
        for format in [Format::Mod, Format::S3m, Format::It] {
            let offset = if format == Format::Mod { 9 } else { 15 };
            // Alone, and added to an offset effect.
            assert_eq!(start(format, 0, 0), 65536, "{format:?}");
            assert_eq!(start(format, offset, 0x10), 65536 + 0x1000, "{format:?}");
        }
    }

    #[test]
    fn a_plain_vibrato_reads_then_moves_but_not_on_the_first_tick() {
        use crate::module::Vibrato;
        // H8F on two rows: the second row's first tick, and its second.
        let deltas = |style: Vibrato| {
            let cells = vec![Cell { effect: 8, param: 0x8F, ..note(61) }, effect(8, 0x8F)];
            let mut module = module(Format::It, cells);
            module.vibrato = style;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 7);
            let first = (player.channels[0].vibrato_delta, player.channels[0].vibrato_position);
            run(&mut player, 1);
            (first, (player.channels[0].vibrato_delta, player.channels[0].vibrato_position))
        };
        let wave = |position: u8| crate::tables::modplug_waveform(0, position, &mut 0);
        // Five steps of 8 on the first row; the next first tick reads on
        // without moving.
        let ((first, at), (second, after)) = deltas(Vibrato::Plain { shift: 6, rests: false });
        assert_eq!((first, at), (wave(40) * 60 / 64, 40));
        assert_eq!((second, after), (wave(40) * 60 / 64, 48));
        // Resting on the first tick, and twice as shallow.
        let ((first, at), (second, _)) = deltas(Vibrato::Plain { shift: 7, rests: true });
        assert_eq!((first, at), (0, 40));
        assert_eq!(second, wave(40) * 60 / 128);
    }

    #[test]
    fn digibooster_oscillators_read_their_own_wave() {
        use crate::module::{Oscillator, Vibrato};
        // H8F, then a new note under H8F: the vibrato reads DigiBooster's
        // wave and carries on through the note.
        let cells = vec![Cell { effect: 8, param: 0x8F, ..note(61) }, Cell { effect: 8, param: 0x8F, ..note(61) }];
        let mut vibrato = module(Format::It, cells);
        vibrato.vibrato = Vibrato::Plain { shift: 7, rests: true };
        vibrato.oscillator = Oscillator::DigiBooster;
        vibrato.old_effects = true;
        let mut player = Player::new(Song::new(vibrato), 48_000);
        run(&mut player, 2);
        let wave = crate::tables::digibooster_waveform;
        assert_eq!((player.channels[0].vibrato_delta, player.channels[0].vibrato_position), (wave(0) * 60 / 128, 8));
        run(&mut player, 6);
        assert_eq!((player.channels[0].vibrato_delta, player.channels[0].vibrato_position), (wave(40) * 60 / 128, 48));
        assert_eq!((wave(0), wave(18), wave(50), wave(64)), (33, 127, -128, 33));

        // Tremolo (R84) reads it too, a 64th of the depth in Impulse
        // Tracker's units, and moves by the speed after the first tick.
        let cells = vec![Cell { effect: 18, param: 0x84, ..note(61) }];
        let mut tremolo = module(Format::It, cells);
        tremolo.oscillator = Oscillator::DigiBooster;
        tremolo.old_effects = true;
        let mut player = Player::new(Song::new(tremolo), 48_000);
        run(&mut player, 1);
        assert_eq!((player.channels[0].tremolo_delta, player.channels[0].tremolo_position), ((33 * 4 / 16 + 2) / 4, 0));
        run(&mut player, 2);
        assert_eq!((player.channels[0].tremolo_delta, player.channels[0].tremolo_position), ((96 * 4 / 16 + 2) / 4, 16));
    }

    #[test]
    fn protracker_offsets_move_on_without_notes_and_stop_at_the_end() {
        // A 1024-frame sample. 901 beside a note moves the start 256 for
        // the note and 256 more after; 901 alone, 256 more; 902 alone
        // reaches the end, and the next bare note is silent until an
        // instrument number comes.
        let cells = vec![
            Cell { effect: 9, param: 1, ..note(61) },
            effect(9, 1),
            Cell { note: 61, ..Cell::default() },
            effect(9, 2),
            Cell { note: 61, ..Cell::default() },
            note(61),
        ];
        let mut module = module(Format::Mod, cells);
        module.samples[0].data = vec![1000; 1024];
        module.samples[0].loop_ = Loop::default();
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 1);
        assert_eq!(player.channels[0].note_offset, 512);
        run(&mut player, 6);
        assert_eq!(player.channels[0].note_offset, 768);
        run(&mut player, 6);
        assert!(player.voices[0].active);
        run(&mut player, 6);
        assert!(player.channels[0].offset_gone);
        assert_eq!(player.channels[0].note_offset, 768);
        run(&mut player, 6);
        assert!(!player.voices[0].active || player.voices[0].dying);
        run(&mut player, 6);
        assert!(!player.channels[0].offset_gone && player.voices[0].active);
    }

    #[test]
    fn protracker_glides_keep_their_target_until_they_arrive() {
        // C-5; C-6 3xx; C-5 alone; 3xx: the last glides on towards C-6.
        let cells = vec![
            note(61),
            Cell { effect: 3, param: 0x01, ..note(73) },
            note(61),
            Cell { effect: 3, param: 0x08, ..Cell::default() },
        ];
        let mut player = Player::new(Song::new(module(Format::Mod, cells.clone())), 48_000);
        run(&mut player, 18);
        let start = player.channels[0].period;
        run(&mut player, 6);
        assert_eq!(player.channels[0].period, start - 5 * 8 * 4);
        // Without ProTracker's ways the plain note took the target with it.
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        player.set_quirks(false);
        run(&mut player, 24);
        assert_eq!(player.channels[0].period, start);

        // Once arrived, the target is gone: 3xx after a glide that got
        // there, from a note slid away, stays put.
        let cells = vec![
            note(61),
            Cell { effect: 3, param: 0xFF, ..note(73) },
            Cell { effect: 2, param: 0x10, ..Cell::default() },
            Cell { effect: 3, param: 0x08, ..Cell::default() },
        ];
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        run(&mut player, 18);
        let slid = player.channels[0].period;
        run(&mut player, 6);
        assert_eq!(player.channels[0].period, slid);
    }

    #[test]
    fn protracker_finetune_belongs_to_the_channel() {
        // E52 on a row of its own, then a bare note: played at finetune 2.
        // An instrument number alone then puts the sample's back.
        let cells = vec![
            note(61),
            effect(0xE, 0x52),
            Cell { note: 61, ..Cell::default() },
            Cell { instrument: 1, ..Cell::default() },
            Cell { note: 61, ..Cell::default() },
        ];
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        run(&mut player, 13);
        assert_eq!(player.channels[0].period, protracker_period(60, 2, true));
        run(&mut player, 12);
        assert_eq!(player.channels[0].period, protracker_period(60, 0, true));
    }

    #[test]
    fn protracker_unplayed_delays_still_set_the_period() {
        // C-6 delayed past the row's end never plays, but the C-5 still
        // sounding takes up its period once the next row writes it out.
        let cells = vec![note(61), Cell { effect: 0xE, param: 0xD7, ..note(73) }, Cell::default()];
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        run(&mut player, 12);
        assert_eq!(player.channels[0].period, protracker_period(60, 0, true));
        run(&mut player, 1);
        assert_eq!(player.channels[0].period, protracker_period(72, 0, true));
        assert!(player.voices[0].active);
    }

    #[test]
    fn protracker_plays_the_whole_sample_before_a_loop_from_the_start() {
        let mut module = module(Format::Mod, vec![note(61)]);
        module.type_name = "mod".to_string();
        module.samples[0].loop_ = Loop { kind: LoopKind::Forward, start: 0, end: 32 };
        module.samples.resize(31, Sample::default());
        let song = Song::new(module);
        let wave = &song.waves[0].main;
        assert_eq!((wave.end, wave.loop_start, wave.loop_end), (96, 64, 96));
        assert_eq!(song.sample_frames(0), 64);
        assert_eq!(song.module.samples[0].loop_.end, 32);
    }

    #[test]
    fn scream_tracker_notes_slid_up_to_nothing_stop() {
        // A high note slid up past a period of 0, then slid back down.
        let up = Cell { effect: 6, param: 0x7F, ..Cell::default() };
        let down = Cell { effect: 5, param: 0x10, ..Cell::default() };
        let mut module = module(Format::S3m, vec![note(100), up, up, up, down]);
        module.samples[0].c5_speed = 65535;
        let mut player = Player::new(Song::new(module), 48_000);
        let speed = player.speed as usize;
        render(&mut player, 960 * speed * 4);
        assert_eq!(player.channels[0].period, 0);
        // The slide down finds nothing to move.
        let (audio, _) = render(&mut player, 960 * speed);
        assert_eq!(player.channels[0].period, 0);
        assert!(audio.iter().all(|value| value.abs() < 1e-6));
    }

    #[test]
    fn scream_tracker_amiga_limits_hold_notes_between_c3_and_b5() {
        // A very high note, slid further up, then a very low one slid down.
        let up = Cell { effect: 6, param: 0x10, ..Cell::default() };
        let down = Cell { effect: 5, param: 0x10, ..Cell::default() };
        let mut module = module(Format::S3m, vec![note(100), up, note(13), down]);
        module.amiga_limits = true;
        let mut player = Player::new(Song::new(module), 48_000);
        let speed = player.speed as usize;
        render(&mut player, 960 * speed * 2);
        assert_eq!(player.channels[0].period, 453);
        render(&mut player, 960 * speed * 2);
        assert_eq!(player.channels[0].period, 3424);
    }

    #[test]
    fn scream_tracker_takes_up_a_new_sample_at_once() {
        // Row 0 plays sample 1; row 1 names sample 2 with a glide.
        let glide = Cell { note: 61, instrument: 2, effect: 7, param: 1, ..Cell::default() };
        let mut module = module(Format::S3m, vec![note(61), glide]);
        module.samples.push(Sample {
            data: vec![-10_000; 1000],
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: 1000 },
            c5_speed: 8363,
            volume: 64,
            global_volume: 64,
            ..Sample::default()
        });
        let mut player = Player::new(Song::new(module), 48_000);
        let speed = player.speed as usize;
        render(&mut player, 960 * speed + 100);
        let position = player.voices[0].cursor.position;
        assert_eq!(player.voices[0].sample, 1);
        assert!(position > 0);
    }

    #[test]
    fn scream_tracker_adlib_channels_play_on_the_chip() {
        // A sine on both operators at full volume, on AdLib melody channel 1.
        let mut module = module(Format::S3m, vec![note(61), Cell::default(), Cell { note: NOTE_CUT, ..Cell::default() }]);
        module.channel_settings[0].adlib = Some(0);
        module.samples[0] = Sample {
            adlib: Some([0x01, 0x01, 0x3F, 0x00, 0xF0, 0xF0, 0x00, 0x00, 0, 0, 0, 0]),
            c5_speed: 8363,
            volume: 63,
            global_volume: 64,
            ..Sample::default()
        };
        let mut player = Player::new(Song::new(module), 48_000);
        let (audio, _) = render(&mut player, 960 * 6);
        let peak = audio.iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak > 0.05, "{peak}");
        assert!(!player.voices[0].active);
        // Muted, it is not heard at all, but runs on.
        player.set_muted(0, true);
        render(&mut player, 960);
        let (audio, _) = render(&mut player, 960);
        assert!(audio.iter().all(|value| value.abs() < 0.01));
        player.set_muted(0, false);
        // Keyed off, the note dies away.
        render(&mut player, 960 * 12);
        let (audio, _) = render(&mut player, 960 * 6);
        let peak = audio.iter().fold(0.0f32, |peak, value| peak.max(value.abs()));
        assert!(peak < 0.01, "{peak}");
    }

    #[test]
    fn protracker_vibrato_works_in_whole_periods() {
        // 48F: ProTracker's table at step 8 is 180, times 15, shifted down
        // by 7: 21 periods. Past the halfway point it swings the other way.
        let cells = vec![Cell { effect: 4, param: 0x8F, ..note(61) }, effect(4, 0x8F), effect(4, 0x8F)];
        let mut player = Player::new(Song::new(module(Format::Mod, cells)), 48_000);
        run(&mut player, 3);
        assert_eq!((player.channels[0].vibrato_delta, player.channels[0].vibrato_position), (21 * 4, 64));
        run(&mut player, 7);
        // Position 224 (step 24, in the second half).
        assert_eq!((player.channels[0].vibrato_delta, player.channels[0].vibrato_position), (-21 * 4, 0));
    }

    #[test]
    fn impulse_tracker_keeps_the_last_slides_step() {
        // D01, then K23: two digits that mean nothing together slide on by
        // the step before. (Speed 6: five ticks a row.)
        let volumes = |second: Cell| {
            let mut player = Player::new(Song::new(module(Format::It, vec![note(61), effect(4, 0x01), second])), 48_000);
            run(&mut player, 12);
            let before = player.channels[0].volume;
            run(&mut player, 6);
            (before, player.channels[0].volume)
        };
        assert_eq!(volumes(effect(11, 0x23)), (59, 54));
        assert_eq!(volumes(effect(4, 0x23)), (59, 59));
    }

    #[test]
    fn impulse_tracker_ignores_a_gliding_slide_where_nothing_sounds() {
        // L00 beside a first note: not a sound. G00 plays it.
        let sounds = |glide: u8| {
            let cells = vec![Cell { effect: glide, ..note(61) }];
            let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
            run(&mut player, 3);
            player.sounding(0)
        };
        assert!(!sounds(12));
        assert!(sounds(7));
    }

    #[test]
    fn impulse_tracker_doubles_full_volume_into_silence() {
        // Q?F doubles: 32 becomes 64, and 64 a negative byte.
        let volume = |volume: u8| {
            let cells = vec![Cell { vol_cmd: VolCmd::Volume, vol: volume, ..note(61) }, effect(17, 0xF1)];
            let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
            run(&mut player, 6);
            let before = player.channels[0].volume;
            // The first it changes to.
            (0..6).map(|_| { run(&mut player, 1); player.channels[0].volume }).find(|now| *now != before)
        };
        assert_eq!(volume(64), Some(0));
        assert_eq!(volume(16), Some(32));
    }

    #[test]
    fn impulse_tracker_replays_a_number_after_a_glide_only_where_the_keymap_transposes() {
        use crate::module::Instrument;
        // C-5, G to D-5, then the number alone.
        let restarts = |up: u8| {
            let cells = vec![note(61), Cell { note: 63, effect: 7, param: 1, ..Cell::default() }, Cell { instrument: 1, ..Cell::default() }];
            let mut module = module(Format::It, cells);
            module.use_instruments = true;
            let mut instrument = Instrument::default();
            for (key, entry) in instrument.keymap.iter_mut().enumerate() {
                *entry = ((key as u8 + 1 + up).min(120), 1);
            }
            module.instruments.push(instrument);
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 12);
            let before = player.channels[0].period;
            run(&mut player, 1);
            before != player.channels[0].period
        };
        assert!(!restarts(0));
        assert!(restarts(12));
    }

    #[test]
    fn impulse_tracker_stops_a_slide_past_its_end_and_the_glide_with_it() {
        // L20 up to a far note from volume 63: past 64 on its first tick,
        // so one step of the glide (at G01's speed) is all there is.
        let steps = |volume: u8| {
            let start = Cell { vol_cmd: VolCmd::Volume, vol: volume, ..note(61) };
            let aim = Cell { note: 73, effect: 7, param: 1, ..Cell::default() };
            let mut player = Player::new(Song::new(module(Format::It, vec![start, aim, effect(12, 0x20)])), 48_000);
            run(&mut player, 13);
            let mut last = player.channels[0].period;
            (0..5)
                .filter(|_| {
                    run(&mut player, 1);
                    std::mem::replace(&mut last, player.channels[0].period) != player.channels[0].period
                })
                .count()
        };
        assert_eq!(steps(63), 1);
        assert_eq!(steps(10), 5);
    }

    #[test]
    fn impulse_tracker_waves_wait_where_nothing_sounds() {
        // H88 on a channel whose note was cut leaves the wave where it was.
        let cut = Cell { note: NOTE_CUT, ..Cell::default() };
        let mut player = Player::new(Song::new(module(Format::It, vec![note(61), cut, effect(8, 0x88)])), 48_000);
        run(&mut player, 18);
        assert_eq!(player.channels[0].vibrato_position, 0);
    }

    #[test]
    fn impulse_tracker_glides_restart_only_another_instruments_envelopes() {
        use crate::module::{Envelope, EnvelopePoint, Instrument};
        let position = |second: u8| {
            let cells = vec![note(61), Cell { note: 73, instrument: second, effect: 7, param: 1, ..Cell::default() }];
            let mut module = module(Format::It, cells);
            module.use_instruments = true;
            let envelope = Envelope {
                enabled: true,
                points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 99, value: 10 }],
                ..Envelope::default()
            };
            let mut instrument = Instrument { volume_envelope: envelope, ..Instrument::default() };
            for (key, entry) in instrument.keymap.iter_mut().enumerate() {
                *entry = (key as u8 + 1, 1);
            }
            module.instruments = vec![instrument.clone(), instrument];
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 8);
            player.voices[0].volume_envelope.tick
        };
        assert_eq!(position(1), 8);
        assert_eq!(position(2), 2);
    }

    #[test]
    fn impulse_tracker_old_effects_start_an_instrument_over_after_a_note_off() {
        use crate::module::{Envelope, EnvelopePoint, Instrument};
        let position = |old_effects: bool| {
            let off = Cell { note: NOTE_OFF, ..Cell::default() };
            let number = Cell { instrument: 1, ..Cell::default() };
            let mut module = module(Format::It, vec![note(61), off, number]);
            module.use_instruments = true;
            module.old_effects = old_effects;
            let envelope = Envelope {
                enabled: true,
                points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 99, value: 10 }],
                ..Envelope::default()
            };
            let mut instrument = Instrument { volume_envelope: envelope, ..Instrument::default() };
            for (key, entry) in instrument.keymap.iter_mut().enumerate() {
                *entry = (key as u8 + 1, 1);
            }
            module.instruments = vec![instrument];
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 14);
            player.voices[0].volume_envelope.tick
        };
        assert_eq!(position(true), 2);
        assert_eq!(position(false), 14);
    }

    #[test]
    fn impulse_tracker_number_after_a_compatible_glide_leaves_the_note_alone() {
        use crate::module::Instrument;
        // Instrument 1's note, a glide naming 2, then 1 alone: with
        // "compatible Gxx" it is still 1's note that sounds, and goes on.
        let mut cells = vec![
            note(61),
            Cell { instrument: 2, effect: 7, param: 1, ..Cell::default() },
            Cell { instrument: 1, ..Cell::default() },
        ];
        cells.resize(4, Cell::default());
        let mut module = module(Format::It, cells);
        module.use_instruments = true;
        module.compatible_gxx = true;
        let mut instrument = Instrument::default();
        for (key, entry) in instrument.keymap.iter_mut().enumerate() {
            *entry = (key as u8 + 1, 1);
        }
        module.instruments = vec![instrument.clone(), instrument];
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 12);
        player.voices[0].fade = 1234;
        run(&mut player, 2);
        assert_eq!(player.voices[0].fade, 1234);
    }

    #[test]
    fn impulse_tracker_arpeggio_makes_a_volume_column_glide_up_land_at_once() {
        // g1 up an octave: with J00 beside it, there on its first step;
        // on its own, still on the way.
        let after_a_step = |arpeggio: bool| {
            let glide = Cell { note: 73, vol_cmd: VolCmd::TonePorta, vol: 1, ..Cell::default() };
            let glide = if arpeggio { Cell { effect: 10, param: 0x37, ..glide } } else { glide };
            let mut player = Player::new(Song::new(module(Format::It, vec![note(61), glide])), 48_000);
            run(&mut player, 8);
            !player.channels[0].has_target
        };
        assert!(after_a_step(true));
        assert!(!after_a_step(false));
    }

    #[test]
    fn impulse_tracker_vibrato_stays_out_of_the_pitch_once_a_glide_is_there() {
        // A volume-column vibrato beside a glide to the note that sounds.
        let start = Cell { effect: 8, param: 0x88, ..note(61) };
        let glide = Cell { note: 61, vol_cmd: VolCmd::VibratoDepth, vol: 4, effect: 7, param: 0x10, ..Cell::default() };
        let mut player = Player::new(Song::new(module(Format::It, vec![start, glide])), 48_000);
        run(&mut player, 1);
        let period = player.channels[0].period;
        run(&mut player, 11);
        assert_eq!(player.channels[0].period, period);
    }

    #[test]
    fn impulse_tracker_panning_slides_end_a_held_panbrello() {
        // Y88, then P01: what the panbrello last added is dropped.
        let mut player = Player::new(Song::new(module(Format::It, vec![Cell { effect: 25, param: 0x88, ..note(61) }, effect(16, 0x01)])), 48_000);
        run(&mut player, 6);
        assert_ne!(player.channels[0].panbrello_hold, 0);
        run(&mut player, 2);
        assert_eq!(player.channels[0].panbrello_hold, 0);
    }

    #[test]
    fn impulse_tracker_forgets_to_vary_a_note_with_a_panning_beside_it() {
        use crate::module::Instrument;
        let play = |cell: Cell| {
            let mut module = module(Format::It, vec![cell]);
            module.use_instruments = true;
            let mut instrument = Instrument { volume_swing: 100, pan_swing: 64, ..Instrument::default() };
            for (key, entry) in instrument.keymap.iter_mut().enumerate() {
                *entry = (key as u8 + 1, 1);
            }
            module.instruments = vec![instrument];
            let mut player = Player::new(Song::new(module), 48_000);
            let seed = player.impulse_seed;
            run(&mut player, 1);
            (player.impulse_seed != seed, player.voices[0].varied_volume.is_some(), player.channels[0].pan)
        };
        // Both numbers drawn and used; or, beside a panning, neither.
        let (drawn, varied, _) = play(note(61));
        assert!(drawn && varied);
        assert_eq!(play(Cell { vol_cmd: VolCmd::Panning, vol: 16, ..note(61) }), (false, false, 64));
        // `S8x` comes after them, and has the last word on the panning.
        let (drawn, varied, pan) = play(Cell { effect: 19, param: 0x85, ..note(61) });
        assert!(drawn && varied);
        assert_eq!(pan, 84);
    }

    #[test]
    fn digibooster_glides_on_the_first_tick_and_slides_at_speed_one() {
        // G20 to C-6: one step on the row's first tick with the setting.
        let glide = |first_tick_glide: bool| {
            let cells = vec![note(61), Cell { effect: 7, param: 0x20, ..note(73) }];
            let mut module = module(Format::It, cells);
            module.first_tick_glide = first_tick_glide;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 6);
            let before = player.channels[0].period;
            run(&mut player, 1);
            before - player.channels[0].period
        };
        assert_eq!(glide(false), 0);
        assert!(glide(true) > 0);

        // A01, then F10 and D02: at speed 1, a slide up and a volume slide
        // down on the only tick.
        let slides = |slides_at_speed_one: bool| {
            let cells = vec![Cell { effect: 1, param: 1, ..note(61) }, effect(6, 0x10), effect(4, 0x02)];
            let mut module = module(Format::It, cells);
            module.type_name = "dbm".into();
            module.slides_at_speed_one = slides_at_speed_one;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 1);
            let (period, volume) = (player.channels[0].period, player.channels[0].volume);
            run(&mut player, 1);
            let period = period - player.channels[0].period;
            run(&mut player, 1);
            (period, volume - player.channels[0].volume)
        };
        assert_eq!(slides(false), (0, 0));
        let (period, volume) = slides(true);
        assert!(period > 0 && volume == 2);
    }

    #[test]
    fn own_pitch_rules_under_impulse_tracker_effects_take_the_finetune() {
        use crate::module::Pitch;
        let period = |finetune: i8| {
            let mut module = module(Format::It, vec![note(61)]);
            module.pitch = Pitch::TunedPeriods;
            module.samples[0].finetune = finetune;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 1);
            player.channels[0].period
        };
        // ProTracker's C-5 periods (in quarters): 428, and three eighths
        // of a semitone flat, 437 and a half (half of finetune -3's 875).
        assert_eq!((period(0), period(-3)), (428 * 4, 875 * 2));
    }

    #[test]
    fn composer_669_slides_and_vibrato() {
        use crate::module::{GlideCarry, Vibrato};
        let hertz = |player: &Player| -player.channels[0].period;
        // A portamento up of 4 units of 5 Hz on every tick, carried on to
        // the next row, which has none, and stopped by an effect.
        let cells = vec![Cell { effect: 6, param: 4, ..note(61) }, Cell::default(), effect(1, 4)];
        let mut slides = module(Format::It, cells);
        (slides.slide_hertz, slides.fast_portamentos, slides.glide_carry) = (Some((5, 1)), true, GlideCarry::UntilNoteOrEffect);
        let mut player = Player::new(Song::new(slides), 48_000);
        let start = crate::tables::hertz_note(60, 8363);
        run(&mut player, 6);
        assert_eq!(hertz(&player), start + 6 * 80);
        run(&mut player, 6);
        assert_eq!(hertz(&player), start + 12 * 80);
        run(&mut player, 6);
        assert_eq!(hertz(&player), start + 12 * 80);

        // The vibrato: up by depth times 167 Hz on every other tick.
        let cells = vec![Cell { effect: 8, param: 0x11, ..note(61) }];
        let mut vibrato = module(Format::It, cells);
        (vibrato.slide_hertz, vibrato.vibrato) = (Some((5, 1)), Vibrato::Alternating { hertz: 167 });
        let mut player = Player::new(Song::new(vibrato), 48_000);
        let deltas: Vec<i32> = (0..4)
            .map(|_| {
                player.next_tick();
                player.channels[0].vibrato_delta
            })
            .collect();
        // Depth 4 (one step) times 167 Hz, in units of 5 Hz.
        assert_eq!(deltas, [0, -133, 0, -133]);
    }

    #[test]
    fn a_pattern_loop_may_wait_for_another_channel_s() {
        // Two channels loop rows 0 and 1 once each (E60, E61): together,
        // or one after the other.
        let length = |waits: bool| {
            let mut module = module(Format::Mod, vec![Cell::default()]);
            module.channels = 2;
            module.channel_settings = vec![Default::default(); 2];
            let (start, again) = (effect(14, 0x60), effect(14, 0x61));
            let cells = vec![start, start, again, again, Cell::default(), Cell::default()];
            module.patterns = vec![Pattern { rows: 3, cells }];
            module.one_loop_at_a_time = waits;
            let song = Song::new(module);
            (song.duration() / 0.12).round() as usize
        };
        assert_eq!(length(false), 5);
        assert_eq!(length(true), 7);
    }

    #[test]
    fn fasttracker_loops_count_on_each_channel_alike() {
        // E61 and E62 on one row: each channel keeps its own count and
        // neither waits, so the row plays six times.
        let mut counts = module(Format::Xm, vec![Cell::default()]);
        counts.channels = 2;
        counts.channel_settings = vec![Default::default(); 2];
        counts.patterns = vec![Pattern { rows: 1, cells: vec![effect(14, 0x61), effect(14, 0x62)] }];
        assert_eq!((Song::new(counts).duration() / 0.12).round() as usize, 6);

        // A loop to the right of a jump: the jump goes to the loop's row.
        let mut jump = module(Format::Xm, vec![Cell::default()]);
        jump.channels = 2;
        jump.channel_settings = vec![Default::default(); 2];
        let empty = Cell::default();
        let first = vec![empty, empty, empty, effect(14, 0x60), effect(11, 1), effect(14, 0x61)];
        jump.patterns = vec![Pattern { rows: 3, cells: first }, Pattern { rows: 3, cells: vec![empty; 6] }];
        jump.orders = vec![0, 1];
        let mut player = Player::new(Song::new(jump), 48_000);
        let mut rows = Vec::new();
        for _ in 0..5 * 6 {
            player.next_tick();
            if rows.last() != Some(&(player.order, player.row)) {
                rows.push((player.order, player.row));
            }
        }
        assert_eq!(rows, [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2)]);

        // In ModPlug Tracker's XMs the loop comes first, and the jump after
        // it, to the next pattern's start.
        let mut modplug = player.song.module.clone();
        modplug.tracker = "ModPlug Tracker 1.16".to_string();
        let mut player = Player::new(Song::new(modplug), 48_000);
        let mut rows = Vec::new();
        for _ in 0..7 * 6 {
            player.next_tick();
            if rows.last() != Some(&(player.order, player.row)) {
                rows.push((player.order, player.row));
            }
        }
        assert_eq!(rows, [(0, 0), (0, 1), (0, 2), (0, 1), (0, 2), (1, 0), (1, 1)]);
    }

    #[test]
    fn impulse_tracker_vibrato_moves_before_it_sounds() {
        // H4F: a sixteen-tick cycle, fifteen sixteenths of a semitone
        // deep, already under way on the row's first tick.
        let mut cells = vec![note(61), effect(8, 0x4F)];
        cells.resize(4, Cell::default());
        let play = |old_effects: bool| {
            let mut module = module(Format::It, cells.clone());
            module.linear_slides = true;
            module.old_effects = old_effects;
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 6);
            (0..5)
                .map(|_| {
                    player.next_tick();
                    -player.channels[0].vibrato_delta
                })
                .collect::<Vec<i32>>()
        };
        // Each step is rounded: 24 * 60 / 64 = 22.5 makes 23.
        assert_eq!(play(false), [23, 42, 55, 60, 55]);
        // "Old effects": still on the first tick, twice as deep, inverted.
        assert_eq!(play(true), [0, -45, -84, -111, -120]);

        // ModPlug Tracker's own vibrato starts at the bottom of its swing.
        let mut module = module(Format::It, cells.clone());
        module.linear_slides = true;
        module.quirks.set(Quirk::ModPlugOscillators);
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 6);
        let rises: Vec<i32> = (0..5)
            .map(|_| {
                player.next_tick();
                -player.channels[0].vibrato_delta
            })
            .collect();
        assert_eq!(rises, [-59, -54, -42, -22, 0]);
    }

    #[test]
    fn impulse_tracker_glides_onto_another_sample_start_the_filter_afresh() {
        // Without instruments: a filtered note, the filter opened wide,
        // then a glide onto sample 2.
        let glide = Cell { note: 61, instrument: 2, effect: 7, param: 1, ..Cell::default() };
        let mut module = module(Format::It, vec![note(61), Cell::default(), glide]);
        module.samples.push(module.samples[0].clone());
        let mut player = Player::new(Song::new(module), 48_000);
        let speed = player.speed as usize;
        player.channels[0].cutoff = 32;
        render(&mut player, 960 * speed);
        assert!(player.voices[0].filter.enabled);
        // Opening it wide while the note sounds leaves it as it was...
        player.channels[0].cutoff = 127;
        render(&mut player, 960 * speed);
        assert!(player.voices[0].filter.enabled);
        // ...but the new sample is a new note to the mixer.
        render(&mut player, 960 * speed);
        assert_eq!(player.voices[0].sample, 1);
        assert!(!player.voices[0].filter.enabled);
    }

    #[test]
    fn a_glide_with_nothing_sounding_is_a_plain_note_to_impulse_tracker() {
        // A note, a cut, then a note with a portamento (G01).
        let cut = Cell { note: NOTE_CUT, ..Cell::default() };
        let mut cells = vec![note(61), cut, Cell { effect: 7, param: 1, ..note(73) }];
        cells.resize(4, Cell::default());
        let play = |quirks: bool| {
            let mut module = module(Format::It, cells.clone());
            module.linear_slides = true;
            let mut player = Player::new(Song::new(module), 48_000);
            player.set_quirks(quirks);
            // Into the second row: the cut note has ramped away, and is
            // back at its top.
            render(&mut player, 7 * 960);
            assert!(!player.voices[0].active && player.voices[0].cursor.position == 0);
            render(&mut player, 7 * 960);
            (sounding(&player), player.channels[0].period)
        };
        // Impulse Tracker plays the new note at its own pitch; without
        // that habit it sounds too, but glides there from the old one.
        assert_eq!(play(true), (1, -16726));
        assert_eq!(play(false), (1, -8393));
    }

    #[test]
    fn a_finished_loop_moves_its_start_except_for_modplug() {
        // SB0, SB1, nothing, SB1, then two more rows.
        let mut cells = vec![effect(19, 0xB0), effect(19, 0xB1), Cell::default(), effect(19, 0xB1)];
        cells.resize(6, Cell::default());
        let rows = |modplug: bool| {
            let mut module = module(Format::It, cells.clone());
            if modplug {
                module.quirks.set(Quirk::ModPlugLoops);
            }
            (Song::new(module).duration() / 0.12).round() as u32
        };
        // Impulse Tracker's second loop starts after the first: rows 0 1,
        // 0 1, 2 3, 2 3, 4 5.
        assert_eq!(rows(false), 10);
        // ModPlug's goes back to the first loop's start, where the song
        // has been before in just this state: it has come round.
        assert_eq!(rows(true), 6);
    }

    #[test]
    fn impulse_tracker_cuts_for_good_and_ignores_wild_global_volumes() {
        // SC1, then a volume command: there is no note left to hear it.
        let volume = Cell { vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() };
        let mut cells = vec![Cell { effect: 19, param: 0xC1, ..note(61) }, volume];
        cells.resize(4, Cell::default());
        let mut player = Player::new(Song::new(module(Format::It, cells.clone())), 48_000);
        render(&mut player, 9 * 960);
        assert_eq!(sounding(&player), 0);
        // V81 is no volume at all; V40 is half.
        cells[0] = Cell { effect: 22, param: 0x81, ..note(61) };
        cells[1] = effect(22, 0x40);
        let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
        run(&mut player, 1);
        assert_eq!(player.global_volume, 128);
        run(&mut player, 6);
        assert_eq!(player.global_volume, 64);
    }

    #[test]
    fn switching_an_impulse_tracker_envelope_off_stops_it_where_it_is() {
        use crate::module::{Envelope, EnvelopePoint, Instrument};
        // A volume envelope falling to nothing; S77 on the second row.
        let mut cells = vec![note(61), effect(19, 0x77)];
        cells.resize(4, Cell::default());
        let envelope = Envelope {
            enabled: true,
            points: vec![EnvelopePoint { tick: 0, value: 64 }, EnvelopePoint { tick: 16, value: 0 }],
            ..Envelope::default()
        };
        let instrument = Instrument { volume_envelope: envelope, ..Instrument::default() };
        let mut player = Player::new(Song::new(with_instrument(module(Format::It, cells), instrument)), 48_000);
        run(&mut player, 1);
        let full = player.voices[0].gains.target_left;
        run(&mut player, 6);
        let (position, level) = (player.voices[0].volume_envelope.tick, player.voices[0].gains.target_left);
        // Six ticks were read; the sixth value, 44 of 64, is what holds.
        assert_eq!(position, 6);
        assert!((level / full - 44.0 / 64.0).abs() < 0.001);
        run(&mut player, 8);
        assert_eq!(player.voices[0].volume_envelope.tick, position);
        assert_eq!(player.voices[0].gains.target_left, level);
    }

    #[test]
    fn what_an_offset_needs_beside_it_depends_on_the_impulse_tracker() {
        // As versions 2.14, 2.14 patch 3 and 2.14 patch 5 played them.
        let position = |quirk: Option<Quirk>, beside: Cell| {
            let mut module = module(Format::It, vec![note(61), Cell { effect: 15, param: 8, ..beside }]);
            module.samples[0].data = vec![1000; 8192];
            module.samples[0].loop_.end = 8192;
            quirk.map(|quirk| module.quirks.set(quirk));
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 7);
            player.voices[0].cursor.position >> crate::mixer::FRAC_BITS
        };
        let (instrument, off) = (Cell { instrument: 1, ..Cell::default() }, Cell { note: NOTE_OFF, ..Cell::default() });
        for (quirk, beside, moves) in [
            (Some(Quirk::ImpulseTracker214), instrument, true),
            (Some(Quirk::OffsetNeedsNote), instrument, false),
            (None, instrument, true),
            (Some(Quirk::ImpulseTracker214), off, true),
            (Some(Quirk::OffsetNeedsNote), off, false),
            (None, off, false),
            (Some(Quirk::OffsetNeedsNote), note(61), true),
        ] {
            assert_eq!(position(quirk, beside) >= 2048, moves, "{quirk:?} {beside:?}");
        }
    }

    #[test]
    fn early_impulse_trackers_keep_volume_column_slides_at_another_scale() {
        // `E1` in the volume column, then `E00`: 4 a tick and 4 again, or
        // up to 2.14's second patch 4 and then 16.
        let pitch = |early: bool| {
            let column = Cell { vol_cmd: VolCmd::PortaDown, vol: 1, ..Cell::default() };
            let mut module = module(Format::It, vec![note(61), column, Cell { effect: 5, ..Cell::default() }]);
            module.linear_slides = true;
            if early {
                module.quirks.set(Quirk::ImpulseTracker214);
            }
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 12);
            let first = player.channels[0].period;
            run(&mut player, 6);
            (first, player.channels[0].period)
        };
        let slid = |from: i32, amount: i32| (0..5).fold(from, |period, _| crate::tables::hertz_linear_slide(period, -amount));
        let first = slid(-8363, 16);
        assert_eq!(pitch(false), (first, slid(first, 16)));
        assert_eq!(pitch(true), (first, slid(first, 64)));
    }

    #[test]
    fn older_impulse_trackers_play_their_own_way() {
        let play = |quirk: Option<Quirk>, cells: Vec<Cell>, ticks: usize, set: fn(&mut Module)| {
            let mut module = module(Format::It, cells);
            set(&mut module);
            quirk.map(|quirk| module.quirks.set(quirk));
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, ticks);
            player
        };
        let fx = |effect: u8, param: u8| Cell { effect, param, ..Cell::default() };

        // `W35`, five ticks of it.
        let volume = |quirk| play(quirk, vec![fx(22, 0x80), fx(23, 0x35)], 12, |_| ()).global_volume;
        assert_eq!((volume(None), volume(Some(Quirk::ImpulseTracker211))), (128, 103));

        // `SB1` on row 3 after a finished loop from row 0: back to the row
        // after the loop, or before 2.10 to its start.
        let rows = |quirk| {
            let cells = vec![fx(19, 0xB0), fx(19, 0xB1), Cell::default(), fx(19, 0xB1), Cell::default()];
            play(quirk, cells, 6 * 6 + 1, |_| ()).row()
        };
        assert_eq!((rows(None), rows(Some(Quirk::ImpulseTracker209))), (2, 0));

        // A break beside a loop, to its right; and two channels' loops.
        let place = |quirk, cells: Vec<Cell>, rows: usize| {
            let wide = |module: &mut Module| {
                module.channels = 2;
                module.channel_settings = vec![Default::default(); 2];
                module.patterns[0].rows /= 2;
                module.orders = vec![0, 0];
            };
            let player = play(quirk, cells, 6 * rows + 1, wide);
            (player.order(), player.row())
        };
        let beside = vec![Cell::default(), Cell::default(), fx(19, 0xB1), fx(3, 0), Cell::default(), Cell::default()];
        assert_eq!(place(None, beside.clone(), 2), (0, 0));
        assert_eq!(place(Some(Quirk::BreakBeatsLoop), beside, 2), (1, 0));
        let mut both = vec![Cell::default(); 8];
        (both[2], both[5]) = (fx(19, 0xB0), fx(19, 0xB1));
        assert_eq!(place(None, both.clone(), 3), (0, 0));
        assert_eq!(place(Some(Quirk::SharedLoop), both, 3), (0, 1));

        // A note-off beside a vibrato.
        let wave = |quirk| {
            let cells = vec![note(61), fx(8, 0x4F), Cell { note: NOTE_OFF, ..fx(8, 0x4F) }];
            play(quirk, cells, 13, |_| ()).channels[0].vibrato_position
        };
        assert!(wave(Some(Quirk::ImpulseTracker208)) < wave(None));

        // A glide beside a note-off.
        let glides = |quirk| {
            let cells = vec![note(61), Cell { note: 73, ..fx(7, 1) }, Cell { note: NOTE_OFF, ..fx(7, 0) }, fx(7, 0)];
            let mut player = play(quirk, cells, 12, |_| ());
            [6, 6].map(|ticks| {
                let from = player.channels[0].period;
                run(&mut player, ticks);
                player.channels[0].period != from
            })
        };
        assert_eq!((glides(None), glides(Some(Quirk::NoteOffHoldsGlide))), ([true, true], [false, true]));

        // `T14` slides from 125 or is nothing at all.
        let tempo = |quirk| play(quirk, vec![fx(20, 0x14)], 6, |_| ()).tempo();
        assert_eq!((tempo(None), tempo(Some(Quirk::NoTempoSlides))), (145, 125));

        // A sample to the left whose instrument is to the right, or with no
        // instruments at all.
        let pan = |quirk, cells: Vec<Cell>, instruments: bool, old_effects: bool| {
            let mut module = module(Format::It, cells);
            module.samples[0].panning = Some(32);
            module.old_effects = old_effects;
            if instruments {
                module = with_instrument(module, crate::module::Instrument { default_pan: Some(224), ..Default::default() });
            }
            module.quirks = Default::default();
            Option::map(quirk, |quirk| module.quirks.set(quirk));
            let mut player = Player::new(Song::new(module), 48_000);
            run(&mut player, 7);
            player.voices[0].gains.target_left > player.voices[0].gains.target_right
        };
        let (named, unnamed) = (vec![note(61); 2], vec![note(61), Cell { instrument: 0, ..note(61) }]);
        for (quirk, cells, instruments, old_effects, left) in [
            (None, &named, true, true, true),
            (Some(Quirk::ImpulseTracker211), &named, true, false, true),
            (Some(Quirk::ImpulseTracker211), &named, true, true, false),
            (Some(Quirk::ImpulseTracker211), &unnamed, true, true, true),
            (Some(Quirk::InstrumentPansFirst), &named, true, false, false),
            (Some(Quirk::InstrumentPansFirst), &named, false, false, false),
            (Some(Quirk::ImpulseTracker208), &named, true, false, false),
            (Some(Quirk::ImpulseTracker208), &named, false, false, false),
            (None, &named, false, false, true),
        ] {
            assert_eq!(pan(quirk, cells.clone(), instruments, old_effects), left, "{quirk:?} {instruments} {old_effects}");
        }
    }

    #[test]
    fn impulse_tracker_slides_in_both_columns_share_a_memory() {
        // A slide down of 9 in the volume column beside E02: the effect
        // column has the last word, and both columns slide by its 2.
        let both = Cell { vol_cmd: VolCmd::PortaDown, vol: 9, effect: 5, param: 2, ..Cell::default() };
        // Then G00 alone glides by that same 2 (the memory is shared).
        let mut cells = vec![note(61), both, Cell { effect: 7, ..note(49) }];
        cells.resize(4, Cell::default());
        let mut module = module(Format::It, cells);
        module.linear_slides = true;
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 12);
        let mut expected = -8363;
        for _ in 0..10 {
            expected = crate::tables::hertz_linear_slide(expected, -8);
        }
        assert_eq!(player.channels[0].period, expected);
        run(&mut player, 6);
        for _ in 0..5 {
            expected = crate::tables::hertz_linear_slide(expected, -8);
        }
        assert_eq!(player.channels[0].period, expected);
    }

    #[test]
    fn an_impulse_tracker_filter_opened_wide_mid_note_stays_on() {
        // Z40 closes the filter half way; Z7F opens it fully, which only a
        // new note takes for "no filter".
        let mut cells = vec![Cell { effect: 26, param: 0x40, ..note(61) }, effect(26, 0x7F), note(61)];
        cells.resize(4, Cell::default());
        let mut player = Player::new(Song::new(module(Format::It, cells)), 48_000);
        run(&mut player, 1);
        assert!(player.voices[0].filter.enabled);
        run(&mut player, 6);
        assert!(player.voices[0].filter.enabled);
        run(&mut player, 6);
        assert!(!player.voices[0].filter.enabled);
    }

    #[test]
    fn zxx_runs_the_macro_the_channel_has_chosen() {
        // The song's second macro sets the resonance. Z30 with the first
        // macro is a cutoff; after SF1 it is a resonance; \\10 slides the
        // resonance down to 0x10 by the end of its row.
        let mut macros = crate::module::Macros::default();
        macros.parametric[1] = "F0F001z".to_string();
        let mut cells =
            vec![Cell { effect: 26, param: 0x30, ..note(61) }, effect(19, 0xF1), effect(26, 0x50), effect(28, 0x10)];
        cells.resize(6, Cell::default());
        let mut module = module(Format::It, cells);
        module.macros = Some(macros);
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 1);
        assert_eq!((player.channels[0].cutoff, player.channels[0].resonance), (0x30, 0));
        run(&mut player, 12);
        assert_eq!((player.channels[0].cutoff, player.channels[0].resonance), (0x30, 0x50));
        run(&mut player, 8);
        let midway = player.channels[0].resonance;
        assert!(midway < 0x50 && midway > 0x10, "{midway}");
        run(&mut player, 3);
        assert_eq!(player.channels[0].resonance, 0x10);
    }

    #[test]
    fn a_midi_reset_in_a_macro_opens_every_channels_filter() {
        // Z20 on two channels, then ZFF, whose macro is a lone FF.
        let mut macros = crate::module::Macros::default();
        macros.fixed[0x7F] = "FF".to_string();
        let mut module = module(Format::It, vec![]);
        module.channels = 2;
        module.channel_settings = vec![Default::default(); 2];
        let cells = vec![effect(26, 0x20), effect(26, 0x20), effect(26, 0xFF), Cell::default()];
        module.patterns[0] = Pattern { rows: 2, cells };
        module.macros = Some(macros);
        let mut player = Player::new(Song::new(module), 48_000);
        run(&mut player, 1);
        assert_eq!((player.channels[0].cutoff, player.channels[1].cutoff), (0x20, 0x20));
        run(&mut player, 6);
        assert_eq!((player.channels[0].cutoff, player.channels[1].cutoff), (127, 127));
        assert_eq!((player.channels[0].resonance, player.channels[1].resonance), (0, 0));
    }

    #[test]
    fn a_macros_u_is_the_volume_the_mixer_last_worked_out() {
        // A note at volume 32, cut; then a note whose Z00 runs "F0F000u".
        let mut macros = crate::module::Macros::default();
        macros.parametric[0] = "F0F000u".to_string();
        let cut = Cell { note: NOTE_CUT, ..Cell::default() };
        let cells = vec![Cell { vol_cmd: VolCmd::Volume, vol: 32, ..note(61) }, cut, Cell { effect: 26, param: 0, ..note(61) }];
        let mut module = module(Format::It, cells);
        module.macros = Some(macros);
        let mut player = Player::new(Song::new(module), 48_000);
        let speed = player.speed as usize;
        render(&mut player, 960 * speed * 2 - 100);
        // Half volume is 64 of 128; the cut leaves it as it was.
        assert_eq!(player.voices[0].final_volume, 64);
        render(&mut player, 960);
        assert_eq!(player.channels[0].cutoff, 64);
    }

    #[test]
    fn impulse_tracker_silences_a_voice_whose_volume_rounds_to_nothing() {
        // Global, sample and module volumes all at 1 of 64 or 128: well under
        // one of Impulse Tracker's 16384 steps, so nothing comes out.
        let mut quiet = module(Format::It, vec![note(61)]);
        quiet.global_volume = 1;
        quiet.samples[0].global_volume = 1;
        quiet.samples[0].volume = 1;
        let mut player = Player::new(Song::new(quiet.clone()), 48_000);
        let (left, _) = render(&mut player, 4800);
        assert!(left.iter().all(|&sample| sample == 0.0));
        // Other formats keep the faint sound.
        quiet.format = Format::S3m;
        let mut player = Player::new(Song::new(quiet), 48_000);
        let (left, _) = render(&mut player, 4800);
        assert!(left.iter().any(|&sample| sample != 0.0));
    }

    #[test]
    fn scream_tracker_starts_ticks_on_the_sound_blaster_s_blocks() {
        // The gaps between rows of three ticks at tempo 125, in blocks of 64
        // bytes, as the program itself played them in mono and in stereo.
        for mix_rate in [43_478, 22_000] {
            let mut scream = module(Format::S3m, vec![Cell::default(); 64]);
            scream.mix_rate = Some(mix_rate);
            (scream.initial_speed, scream.initial_tempo) = (3, 125);
            let mut player = Player::new(Song::new(scream), 1_000_000);
            let gaps: Vec<u32> = (0..12)
                .map(|_| (0..3).map(|_| player.skip_tick()).sum::<u32>())
                .map(|micros| (micros as f64 / (64.0 * 23.0)).round() as u32)
                .collect();
            assert_eq!(gaps, [40, 41, 41, 41, 40, 41, 41, 41, 40, 41, 41, 40]);
        }
    }

    #[test]
    fn impulse_tracker_steps_through_samples_in_sixteen_bit_fractions() {
        // C-5 at 8363 Hz, mixed at 48 kHz: 8363 * 65536 / 48000 = 11418.6,
        // which Impulse Tracker's mixer keeps as 11418 sixty-five-thousandths.
        let mut player = Player::new(Song::new(module(Format::It, vec![note(61)])), 48_000);
        render(&mut player, 960);
        assert_eq!(player.voices[0].cursor.increment, 11418 << (FRAC_BITS - 16));
        // Scream Tracker's from its clock over a whole period, 14317056 /
        // 1712 = 8362 Hz, stepped at its own 22000 Hz: 24909 steps there,
        // which the Sound Blaster plays at a million over 46, 21739 Hz.
        let mut scream = module(Format::S3m, vec![note(61)]);
        scream.mix_rate = Some(22_000);
        let mut player = Player::new(Song::new(scream), 48_000);
        render(&mut player, 960);
        assert_eq!(player.voices[0].cursor.increment, ((24909u64 * 1_000_000) << (FRAC_BITS - 16)) / (46 * 48_000));
    }

    #[test]
    fn scream_tracker_note_cuts_wait_for_a_pitch() {
        // Cut on tick 1, the note stays silent through a volume of its own
        // and comes back with a slide, going on from where it stopped.
        let cut = Cell { note: 61, instrument: 1, effect: 19, param: 0xC1, ..Cell::default() };
        let loud = Cell { vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() };
        let slide = Cell { effect: 5, param: 1, ..Cell::default() };
        let mut scream = module(Format::S3m, vec![cut, loud, slide]);
        scream.tracker = "Scream Tracker 3.20 - 3.21 (SB)".into();
        let mut player = Player::new(Song::new(scream), 48_000);
        let row = 5760;
        let (left, _) = render(&mut player, row * 3);
        let peak = |from: usize| left[from..from + 960].iter().fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(peak(0) > 0.01);
        assert!(peak(row + 960) == 0.0, "{}", peak(row + 960));
        assert!(peak(row * 2 + 1920) > 0.01);
    }

    #[test]
    fn scream_tracker_vibrato_holds_through_a_first_tick() {
        // H48 at speed 6: the sine in steps of 4, times 8 over 32; each
        // row's first tick keeps the last one's pitch, and a row with no
        // effect goes back to the note's own.
        let vibrato = Cell { effect: 8, param: 0x48, ..Cell::default() };
        let mut scream = module(Format::S3m, vec![Cell { effect: 8, param: 0x48, ..note(61) }, vibrato, Cell::default()]);
        scream.tracker = "Scream Tracker 3.20 - 3.21 (SB)".into();
        let mut player = Player::new(Song::new(scream), 48_000);
        let mut periods = Vec::new();
        for _ in 0..13 {
            render(&mut player, 960);
            periods.push(player.voices[0].period - 1712);
        }
        assert_eq!(periods[..7], [0, 0, 0x61 / 4, 0xB4 / 4, 0xEB / 4, 0xFF / 4, 0xFF / 4]);
        assert_eq!(periods[12], 0);
    }

    #[test]
    fn scream_tracker_channels_keep_what_effects_leave() {
        let heard = |cells: Vec<Cell>| {
            let mut scream = module(Format::S3m, cells);
            scream.tracker = "Scream Tracker 3.20 - 3.21 (SB)".into();
            let mut player = Player::new(Song::new(scream), 48_000);
            let mut ticks = Vec::new();
            for _ in 0..18 {
                render(&mut player, 960);
                let sounds = player.voices[0].active && !player.voices[0].dying && player.voices[0].halted.is_none();
                ticks.push(if sounds { player.channels[0].st3.heard } else { 0 });
            }
            ticks
        };
        let volume = Cell { vol_cmd: VolCmd::Volume, vol: 64, ..Cell::default() };
        // A global volume waits for the channel's own to be set.
        let global = heard(vec![note(61), effect(22, 32), volume]);
        assert_eq!((global[11], global[12]), (63, 31));
        // A tremor's silence outlasts its row: on, off, and left there.
        let tremor = heard(vec![note(61), effect(9, 0x04), Cell::default()]);
        assert!(tremor[6..].contains(&0) && tremor[17] == tremor[11], "{tremor:?}");
        // After a note-off a glide's note stays silent, with no instrument
        // number to bring the sample back.
        let off = Cell { note: NOTE_CUT, ..Cell::default() };
        let glide = Cell { note: 63, effect: 7, param: 8, ..Cell::default() };
        assert_eq!(heard(vec![note(61), off, Cell { vol_cmd: VolCmd::Volume, vol: 64, ..glide }])[12..], [0; 6]);
        assert!(heard(vec![note(61), off, Cell { instrument: 1, ..glide }])[14] > 0);
    }

    #[test]
    fn an_ultrasound_hears_of_a_held_note_s_pitch_when_its_turn_comes() {
        // The second channel slides down while the first starts a note.
        let cells = vec![note(61), note(61), note(61), effect(5, 0x20), Cell::default(), effect(5, 0x20)];
        let mut scream = module(Format::S3m, cells);
        (scream.channels, scream.channel_settings) = (2, vec![Default::default(); 2]);
        scream.patterns[0].rows = 3;
        scream.initial_speed = 1;
        scream.ultrasound = Some(crate::module::Ultrasound { voices: 16, stereo: true });
        scream.fast_volume_slides = false;
        let mut player = Player::new(Song::new(scream), 1_000_000);
        player.next_tick();
        player.channels[1].period += 400;
        player.voices[0].fresh = true;
        player.update_voices(&player.song.clone());
        let voice = &player.voices[1];
        // (A millionth of a second a word.)
        assert_eq!(voice.turn, ultrasound::SET_UP + ultrasound::RAMP + ultrasound::KEEP_UP / 2);
        assert!(voice.coming.is_some_and(|coming| coming < voice.cursor.increment));
        // ...which is also where the driver sees it, in whole samples.
        let seen = voice.cursor.position + voice.turn as u64 * voice.cursor.increment;
        assert_eq!(voice.reached, seen >> FRAC_BITS << FRAC_BITS);
    }

    #[test]
    fn panning_on_an_ultrasound_restarts_the_voice_a_tick_back() {
        let pan = Cell { effect: 19, param: 0x8C, ..Cell::default() };
        let mut scream = module(Format::S3m, vec![note(61), pan]);
        scream.samples[0].data.resize(65536, 0);
        scream.samples[0].loop_ = Loop::default();
        scream.ultrasound = Some(crate::module::Ultrasound { voices: 16, stereo: true });
        let mut player = Player::new(Song::new(scream.clone()), 48_000);
        let tick = player.tick_frames() as usize;
        render(&mut player, tick * 5 + 10);
        let reached = player.voices[0].reached;
        render(&mut player, tick);
        assert!(player.voices[0].cursor.position < reached + (tick as u64 / 4 << FRAC_BITS));
        assert_eq!(player.voices[0].balance, Some(0xC));
        // The Sound Blaster Pro pays no heed.
        (scream.ultrasound, scream.fixed_panning) = (None, true);
        let mut player = Player::new(Song::new(scream), 48_000);
        render(&mut player, tick * 7);
        assert_eq!(player.channels[0].pan, 128);
    }

    #[test]
    fn notes_on_an_ultrasound_wait_for_each_other() {
        // Scream Tracker 3.21, recorded: three notes on a row come about 9
        // frames in 48,000 late, and seven about 25.
        for (channels, late) in [(3, 9..=13), (7, 24..=29)] {
            let mut scream = module(Format::S3m, vec![note(61)]);
            (scream.channels, scream.channel_settings) = (channels, vec![Default::default(); channels]);
            scream.patterns[0].cells = vec![Cell::default(); 64 * channels];
            scream.patterns[0].cells[..channels].fill(note(61));
            scream.patterns[0].rows = 64;
            scream.ultrasound = Some(crate::module::Ultrasound { voices: 16, stereo: true });
            let mut player = Player::new(Song::new(scream), 48_000);
            let (left, _) = render(&mut player, 100);
            let first = left.iter().position(|&sample| sample != 0.0).unwrap();
            assert!(late.contains(&first), "{channels} notes after {first} frames");
        }
    }

    #[test]
    fn a_muted_channel_on_an_ultrasound_takes_its_time_all_the_same() {
        // A note on every row of three channels: each lets go of the one
        // before, which the card has to be told, heard or not.
        let mut scream = module(Format::S3m, vec![note(61)]);
        (scream.channels, scream.channel_settings) = (3, vec![Default::default(); 3]);
        scream.patterns[0].cells = vec![note(61); 64 * 3];
        scream.patterns[0].rows = 64;
        scream.ultrasound = Some(crate::module::Ultrasound { voices: 16, stereo: true });
        let song = Song::new(scream);
        let last = |muted: bool| {
            let mut player = Player::new(song.clone(), 48_000);
            player.set_muted(0, muted);
            player.set_muted(1, muted);
            let (mut left, mut right, mut taps) = (vec![0.0; 40_000], vec![0.0; 40_000], vec![0.0; 120_000]);
            player.render(&mut left, &mut right, Some(&mut taps));
            taps.split_off(80_000)
        };
        assert!(last(true).iter().any(|&sample| sample != 0.0));
        assert!(last(false) == last(true));
    }

    #[test]
    fn scream_tracker_glides_leave_a_finished_sample_finished() {
        // A sample that has run out stays silent under a glide, instrument
        // and all; a note-off leaves it at its top, and the glide plays it.
        let glide = Cell { note: 66, instrument: 1, effect: 7, param: 0x10, ..Cell::default() };
        let off = Cell { note: NOTE_OFF, ..Cell::default() };
        let mut scream = module(Format::S3m, vec![note(61), glide, off, glide]);
        scream.samples[0].loop_ = Loop::default();
        let mut player = Player::new(Song::new(scream), 48_000);
        let row = 5760;
        let (left, _) = render(&mut player, row * 4);
        assert!(left[..300].iter().any(|&sample| sample != 0.0));
        assert!(left[row..row * 2].iter().all(|&sample| sample == 0.0));
        assert!(left[row * 3..row * 3 + 300].iter().any(|&sample| sample != 0.0));
    }

    /// The rows played, from cells `(row, channel, effect, parameter)` of
    /// the first of two patterns of 64 rows.
    fn rows_played(format: Format, tracker: &str, cells: &[(usize, usize, u8, u8)], count: usize) -> Vec<(usize, usize)> {
        let mut module = module(format, vec![Cell::default()]);
        (module.type_name, module.tracker) = (match format { Format::S3m => "s3m", Format::Mod => "mod", _ => "xm" }.into(), tracker.into());
        (module.channels, module.channel_settings) = (2, vec![Default::default(); 2]);
        module.initial_speed = 2;
        let mut first = vec![Cell::default(); 128];
        for &(row, channel, command, param) in cells {
            first[row * 2 + channel] = effect(command, param);
        }
        module.patterns = vec![Pattern { rows: 64, cells: first }, Pattern { rows: 64, cells: vec![Cell::default(); 128] }];
        module.orders = vec![0, 1];
        let mut player = Player::new(Song::new(module), 48_000);
        let mut rows = Vec::new();
        while rows.len() < count && player.skip_tick() != 0 {
            if player.tick() == 0 {
                rows.push((player.order(), player.row()));
            }
        }
        rows
    }

    #[test]
    fn scream_tracker_breaks_wait_for_its_one_loop() {
        let rows = |cells: &[_], count| rows_played(Format::S3m, "Scream Tracker 3.20 - 3.21 (SB)", cells, count);
        // SB1 with a break beside it: only once the loop is done.
        assert_eq!(rows(&[(1, 0, 19, 0xB1), (1, 1, 3, 0x05)], 5), [(0, 0), (0, 1), (0, 0), (0, 1), (1, 5)]);
        // A break to row 70 plays one row there.
        assert_eq!(rows(&[(0, 0, 3, 0x70)], 2), [(0, 0), (1, 70)]);
        // A break beside a row delay happens again with the repeat, from
        // the order it had gone on to: past the end here, and round.
        assert_eq!(rows(&[(0, 0, 3, 0x05), (0, 1, 19, 0xE1)], 2), [(0, 0), (0, 0)]);
    }

    #[test]
    fn fasttracker_skips_a_row_after_a_delay_beside_a_break() {
        let rows = |delay| rows_played(Format::Xm, "FastTracker v2.00", &[(0, 0, 13, 5), (0, 1, 14, delay)], 4);
        let after = |delay| rows(delay).into_iter().find(|&(order, _)| order == 1);
        assert_eq!(after(0xE0), Some((1, 5)));
        assert_eq!(after(0xE2), Some((1, 6)));
        let looped = |delay| rows_played(Format::Xm, "FastTracker v2.00", &[(1, 0, 14, 0x61), (1, 1, 14, delay)], 5);
        assert_eq!(looped(0xE0)[2], (0, 0));
        assert_eq!(looped(0xE1)[3], (0, 1));
    }

    #[test]
    fn protracker_moves_on_before_a_row_delay_repeats() {
        let rows = |cells: &[_], count| rows_played(Format::Mod, "ProTracker or compatible", cells, count);
        // D05 and EE1: row 5 is passed over.
        assert_eq!(rows(&[(0, 0, 13, 5), (0, 1, 14, 0xE1)], 3), [(0, 0), (0, 0), (1, 6)]);
        // E63 beside EE1 counts on the repeat too, so the loop is
        // never done: the third time round is the first again, the end.
        let played = rows(&[(2, 0, 14, 0x63), (2, 1, 14, 0xE1)], 9);
        assert_eq!((played[4], played.len()), ((0, 0), 8));
        // A jump beside a loop goes to the loop's row.
        assert_eq!(rows(&[(2, 0, 14, 0x60), (3, 0, 11, 1), (3, 1, 14, 0x61)], 5)[4], (1, 0));
    }

    #[test]
    fn impulse_tracker_s_filter_starts_with_something_in_it() {
        // Silence through a closed filter: a thump, in its own songs.
        let loudest = |tracker: &str| {
            let mut module = module(Format::It, vec![Cell { effect: 26, param: 0x10, ..note(61) }]);
            module.tracker = tracker.to_string();
            module.samples[0].data.fill(0);
            let mut player = Player::new(Song::new(module), 48_000);
            let (left, _) = render(&mut player, 2000);
            left.iter().fold(0f32, |most, sample| most.max(sample.abs()))
        };
        assert!(loudest("Impulse Tracker 2.14p4-5") > 0.001);
        assert_eq!(loudest("Schism Tracker 0.50"), 0.0);
        // The remainder of 8363 * 65536 by 48000, in sixteen bits.
        assert_eq!(impulse::filter_left_over(8363, 48_000), (8363u32 * 65536 % 48_000) as u16 as i16 as f32 * 2.0);
    }

    #[test]
    fn odd_modules_do_not_panic() {
        // Notes with no instrument, instruments that do not exist, wild
        // effects: all of it must render something or nothing, quietly.
        let mut cells = Vec::new();
        for index in 0..256u32 {
            cells.push(Cell {
                note: (index * 7 % 256) as u8,
                instrument: (index * 13 % 256) as u8,
                vol_cmd: VolCmd::Volume,
                vol: (index % 80) as u8,
                effect: (index % 36) as u8,
                param: (index * 31 % 256) as u8,
            });
        }
        for format in [Format::Mod, Format::S3m, Format::Xm, Format::It] {
            let mut module = module(format, cells.clone());
            module.orders = vec![0, ORDER_SKIP, 7, 0, ORDER_END];
            let mut player = Player::new(Song::new(module), 44_100);
            player.set_repeat(true);
            render(&mut player, 44_100 * 3);
        }
    }
}
