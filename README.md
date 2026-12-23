# traqueur

A tracker module player: a pattern view that follows the music, an
oscilloscope for every channel, and a replayer written from scratch in
safe Rust.

Built with [GPUI](https://www.gpui.rs). Runs on macOS, Linux (Wayland and
X11) and Windows, and builds to WebAssembly to run
[in a browser](#in-a-browser).

## Status

Not finished yet: it plays music well, but there has been no release, and
parts of it are still changing.

- There are no downloads: build it from source, as below.
- Linux, Windows and the browser version get far less testing than macOS.
- Settings, their file and piste's API can still change without notice.
- Playback is closest to the original for ProTracker, FastTracker 2,
  Impulse Tracker and Scream Tracker 3 files. A StarTrekker song's
  synthesised instruments are in a second file, `song.mod.nt`: keep it
  beside the song, and in a browser choose both or their folder. [ACCURACY.md](crates/piste/ACCURACY.md) has the measurements.

If a song sounds wrong, an issue naming the file and the tracker it was
made in helps a great deal.

## Building

This needs Rust 1.100 or later (`rustup update stable`).

```sh
cargo run --release             # the player
cargo run --release -- song.xm  # open files or folders straight away
cargo test --workspace
```

There is nothing to install besides a Rust toolchain, a C compiler and
CMake: no system libraries. The audio encoders used for export (LAME,
FDK AAC, libvorbis, libopus) are built from sources bundled in their
crates. On Linux the usual GPUI packages are needed (Vulkan, a font
stack, ALSA headers for audio).

Exporting the oscilloscopes as a video needs an `ffmpeg` executable at
run time, not to build: the one chosen in the export panel, else one next
to traqueur, else the first on the `PATH`. The panel has the format (MP4,
MOV, MKV or WebM), the codec (H.264, HEVC, VP8, VP9, AV1, or on a Mac ProRes), the
size from 480p to 2160p in 4:3, 16:9 or 9:16, the frame rate and the
quality, which can be a constant or variable bit rate or a rate factor of
your own. Encoding is done by the graphics chip where one does the codec
(VideoToolbox on macOS; NVENC, Quick Sync, AMF or VA-API elsewhere, each
tried out first), or in software, with x264's presets from `ultrafast` to
`veryslow` and the nearest to them for the other encoders. The
frames are drawn by wgpu, which needs a graphics driver: a software one,
such as Mesa's llvmpipe, will do, only slowly.

### In a browser

```sh
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130   # the version in Cargo.lock
web/build.sh                                        # writes web/pkg
python3 -m http.server -d web                       # then open localhost:8000
```

The same app, compiled to WebAssembly and drawn with WebGPU. Files come
from the page: drop files or folders on it, or use "open modules" or "open a folder".
Chromium browsers open a folder with their own folder picker, asking only
to read it; others use a folder upload field, which the browser may word
as an upload though nothing leaves the machine. Those others also tend to
run it less well, and the welcome screen says so. A file is read when it is
needed rather than kept in memory. A page has one thread and no file
system, so the audio is rendered from the sound callback and the frame
loop rather than a thread of its own, settings are kept in the page's
storage, the playlist is not brought back after a reload, and revealing
files and copying paths are not there.

Exports are downloads. WAV and FLAC are made by the app itself; AAC, Opus
and the videos' H.264, HEVC, VP9 and AV1 by the browser's own encoders (WebCodecs),
so what is offered depends on the browser, and there is no MP3 or Vorbis.
One file per channel comes as a `.zip`, and so do a song's samples.

The page can be installed as an app from the browser's menu, and then
opens without a connection too. A new version is fetched while the old one
runs and takes over the next time it is opened. (From `localhost` nothing
is kept, so that a new build shows at once, unless the address ends in
`?keep`.)

The song shows in the browser's media menu and the system's now-playing
display, and media keys work, also while the page is in the background.

It will be at <https://bomberfish.github.io/traqueur/>, published by hand
(the `pages` workflow) rather than on every commit, so it may be behind
`master`.

## What it plays

The replayer is `piste`, a crate in this repository (`crates/piste`): no
dependencies, `#![forbid(unsafe_code)]`, and fast enough to render a
module several hundred to a few thousand times faster than real time.

| | |
| --- | --- |
| ProTracker and kin | MOD (31 and 15 instruments, FLT8, xCHN, WOW, PT36), Ice Tracker / SoundTracker 2.6 |
| Scream Tracker | S3M, STM, STX |
| FastTracker 2 | XM (1.02 to 1.04) |
| Impulse Tracker | IT (compressed samples, instruments, filters), MO3 (lossless samples) |
| Amiga | Future Composer 1.0 to 1.4, OctaMED (MMD0 to MMD3), MED 1.12 to 3.2 (MED2 to MED4), Oktalyzer, DigiBooster Pro, Digi Booster, Digital Tracker, SoundFX, Digital Symphony, IMS |
| PC | Composer 669, ASYLUM and DSMI AMF, DSIK, Farandole, General Digital Music, Imago Orpheus, J2B, DigiTrakker, MultiTracker, Epic MASI, PolyTracker, Real Tracker, UltraTracker, X-Tracker |

Every format is translated on loading into the rules of one of four
families (ProTracker, Scream Tracker 3, FastTracker 2, Impulse Tracker)
and played by one core. Unreal music packages (UMX) and gzipped modules
open too.

Files packed with PowerPacker, XPK (SQSH), MMCMP, Pack-Ice or AC1D are unpacked
on the way in. Formats are recognised by content, not by file name.

Playback is checked against ports and clones of the original trackers
where there are any (ProTracker, FastTracker 2, Scream Tracker 3, Impulse
Tracker), and against libopenmpt for the rest. None of them is linked or
shipped, though piste has learnt a good deal from their source: see
[THIRD-PARTY.md](crates/piste/THIRD-PARTY.md).

### Taking a song apart

The export panel (`cmd-e`) also has "samples" and "midi". Samples are saved
as WAV files, with their loops and a rate that puts them at pitch on middle C,
untouched otherwise. MIDI has the notes for a sequencer, as they are played: a
track for each channel, with a program change for each instrument's number
(MIDI cannot say what it sounds like, so choose the sounds yourself), slides,
vibratos and arpeggios as pitch bends over two octaves either way, and volume
as expression.

### Tracker quirks

Every tracker had habits that music written in it came to depend on:
ProTracker changes tempo a tick late, Scream Tracker shares one memory
between effects, FastTracker restarts the next pattern on the row of a
stray `E60`, ModPlug mixed louder. `piste` works out which tracker made a
file and plays it that tracker's way. The info pane lists the quirks in
force, and `audio.quirks = false` (or the switch in settings) plays every
file by the plain rules of its format instead.

### Amiga sound

MOD files are played through an emulation of the Amiga's sound chip,
which held each sample value until the next rather than smoothing between
them; much of how these files are meant to sound is in those hard edges.
`audio.amiga` chooses the machine: `a1200` (the default, brighter),
`a500` (with that machine's fixed low-pass) or `off` (ordinary
interpolation). The LED filter follows the music's `E0x` commands.

### Sound Blaster sound

Scream Tracker 2 and 3, MultiTracker and Composer 669 mixed for a Sound
Blaster in eight bits, which leaves a slight roughness that comes and
goes with the notes. Songs they saved are mixed with the same arithmetic,
unless `audio.sound_blaster` is `false`. It goes with the `authentic`
interpolation, and does not apply to songs made on a Gravis Ultrasound or
with AdLib instruments.

A Sound Blaster Pro also had a filter that dulled everything above 3.2 kHz.
Of these trackers only MultiTracker left it on, and no file says whether its
author had that card or a later one without it, so `audio.sound_blaster_pro_filter`
is off unless you turn it on.

## Using it

Drop files or folders on the window, or open them with the keys below.
Click a channel's oscilloscope or header to mute it, right-click to solo.
"stereo scopes" in the settings draws each channel's left above its right
in modules with stereo samples, and "waveforms" sets how wide the scopes'
lines are and how much their waves are smoothed. Exported videos follow
both; the sound is not touched.
Drag on the overview strip to seek and on the volume bar to set the
level. Click a sample or instrument in the details pane to hear it.

Right-click for a menu about what is there: playlist entries and the space
around them, the song's title, the rows of the pattern view, the
details pane, the meters and the recent list. These are the system's own
menus on macOS and Windows and drawn by traqueur elsewhere
(`ui.context_menus = "gpui"` draws them everywhere).

### The playlist

Click an entry to select it and double-click to play it. `cmd`-click adds
or removes one, `shift`-click selects a range and `cmd-shift`-click adds a
range. Drag the selection to move it. Removing, moving and sorting keep the
playing song current and the selection on its entries. The menus also sort
(by title, filename, format or length, reversed or shuffled), remove
duplicate files (compared by content) and missing ones, and move entries to
either end.

A folder added to the playlist stays a folder there, with its subfolders:
a tree you can open and close (click a triangle, or double-click the name;
`alt`-click does all of them). Playing runs through it in order, closed
folders included. Clicking a folder's name selects its songs, its `×` removes
them, and dragging it moves it whole. Drag songs onto a folder to put them in
it; these folders are the playlist's own, and nothing moves on disk. Sorting,
reversing, shuffling and moving up, down or to either end all stay within
each folder, and "play next" on a song from another folder queues it without
taking it out of its own. The menus also collapse or expand everything, take
a level out of the tree, and group the whole list by the directory each file
is in.

These keys work after a click in the playlist; elsewhere the arrows,
`backspace` and `esc` do what the table below says.

| Key | |
| --- | --- |
| `↑` `↓`, `home` `end` | move the selection; with `shift`, extend it |
| `cmd-a` | select all |
| `esc` | select nothing and leave the playlist |
| `enter` | play |
| `cmd-enter` | play next |
| `backspace` `delete` | remove the selection |
| `alt-↑` `alt-↓` | move the selection up or down |
| `←` `→` | close or open the folder (where there is nothing to do, seek) |

| Key | |
| --- | --- |
| `space` | play / pause |
| `.` | stop |
| `n` `p` | next / previous song |
| `←` `→` | seek 5 seconds |
| `shift-←` `shift-→` | previous / next order |
| `↑` `↓` | volume |
| `r` | repeat: off, playlist, song |
| `s` | shuffle |
| `m` | automix: mix each song into the next |
| `1`…`0` | mute channels 1–10; `u` unmutes all |
| `[` `]` | tempo; `-` `=` pitch; `backspace` resets both |
| `v` | channel oscilloscopes |
| `cmd-b` `cmd-i` | playlist pane, details pane |
| `cmd-o` `cmd-shift-o` | open files, open a folder |
| `cmd-z` | undo removing from the playlist |
| `cmd-backspace` | clear the playlist |
| `cmd-e` | export the song, or some of its channels together or apart, as WAV, FLAC, MP3, AAC, Vorbis or Opus, its samples, or its notes as MIDI (again to go ahead, and again to stop) |
| `cmd-shift-e` | export the oscilloscopes as a video with the song (again to go ahead, or to stop) |
| `cmd-t` `cmd-shift-t` | next / previous theme |
| `cmd-=` `cmd--` | text size |
| `cmd-,` | settings |
| `?` | help |

`cmd` is `ctrl` on Linux and Windows.

## Configuration

Settings live in `$XDG_CONFIG_HOME/traqueur/config.toml` (`~/.config` by
default) and are written back when changed in the app. Everything is
optional.

```toml
[ui]
theme = "traqueur"       # see below
font = "Berkeley Mono"   # the bundled font; any installed family works
font_size = 12
line_height = 1.4
padding = 4
radius = 0
square_corners = true
smooth_scroll = true
channel_colours = false  # each channel its own colour
trace_width = 1.25       # the scopes' lines, 0.5 to 6 pixels
trace_smoothing = 0      # smooth the scopes' waves, 0 to 100 percent
stereo_scopes = false    # each channel's left above its right, if any sample is stereo
meter_colours = false    # spectrum and level meters green, yellow, red
hex_rows = false
fps_meter = false
wide_gamut = true         # the default theme in Display P3 where the display has it
context_menus = "platform"  # or "gpui": who draws the right-click menus

[audio]
volume = 1.0
interpolation = "authentic"  # authentic, nearest, linear, cubic, sinc
separation = 100         # stereo separation, 0 (mono) to 200
ramping = true           # smooth volume changes to avoid clicks
quirks = true            # imitate each tracker's habits
amiga = "a1200"          # a500, a1200, off
sound_blaster = true     # mix in eight bits what was made on a Sound Blaster
sound_blaster_pro_filter = false  # MultiTracker's songs as that card dulled them

[playback]
repeat = "off"           # off, all, one
shuffle = false
restore_session = true
automix = false          # mix each song into the next, in tempo and key
automix_bars = 8         # how long the mix lasts, in bars

[export]
format = "wav"           # suggested in the save dialog: wav, flac, mp3, aac, vorbis, opus;
                         # a name ending .wav .flac .mp3 .m4a .ogg or .opus picks that instead
bits = 16                # wav and flac: 16 (dithered) or 24
flac_level = 5           # 0 (fastest) to 8 (smallest)
mp3 = "v0"               # v0 to v9 (variable bitrate), or kbit/s such as "320"
aac_kbps = 256
vorbis_quality = 6.0     # -2 to 10
opus_kbps = 160

[video]                  # exporting the oscilloscopes as a video
ffmpeg = ""              # the ffmpeg to use; empty looks next to traqueur, then on the PATH
width = 1440
height = 1080
fps = 60
format = "mp4"           # mp4, mov, mkv, webm (another where that cannot hold the codec)
codec = "h264"           # h264, hevc, vp8, vp9, av1, prores (on a Mac)
hardware = true          # encode on the graphics chip where it can
preset = "medium"        # in software: ultrafast, superfast, veryfast, faster, fast, medium, slow, slower, veryslow
quality = "standard"     # low, standard, high, custom
rate = "vbr"             # custom quality: cbr, vbr (at kbps) or crf (at crf)
kbps = 10000             # 250 to 100000
crf = 20                 # 0 (best) to 51, or 63 for vp8, vp9 and av1

[colors]                 # override single colours of the current theme
accent = "#ff8800"
```

Themes: `traqueur` (white on black, the default), `traqueur-light`,
`kanagawa`, `kanagawa-lotus`, `gruvbox-dark`, `gruvbox-light`,
`catppuccin-mocha`, `catppuccin-latte`, `tokyo-night`, `tokyo-night-day`,
`nord`, `dracula`, `solarized-dark`, `solarized-light`, `one-dark`,
`one-light`, `rose-pine-dawn`, and a set after the trackers themselves:
`fasttracker`, `impulse`, `protracker`, `screamtracker`, `openmpt`,
`milkytracker`, `renoise`. Define your own
under `[themes.<name>]` with the same keys as `[colors]`.

## How it is put together

```
crates/piste     the replayer: loaders, sequencer, mixer
src/audio        the engine: a render thread feeding the sound card
src/ui           the window: pattern, oscilloscopes, panes
src/video        the oscilloscopes drawn offline and piped into ffmpeg
```

A render thread runs `piste` a little ahead of the sound card and pushes
audio through a lock-free ring to the output callback. Alongside the
audio it records where the song was at each moment and what each channel
was playing, stamped with frame numbers; the interface reads those back
at the frame now leaving the speakers, so the pattern cursor and the
oscilloscopes show what is being heard, not what was last computed.

Each channel's oscilloscope is the channel's own signal, tapped inside
the mixer as the song is rendered (one mono plane per channel, or its
left and right in a module with stereo samples), so it costs almost
nothing. Traces are locked to the waveform's own period by
correlation, with sub-sample precision, which is what keeps them still.

### Developing

In debug builds, `TRAQUEUR_DEBUG` drives the interface without input
events, for screenshots: a comma-separated list of `settings`, `help`,
`tab:samples`, `tab:instruments`, `tab:message`, `seek:<seconds>`,
`pause`, `mute:<channel>`, `solo:<channel>`, `theme:<name>`, `unload`,
`size:<width>x<height>`, `tempo:<percent>`, `error:<text>`,
`hover-seek:<percent>`,
`select:<n>+<n>...`, `playnext`, `sort:<title|filename|format|length>`,
`remove`, `undo`,
`add:<path>`, `collapse:<folder|all>`, `expand:<folder|all>`,
`ungroup:<folder>`, `group` and
`menu:<entry|folder|playlist|song|scopes|pattern|master>`, applied `TRAQUEUR_DEBUG_AT` thirtieths of a second after launch
(default 90). Point `XDG_CONFIG_HOME` at a scratch directory to leave
your own settings alone.

`TRAQUEUR_FPS_LOG=1` prints the frames drawn each second, and
`TRAQUEUR_DISPLAY=<n>` opens the window on the n-th display.

Frames are drawn at the display's own rate, focused or not. On macOS,
GPUI's display link ticks at most 120 times a second, so frames are
paced by `CVDisplayLink` instead wherever one can still be started (it
is deprecated; the view's own link takes over if not); that is the one
change in the vendored copy of GPUI's macOS backend
(`vendor/gpui_platform_macos`, wired in through `[patch.crates-io]`).
The one of its web backend (`vendor/gpui_platform_web`) is there to build
with web-sys's unstable APIs switched on, which WebCodecs needs.
`TRAQUEUR_DISPLAY_LINK=ca` or `=cv` forces either.

To check what a machine can do, apart from traqueur: `swift
tools/refresh/ticks.swift` counts display-link ticks on the fastest
screen (the reason for the change above shows as CADisplayLink at half
the rate of CVDisplayLink), and `tools/refresh/presents.swift` counts
the frames a bare window gets onto that screen, which is the ceiling
for any app at that moment: when the window server is busy with other
animating windows it can be well under the screen's rate. Compare with
traqueur's own count from `TRAQUEUR_FPS_LOG=1` in a release build.

On macOS the window is drawn in Display P3. Themes are written in sRGB
and translated so they look as intended; the default theme's colours are
P3 values in their own right, so on a wide-gamut display they are more
vivid than sRGB can show (`ui.wide_gamut = false` keeps them within
sRGB).

`cargo run --release --example probe -- song.mod` measures how fast
`piste` renders a file; `cargo run --release --example video -- song.mod
out.mp4 [h264|hevc|vp8|vp9|av1|prores] [WxH] [fps]` exports a video without
the app (its options are listed at the top of `examples/video.rs`),
and `--example export -- song.mod folder [format] [split]` the sound, or
with `samples` or `midi` for the format, those.

## Licence

MIT; see [LICENCE](LICENCE). The vendored copies of GPUI's macOS and web
backends in `vendor/` keep their own Apache 2.0 licence. piste has
code ported from other players, whose notices are in
[crates/piste/THIRD-PARTY.md](crates/piste/THIRD-PARTY.md). The audio
encoders have licences of their own, summarised in
[crates/piste/EXPORT-LICENCES.md](crates/piste/EXPORT-LICENCES.md); AAC
in particular comes with no patent licence.
