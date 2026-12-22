//! Tracker quirks: the ways a tracker departs from the plain reading of
//! its format, which music written in it came to rely on.
//!
//! A loader works out which tracker made a file and records that
//! tracker's quirks in the module. The player follows them unless told
//! not to, in which case every format plays by its plain rules.

use crate::module::Format;

/// One quirk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Quirk {
    /// ProTracker timed by the screen's refresh: `Fxx` always sets the
    /// ticks per row, never the tempo.
    VblankTiming,
    /// The loader could not tell whether the file wants [`VblankTiming`];
    /// settled by the song's length once it is loaded.
    ///
    /// [`VblankTiming`]: Quirk::VblankTiming
    VblankSuspect,
    /// ProTracker: a new tempo takes hold on the row's second tick.
    TempoOnSecondTick,
    /// ProTracker: slides do not remember their last parameter.
    NoSlideMemory,
    /// ProTracker: a row delay beside a pattern break passes over the row
    /// broken to.
    DelayBreakSkipsRow,
    /// ProTracker, FastTracker: a pattern loop beside a row delay comes
    /// back one row late.
    LoopAfterDelaySkipsRow,
    /// FastTracker: after `E60`, the next pattern starts on that row.
    LoopRestartsNextPattern,
    /// Scream Tracker: one parameter memory shared by most effects.
    SharedEffectMemory,
    /// Impulse Tracker: pitch is a whole number of hertz.
    WholeHertz,
    /// Impulse Tracker: in a song with instruments, a note whose
    /// instrument has no sample for it takes the whole cell with it,
    /// effects included.
    EmptyKeySwallowsCell,
    /// Impulse Tracker: a channel that has played nothing remembers C-0,
    /// which an instrument number on its own will then play.
    FirstNoteMemory,
    /// Impulse Tracker: a note with a tone portamento, when nothing is
    /// sounding to glide from, simply plays. Without this it starts at the
    /// pitch the channel was left at and glides from there, and with no
    /// instrument number beside it stays a released note.
    GlideNeedsNote,
    /// Impulse Tracker: an instrument's or sample's own panning holds for
    /// the one note, and the channel's panning returns with the next.
    /// Without this it is taken with the instrument number and stays.
    NotePanning,
    /// ModPlug Tracker: its own, louder mixing levels.
    ModPlugLevels,
    /// ModPlug Tracker: a pattern loop waits while another channel's loop
    /// is running.
    OneLoopAtATime,
    /// ModPlug Tracker, playing an IT file: a pattern loop that has
    /// finished keeps its start row, a loop beats a jump on its row as it
    /// does a break, and leaving the pattern by a break or jump forgets
    /// every loop that was running.
    ModPlugLoops,
    /// ModPlug Tracker, playing an IT file: vibrato, tremolo and panbrello
    /// keep its MOD player's coarser waveforms, read before they move on;
    /// a vibrato starts a quarter of the way round and downwards, and a
    /// panbrello lets go of the panning as soon as it stops.
    ModPlugOscillators,
    /// ModPlug Tracker: Impulse Tracker's linear slides are worked out on
    /// whole Amiga periods, which are coarse in the high octaves: notes
    /// there sit a few cents off, and slides move in larger steps.
    ModPlugPeriods,
    /// ModPlug Tracker: ping-pong loops turn at the loop's end, playing
    /// its last frame twice, where Impulse Tracker turns on that frame.
    /// Settled when the song is prepared: switching quirks off in the
    /// player does not undo it.
    ModPlugPingPong,
    /// FastTracker: a panning envelope that reaches its sustain point
    /// while the key is still down stays there for good.
    PanEnvelopeSticks,
    /// FastTracker: a delayed cell (`EDx`) starts the envelopes over
    /// whatever it holds: with no note the last one plays again, and a
    /// key-off releases nothing.
    DelayedNoteRetriggers,
    /// FastTracker: a glide in the volume column beside a `3xx` counts
    /// double, and the `3xx` not at all.
    DoubledVolumeGlide,
    /// FastTracker: a volume-column pan slide left by 0 goes hard left.
    PanSlideZero,
    /// FastTracker: `Lxx` moves the panning envelope only if the volume
    /// envelope has a sustain point.
    EnvelopePositionNeedsSustain,
    /// FastTracker: the tremolo's ramp is a triangle whose direction
    /// depends on where the vibrato is.
    TremoloRampFollowsVibrato,
    /// FastTracker: an arpeggio on a row of sixteen ticks or more reads
    /// past the end of its table.
    ArpeggioTableOverrun,
    /// FastTracker: a glide that came up to its note from below treats
    /// later glides to that note as coming from above.
    GlideArrivesFromBelow,
    /// FastTracker: on a row's first tick `Rxy` counts oddly: an
    /// instrument number sets its count back, and a volume in the volume
    /// column holds it off.
    RetriggerFirstTick,
    /// ProTracker: an instrument number without a note swaps in the new
    /// sample only when the playing one reaches the end of its loop, and
    /// brings a stopped channel's looped sample back to life.
    SampleSwap,
    /// ProTracker: `E9x` also retriggers on a row's first tick when the
    /// row has no note, and brings back a sample that has stopped.
    RetriggerWithoutNote,
    /// ProTracker: `9xx` moves the channel's start for good, adding its
    /// amount twice over; notes without an instrument number start from
    /// there, and an instrument number puts it back.
    StackedOffset,
    /// Scream Tracker: a note without an instrument number starts from the
    /// last sample offset the channel used.
    OffsetWithoutInstrument,
    /// Scream Tracker: the pitch heard never goes above period 64, though
    /// the channel's own period may, and slides stop at period 32767.
    St3PeriodLimits,
    /// Scream Tracker: `Kxy` and `Lxy` leave out their volume slide on a
    /// row's first tick, fine or fast slides included.
    NoCombinedSlidesOnFirstTick,
    /// ProTracker: an arpeggio past the top of its period table reads on
    /// into the next finetune's, or plays period 0.
    ArpeggioWraparound,
    /// FastTracker: an arpeggio counts the row's ticks down, so on a row
    /// of six its `y` comes before its `x`, and it stands on whatever note
    /// slides have brought the pitch to.
    ArpeggioCountsDown,
    /// FastTracker: a period slid below its lowest octave wraps round to
    /// high pitches rather than falling silent.
    FrequencyWraps,
    /// FastTracker: a sample's finetune counts only in eighths of its
    /// steps, sixteen to the semitone.
    FinetuneEighths,
    /// FastTracker: a key-off cutting a note that has no volume envelope
    /// also starts its fade, so a later volume cannot bring it back; and
    /// an instrument number on its own presses the key again.
    KeyOffFades,
    /// ProTracker: a note without a glide leaves the glide's target where
    /// it was, and a glide that arrives forgets its target, so a later
    /// `3xx` goes nowhere.
    GlideTargetSticks,
    /// ProTracker: vibrato and tremolo on its own 32-step table, worked
    /// out in whole periods and volumes; the tremolo's ramp turns by the
    /// vibrato's position, and the random waveform is a square.
    ProTrackerOscillators,
    /// ProTracker: finetune belongs to the channel. `E5x` sets it on any
    /// row, an instrument number puts back its sample's, and a note with
    /// no instrument number plays at whatever it is.
    ChannelFinetune,
    /// ProTracker: a delayed note the row is too short for still sets the
    /// channel's period, which the sounding note takes up when a later
    /// tick writes the period out.
    UnplayedDelaySetsPeriod,
    /// Impulse Tracker 2.13 and 2.14, before its first patch: an envelope
    /// passes over the last tick before each of its points, so that it runs
    /// fast. (Not with old effects on.)
    EnvelopesSkipTicks,
    /// Impulse Tracker up to 2.14's second patch. The volume column's pitch
    /// slides keep their amount in the memory they share with `Exx` and
    /// `Fxx` at four times the scale, and `Oxx` beside a note-off moves the
    /// note that is ending.
    ImpulseTracker214,
    /// Impulse Tracker 2.12: an instrument's own panning goes before its
    /// sample's, and a sample's counts for nothing in a song without
    /// instruments.
    InstrumentPansFirst,
    /// Impulse Tracker up to 2.11: `Wxy` with both digits slides down by
    /// the second, and with old effects on an instrument's panning goes
    /// before its sample's on the rows that name it.
    ImpulseTracker211,
    /// Impulse Tracker up to 2.09: a pattern loop that has finished keeps
    /// its start.
    ImpulseTracker209,
    /// Impulse Tracker up to 2.07: a glide beside a note-off or cut waits
    /// for its next row.
    NoteOffHoldsGlide,
    /// Impulse Tracker up to 2.08: samples' own panning counts for nothing,
    /// and a note-off beside a vibrato starts its wave over as a note does.
    ImpulseTracker208,
    /// Impulse Tracker 2.08: the "old effects" switch is also the one that
    /// gives `Gxx` a memory of its own.
    OldEffectsPartMemories,
    /// Impulse Tracker before 2.00: a break to the right of a pattern loop
    /// goes before it.
    BreakBeatsLoop,
    /// Impulse Tracker before 1.04: all channels share one pattern loop.
    SharedLoop,
    /// Impulse Tracker up to 2.06: `T` only sets the tempo, from 33 up.
    NoTempoSlides,
    /// Impulse Tracker 2.14's third patch: `Oxx` needs a note beside it, an
    /// instrument number being enough before and since.
    OffsetNeedsNote,
    /// Scream Tracker up to 3.01. A pattern loop with no start given comes
    /// back to its own row, one that has finished keeps its start, and a
    /// break does not wait for it. `Oxx` has no memory; `S1x`, `S8x` and
    /// `Uxy` do nothing. A slide after a vibrato moves the channel's own
    /// pitch rather than taking up the one heard, a glide goes on from the
    /// one heard, and neither stops at the ends of the range.
    ScreamTracker301,
    /// Scream Tracker up to 3.03. `I00` is a tremor of no length, `Cxx`
    /// takes any digits, `S1x` is for all the channels at once and rounds
    /// another way, and `SB0` beside a row delay marks the next row.
    ScreamTracker303,
}

impl Quirk {
    pub const ALL: [Quirk; 57] = [
        Quirk::VblankTiming,
        Quirk::VblankSuspect,
        Quirk::TempoOnSecondTick,
        Quirk::NoSlideMemory,
        Quirk::DelayBreakSkipsRow,
        Quirk::LoopAfterDelaySkipsRow,
        Quirk::LoopRestartsNextPattern,
        Quirk::SharedEffectMemory,
        Quirk::WholeHertz,
        Quirk::EmptyKeySwallowsCell,
        Quirk::FirstNoteMemory,
        Quirk::GlideNeedsNote,
        Quirk::NotePanning,
        Quirk::ModPlugLevels,
        Quirk::OneLoopAtATime,
        Quirk::ModPlugLoops,
        Quirk::ModPlugOscillators,
        Quirk::ModPlugPeriods,
        Quirk::ModPlugPingPong,
        Quirk::PanEnvelopeSticks,
        Quirk::DelayedNoteRetriggers,
        Quirk::DoubledVolumeGlide,
        Quirk::PanSlideZero,
        Quirk::EnvelopePositionNeedsSustain,
        Quirk::TremoloRampFollowsVibrato,
        Quirk::ArpeggioTableOverrun,
        Quirk::GlideArrivesFromBelow,
        Quirk::RetriggerFirstTick,
        Quirk::SampleSwap,
        Quirk::RetriggerWithoutNote,
        Quirk::StackedOffset,
        Quirk::OffsetWithoutInstrument,
        Quirk::St3PeriodLimits,
        Quirk::NoCombinedSlidesOnFirstTick,
        Quirk::ArpeggioWraparound,
        Quirk::ArpeggioCountsDown,
        Quirk::FrequencyWraps,
        Quirk::FinetuneEighths,
        Quirk::KeyOffFades,
        Quirk::GlideTargetSticks,
        Quirk::ProTrackerOscillators,
        Quirk::ChannelFinetune,
        Quirk::UnplayedDelaySetsPeriod,
        Quirk::EnvelopesSkipTicks,
        Quirk::ImpulseTracker214,
        Quirk::InstrumentPansFirst,
        Quirk::ImpulseTracker211,
        Quirk::ImpulseTracker209,
        Quirk::NoteOffHoldsGlide,
        Quirk::ImpulseTracker208,
        Quirk::OldEffectsPartMemories,
        Quirk::BreakBeatsLoop,
        Quirk::SharedLoop,
        Quirk::NoTempoSlides,
        Quirk::OffsetNeedsNote,
        Quirk::ScreamTracker301,
        Quirk::ScreamTracker303,
    ];

    /// A short name for display.
    pub fn name(self) -> &'static str {
        match self {
            Quirk::VblankTiming => "vblank timing",
            Quirk::VblankSuspect => "timing unknown",
            Quirk::TempoOnSecondTick => "late tempo",
            Quirk::NoSlideMemory => "no slide memory",
            Quirk::DelayBreakSkipsRow => "delay+break skips a row",
            Quirk::LoopAfterDelaySkipsRow => "loop+delay skips a row",
            Quirk::LoopRestartsNextPattern => "E60 carries over",
            Quirk::SharedEffectMemory => "shared effect memory",
            Quirk::WholeHertz => "whole-hertz pitch",
            Quirk::EmptyKeySwallowsCell => "empty key swallows the cell",
            Quirk::FirstNoteMemory => "first note is C-0",
            Quirk::GlideNeedsNote => "a glide needs a note",
            Quirk::NotePanning => "panning per note",
            Quirk::ModPlugLevels => "modplug levels",
            Quirk::OneLoopAtATime => "one loop at a time",
            Quirk::ModPlugLoops => "modplug pattern loops",
            Quirk::ModPlugOscillators => "modplug vibrato",
            Quirk::ModPlugPeriods => "modplug periods",
            Quirk::ModPlugPingPong => "modplug ping-pong",
            Quirk::PanEnvelopeSticks => "pan envelope sticks",
            Quirk::DelayedNoteRetriggers => "delayed notes retrigger",
            Quirk::DoubledVolumeGlide => "Mx doubles beside 3xx",
            Quirk::PanSlideZero => "pan slide by 0 goes left",
            Quirk::EnvelopePositionNeedsSustain => "Lxx spares the pan envelope",
            Quirk::TremoloRampFollowsVibrato => "tremolo ramp follows vibrato",
            Quirk::ArpeggioTableOverrun => "arpeggio past 16 ticks",
            Quirk::GlideArrivesFromBelow => "glide sticks above",
            Quirk::RetriggerFirstTick => "Rxy first-tick rules",
            Quirk::SampleSwap => "sample swap at loop end",
            Quirk::RetriggerWithoutNote => "E9x on the first tick",
            Quirk::StackedOffset => "9xx stacks",
            Quirk::OffsetWithoutInstrument => "offset without instrument",
            Quirk::St3PeriodLimits => "ST3 period limits",
            Quirk::NoCombinedSlidesOnFirstTick => "Kxy/Lxy skip the first tick",
            Quirk::ArpeggioWraparound => "arpeggio wraps round",
            Quirk::ArpeggioCountsDown => "arpeggio counts down",
            Quirk::FrequencyWraps => "pitch wraps round",
            Quirk::FinetuneEighths => "coarse finetune",
            Quirk::KeyOffFades => "key-off fades",
            Quirk::GlideTargetSticks => "glide target sticks",
            Quirk::ProTrackerOscillators => "ProTracker vibrato",
            Quirk::ChannelFinetune => "finetune per channel",
            Quirk::UnplayedDelaySetsPeriod => "unplayed delays set the period",
            Quirk::EnvelopesSkipTicks => "envelopes skip ticks",
            Quirk::ImpulseTracker214 => "effects as before version 2.14's patch 3",
            Quirk::InstrumentPansFirst => "instrument panning before sample panning",
            Quirk::ImpulseTracker211 => "effects as before version 2.12",
            Quirk::ImpulseTracker209 => "pattern loops as before version 2.10",
            Quirk::NoteOffHoldsGlide => "note-offs hold glides for a row",
            Quirk::ImpulseTracker208 => "effects as before version 2.09",
            Quirk::OldEffectsPartMemories => "old effects part the slide memories",
            Quirk::BreakBeatsLoop => "a break goes before a loop on its left",
            Quirk::SharedLoop => "one pattern loop for all channels",
            Quirk::NoTempoSlides => "no tempo slides",
            Quirk::OffsetNeedsNote => "offsets need a note",
            Quirk::ScreamTracker301 => "effects as before version 3.03",
            Quirk::ScreamTracker303 => "effects as before version 3.20",
        }
    }
}

/// A set of quirks.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Quirks(u128);

impl Quirks {
    /// No quirks: the plain rules.
    pub const fn none() -> Quirks {
        Quirks(0)
    }

    /// What the format's own tracker does: ProTracker for MOD, Scream
    /// Tracker 3 for S3M, FastTracker 2 for XM, Impulse Tracker for IT.
    pub fn of(format: Format) -> Quirks {
        let list: &[Quirk] = match format {
            Format::Mod => &[
                Quirk::TempoOnSecondTick,
                Quirk::SampleSwap,
                Quirk::RetriggerWithoutNote,
                Quirk::StackedOffset,
                Quirk::ArpeggioWraparound,
                Quirk::NoSlideMemory,
                Quirk::DelayBreakSkipsRow,
                Quirk::LoopAfterDelaySkipsRow,
                Quirk::GlideTargetSticks,
                Quirk::ProTrackerOscillators,
                Quirk::ChannelFinetune,
                Quirk::UnplayedDelaySetsPeriod,
            ],
            Format::S3m => &[Quirk::SharedEffectMemory, Quirk::OffsetWithoutInstrument, Quirk::St3PeriodLimits, Quirk::NoCombinedSlidesOnFirstTick],
            Format::Xm => &[
                Quirk::LoopAfterDelaySkipsRow,
                Quirk::LoopRestartsNextPattern,
                Quirk::PanEnvelopeSticks,
                Quirk::DelayedNoteRetriggers,
                Quirk::DoubledVolumeGlide,
                Quirk::PanSlideZero,
                Quirk::EnvelopePositionNeedsSustain,
                Quirk::TremoloRampFollowsVibrato,
                Quirk::ArpeggioTableOverrun,
                Quirk::GlideArrivesFromBelow,
                Quirk::RetriggerFirstTick,
                Quirk::ArpeggioCountsDown,
                Quirk::FrequencyWraps,
                Quirk::FinetuneEighths,
                Quirk::KeyOffFades,
            ],
            Format::It => &[
                Quirk::WholeHertz,
                Quirk::EmptyKeySwallowsCell,
                Quirk::FirstNoteMemory,
                Quirk::GlideNeedsNote,
                Quirk::NotePanning,
            ],
        };
        let mut quirks = Quirks::none();
        for quirk in list {
            quirks.set(*quirk);
        }
        quirks
    }

    pub fn has(self, quirk: Quirk) -> bool {
        self.0 & (1 << quirk as u8) != 0
    }

    pub fn set(&mut self, quirk: Quirk) {
        self.0 |= 1 << quirk as u8;
    }

    pub fn unset(&mut self, quirk: Quirk) {
        self.0 &= !(1 << quirk as u8);
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The quirks in the set.
    pub fn iter(self) -> impl Iterator<Item = Quirk> {
        Quirk::ALL.into_iter().filter(move |quirk| self.has(*quirk))
    }
}

impl std::fmt::Debug for Quirks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_hold_what_was_put_in() {
        let mut quirks = Quirks::none();
        assert!(quirks.is_empty());
        quirks.set(Quirk::WholeHertz);
        quirks.set(Quirk::VblankTiming);
        assert!(quirks.has(Quirk::WholeHertz) && quirks.has(Quirk::VblankTiming));
        assert!(!quirks.has(Quirk::SharedEffectMemory));
        quirks.unset(Quirk::WholeHertz);
        assert_eq!(quirks.iter().collect::<Vec<_>>(), [Quirk::VblankTiming]);
    }

    #[test]
    fn every_quirk_is_listed_once() {
        for (index, quirk) in Quirk::ALL.into_iter().enumerate() {
            assert_eq!(quirk as usize, index);
        }
    }
}
