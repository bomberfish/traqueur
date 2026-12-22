//! StarTrekker's synthetic instruments ("AM" sounds), which it keeps in a
//! file of their own beside the song: `song.mod` has a `song.mod.nt`.

use crate::module::{AmSound, Format, Loop, LoopKind, Module, Sample, StarTrekker};
use crate::quirks::Quirk;

/// What a companion's name adds to its song's, dot aside, in the order to
/// look for them.
pub const COMPANIONS: [&str; 4] = ["nt", "NT", "as", "AS"];

/// Bytes before the first instrument's (number 0, which is not used), and
/// each one's.
const HEADER: usize = 24;
const RECORD: usize = 120;
/// The waveforms' length, and how many lengths of noise are kept: the
/// program makes new noise on every tick.
pub(crate) const WAVE: usize = 32;
pub(crate) const NOISES: usize = 64;

/// A quarter of the program's sine.
const QUARTER: [i8; 9] = [0, 25, 49, 71, 90, 106, 117, 125, 127];

impl Module {
    /// Whether the song may have a second file with some of its sounds
    /// (see [`COMPANIONS`]), to be given to
    /// [`add_companion`](Module::add_companion).
    pub fn wants_companion(&self) -> bool {
        self.format == Format::Mod
            && self.channels == 4
            && self.samples.len() == 31
            && self.startrekker.is_none()
            && self.tracker.contains("Startrekker")
    }

    /// Takes the sounds kept beside a StarTrekker song, given that file's
    /// contents. Gives whether it was one, with sounds in it.
    pub fn add_companion(&mut self, data: &[u8]) -> bool {
        if !self.wants_companion() {
            return false;
        }
        let version = match data.get(..16) {
            Some(b"ST1.2 ModuleINFO") => "Startrekker 1.2",
            Some(b"ST1.3 ModuleINFO") => "Startrekker 1.3",
            Some(b"AudioSculpture10") => "Audio Sculpture 1.0 (Startrekker)",
            _ => return false,
        };
        // (A file cut short has nothing but zeros after that.)
        let sounds: Vec<Option<AmSound>> = (1..=31)
            .map(|number| {
                let record = data.get(HEADER + RECORD * number..)?;
                let word = |at: usize| record.get(at..at + 2).map_or(0, |pair| i16::from_be_bytes([pair[0], pair[1]]));
                record.starts_with(b"AM").then(|| AmSound {
                    level: word(6),
                    attack: (word(8), word(10)),
                    second_attack: (word(12), word(14)),
                    decay: (word(16), word(18)),
                    sustain: word(20),
                    release: word(24),
                    wave: (word(26) & 3) as u8,
                    fall: word(28),
                    vibrato_depth: word(30),
                    vibrato_speed: word(32),
                    octave: (word(34) & 63) as u8,
                })
            })
            .collect();
        self.tracker = version.to_string();
        if sounds.iter().all(Option::is_none) {
            return false;
        }
        let sine = (0..WAVE).map(|at| {
            let value = QUARTER[if at % 16 > 8 { 16 - at % 16 } else { at % 16 }];
            if at < 16 { value } else { -value }
        });
        let waves: [(&str, Vec<i8>); 4] = [
            ("AM sine", sine.collect()),
            ("AM sawtooth", (0..WAVE as i32).map(|at| (at * 8 - 128) as i8).collect()),
            ("AM pulse", (0..WAVE).map(|at| if at < 16 { -128 } else { 127 }).collect()),
            ("AM noise", (0..NOISES).flat_map(noise).collect()),
        ];
        let first_wave = self.samples.len();
        self.samples.extend(waves.map(|(name, data)| Sample {
            name: name.to_string(),
            loop_: Loop { kind: LoopKind::Forward, start: 0, end: data.len() as u32 },
            data: data.into_iter().map(|value| (value as i16) << 8).collect(),
            volume: 64,
            global_volume: 64,
            c5_speed: 8363,
            ..Sample::default()
        }));
        self.startrekker =
            Some(Box::new(StarTrekker { sounds, first_wave, macros: version == "Startrekker 1.3" }));
        // Whatever its notes and sample headers look like, the song is the
        // Amiga's.
        (self.amiga, self.amiga_limits) = (true, true);
        self.quirks.set(Quirk::SampleSwap);
        true
    }
}

/// A tick's noise. The program stirs in where the screen's beam is, across
/// the line; it starts from another place for each `which`.
fn noise(which: usize) -> [i8; WAVE] {
    let mut beam = which * 97;
    let mut value = 0x7327u16;
    std::array::from_fn(|_| {
        let out = value as i8;
        value = value & 0xFF00 | (value as u8).wrapping_add((beam % 227) as u8) as u16;
        value = (value ^ 0x7C).rotate_left(3);
        beam += 30;
        out
    })
}
