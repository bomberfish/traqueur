//! The parsed song: everything a loader produces and the player reads.
//!
//! A [`Module`] is immutable once loaded and is shared between the render
//! thread, which plays it, and the interface, which displays it.

/// Which tracker's rules the song plays by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// ProTracker and its relatives (`.mod`).
    Mod,
    /// Scream Tracker 3 (`.s3m`).
    S3m,
    /// FastTracker 2 (`.xm`).
    Xm,
    /// Impulse Tracker (`.it`).
    It,
}

/// Notes are `1..=120` for C-0 to B-9; 0 is "no note".
pub const NOTE_NONE: u8 = 0;
pub const NOTE_MIN: u8 = 1;
pub const NOTE_MAX: u8 = 120;
/// `~~~`: start the instrument's fade-out.
pub const NOTE_FADE: u8 = 0xFD;
/// `^^^`: silence the channel at once.
pub const NOTE_CUT: u8 = 0xFE;
/// `===`: release the key.
pub const NOTE_OFF: u8 = 0xFF;

/// What the volume column holds. XM and IT encode these differently on
/// disk; loaders translate both into this one set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum VolCmd {
    #[default]
    None = 0,
    /// Set volume, 0..=64.
    Volume = 1,
    /// Set panning, 0..=64 (32 is the centre).
    Panning = 2,
    SlideUp = 3,
    SlideDown = 4,
    FineUp = 5,
    FineDown = 6,
    VibratoSpeed = 7,
    VibratoDepth = 8,
    PanSlideLeft = 9,
    PanSlideRight = 10,
    TonePorta = 11,
    PortaUp = 12,
    PortaDown = 13,
    /// A note's sample offset in steps of 65536 frames: added to that of
    /// an offset effect beside it, or the offset by itself. (Formats whose
    /// offsets reach further than `Oxx` alone: Digital Symphony,
    /// DigiTrakker, UltraTracker.)
    Offset = 14,
}

/// One pattern cell.
///
/// `effect` is the format's own effect number: for MOD and XM, 0..=35 for
/// the letters `0-9A-Z` (effect 0 with parameter 0 is "nothing"); for S3M
/// and IT, 1..=26 for `A-Z` and 0 for "nothing". MOD has a few more, which
/// only converted formats use: [`EFFECT_SYNTH_PORTA`], [`EFFECT_RETUNE`],
/// [`EFFECT_TEMPO`], [`EFFECT_PARAMETER_LOW`], [`EFFECT_MEGA_ARPEGGIO`] and
/// [`EFFECT_SYNTH_JUMP`]; and every
/// family but XM's has the note slides from [`EFFECT_NOTE_SLIDE_UP`] on,
/// [`EFFECT_KEY_OFF`], and the backwards playing from
/// [`EFFECT_PLAY_BACKWARDS`] on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cell {
    pub note: u8,
    /// One-based; 0 is "no instrument".
    pub instrument: u8,
    pub vol_cmd: VolCmd,
    pub vol: u8,
    pub effect: u8,
    pub param: u8,
}

/// MOD-family effect beyond the letters: Future Composer's portamento.
/// From this row on, on every other tick, the period falls by the
/// parameter (a signed byte; it rises if that is negative), until the
/// channel's next note or the next of these; 0 stops it.
pub const EFFECT_SYNTH_PORTA: u8 = 36;
/// MOD-family effect beyond the letters: the note beside it does not
/// start, but moves the sounding note to its pitch at once.
pub const EFFECT_RETUNE: u8 = 37;

/// MOD-family effect beyond the letters: sets the tempo to its parameter,
/// whatever that is (`Fxx` takes parameters below 32 for speeds). With
/// [`EFFECT_PARAMETER_LOW`] in the same channel on the row below, the
/// two make one number: this parameter times 256, plus that one.
pub const EFFECT_TEMPO: u8 = 38;
/// MOD-family effect beyond the letters: the low byte of the parameter
/// of the effect above it. It does nothing by itself.
pub const EFFECT_PARAMETER_LOW: u8 = 39;
/// MOD-family effect beyond the letters: His Master's NoiseTracker's mega
/// arpeggio. The low half of the parameter picks one of sixteen sixteen-
/// step note patterns, which the channel steps through a tick at a time.
pub const EFFECT_MEGA_ARPEGGIO: u8 = 48;
/// MOD-family effect beyond the letters: OctaMED's synth jump. On the
/// row's first tick, the second track of the channel's synthetic
/// instrument (see [`Synth`](crate::synth::Synth)) carries on at the first
/// [`Step::Mark`](crate::synth::Step::Mark) numbered the parameter or more,
/// leaving off any wait.
pub const EFFECT_SYNTH_JUMP: u8 = 49;

/// Effect beyond the letters, in every family but FastTracker's: slides
/// the note up by whole semitones. The parameter's high nibble is how
/// many ticks apart the steps fall, its low nibble how many semitones
/// make a step; a nibble left at 0 keeps the channel's last. The first
/// step comes that many ticks into the row (but see
/// [`Module::note_slides_on_first_tick`]).
pub const EFFECT_NOTE_SLIDE_UP: u8 = 40;
/// As [`EFFECT_NOTE_SLIDE_UP`], down.
pub const EFFECT_NOTE_SLIDE_DOWN: u8 = 41;
/// As [`EFFECT_NOTE_SLIDE_UP`], starting the sample over at each step.
pub const EFFECT_NOTE_SLIDE_UP_RETRIGGER: u8 = 42;
/// As [`EFFECT_NOTE_SLIDE_DOWN`], starting the sample over at each step.
pub const EFFECT_NOTE_SLIDE_DOWN_RETRIGGER: u8 = 43;
/// Effect beyond the letters, in every family but FastTracker's (whose
/// `Kxx` it is with a parameter of 0): releases the key on the row's
/// first tick, after any note beside it has started.
pub const EFFECT_KEY_OFF: u8 = 44;
/// Effect beyond the letters, in every family but FastTracker's: the
/// sounding note plays on backwards (parameter 1) or forwards (0) from
/// where it is. Turned backwards at its first frame, it plays from the
/// end of its sample (or loop) back; a sample that loops loops
/// backwards. The channel's next note plays forwards.
pub const EFFECT_PLAY_BACKWARDS: u8 = 45;
/// Effect beyond the letters, in every family but FastTracker's: on every
/// tick of the row, the sounding note plays its whole sample backwards,
/// loop or no loop, from the parameter times 256 frames before its end
/// (Polytracker).
pub const EFFECT_REVERSE_OFFSET: u8 = 46;
/// Effect beyond the letters, in every family but FastTracker's: on the
/// row's first tick, the sounding note plays its whole sample backwards
/// from the end, once (parameter 0) or then to and fro over all of it
/// (any other). A note on the channel, or on the other channel of its
/// pair (0 and 1, 2 and 3, ...), turns it forwards again (DigiBooster).
pub const EFFECT_REVERSE_SAMPLE: u8 = 47;
/// Effect beyond the letters, in Impulse Tracker's family, for songs with
/// an [`Echo`]: on the row's first tick, the channel stops feeding the
/// echo (low nibble 1) or starts again (0); a high nibble of 1 does this
/// for every channel at once, of 0 or 2 for this one only. Any other
/// parameter does nothing (DigiBooster Pro's `Vxx`).
pub const EFFECT_ECHO_SWITCH: u8 = 50;
/// Effect beyond the letters, in Impulse Tracker's family, for songs with
/// an [`Echo`]: on the row's first tick, if the channel feeds the echo,
/// changes one of its settings. Bits 5 and 6 of the parameter pick the
/// delay, feedback, mix or cross; its low five bits, times eight, are the
/// new value, near enough (DigiBooster Pro's `Wxx` to `Zxx`). Parameters
/// below 128 do nothing.
pub const EFFECT_ECHO_SETTING: u8 = 51;

impl Cell {
    pub fn is_empty(&self) -> bool {
        *self == Cell::default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Pattern {
    pub rows: usize,
    /// Row-major: `cells[row * channels + channel]`.
    pub cells: Vec<Cell>,
}

/// Order list entry `+++`: skip to the next order.
pub const ORDER_SKIP: u16 = 0xFFFE;
/// Order list entry `---`: the song ends here.
pub const ORDER_END: u16 = 0xFFFF;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopKind {
    #[default]
    None,
    Forward,
    PingPong,
}

/// A loop over sample frames `start..end`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loop {
    pub kind: LoopKind,
    pub start: u32,
    /// Exclusive.
    pub end: u32,
}

impl Loop {
    pub fn is_active(&self) -> bool {
        self.kind != LoopKind::None && self.end > self.start
    }
}

/// Automatic vibrato, with the raw values from the file. XM stores this per
/// instrument (loaders copy it to each of the instrument's samples); IT
/// stores it per sample. The player interprets it by [`Format`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AutoVibrato {
    pub waveform: u8,
    pub sweep: u8,
    pub depth: u8,
    pub rate: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub name: String,
    pub filename: String,
    /// The frames: all of them for a mono sample, the left channel of a
    /// stereo one. 8-bit data is widened to 16 bits.
    pub data: Vec<i16>,
    /// The right channel of a stereo sample, as long as `data`; empty for
    /// a mono sample.
    pub right: Vec<i16>,
    /// The file has it in 16 bits, in a format whose sample offsets count
    /// bytes (PolyTracker, Imago Orpheus).
    pub bits16: bool,
    pub loop_: Loop,
    /// IT's sustain loop, held until the key is released.
    pub sustain: Loop,
    /// Playback rate in Hz at C-5. MOD, S3M and IT pitch notes from this.
    pub c5_speed: u32,
    /// XM pitches notes from these two instead: semitones, and 1/128
    /// semitones (-128..=127). MOD loaders also fill `finetune` with the
    /// file's -8..=7 for the "set finetune" effect.
    pub relative_note: i8,
    pub finetune: i8,
    /// Default volume, 0..=64.
    pub volume: u8,
    /// IT's per-sample global volume, 0..=64 (64 elsewhere).
    pub global_volume: u8,
    /// Default panning 0..=255, if the sample sets one.
    pub panning: Option<u8>,
    pub vibrato: AutoVibrato,
    /// Scream Tracker: an AdLib melody instrument's twelve bytes of OPL2
    /// settings, in place of sample data.
    pub adlib: Option<[u8; 12]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnvelopePoint {
    /// Position in ticks from the start of the envelope.
    pub tick: u16,
    /// 0..=64. For panning and pitch envelopes 32 is the centre.
    pub value: u8,
}

#[derive(Clone, Debug, Default)]
pub struct Envelope {
    pub enabled: bool,
    /// IT: the envelope carries on from the previous note's position.
    pub carry: bool,
    /// IT: a pitch envelope that drives the filter cutoff instead.
    pub filter: bool,
    pub points: Vec<EnvelopePoint>,
    /// Indices of the first and last point of the loop. In FastTracker 2 the
    /// last can come before the first, and the envelope leaps ahead there.
    pub loop_: Option<(u8, u8)>,
    /// Indices of the sustain loop's points; XM's single sustain point is
    /// both. Held until the key is released.
    pub sustain: Option<(u8, u8)>,
}

/// What happens to a note still sounding when its channel plays another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NewNoteAction {
    #[default]
    Cut,
    Continue,
    Off,
    Fade,
}

/// Which earlier notes count as duplicates of a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuplicateCheck {
    #[default]
    Off,
    Note,
    Sample,
    Instrument,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuplicateAction {
    #[default]
    Cut,
    Off,
    Fade,
}

#[derive(Clone, Debug)]
pub struct Instrument {
    pub name: String,
    pub filename: String,
    /// For each pattern note (index `note - 1`, 120 entries): the note to
    /// play and the one-based sample to play it with (0 for none).
    pub keymap: Vec<(u8, u8)>,
    pub volume_envelope: Envelope,
    pub panning_envelope: Envelope,
    pub pitch_envelope: Envelope,
    /// Subtracted every tick, once fading, from a level that starts at 65536.
    pub fadeout: u32,
    /// 0..=128.
    pub global_volume: u8,
    /// 0..=255, if the instrument sets one.
    pub default_pan: Option<u8>,
    pub new_note_action: NewNoteAction,
    pub duplicate_check: DuplicateCheck,
    pub duplicate_action: DuplicateAction,
    /// IT pitch-pan separation, -32..=32, around `pitch_pan_centre` (a
    /// zero-based note).
    pub pitch_pan_separation: i8,
    pub pitch_pan_centre: u8,
    /// IT random volume and panning variation, as stored.
    pub volume_swing: u8,
    pub pan_swing: u8,
    /// IT initial filter cutoff and resonance, 0..=127, if set.
    pub cutoff: Option<u8>,
    pub resonance: Option<u8>,
    /// The program of a synthetic instrument, run by every voice that
    /// plays it.
    pub synth: Option<crate::synth::Synth>,
}

impl Default for Instrument {
    fn default() -> Self {
        Instrument {
            name: String::new(),
            filename: String::new(),
            keymap: (1..=120u8).map(|note| (note, 0)).collect(),
            volume_envelope: Envelope::default(),
            panning_envelope: Envelope::default(),
            pitch_envelope: Envelope::default(),
            fadeout: 0,
            global_volume: 128,
            default_pan: None,
            new_note_action: NewNoteAction::Cut,
            duplicate_check: DuplicateCheck::Off,
            duplicate_action: DuplicateAction::Cut,
            pitch_pan_separation: 0,
            pitch_pan_centre: 60,
            volume_swing: 0,
            pan_swing: 0,
            cutoff: None,
            resonance: None,
            synth: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelSetting {
    /// 0..=255, 128 is the centre.
    pub pan: u8,
    /// 0..=64.
    pub volume: u8,
    pub muted: bool,
    pub surround: bool,
    /// Scream Tracker: the AdLib melody channel, 0..=8, this channel plays
    /// on, if it is one of those rather than a sample channel.
    pub adlib: Option<u8>,
}

impl Default for ChannelSetting {
    fn default() -> Self {
        ChannelSetting { pan: 128, volume: 64, muted: false, surround: false, adlib: None }
    }
}

/// StarTrekker's synthetic instruments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StarTrekker {
    /// One for each instrument that has one.
    pub sounds: Vec<Option<AmSound>>,
    /// Which of the samples is the first of the four waveforms: a sine, a
    /// sawtooth, a pulse, and noise.
    pub first_wave: usize,
    /// Version 1.3's `Exy` runs a macro the user has loaded, which no song
    /// holds, where earlier ones switch the filter.
    pub macros: bool,
}

/// An "AM" sound: a short waveform with an envelope, a vibrato and a steady
/// fall in pitch. Levels go to 256; stages are a level to reach and how far
/// to move towards it on each tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AmSound {
    /// The level a note begins at.
    pub level: i16,
    pub attack: (i16, i16),
    pub second_attack: (i16, i16),
    pub decay: (i16, i16),
    /// Ticks to stay there before the release, less one.
    pub sustain: i16,
    /// How far to fall on each tick after that.
    pub release: i16,
    /// 0..=3.
    pub wave: u8,
    /// Added to the period on every tick.
    pub fall: i16,
    pub vibrato_depth: i16,
    /// In degrees a tick.
    pub vibrato_speed: i16,
    /// Octaves to go down.
    pub octave: u8,
}

/// How notes become pitch, where a format has its own rule rather than
/// its rule family's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pitch {
    /// The family's own: ProTracker's, Scream Tracker's, FastTracker's or
    /// Impulse Tracker's arithmetic.
    #[default]
    Family,
    /// ProTracker's tuned period table and PAL clock, under other effect
    /// rules (Oktalyzer).
    ProTracker,
    /// ProTracker's tuned periods with the sample rate applied after
    /// (Digital Tracker): slides move as far whatever the rate.
    TunedPeriods,
    /// Scream Tracker's periods, an octave down, the sample rate applied
    /// after (DigiTrakker).
    OctavePeriods,
}

/// Whether a tone portamento goes on by itself on the rows after its own,
/// at the speed it last had.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlideCarry {
    /// It stops with its row.
    #[default]
    None,
    /// It goes on until the channel's next note (Farandole Composer,
    /// UltraTracker).
    UntilNote,
    /// It goes on until the channel's next note or any other effect, and
    /// so do portamentos up and down (Composer 669).
    UntilNoteOrEffect,
}

/// How an arpeggio plays, where a format departs from its family's way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Arpeggio {
    /// As the family does: a passing transposition of the pitch.
    #[default]
    Family,
    /// Each tick plays the channel's note, or the note so many semitones
    /// above it, outright (a slide's work is lost), in the order base,
    /// first, second; the pitch stays where the row's last tick left it
    /// (Scream Tracker 2).
    Held,
    /// As `Held`, in the order second, base, first (DigiBooster,
    /// DigiBooster Pro).
    HeldFromSecond,
    /// Passing transpositions, as the family's, but from the first tick on:
    /// first, second, base (OctaMED).
    OctaMed,
    /// As `OctaMed`, but second, first, base (MED).
    Med,
}

/// How a vibrato moves under Impulse Tracker's effects, in a format that
/// does not share its tracker's oscillators.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Vibrato {
    /// Impulse Tracker's.
    #[default]
    Family,
    /// libopenmpt's for such formats: the wave read, then moved on (not
    /// on a row's first tick), the pitch bent by the wave times the depth
    /// over 2 to the power `shift`; with `rests`, no vibrato at all on a
    /// row's first tick (DigiTrakker: 6; DigiBooster Pro: 7, resting).
    Plain { shift: u8, rests: bool },
    /// On every other tick, counted from the note, the frequency rises by
    /// the depth (four to a parameter step) times `hertz`; on the rest it
    /// is as it was (Composer 669: 167).
    Alternating { hertz: u16 },
}

/// The wave vibrato and tremolo read, for formats under Impulse
/// Tracker's effects whose tracker has a wave of its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Oscillator {
    /// Whatever the family and the waveform effects choose.
    #[default]
    Family,
    /// DigiBooster's: one lopsided sine of 32 steps, two positions to a
    /// step, whatever waveform is asked for. Tremolo reads it and moves
    /// on as ModPlug's oscillators do (by the speed, not on a row's first
    /// tick), at a 64th of the depth in Impulse Tracker's volume units.
    /// A new note starts the tremolo over but leaves the vibrato where it
    /// was.
    DigiBooster,
}

/// How a pan position divides a voice between left and right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanLaw {
    /// Each side's share is its distance from the other: centre is half
    /// on each.
    #[default]
    Linear,
    /// FastTracker's: the square root of that, so a voice is as loud
    /// wherever it sits.
    EqualPower,
    /// OpenMPT 1.17's: twice the linear share, at most whole, so a voice
    /// is whole on the side it leans to and in the centre.
    Balance,
}

/// What a vibrato does on the first tick of a row, where a song's format
/// departs from its family's way. (ProTracker, Scream Tracker 3 and
/// FastTracker, as played here, let the pitch rest on that tick; Impulse
/// Tracker's vibrato has rules of its own.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FirstTick {
    /// As the family does.
    #[default]
    Family,
    /// It sounds, from where it stood, but does not move on.
    Hold,
    /// It sounds and moves on, as on any other tick.
    Run,
}

/// Impulse Tracker's MIDI macros: what `Zxx` sends. A macro is a string
/// of hex digits and letters that stand for values of the moment (`z` is
/// the effect's parameter). The player understands the messages addressed
/// to the tracker's own filter, `F0F000xx` (cutoff) and `F0F001xx`
/// (resonance), and ignores the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Macros {
    /// The sixteen macros `Z00`..`Z7F` can run; `SFx` picks which.
    pub parametric: Vec<String>,
    /// One for each of `Z80`..`ZFF`.
    pub fixed: Vec<String>,
}

impl Default for Macros {
    /// What Impulse Tracker starts with: `Z00`..`Z7F` set the cutoff and
    /// `Z80`..`Z8F` the resonance, in sixteen steps.
    fn default() -> Macros {
        let mut parametric = vec![String::new(); 16];
        parametric[0] = "F0F000z".to_string();
        let mut fixed = vec![String::new(); 128];
        for (step, macro_) in fixed.iter_mut().take(16).enumerate() {
            *macro_ = format!("F0F001{:02X}", step * 8);
        }
        Macros { parametric, fixed }
    }
}

/// A stereo echo that some channels are sent through instead of straight
/// to the output (DigiBooster Pro's). What comes out is the input, less
/// the mix, plus the delay line, by the mix; what goes into the delay
/// line is the input and the line's own output, each crossed over to the
/// other side by the cross and weighed against each other by the
/// feedback. The echo only runs while some voice feeds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Echo {
    /// In units of two milliseconds; 0 is taken as 167.
    pub delay: u8,
    /// 0..=255: how much of the delay line comes round again.
    pub feedback: u8,
    /// 0..=255: how much of the output is the delay line.
    pub mix: u8,
    /// 0..=255: how much crosses to the other side.
    pub cross: u8,
    /// Which channels feed it at the start, one entry a channel.
    pub channels: Vec<bool>,
}

/// What OctaMED Soundstudio does to all it has mixed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MedMix {
    /// 0 for no echo, 1 for one that stays on its side, 2 for one that comes
    /// back on the other.
    pub echo: u8,
    /// How often an echo is halved.
    pub echo_depth: u8,
    /// Its delay in milliseconds.
    pub echo_length: u16,
    /// -4..=4: below 0 each side has some of the other added to it, half of it
    /// at -4, and above 0 taken from it, half at 4.
    pub separation: i8,
    /// In stereo: its player has what it mixes for the left on the Amiga's
    /// right, and the other way about.
    pub stereo: bool,
}

/// How Scream Tracker 3 drove a Gravis Ultrasound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ultrasound {
    /// Hardware voices in use: 16, 24 or 32. The more of them, the lower
    /// the card's output rate.
    pub voices: u8,
    pub stereo: bool,
}

/// An X-Tracker song as its file has it: a row there has three effects to a
/// track and one of its own, and volumes are finer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XTracker {
    /// One for each of the song's patterns.
    pub patterns: Vec<XPattern>,
    /// The volume of each sample, 0..=255.
    pub volumes: Vec<u8>,
    /// The most tracks any of its patterns has, which sets the rate an
    /// Ultrasound plays them all at.
    pub tracks: u8,
}

/// The rows of one of X-Tracker's patterns.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XPattern {
    /// How many tracks it has; the song's others stop.
    pub tracks: u8,
    /// Its rows to a beat (the upper four bits) and beats to a measure.
    pub beat: u8,
    /// The effect of each row that is no track's, and its parameter.
    pub global: Vec<(u8, u8)>,
    /// Row by row, one for each of its tracks.
    pub cells: Vec<XCell>,
}

/// A track's part of a row in an X-Tracker pattern.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XCell {
    pub instrument: Option<u8>,
    /// 1..=108 from C-0, 255 for none from here on, or 128 and a note only
    /// for a portamento to go to.
    pub note: Option<u8>,
    pub volume: Option<u8>,
    /// Number and parameter of the effect on the instrument, on the note
    /// and on the volume.
    pub effects: [Option<(u8, u8)>; 3],
}

/// A song of DigiTrakker's as its file has it: two effects to a cell, and
/// envelopes, a fade and a vibrato for each sample of an instrument.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DigiTrakker {
    /// One for each of the song's patterns, row by row, a cell for each of
    /// the module's channels.
    pub patterns: Vec<Vec<DCell>>,
    /// By number, from 1 on. One that is missing is empty.
    pub instruments: Vec<Vec<DZone>>,
    /// The volume, panning and frequency envelopes, by number.
    pub envelopes: [Vec<DEnvelope>; 3],
    pub samples: Vec<DSample>,
    /// How many channels it plays: what follows them is muted.
    pub channels: u8,
    /// Each channel's balance, 0..=127.
    pub balances: [u8; 32],
    /// 0..=255.
    pub main_volume: u8,
    /// The ticks to a row (0 for 256) and the beats a minute.
    pub speed: u8,
    pub tempo: u8,
    /// Its versions up to 2.3 play whole ticks a second only.
    pub whole_ticks: bool,
}

/// A cell of DigiTrakker's: the note (1..=120, or 255 for a key-off), the
/// instrument, the volume and one from there, all 0 for none; then two
/// effects and their parameters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DCell {
    pub note: u8,
    pub instrument: u8,
    pub volume: u8,
    pub effects: [(u8, u8); 2],
}

/// The part of one of DigiTrakker's instruments that plays one sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DZone {
    /// 0 for none.
    pub sample: u8,
    /// Its highest note, counting from 0.
    pub highest: u8,
    pub volume: Option<u8>,
    pub balance: Option<u8>,
    /// The numbers of its envelopes: volume, panning, frequency.
    pub envelopes: [Option<u8>; 3],
    pub fadeout: u16,
    pub vibrato: AutoVibrato,
}

impl Default for DZone {
    /// Without a sample, it turns the channel's volume off.
    fn default() -> DZone {
        DZone {
            sample: 0, highest: 0, volume: Some(0), balance: None, envelopes: [None; 3], fadeout: 0xFFFF,
            vibrato: AutoVibrato::default(),
        }
    }
}

/// An envelope of DigiTrakker's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DEnvelope {
    /// Ticks from the point before and value, 0..=63. The first point with
    /// no ticks ends it.
    pub points: [(u8, u8); 15],
    pub sustain: Option<u8>,
    pub loop_: Option<(u8, u8)>,
}

/// A sample as DigiTrakker counts it: in bytes, also in 16 bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DSample {
    /// What it plays a C-4 at.
    pub rate: u32,
    /// The last byte.
    pub last: u32,
    /// The end of what is played, which a loop can bring forward.
    pub end: u32,
    pub bits16: bool,
}
/// A song's patterns as UltraTracker keeps them, two effects to a cell, and
/// what else of it plays only in its own way.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UltraTracker {
    /// The version of the file format: 4 is UltraTracker 1.6's, 3 is 1.5's.
    pub version: u8,
    /// Each pattern's cells, row by row.
    pub patterns: Vec<Vec<UltraCell>>,
    pub samples: Vec<UltraSample>,
}

/// A cell of one of UltraTracker's patterns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UltraCell {
    /// 1..=96, 0 for none.
    pub note: u8,
    pub instrument: u8,
    /// Two effects: the lower four bits' parameter is `low`, the upper's
    /// `high`.
    pub effects: u8,
    pub low: u8,
    pub high: u8,
}

/// What UltraTracker knows of a sample besides its frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UltraSample {
    /// 0..=255, a step along a logarithmic scale.
    pub volume: u8,
    /// The rate of its middle C, in hertz.
    pub speed: u16,
    /// Added to whatever rate it plays at, in hertz.
    pub finetune: i16,
}

/// A song's patterns as Farandole Composer keeps them, whose effects are its
/// own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Farandole {
    /// By the number the order list gives them.
    pub patterns: Vec<FarPattern>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FarPattern {
    /// The last row it plays.
    pub last: usize,
    pub cells: Vec<FarCell>,
}

/// A cell of one of them, as the file has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FarCell {
    /// Counting from 1, 0 for none.
    pub note: u8,
    /// Counting from 0.
    pub sample: u8,
    /// 1..=16, 0 for none.
    pub volume: u8,
    /// The effect in the upper four bits, its parameter in the others.
    pub effect: u8,
}

/// A song as Imago Orpheus keeps it, two effects to a cell.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Orpheus {
    /// It has something that takes a Sound Blaster AWE32: a filter, or
    /// samples of 16 bits or with ping-pong loops.
    pub awe32: bool,
    /// The master volume it starts with, 0..=64.
    pub master: u8,
    /// Each pattern's cells, row by row.
    pub patterns: Vec<Vec<OrpheusCell>>,
    pub instruments: Vec<OrpheusInstrument>,
}

/// A cell of one of Imago Orpheus's patterns, as the file has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrpheusCell {
    /// The octave in the upper four bits, 160 for a key-off, 255 for none.
    pub note: u8,
    pub instrument: u8,
    /// Each with its parameter.
    pub effects: [(u8, u8); 2],
}

impl Default for OrpheusCell {
    fn default() -> OrpheusCell {
        OrpheusCell { note: 255, instrument: 0, effects: [(0, 0); 2] }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrpheusInstrument {
    /// Which of its samples each note plays, and where the module has those.
    pub map: Vec<u8>,
    pub samples: Vec<usize>,
    /// Of volume, panning and the filter.
    pub envelopes: [OrpheusEnvelope; 3],
    /// The lower half of its fade-out rate, all that counts.
    pub fade: u8,
}

/// An envelope of Imago Orpheus's: ticks and values, and points by number.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrpheusEnvelope {
    pub on: bool,
    pub points: Vec<(u16, u16)>,
    pub sustained: bool,
    pub sustain: u8,
    pub loop_: Option<(u8, u8)>,
}

/// OctaMED's command `08`, "hold and decay": the notes its channel starts
/// after it, until an instrument number, are held for the low digit's ticks
/// and then lose the high digit of volume a tick.
pub const EFFECT_HOLD: u8 = 52;
/// SoundFX's commands `7` and `8`: from the next tick on, the pitch slides
/// down, or up, by the parameter's high digit in semitones, its period
/// changing by the low digit on every tick but a row's first.
pub const EFFECT_SOUNDFX_STEP_DOWN: u8 = 53;
/// See [`EFFECT_SOUNDFX_STEP_DOWN`].
pub const EFFECT_SOUNDFX_STEP_UP: u8 = 54;
/// SoundFX 1.x's command `9`: until the next note, the period swings about
/// the note's by eight times the high digit, eight at a time, every so many
/// ticks (the low digit).
pub const EFFECT_SOUNDFX_SWING: u8 = 55;

/// MED's old vibrato, command `3` before MED 3 and `5` since: on a row's
/// first three ticks the period is the parameter less, then the note's own.
pub const EFFECT_MED_VIBRATO: u8 = 56;

/// The first of Oktalyzer's commands that move a note by semitones, its `a`,
/// `b`, `c` (arpeggios), `d`, `u` (slides), `l` and `h` (the same, once);
/// then the seven again as a channel mixed in software has them. The last two
/// are `v` in the first and the second channel of a mixed pair: the volume,
/// or a slide of it, of both.
pub const EFFECT_OKTALYZER: u8 = 57;

/// OctaMED's command `14`: a vibrato half as deep as its command `4`.
pub const EFFECT_MED_SHALLOW_VIBRATO: u8 = 73;
/// OctaMED's `FF4` and `FF5`, for triplets: the note waits until a third of
/// the row is over, or with a parameter of 2, two.
pub const EFFECT_MED_TRIPLET: u8 = 74;
/// OctaMED Soundstudio's commands `21` and `22`: on every tick the pitch goes
/// up, or down, by the parameter's 2048ths of itself.
pub const EFFECT_MED_SHARE_UP: u8 = 75;
pub const EFFECT_MED_SHARE_DOWN: u8 = 76;
/// Its command `2F`, which changes a [`MedMix`]: `E1` to `E6` the depth of
/// the echo, from the faintest, and `DC` to `D4` the separation, -4 to 4.
pub const EFFECT_MED_MIX: u8 = 77;

/// What OctaMED's tempo counts, which says how its player times a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MedClock {
    /// A CIA timer: the tempo divides 470000, and the tempos up to 10 stand
    /// for Soundtracker's.
    Timer,
    /// Beats per minute, with this many lines to the beat.
    Beats(u8),
    /// The five to eight channel mode: ten tempos, a tick being one buffer of
    /// the mix.
    EightChannel,
    /// MED 1.12's: a tick is 625000 / tempo microseconds, and the module's
    /// tempo is four times the song's.
    Microseconds,
    /// Lengths of OctaMED Soundstudio's own mix: by a tempo as the timer's, or
    /// by beats per minute with this many lines to the beat. Such songs count
    /// pitch in hertz.
    Mixed(Option<u8>),
}

#[derive(Clone, Debug)]
pub struct Module {
    pub format: Format,
    /// The file type as a short lower-case name: `mod`, `s3m`, `669`. Many
    /// file types share one [`Format`]'s rules.
    pub type_name: String,
    /// For display: "ProTracker MOD (M.K.)", "Impulse Tracker 2.14".
    pub format_name: String,
    /// The program that saved the file, as far as it can be told.
    pub tracker: String,
    /// The program the file names, where that is not the one that saved it:
    /// ModPlug Tracker and early OpenMPT signed their XMs as FastTracker.
    pub signature: Option<String>,
    pub title: String,
    pub message: String,
    pub channels: usize,
    /// A pattern index per order, or [`ORDER_SKIP`] / [`ORDER_END`].
    pub orders: Vec<u16>,
    /// The order playback returns to after the last one.
    pub restart: usize,
    /// The speed each pattern starts at, in a format that has it beside the
    /// pattern (Composer 669).
    pub pattern_speeds: Vec<u8>,
    pub patterns: Vec<Pattern>,
    /// `samples[0]` is sample 1.
    pub samples: Vec<Sample>,
    /// `instruments[0]` is instrument 1. Empty when patterns address
    /// samples directly.
    pub instruments: Vec<Instrument>,
    /// Pattern instrument numbers refer to `instruments`, not `samples`.
    pub use_instruments: bool,
    /// One per channel.
    pub channel_settings: Vec<ChannelSetting>,
    /// Ticks per row at the start.
    pub initial_speed: u32,
    /// Beats per minute at the start: the whole part.
    pub initial_tempo: u32,
    /// The rest of the starting tempo, in ten-thousandths of a beat per
    /// minute (0..=9999), for the formats whose own timing does not land
    /// on whole tempos.
    pub initial_tempo_fraction: u32,
    /// 0..=128.
    pub global_volume: u8,
    /// The overall mixing level the file asks for (IT "mixing volume", S3M
    /// master volume), 128 for full: 0..=128, but up to 254 for Scream
    /// Tracker's mono Sound Blaster mix. 48 where the format has none.
    pub mix_volume: u8,
    /// IT stereo separation, 0..=128.
    pub pan_separation: u8,
    /// The rate the tracker itself mixed at, where its pitches were worked
    /// out against it in whole steps: Scream Tracker's Sound Blaster mix.
    pub mix_rate: Option<u32>,
    /// The Gravis Ultrasound a Scream Tracker file was saved with, whose
    /// pitches, levels and timing it was heard at.
    pub ultrasound: Option<Ultrasound>,
    /// How an OctaMED song's tempo is turned into time on the Amiga; not for
    /// its software-mixed songs.
    pub med_clock: Option<MedClock>,
    /// Some sample is longer than 65,535 frames. [`Song`](crate::Song) finds
    /// this out, as it lets go of the samples it lays out.
    pub long_samples: bool,
    /// Oktalyzer's pairs of channels mixed in software: a bit for the first
    /// channel of each.
    pub mixed_pairs: u8,
    /// Each OctaMED instrument's hold and decay, in the order of
    /// [`instruments`](Module::instruments). A synthetic one's decay is where
    /// its level's script goes on, by the [`Mark`](crate::synth::Step::Mark)s
    /// in it.
    pub med_holds: Vec<(u8, u8)>,
    /// Channels keep to their own sides whatever the song's panning
    /// commands say, as on the Sound Blaster Pro.
    pub fixed_panning: bool,
    /// Pitch slides are linear in pitch (XM linear table, IT linear slides)
    /// rather than in Amiga periods.
    pub linear_slides: bool,
    /// IT "old effects".
    pub old_effects: bool,
    /// IT "compatible Gxx".
    pub compatible_gxx: bool,
    /// Volume slides also run on the first tick of a row (Scream Tracker
    /// 3.0, OctaMED).
    pub fast_volume_slides: bool,
    /// Portamentos up, down and to a note also run on the first tick of
    /// a row (OctaMED unless it is told to slide as Soundtracker does,
    /// Oktalyzer, Digital Tracker, Composer 669).
    pub fast_portamentos: bool,
    /// Portamento to a note also runs on the first tick of a row
    /// (DigiBooster Pro).
    pub first_tick_glide: bool,
    /// At a speed of 1, portamentos and volume slides run on the row's
    /// one tick (DigiBooster Pro).
    pub slides_at_speed_one: bool,
    /// What a vibrato does on the first tick of a row.
    pub first_tick_vibrato: FirstTick,
    /// Envelopes stand still on the first tick of a row (OctaMED, whose
    /// hold and decay count that way).
    pub envelopes_skip_first_tick: bool,
    /// In a song with instruments, an instrument number with no note
    /// beside it starts the sounding note's envelopes and fade over, and
    /// brings back the default volume of the sample that is sounding
    /// rather than that of the instrument named (OctaMED). Beside a note
    /// glided to, it starts them over too.
    pub lone_instrument_restarts_envelopes: bool,
    /// Note slides ([`EFFECT_NOTE_SLIDE_UP`] and the rest) take their
    /// first step on the first tick of a row, and further steps on every
    /// tick after it only at a speed of 1 (Oktalyzer).
    pub note_slides_on_first_tick: bool,
    /// A retrigger (`E9x`, `Qxy`) starts a channel's last note over even
    /// when it has played to its end (OctaMED).
    pub retrigger_restarts_ended_notes: bool,
    /// Whether a tone portamento goes on by itself after its row.
    pub glide_carry: GlideCarry,
    /// How an arpeggio plays.
    pub arpeggio: Arpeggio,
    /// How a vibrato moves, for formats under Impulse Tracker's effects.
    pub vibrato: Vibrato,
    /// The wave vibrato and tremolo read.
    pub oscillator: Oscillator,
    /// Under Impulse Tracker's effects, pitch slides and vibrato move the
    /// frequency by a fixed number of hertz to a unit of slide (a quarter
    /// of a portamento's parameter step), numerator over denominator,
    /// whatever the pitch (Composer 669, Farandole Composer).
    pub slide_hertz: Option<(u32, u32)>,
    /// A pattern loop does not start while another channel's is under
    /// way (formats libopenmpt plays by ProTracker's or Scream Tracker's
    /// rules without those trackers' own loops: DigiBooster, SoundFX,
    /// ASYLUM and DSMI AMF, Composer 669, Farandole, Scream Tracker 2,
    /// DSIK, MultiTracker, and OctaMED songs that ProTracker could hold).
    pub one_loop_at_a_time: bool,
    /// The lowest and highest period a channel may reach, in the player's
    /// units (four to an Amiga period), for formats with limits of their
    /// own. Applied whatever `amiga_limits` says.
    pub period_limits: Option<(u32, u32)>,
    /// Scream Tracker 2: the speed effect's parameter is the tracker's
    /// tempo byte. Its high nibble is the ticks per row, and the whole of
    /// it sets the length of a tick, which seldom makes a whole tempo.
    pub st2_tempo: bool,
    /// ...and the byte it starts with.
    pub st2_first_tempo: u8,
    /// Scream Tracker 3 swings vibratos twice as wide, as its version 2 did.
    pub st2_vibrato: bool,
    /// What an X-Tracker file has that the patterns here cannot hold.
    pub xtracker: Option<Box<XTracker>>,
    /// ...and a DigiTrakker file.
    pub digitrakker: Option<Box<DigiTrakker>>,
    /// ...and an UltraTracker song's.
    pub ultratracker: Option<Box<UltraTracker>>,
    /// ...and a Farandole Composer song's.
    pub farandole: Option<Box<Farandole>>,
    /// ...and an Imago Orpheus song.
    pub orpheus: Option<Box<Orpheus>>,
    /// The sounds a StarTrekker song keeps in a second file, once they are
    /// added ([`Module::add_companion`]).
    pub startrekker: Option<Box<StarTrekker>>,
    /// Periods are clamped to the Amiga's range (ProTracker, S3M's flag).
    pub amiga_limits: bool,
    /// Music for the Amiga's own sound chip, which the player can imitate.
    pub amiga: bool,
    /// How a pan position divides a voice between left and right.
    pub pan_law: PanLaw,
    /// How notes become pitch.
    pub pitch: Pitch,
    /// How the tracker the music was written in, on the sound hardware it
    /// was written for, read between sample frames: what "authentic"
    /// playback uses.
    pub native_interpolation: crate::mixer::Interpolation,
    /// IT: the song's own MIDI macros, when it brings any.
    pub macros: Option<Macros>,
    /// OctaMED Soundstudio's echo and stereo separation.
    pub med_mix: Option<MedMix>,
    /// An echo some channels play through.
    pub echo: Option<Echo>,
    /// The quirks of the tracker that made the file.
    pub quirks: crate::quirks::Quirks,
    /// Pattern highlighting hints.
    pub rows_per_beat: u8,
    pub rows_per_measure: u8,
    /// Anything odd met while loading, for the interface to show.
    pub warnings: Vec<String>,
}

impl Module {
    /// ModPlug Tracker saved the song, which plays by its rules.
    /// (Asked many times a tick, so the first letter settles most.)
    #[inline]
    pub(crate) fn by_modplug(&self) -> bool {
        self.tracker.as_bytes().first() == Some(&b'M') && self.tracker.starts_with("ModPlug Tracker")
    }

    /// OpenMPT saved the song.
    #[inline]
    pub(crate) fn by_openmpt(&self) -> bool {
        self.tracker.as_bytes().first() == Some(&b'O') && self.tracker.starts_with("OpenMPT ")
    }

    /// An empty module of the given format, with every setting at its
    /// conventional default, for loaders to fill in.
    pub fn new(format: Format) -> Module {
        Module {
            format,
            type_name: match format {
                Format::Mod => "mod",
                Format::S3m => "s3m",
                Format::Xm => "xm",
                Format::It => "it",
            }
            .to_string(),
            format_name: String::new(),
            tracker: String::new(),
            signature: None,
            title: String::new(),
            message: String::new(),
            channels: 0,
            orders: Vec::new(),
            restart: 0,
            pattern_speeds: Vec::new(),
            patterns: Vec::new(),
            samples: Vec::new(),
            instruments: Vec::new(),
            use_instruments: false,
            channel_settings: Vec::new(),
            initial_speed: 6,
            initial_tempo: 125,
            initial_tempo_fraction: 0,
            global_volume: 128,
            mix_volume: 48,
            pan_separation: 128,
            mix_rate: None,
            ultrasound: None,
            med_clock: None,
            long_samples: false,
            mixed_pairs: 0,
            med_holds: Vec::new(),
            fixed_panning: false,
            linear_slides: false,
            old_effects: false,
            compatible_gxx: false,
            fast_volume_slides: false,
            fast_portamentos: false,
            first_tick_glide: false,
            slides_at_speed_one: false,
            first_tick_vibrato: FirstTick::Family,
            envelopes_skip_first_tick: false,
            lone_instrument_restarts_envelopes: false,
            note_slides_on_first_tick: false,
            retrigger_restarts_ended_notes: false,
            glide_carry: GlideCarry::None,
            arpeggio: Arpeggio::Family,
            vibrato: Vibrato::Family,
            oscillator: Oscillator::Family,
            slide_hertz: None,
            one_loop_at_a_time: false,
            period_limits: None,
            st2_tempo: false,
            st2_first_tempo: 0,
            st2_vibrato: false,
            xtracker: None,
            digitrakker: None,
            ultratracker: None,
            startrekker: None,
            farandole: None,
            orpheus: None,
            amiga_limits: false,
            amiga: false,
            pan_law: if format == Format::Xm { PanLaw::EqualPower } else { PanLaw::Linear },
            pitch: Pitch::Family,
            // ProTracker on Paula and Scream Tracker on a SoundBlaster held
            // each frame; FastTracker 2 and Impulse Tracker's own drivers
            // drew straight lines between them.
            native_interpolation: match format {
                Format::Mod | Format::S3m => crate::mixer::Interpolation::Nearest,
                Format::Xm | Format::It => crate::mixer::Interpolation::Linear,
            },
            macros: None,
            med_mix: None,
            echo: None,
            quirks: crate::quirks::Quirks::of(format),
            rows_per_beat: 4,
            rows_per_measure: 16,
            warnings: Vec::new(),
        }
    }

    /// Sets the starting tempo from beats per minute, kept to the nearest
    /// ten-thousandth. A tempo below one is no tempo at all: the usual
    /// 125 stands in.
    pub fn set_initial_tempo(&mut self, tempo: f64) {
        let exact = (tempo.clamp(0.0, 65_535.0) * 10_000.0).round() as u32;
        (self.initial_tempo, self.initial_tempo_fraction) = (exact / 10_000, exact % 10_000);
        if self.initial_tempo == 0 {
            (self.initial_tempo, self.initial_tempo_fraction) = (125, 0);
        }
    }

    /// Whether the file is one FastTracker 2 had for its own: an XM, or a MOD
    /// of the kind it saved, which it plays by the same rules.
    pub(crate) fn in_fasttracker(&self) -> bool {
        self.format == Format::Xm && matches!(self.type_name.as_str(), "xm" | "mo3" | "mod")
    }

    /// The cell at `row`, `channel` of `pattern`, if all three exist.
    pub fn cell(&self, pattern: usize, row: usize, channel: usize) -> Option<&Cell> {
        let pattern = self.patterns.get(pattern)?;
        if row >= pattern.rows || channel >= self.channels {
            return None;
        }
        pattern.cells.get(row * self.channels + channel)
    }
}
