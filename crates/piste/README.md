# piste

A tracker module replayer in safe Rust: `#![forbid(unsafe_code)]`, no
dependencies, runs anywhere Rust does (native and `wasm32`). It replaces
libopenmpt in traqueur.

```rust
let song = piste::Song::load(&bytes)?;          // any supported format
let mut player = piste::Player::new(song, 48_000);
let (mut left, mut right) = (vec![0.0; 512], vec![0.0; 512]);
player.render(&mut left, &mut right, None);       // or Some(taps) for per-channel signals
```

## How it is built

```
bytes ─► load::unpack ─► load::<format> ─► Module ─► Song::new ─► Song ─► Player ─► f32 frames
         (PP20, XPK,     (one loader per   (one data   (checks       (shared,    (sequencer,
          MMCMP, UMX,     file format)      model)      invariants,   immutable)  effects,
          gzip)                                         prepares                  voices, mixer)
                                                        samples)
```

**One data model.** Every loader produces a `Module` (`module.rs`): orders,
patterns of `Cell`s, samples as `i16` frames (stereo kept), instruments
with key maps and envelopes, and a handful of flags. Each cell keeps its
effect in the numbering of one of four *rule families*, `Format::{Mod, S3m,
Xm, It}`: the formats of ProTracker, Scream Tracker 3, FastTracker 2 and
Impulse Tracker. A loader for any other format translates the file's
effects into the family libopenmpt uses for it, so the player only ever
interprets four effect sets.

**Loaders** (`load/`) read through a bounds-checked `Reader`, never panic,
cap every allocation, and load damaged files as far as they go, with
warnings. Signature-checked formats are tried first, signature-less ones
last; packed files are unwrapped first (up to two levels deep).

**`Song`** (`song.rs`) makes the invariants the player relies on true of
any module and prepares each sample once (`wave.rs`): guard frames for the
interpolator, ping-pong loops unrolled, sustain loops laid out apart, so
the mixer's inner loop never branches on loop kind. It is shared by `Arc`;
a duration is found once by running the sequencer with the mixer off.

**`Player`** (`player.rs` and `player/`):

- *Sequencer*: rows and ticks, whole frames per tick as the trackers had,
  and row navigation (jumps, breaks, pattern loops and row delays meet
  differently in each tracker). A song ends when a row comes round again
  in the same pattern-loop state.
- *Effects* (`effects.rs`): each family's effect numbers decoded into one
  shared `Fx` set, with first-tick and later-tick behaviour. Note and
  instrument handling particular to a tracker lives in its own file:
  `impulse.rs`, `fasttracker.rs`; scripted instruments (Future Composer)
  in `synth.rs`.
- *Voices* (`voice.rs`): one per channel plus a pool for notes left
  ringing (new-note actions), envelopes, fades, auto-vibrato.
- *Mixer* (`mixer.rs`): two passes per chunk, resample (nearest, linear,
  cubic or 8-tap windowed sinc) then accumulate with click-free gain
  ramps; IT's resonant filter. Channel taps come from the same pass, so
  per-channel oscilloscopes cost almost nothing.
- *Amiga* (`paula.rs`): music written for the Amiga can go through an
  emulation of its sound chip (band-limited steps) and the A500/A1200
  output filters, the LED filter following `E0x`.

**Quirks** (`quirks.rs`). What a tracker's manual promised is plain
format behaviour; what it did by accident, and music came to rely on, is
a `Quirk`. Loaders record the quirks of the tracker that made a file
(ModPlug-made XM and IT files get ModPlug's instead of the format's own);
`Player::set_quirks(false)` plays every file by the plain rules.

## Correctness and speed

Playback is checked against libopenmpt as a development oracle, file by
file: identical row sequence and timing, waveform correlation per channel,
level. The oracle is not part of this crate or its build. The test suite
(`cargo test`) builds small modules in memory and checks behaviours one at
a time; every loader has fuzz-style tests against damaged input.

A release build renders typical modules several hundred to a few thousand
times faster than real time on one core. Seeking replays the song with
the mixer off, so long notes and loops land where they should.
