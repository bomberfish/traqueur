//! Synthetic instruments: sounds a small program makes, tick by tick,
//! rather than a recording played back as it is.
//!
//! Some trackers (Future Composer, OctaMED's synth sounds) describe an
//! instrument as a script. Every tick of a note the script may put another
//! short waveform under the play position, move the pitch, change the
//! level, wait, or jump back to repeat itself; the timbres such trackers
//! are known for (a pulse wave whose width sweeps, arpeggiated chords,
//! drums made of a noise burst and a falling tone) are all scripts.
//!
//! An [`Instrument`](crate::module::Instrument) may carry one [`Synth`].
//! The note is started as any other, on the sample its keymap names; from
//! then on the voice runs the scripts, once per tick and starting with the
//! tick the note begins on.

/// When a script's change of waveform takes hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Change {
    /// On this tick. The play position is kept if the new wave reaches
    /// that far, so a wave of the same length carries on in phase; asking
    /// for the wave already sounding does nothing.
    #[default]
    Now,
    /// When the wave now sounding next reaches its end (the end of its
    /// loop, if it loops), as the Amiga's sound chip takes up a new
    /// waveform. The new one starts at its loop; one that has no loop is
    /// not heard, and the voice goes to rest. Asking for the wave already
    /// sounding waits for another to be.
    AtWaveEnd,
}

/// Whose replay routine runs a script, where their bookkeeping differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Replay {
    /// The steps mean what they say, and every note starts afresh.
    #[default]
    Plain,
    /// Future Composer 1.0 to 1.3 and 1.4. A note leaves its level, its
    /// pitch byte and its slides to the next on the channel, but silences
    /// it: only a script's [`Change::Now`] is heard from then on; the
    /// level script (the second track) first moves a whole pace after the
    /// note begins; every other tick is counted from the song's start, not
    /// the note's; and a recording asked for starts from its beginning.
    FutureComposer,
}

/// One step of a script.
///
/// A track runs its steps one after another within a tick until one of
/// them ends its turn; each step's description says whether it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The track is over. What it set stays as it is. Ends the turn, and
    /// every turn after.
    End,
    /// Carry on at the step with this index. A track that jumps a dozen
    /// times in one turn is cut short until the next, so a script cannot
    /// spin for ever.
    Jump(u16),
    /// Sit out this many turns after this one. Ends the turn.
    Wait(u16),
    /// Sit out this many ticks after this one, whatever the pace, which
    /// counts on from where it was afterwards. A restart does not cut it
    /// short. Ends the turn. (Future Composer's level sustain.)
    Sustain(u8),
    /// From now on the track takes a turn only every so many ticks,
    /// counted from this one: 1 is every tick.
    Pace(u8),
    /// Send another track of the same voice to one of its steps. It takes
    /// its next turn as soon as it can, and leaves off any wait.
    Restart { track: u8, step: u16 },
    /// Put another waveform under the voice: a one-based sample number, 0
    /// meaning none (the step then does nothing).
    Wave { sample: u16, when: Change },
    /// Play this many entries up (or down) the pitch table from the note
    /// played, wrapping round the table's ends. Ends the turn.
    Transpose(i8),
    /// Play this entry of the pitch table, whatever note was played. Ends
    /// the turn.
    Note(u8),
    /// A triangle vibrato, in Future Composer's manner: the period swings
    /// `depth` either way of the note, moving `speed` a tick. That is its
    /// size for notes in the pitch table's fifth octave and above (entry
    /// 48 on); it doubles with each octave below. The first of these in a
    /// note also sets how many ticks pass before the swing begins; later
    /// ones change speed and depth only.
    Vibrato { speed: u8, depth: u8, delay: u8 },
    /// Bend the pitch: on every other tick, `ticks` times in all, the
    /// period falls by `step` (rises, if that is negative). What has been
    /// bent stays bent.
    Bend { step: i8, ticks: u8 },
    /// Set the level, 0..=64. Ends the turn.
    Volume(u8),
    /// Slide the level by `step` on every other tick, `ticks` times in
    /// all, starting now; meanwhile the track takes no turns. Ends the
    /// turn.
    VolumeSlide { step: i8, ticks: u8 },

    // OctaMED's steps. In its scripts the level and the pitch move on by
    // themselves on every turn a track takes, waits included, before its
    // steps run; a few things run on every tick, whatever the pace.
    /// Does nothing: marks the place of the original's byte `n` in its
    /// table, for [`EFFECT_SYNTH_JUMP`](crate::module::EFFECT_SYNTH_JUMP)
    /// to find.
    Mark(u16),
    /// As [`Step::Pace`], but the count to the track's next turn, already
    /// under way, is left alone: the new pace is felt from that turn on.
    Repace(u8),
    /// From now on, on each of this track's turns, the level moves by
    /// this much (0..=64 is the scale; it stops at either end). The step
    /// is taken in 256ths of a level and wraps at 16 bits, as the
    /// original's does, so a step of 128 or more goes down.
    VolumeStep(i16),
    /// From now on, on each of this track's turns, the period falls by
    /// this much (rises, if it is negative). What has been bent stays bent.
    PitchStep(i16),
    /// Drop what [`Step::PitchStep`] and [`Step::Bend`] have done to the
    /// pitch so far (they go on from there), and the arpeggio's note of
    /// this tick. Ends the turn.
    ResetPitch,
    /// From now on, on each of this track's turns, the level is read from
    /// a waveform: one-based sample number `sample`, a value of its first
    /// 128 at a turn, -128..=127 standing for 0..=64. At the 128th it
    /// stays, or starts over if `looped`. A sample that is not there
    /// reads as 0 (half the level).
    VolumeEnvelope { sample: u16, looped: bool },
    /// The `notes` steps after this one are an arpeggio's
    /// ([`Step::ArpeggioNote`]): from this tick on, every tick plays the
    /// next of them, round and round, until the note ends. The track
    /// carries on after them. Ends the turn (none, with no notes).
    Arpeggio(u8),
    /// A note of an arpeggio, in semitones above the one played. Run as
    /// a step, it does nothing.
    ArpeggioNote(u8),
    /// A vibrato in OctaMED's manner runs on every tick: the period moves
    /// by the waveform's value (-128..=127) times `depth`, over 256 (and
    /// rounded towards zero, in quarters of a period). Its position moves
    /// `speed` 512ths of a cycle a tick. Depth 0 stops it.
    VibratoSpeed(u8),
    /// See [`Step::VibratoSpeed`].
    VibratoDepth(u8),
    /// The vibrato's waveform: a sine for 0, else the first 32 values of
    /// one-based sample number `sample` (a sample not there reads as 0).
    VibratoWave(u16),
    /// After `ticks` more ticks, the track carries on at step `then`,
    /// whatever it is doing: a wait goes on, and the pace is not reset.
    /// For a note's hold and decay.
    Hold { ticks: u8, then: u16 },
}

/// A synthetic instrument's program.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Synth {
    /// The scripts, each a list of steps. All of them take their turn on
    /// every tick, in this order, so a [`Step::Restart`] reaches a later
    /// track within the same tick. (Future Composer has two: one for the
    /// waveform and pitch, one for the level. OctaMED has the same two the
    /// other way round, and its pattern command
    /// [`EFFECT_SYNTH_JUMP`](crate::module::EFFECT_SYNTH_JUMP) moves the
    /// second.)
    pub tracks: Vec<Vec<Step>>,
    /// The pitch table [`Step::Transpose`] and [`Step::Note`] look notes
    /// up in: an Amiga period for each entry, the pattern note 1 being
    /// entry 0. With a table, the voice sounds at its note's entry (as
    /// the script moves it) rather than at the period the song's format
    /// would give that note; slides still move it from there. Empty for
    /// none: those two steps then do nothing.
    pub periods: Vec<u16>,
    /// The shortest and longest period, in the table's units, a voice
    /// may reach: none is ever shorter, and a bent pitch is kept from
    /// going longer.
    pub period_range: (u16, u16),
    /// The one-based number of a sample holding a loop of silence, 0 for
    /// none. A voice whose wave does not loop moves on to it when the
    /// wave runs out, so its scripts carry on and may start another wave;
    /// without one, the voice ends with its wave.
    pub rest: u16,
    /// The routine that runs the scripts.
    pub replay: Replay,
}
