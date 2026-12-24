# How faithful piste is

piste is checked against the players that defined each format, where they
can be run, and against libopenmpt everywhere else.

## Against the original players

Each file is rendered by piste, by libopenmpt and by a port or clone of
the tracker it was written for. Each player is then scored against that
render, on sixth-octave spectra (MOD on its waveform). "Closer" means a
score at least 0.02 higher.

| Format | Reference | Files | piste closer | Tied | libopenmpt closer |
|---|---|---|---|---|---|
| MOD | pt2-clone (ProTracker 2.3D), A1200 Paula emulation | 41 | 38 | 3 | 0 |
| XM | ft2play (FastTracker 2.09) | 78 | 38 | 40 | 0 |
| IT | it2play (Impulse Tracker 2.15, SB16 or SB16 MMX driver) | 165 | 86 | 79 | 0 |
| S3M | st3play (Scream Tracker 3.21) | 25 | 20 | 4 | 1 |

The mean correlation of the waveforms themselves, over the first minute of
the same files (1 is the same wave):

| Format | piste | libopenmpt 0.8.7 |
|---|---|---|
| MOD | 0.993 | 0.521 |
| XM | 1.000 | 0.942 |
| IT | 0.982 | 0.802 |
| S3M | 0.781 | 0.358 |

These are the songs at hand (some real ones, the rest OpenMPT's and
libxmp's test files) that were not saved by OpenMPT or ModPlug Tracker;
piste plays those by their own maker's rules, so an original player is no
yardstick for them. The one S3M where libopenmpt is closer cancels itself
out: what is left to score is rounding noise in all three players.

A song that never ends plays on in the original players until their
time limit; piste and libopenmpt are both scored up to the earlier of
their own ends, so that both are judged on the same stretch. A stretch
where neither player's output moves counts as silence even if it sits
off zero: Scream Tracker's Sound Blaster leaves a steady DC offset there,
which is not heard.

A Scream Tracker song sounds the way its author's sound card played it,
and the file says which card that was. Songs saved on a Gravis
Ultrasound are compared with st3play's emulation of one, and piste gives
them the card's own pitch steps, logarithmic volumes and volume ramps, 16
pan positions and tick timer, and its habit of restarting a held note that is panned.
The rest are compared with st3play's Sound Blaster: there every channel
is hard left or hard right, and panning commands do nothing. Two known
differences from st3play are deliberate. It puts the left channels on
the right for a Sound Blaster, and it reads the file's panning table by
sound channel, where Scream Tracker's own files write it by pattern
column.

Few songs use every corner of an effect, so the songs Scream Tracker
saved are also checked with random ones: a channel of random notes,
volumes and parameters for each effect, and for all of them mixed, played
by st3play and by piste and compared tick by tick. As an Ultrasound plays
them, 99 to 100% of ticks agree; as a Sound Blaster does, 91 to 100%. The
rest are at the faintest volumes, where the Sound Blaster's eight bits
round coarsely, and at extreme pitches, which fold over differently at its
22 kHz. On AdLib channels every tick agrees.

Songs FastTracker 2 saved are checked the same way against ft2play, with
envelopes, automatic vibrato, row delays, delayed notes, missing
instruments, notes past either end of the range and both kinds of periods.
In the 288 random songs last run, each mixing many effects, every tick
agrees in pitch, volume and panning. So it does in the real songs: of 61
files that carry FastTracker's name, 56 agree throughout their first minute
and a half, two
have nothing to play, and the other three were made by OpenMPT or
ModPlug Tracker, whose rules piste follows for them.

MODs with the signatures FastTracker 2 gives more channels (`6CHN`, `8CHN`,
`10CH` and so on) play by its rules too, since it plays a MOD as the song it
would have made of it. Of 240 random ones with eight channels, 232 agree with
ft2play on every tick in pitch and volume; the others are off by one to four
ticks, where a sample has just run out. A real one at hand has the same
waveform as ft2play's (1.000, libopenmpt: 0.819). One thing is not taken from
FastTracker 2: it plays these MODs in mono, and piste keeps the channels to
the left and right, as MODs have them.

Songs Impulse Tracker saved are checked against it2play likewise, with
linear and Amiga slides, "old effects", "compatible Gxx", envelopes,
automatic vibrato, new-note actions and random volume and panning (its
random numbers are the same every time, and so are piste's). For each effect alone every tick
agrees, but for a stray one among the Amiga slides. So it does in nearly
every song of all of them mixed, with instruments and new-note actions:
of 240 across those settings about ten differ anywhere, the worst agreeing
for 87% of its length.

st3play itself is corrected in one place: for notes above 65535 Hz it
works out the pitch in signed arithmetic that overflows, and some of them
race through their sample and fall silent. Scream Tracker divided
unsigned.

The IT tests count two files with random swing (swing4, swing5) as ties:
piste scores 1.000 on both, but libopenmpt's own score moves from run to
run with its random numbers.

S3M AdLib instruments play on an emulated OPL2 chip, ported from
st3play's, which matches st3play sample for sample. On OpenMPT's AdLib
tests piste's waveforms correlate 0.98 to 1.00 with st3play's, against
0.005 to 0.09 for libopenmpt.

How each format is scored:

- **MOD** is scored on waveform correlation, so it must match sample for
  sample.
  - All 41 files score 0.95 or more with piste, 34 of them 0.99 or more,
    against 4 and 2 with libopenmpt (with its own Amiga emulation on).
    libopenmpt keeps a PC clock, not the Amiga's, and drifts out of step
    within seconds.
  - The clone renders them with 128 KB samples, as piste plays them, and
    with its VBlank timing where piste finds a song needs it.
  - One line of the clone is corrected for this. When the period changes it
    keeps how far it was through a sample as a fraction, where the chip
    counts clocks; next to the longest period, which some arpeggios reach,
    that puts it milliseconds out.
  - Three more files were left out: ModPlug's packed samples, eight channels
    under a four-channel signature, and notes ProTracker does not have.
- **XM, IT and S3M** are scored on sixth-octave spectra, because those
  players mix at their sound cards' own rates.

IT files that use the resonant filter (an instrument's cutoff or
resonance, a filter envelope, or Zxx) are rendered with Impulse Tracker's
SB16 MMX driver, the one it filters with; the rest with its SB16 driver,
which has no filter.
(it2play's HQ driver is its own floating-point design, not Impulse
Tracker's, so it is not used as a reference.)

Songs Impulse Tracker saved that use filters sound as that MMX driver made
them. It filters in whole numbers, always rounding down; its volumes close
in on a new level by 1/128 of the way each sample; and where it means to
clear a filter for a new note, a slip leaves a number behind in it, which
is heard as a thump when the cutoff is low.

Like the trackers themselves, piste steps through IT, XM and S3M samples
in 16.16 fixed point, from whole-hertz frequencies. IT notes and linear
slides come from Impulse Tracker's own tables, and S3M samples (but for
the Ultrasound's) are stepped at Scream Tracker's own Sound Blaster rate, then played at the rate the
card really ran at (in stereo about 1.2% slower than Scream Tracker
counted on), with ticks of a whole number of its samples. So long notes stay in phase
with the original players instead of drifting ahead. Schism Tracker's IT
files play as Impulse Tracker plays them, whichever release saved them.

Both players are rendered with the same settings: linear interpolation
with volume ramping for XM, nearest-neighbour for S3M (linear with ramping
for the Ultrasound, which did both), and linear for IT, without ramping
against the SB16 driver and with it against SB16 MMX, which ramps.

Row orders match FastTracker 2, Scream Tracker 3 and Impulse Tracker
on every file not made with ModPlug Tracker or OpenMPT. An order that names a pattern the file lacks plays 64
empty rows, as it did in all three.

ProTracker's own songs are played by a port of its replayer, and checked
against the clone's writes to the sound chip: the period and volume of each
channel on every tick. In 200 random songs mixing every effect of a channel's
all agree, and so do 40 of the 41 real files over their first minute. The other
has notes below ProTracker's lowest, so another tracker made it, and piste
does not hold it to ProTracker's range.

The order is checked with random songs as well: patterns strewn with jumps,
breaks (to rows that do not exist, too), pattern loops, row delays, speeds
and tempos, on several channels at once. The order, row, tick and tempo agree
on each of the first 4000 ticks in all 660 MODs last run (against
ProTracker's order logic, taken from its clone's source), all 200 XMs, all
200 ITs and 198 of 200 S3Ms. The other two break to a row past 63, where
Scream Tracker takes whatever lies in memory after the pattern for a row;
piste plays an empty one.

## Against the original programs

Ports can be wrong in the same way as piste, so the trackers themselves are
run too, on songs picked at random from Modland's folders for each. The DOS
ones play in DOSBox-X, which records its emulated sound card; piste is
rendered at the rate the tracker mixes at, and compared in half-second
windows over about the first half minute.

| Program | Songs | Mean correlation |
|---|---|---|
| FastTracker 2.09, Sound Blaster 16 at 44,000 Hz | 13 | 0.990 to 1.000 |
| Impulse Tracker 2.14, Sound Blaster 16 at 45,454 Hz | 13 | 0.981 to 1.000 |
| Impulse Tracker 2.14 patch 3, the same | 2 | 0.977 and 0.997 |
| Scream Tracker 3.21, Gravis Ultrasound | 47 | 0.920 to 0.999 |
| Scream Tracker 3.21, Sound Blaster Pro | 5 | 0.973 to 0.993 |
| Scream Tracker 3.01, Gravis Ultrasound | 6 | 0.959 to 0.993 |
| Scream Tracker 3.01, Sound Blaster Pro | 6 | 0.972 to 0.994 |
| Scream Tracker 3.03, Gravis Ultrasound | 2 | 0.976 and 0.997 |
| MultiTracker 1.01b, Sound Blaster Pro at 20,000 Hz | 19 | 0.793 to 0.982 |
| MultiTracker 1.01b, Gravis Ultrasound | 68 | 0.829 to 0.997 |
| Scream Tracker 2.3, Sound Blaster at 15,909 Hz | 23 | 0.988 to 0.998 |
| X-Tracker 1.03, Gravis Ultrasound | 23 | 0.837 to 0.998 |
| PolyTracker 2.03, Gravis Ultrasound | 25 | 0.854 to 0.997 |
| Composer 669 1.3, Sound Blaster Pro at 21,739 Hz | 26 | 0.863 to 0.996 |
| DigiTrakker 3.2, Gravis Ultrasound | 53 | 0.588 to 0.999 |
| UltraTracker 1.5, Gravis Ultrasound | 13 | 0.896 to 0.989 |
| UltraTracker 1.61, Gravis Ultrasound | 14 | 0.849 to 0.992 |
| Farandole Composer 1.00, Gravis Ultrasound | 37 | 0.646 to 0.977 |
| Imago Orpheus 1.00, Sound Blaster 16 at 44,100 Hz | 9 | 0.770 to 0.995 |

Those renders are at the tracker's own rate. A player is asked for another, and
mixing at 48,000 Hz leaves out what a mix at 20,000 folds down, and adds treble
it never had. `Player::set_native_rate`, which traqueur's "authentic" setting
turns on, mixes at the tracker's rate, or its card's, and goes from frame to
frame in straight lines. The same recordings, band by band, as correlation and
as level beside the recording's:

| Song | Band | Mixed at 48,000 Hz | At its own rate |
|---|---|---|---|
| MultiTracker, Ultrasound (19,294 Hz) | 8 to 9.3 kHz | 0.62, +4.5 dB | 0.68, -0.1 dB |
| | 10 to 16 kHz | 0.23, +4.0 dB | 0.67, 0.0 dB |
| Scream Tracker 3, Sound Blaster (21,739 Hz) | 4 to 8 kHz | 0.87, +3.0 dB | 0.94, +1.6 dB |
| | 8 to 10.6 kHz | 0.65, +6.8 dB | 0.88, +3.5 dB |
| | 11 to 16 kHz | 0.34, +11.4 dB | 0.80, +5.3 dB |
| Scream Tracker 3, Ultrasound (38,588 Hz) | 8 to 19 kHz | 0.41, +2.0 dB | 0.40, 0.0 dB |

The Sound Blaster Pro also had a filter for the treble, which a program could
switch off. Recorded with the emulator's allowed and forbidden, Scream Tracker 3
and Composer 669 switch it off, and MultiTracker does not: its songs were 8 dB
down at 4 kHz there, and 16 at 8 kHz. (What is left of a difference in the
others is a gentle slope of the emulator's own.) `Player::set_card_filter` has it,
as a Butterworth of the second order at 3.2 kHz, which is what people who
measured the card describe; the emulator's is two of the first. Two MultiTracker
songs go from 0.943 to 0.971 and from 0.900 to 0.958 with it. It is off by
default, for no file says that its author had that model.

Impulse Tracker's Sound Blaster 16 driver mixes at 45,454 Hz, near enough to
48,000 that it was long left out, but what it folds down is heard. Six songs of
Impulse Tracker's recorded in 2.14 score 0.920 to 0.991 mixed at 48,000 Hz, and
0.967 to 0.997 with the setting on. That driver does not smooth changes of
volume and piste does; they differ by 29 dB or more below the song, and the
scores by 0.0006 at most.

The straight lines are the emulator's way, so that part of the match shows only
that piste does the same. A real card holds each value until the next and then
filters, each model its own way: held values alone were up to 19 dB too bright
at the very top. It is done for Scream Tracker 2 and
3, MultiTracker, Composer 669 and the Ultrasound's own trackers. FastTracker 2
and Impulse Tracker let the user choose the rate, and songs with AdLib
instruments are left alone.

FastTracker 2.09 is also compared sample by sample, with the emulator's mixer
set to its 44,000 Hz and the emulator's own filters undone. That explains the
two songs with a half-second window that scored low (0.78 and 0.92): in one the
emulator's resampling had dulled some quiet hi-hats, and in the other a key
typed to start the song had sounded a note over it. Recorded again without
either, the 13 songs differ from piste by 0.15% to 0.48% of their level.

Another 146 songs picked at random were then recorded for 45 seconds each. Of
these, 22 had places where a sample was off by more than 6% of the song's level,
three of them differing by about 2% overall. With the first three rules below,
which piste lacked, those 22 differ by 0.15% to 0.62%, and no sample is off by
more than 3%. Two others carry FastTracker's name but not its other marks, and
piste plays them by other rules. The rest agreed already. ft2play has these
rules, and all 157 of FastTracker's own songs agree with it over 100 seconds.

- An envelope loop that ends before it starts leaps ahead.
- A note that is stopped fades out at the pitch it had, its automatic vibrato
  stopping with it.
- A note started twice in a tick, as with `R01`, sets out from the volume of
  the note before it, which is gone at once.
- A volume beside a delayed key-off comes over the whole tick, if the
  instrument has a volume envelope. (Found with a test song of libxmp's.)
- A pattern with nothing in it plays as 64 rows, whatever length the file
  gives. That was measured in 2.04 and 2.09 with songs made for it; no real song
  at hand has such a pattern of another length. In an MO3 it keeps its length.

Only songs FastTracker 2 seems to have saved itself get these rules, not other
trackers' XMs.

One difference is known and left: where a sample has both loop bits set,
FastTracker 2 plays it back and forth, but blends the frame at the turn with
the wrong neighbour. In the one song seen with it, that comes to 0.06%.

FastTracker 2.03 to 2.06, 2.08 and 2.09 were disassembled and compared (2.07
was not to be found, and 2.09a was not looked at closely). The code for effects,
envelopes, key-offs, the volume column and pattern jumps is the same. What differs is
how the Sound Blaster is mixed, measured on up to three songs and a few tests:

| Version | Mixing |
|---|---|
| 2.08, 2.09 | volume changes are smoothed, as in piste |
| 2.06 | volume changes are not smoothed; the tick length is piste's |
| 2.05 | as 2.06, with a click on every tick, which the notes to 2.06 own up to |
| 2.04 | not smoothed; panned in 16 even steps, so that the middle is a little to the right; ticks start on blocks of 16 frames |
| 2.03 | not run |

All six write the same version number and name into a song, and nothing else
was found in the files that tells them apart, so piste plays every song as 2.09
does. (One song on 2.06 had seemed to differ from piste without smoothing by 6%.
That was the setup it was recorded with. Again, with one that both versions play
to the end: 0.997 on 2.06 against piste without smoothing, and 0.9985 on 2.09
against piste with it.)

ft2play and it2play were checked the same way on a few of the songs, and score
the same as piste. The two in patch 3
were saved by later versions than plain 2.14: one makes no sound there, for no
reason yet known, and the other has envelopes, which 2.14 plays differently.

Impulse Tracker 2.13 and 2.14 step over the tick before each point of an
envelope, unless old effects are on, so their envelopes run fast; the notes
to 2.14's first patch own up to it. The code that does it is in those two
versions alone, of all from 2.00 to patch 3 that were looked at (not 2.01 to
2.03), and both leave their number in what they save. Of 360 songs picked at
random from Modland, 20 have instruments and come from them without old
effects (leaving out ModPlug Tracker's, which also say 2.14). The rule gives
the levels measured on each tick of a held note. (it2play follows 2.15, and
does not have it.)

Other rules changed between its versions too, and a song plays by those of the
one that saved it. They were read from the programs, then each was tried with
a small song in the version named, recorded, and compared with piste:

| Saved by | What differs from the last version | Recorded in |
| --- | --- | --- |
| 2.14 patch 3 | `Oxx` needs a note beside it, not just an instrument | patch 3 |
| up to 2.14 patch 2 | `Oxx` beside a note-off moves the note that is ending; slides in the volume column leave another amount for `E00`, `F00` and `G00` | 2.12, 2.14 |
| 2.12 | an instrument's panning goes before its sample's, and a sample's is ignored without instruments | 2.12 |
| up to 2.11 | `Wxy` with both digits slides down; with old effects, an instrument's panning goes before its sample's | 2.11 |
| up to 2.09 | a finished pattern loop keeps its start | 2.09 |
| 2.08 | "old effects" also gives `Gxx` its own memory | 2.08 |
| up to 2.08 | samples' own panning is ignored, and a note-off beside `Hxy` starts the wave over as a note does | 2.08 |
| up to 2.07 | a glide beside a note-off or cut waits for its next row | 2.07 |
| up to 2.06 | `T` below 33 does nothing, and `T00` recalls nothing | not recorded |
| 1.x | a break to the right of a loop wins; before 1.04 all channels share one loop | see below |

The loop rules were checked against libxmp's five tests of them, which give the
row at every tick for versions 1.00 to 2.10: piste has every one right. In
2.09 itself a song with two loop ends after one start repeats for ever; piste
plays the same rows, and ends the song there. Versions before 2.07 would not
play the test songs, so the rule for `T` rests on the program alone. Tremor
differs in 2.00 too; that was read there and not taken over.

In its usual mixing mode Impulse Tracker has 128 levels of volume for a voice,
and the measured levels show it. Its 32-bit modes have 32,768, as piste and
it2play do. Which one was in use is not in the file.

On a Sound Blaster, Scream Tracker counts a tick as a whole number of bytes
at 43,478 a second, in stereo as in mono, and starts it with the next block of
64. That was measured on songs with a click on each row, at three tempos: the
rule gives the gap before every one of 1,531 rows. st3play counts at 22,000 Hz
in stereo and has no blocks, as piste did when these songs scored 0.643 to
0.913. Its left and right come out the other way round in the emulator. Real
cards are said to differ in that, so piste keeps to the sides the manual gives.

Four songs whose sound would not line up with st3play's agree with it note by
note. Its log of each tick has the same rows, and the same pitches once the
card's rate is allowed for: in stereo a Sound Blaster plays at 21,739 a second,
not 22,000, so notes are 1.2% lower than st3play has them. Over a minute
`fl303_00`, `fx303_offset` and `PeriodLimitUpper` have no other difference; in
`e46` 382 notes that run out do so a tick apart. It is the lengths of the
ticks, above, and that rate which pull the waveforms apart.

Scream Tracker 3.01 and 3.03 play some effects unlike 3.21, which st3play
follows, and of 300 S3M files picked at random from Modland 64 were saved by
3.01 and 3 by 3.03. What differs was read from the code of 3.01, 3.03 and
3.20, and then played: eight small songs, each using one or two of the
differences over and over, now match 3.01 to about 0.9 or better in every
window until they end, nearly all to 0.98, where before each was far off for
much of its length. They match 3.03 as well. In 3.01 a pattern loop with no start given comes back to its own row,
and a break does not wait for it; `Oxx` has no memory; `S1x` and `Uxy` do
nothing; and slides and glides after a vibrato start from other pitches.
Up to 3.03 `I00` is a tremor of no length, `Cxx` takes hexadecimal digits,
and `SB0` beside a row delay marks the next row. `S1x` rounds differently in
3.03, and counts for every channel. Of the 68 early songs found in that sample,
11 play differently for it in their first four minutes. Six of those were
played in 3.01, and each comes closer to it, the most from 0.815 to 0.950.
libxmp's two tests of 3.01's loops now come out as long as it says too.
The flag for fast volume slides does nothing in 3.01, played with it and
without, where 3.03 and 3.21 obey it; those for the Amiga's limits and Scream
Tracker 2's vibrato work in all three.
Version 3.00 was not to be found: piste treats it as 3.01, with the volume
slides on every tick that 3.20's notes say it had.

On an Ultrasound, rows keep the time piste gives them, to within four frames
in 48,000. The more channels start a note on a row, the later their notes are
heard: about 9 frames for three, 25 for seven. The code says why, and piste
does the same. The driver sees to the channels in turn, and only then starts
their new notes, all together; by then their volumes are on their way up. A
note takes it 83 words to the card, many of them only there to wait, at about
a millionth of a second each. Since then every one of the 17 recordings in
the table is matched better than before, the most from 0.734 to 0.833. (That
song ends within the half minute, and silence counts as nothing; the table has
its first twelve seconds, 0.987, which were 0.898.) On an emulated PC three times as fast it was
still 21 frames for seven, so it is the card's bus that counts, not the
processor. How fast a real PC's bus was is not measured. (DOSBox-X pans an
Ultrasound twice as far as the table it takes from the chip's manual says;
piste uses the same table as it stands. The scores add the two sides up, and
hardly change with it.)

Thirty-eight more songs of 3.21, picked at random from those saved on one, were
then recorded for half a minute each: 0.981 on average, half of them above
0.99. In two of the lowest a held note crept away from the recording, by a
millisecond in a few seconds. The driver tells the card a held note's pitch when
it comes to that channel, and looks there where the note has got to, from which
a pan starts it again; piste had both at the start of the tick. The two went
from 0.968 to 0.981 and from 0.979 to 0.983. In a test song, each pan takes a
note back 20.190 ms in Scream Tracker and 20.192 in piste.

What is left in the lowest, 0.92 to 0.96, is how the emulator works: it makes
the card's output two frames at a time, so notes start up to a twentieth of a
millisecond off, which shows in bright sounds and in slides. (Its mixing has to
be set to be sample-accurate too, or a pan goes a whole millisecond further.)

The Amiga's trackers before ProTracker are followed from their own programs:
NoiseTracker 1.2 and 2.0, SoundTracker 2.1, III and VI, and Ultimate
Soundtracker 1.21. Playing routines taken from them are run in a 68000
emulator, and the pitch, the volume and the sample they give the sound chip
compared with piste's on each tick. For 15-sample songs from Modland, over
the first minute:

| Taken to be made with | Compared with | Songs | Same on every tick |
|---|---|---|---|
| Ultimate Soundtracker | Ultimate Soundtracker 27 | 64 | 60 |
| SoundTracker II | SoundTracker VI | 64 | 56 |
| SoundTracker III to VI | SoundTracker VI | 107 | 78 |
| Master Soundtracker | SoundTracker IX | 135 | 124 |
| SoundTracker 2.0 to 2.2 | SoundTracker 2.2 | 30 | 28 |

(Which tracker made a file is piste's guess: nothing in it says.)

What is left was looked at song by song, and none of it is known to be a fault
in piste:

- in most, effect E. SoundTracker III to VI start a volume slide with it, and
  the others switch the filter. The songs use it as a filter switch (E09 and
  E08 in turns, or once at the start), so piste plays it as one unless the
  song has volume slides as well;
- samples that loop from their very start but not to their very end. The
  programs of SoundTracker 2.1 and VI go round the whole sample, as piste
  does, and the routines' author changed that. (Master Soundtracker's own
  program was not to be had unpacked, and is taken to do the same);
- loops that run two bytes past the end of the sample, which piste ends with
  the sample. It cannot be heard;
- one jump to the song's start, which the routine gets wrong and SoundTracker
  2.1 does not;
- arpeggios past the highest note, which read whatever each program kept after
  its table. For most of them that is a zero and then the notes' names, and
  piste reads those. SoundTracker III and VI as D.O.C. released them had other
  things there.

What the comparison does not cover:

- NoiseTracker 1.x, whose vibrato is twice as deep. Its files cannot be told
  from 2.0's, whose rules they get;
- one channel modulating the next, in SoundTracker III to VI (effects 3 to B),
  which piste does not play.

### Against the whole machine

UADE emulates the Amiga itself and runs a replay routine for each format, so
it hears what registers do not show. Songs from Modland and a few at hand are
played in it and in piste, and the four channels compared as sound, every
fiftieth of a second.

Of eight songs each, the number in which no channel is heard for two such
stretches or more in one and not in the other: OctaMED MMD0 8 (it was none),
MMD1 7 (2), MMD2 8 (2), Oktalyzer 8 (3) and SoundFX 8 (1). All eight Digi
Booster songs agree too, once their eight channels are added up into Paula's
four.

That hears when a note sounds and how loud it is, not how high. So the periods
and volumes UADE's routines write to Paula are also compared with piste's, on
every tick, for songs on four channels. SoundFX was the first: of 113 songs, 44
had wrong pitches in their first 45 seconds. Its effects now run as its own two
replay routines have them (`player/soundfx.rs`), and all 778,000 ticks agree in
pitch and in volume. Its arpeggio turns back by way of the base note, a slide by
semitones moves from the tick after the one that asks for it, the lowest notes
go on below ProTracker's, and SoundFX 2.0 (MultiMedia Sound) has commands of its
own, where it was played by 1.x's.

Oktalyzer was next, read from the replay routine its author wrote
(`player/oktalyzer.rs`). Its three arpeggios each have an order of their own and
were played as ProTracker's; its volume slides move on a row's first tick too; a
jump's place is in decimal; a channel mixed in software has no portamento; and
the command to release a sample does nothing. Of 55 songs on four channels, 50
agree on every tick of 45 seconds, three differ on one or two ticks, and two
begin with a silence that UADE gives up on. Channels mixed in software write no
periods of their own, and are compared by their spectrum alone, in 23 songs. A
pair of them has one volume, which either channel sets. It is mixed at the pitch
of its higher note, and each tick takes a whole number of words of the lower
note's sample, never fewer than are due, so that the lower note is up to about a
hundredth sharp; piste has it so too (441 Hz in both for a chord in one song,
where it was 436).

All 23 OctaMED songs on four channels (eight each of MMD0 and MMD2, seven of
MMD1) agree on every tick, 140,000 of them. For that its vibrato had to read its
own wave, which is deeper than ProTracker's can be; a volume past 64 to do
nothing; a track's volume to come to a whole number; and a finetuned note to
reach a period of 112.

What the rest found:

- ticks. Each of these formats now lasts what its player sets the Amiga to,
  where they were whole frames of a rounded tempo;
- OctaMED's hold and decay, which its player counts itself, and command `08`.
  Read again in the player's source: a note is held on into the row that comes
  next, jump or no jump; one started over is held for longer by the ticks gone
  by, or as if new if its time was up; and synthetic instruments go by the same
  count, so command `08` sets theirs too, the decay being where their level's
  script goes on. Four of 1,120 songs from Modland (MMD0 to MMD2) play otherwise
  for it: against UADE two go from 92.0% and 94.4% of ticks the same to 98.8%
  and 99.6%, one from 95.1% to 95.7%, and one stays at 98.0%;
- in its five to eight channel mode, instrument volumes are not read, and two
  channels have one volume;
- Ultimate Soundtracker 1.8 to 2.0 was told by its sample names having no disk
  names, where it always wrote them (libopenmpt has the test the same wrong way
  round, under a comment that has it right). In `1db121fd` effect 1 is thus an
  arpeggio, not a slide. In these versions tempo 120 is the timer's too, 121
  beats a minute.

- 127 where Soundtracker keeps its tempo is no tempo but ProTracker's empty
  restart position: 15-sample songs that had been through NoiseTracker or
  ProTracker played 2.9% fast, without their vibratos, glides and volume
  slides. In several of them a well-known sample's loop start is half what the
  sample disks give, so it counts words, not bytes. Such songs, and those with
  tempo 120 but NoiseTracker's vibratos (`482`) or its volume slides both ways
  (`A10`, `A01`), are now loaded as ProTracker's. Of 1,957 songs on Modland, 30
  play otherwise in their first half minute; of 29 long enough to compare, the
  25 that UADE does not take for Ultimate Soundtracker's come closer to it, 15
  of them from under 0.8 to over 0.95.

Where the two still differ, and piste is left as it is:

- in Soundtracker's songs an arpeggio's last note sounds on until the next row
  with a note or an effect. UADE goes back to the base note on the next row, as
  later trackers did; none of the five Soundtracker routines at hand (Ultimate
  Soundtracker's, D.O.C.'s VI and IX, 2.2 and 2.4) writes a pitch there;
- UADE plays StarTrekker's synthetic instruments with Audio Sculpture's
  routine. Its levels differ, it starts `426f418a` past an `F00`, and it breaks
  down 19 seconds into `kingkeldon`, which lasts 98;
- in SoundTracker 2.6's songs rows may swing between two speeds, such as 3 and
  4 ticks. UADE plays even rows at a near tempo instead (143 for that), and so
  drifts by 0.1% in `29f922ca`;
- it runs Ultimate Soundtracker 1.0 to 1.21 songs off the timer at 121 beats
  a minute, where they were played on the screen's 50 Hz. At its tempo, the
  three songs tried are the same throughout;
- it never reads a 15-sample song's tempo unless it takes it for Ultimate
  Soundtracker's, which it guesses from the effects. D.O.C. SoundTracker IX
  read it too, and songs with a disk's name on every sample and a tempo such as
  106 or 145 are played at it here;
- Oktalyzer's and OctaMED's 5-8 channel ticks differ by 0.01% and 0.15%, the
  latter because UADE mixes at the higher of the player's two rates.

### Digi Booster

Digi Booster 1.x mixes its eight channels in pairs onto Paula's four, so Paula
does not show what each is asked to play. Its replay routine keeps that in
memory: UADE was made to write it down, each channel's period, volume, sample
and place in it, on every tick. The rules are from the routine's code and its
author's source (Tomasz Piasta's, for version 1.6), and hold for the tracker
too: in Digi Booster 1.7 the code from a note's finetune to its last effect is
the same, instruction for instruction.

Of 40 songs from Modland, three minutes of each, 178 of 1,929,340
channel-ticks differ from piste's, where all but 1% did. 170 of them are one
vibrato, a step out since a note before it ended a few ticks later. What was
wrong (`player/digibooster.rs` has it all):

- a sample is tuned by one less than the finetune it names, so nearly every
  song was an eighth of a semitone sharp; and a finetune is a whole byte;
- vibrato is ProTracker's sine, not a wave of its own. That wave was
  libopenmpt's and libxmp's, which agreed on it;
- `7xx` and `EDx` do nothing, and `E50` and `E51` switch a channel off and on;
- slides run on a row's first tick and rest on its last, an arpeggio starts on
  a note the speed decides, and what it leaves stays;
- `9xx` without a note goes on from where the sample is;
- a pattern delay is counted in ticks, at the speed before its row changes it;
- unpacked patterns hold the first channel of each pair, then the second of
  each.

Heard as a whole, the spectra of ten songs are 0.883 alike to UADE's,
from 0.830, every song closer.

What remains:

- its mixer takes 1 to 3% more of a sample on each tick than it plays, and
  skips what is left over when a note starts in the pair. Long samples thus end
  that much sooner; in piste they last as long as they should;
- the "robot" effect, `8xx`, which none of the 40 songs has;
- `E1x` and `E2x` on a silent channel, which have the tracker play whatever
  is at the bottom of memory. In piste it stays silent.

### OctaMED on five to eight channels

This mode mixes in software as well, and its player is another one,
`pro8player.a`, by OctaMED's author. UADE was made to write down each track's
period, and the volume of the Paula channel it shares, on every tick. Of 30
songs from Modland, a minute and a half of each, 510,511 of 513,549
track-ticks agree. Pitches mostly did already. What was wrong:

- volumes. Each is written straight to the shared channel, where the last one
  stands: instrument numbers first, then commands, then slides. A slide starts
  from the 64 an instrument number gives, and keeps nothing of what it comes
  to, so it is one volume all row long. `18` is not heard, but a slide after it
  starts from nothing;
- tremolo does nothing, held notes stop without decay, and tracks past the
  eighth are not read;
- a track whose partner has a Paula channel to itself is silent.

Track volumes and the song's own do nothing in this mode, though songs can hold
them (two of the 30 do). That is OctaMED's way as well as its player's: the
manual of 2.00 says that they are ignored, 4.00 has the same player library,
byte for byte, and in 5.04's code only the four-channel player reads them. There
the other one gives the shared channel 64 for an instrument number and what a
`0C` command says as it stands. The notes to version 6 offer a volume for each
channel as new.

On any number of channels:

- a note that its instrument's transpose takes below the lowest comes up by
  octaves, and as the target of a glide is left out;
- `FF4` and `FF5` play the note a third and two thirds of the way through the
  row. They did nothing.

What remains:

- notes far above the highest there is a period for: one song reads on from the period table into
  the next finetune's (11 cents off), and one with a sample for each octave,
  far transposed, plays an octave low.

### OctaMED songs mixed in software

MMD2 and MMD3 songs may ask OctaMED Soundstudio to mix them, on up to 64
tracks. Its author's player for them, `promixplayer.a`, was made to write down
each track's frequency and volume in UADE, for 60 songs and half a minute of
each: of some 354,000 track-ticks 25,000 agreed with piste, and now 332,700 do. As
sound, spectra are 0.89 alike to UADE's from 0.74, and 56 of 59 songs closer.
(`player/soundstudio.rs` has its pitches and its effects.)

- It counts in hertz, from an equal-tempered table that loses a few on the
  way, with finetunes added in hertz. Slides, glides and vibrato turn that into
  a period, move it, and turn it back.
- It takes the clock for an NTSC Amiga's wherever it runs, so on a PAL one, as
  UADE is, pitches are 16 cents lower and ticks 0.9% longer than they say.
- Its echo, on one side or crossing over, and its stereo separation were not
  played at all. More than half of the songs have the echo on.
- What it mixes for the left comes out on the right, and a song without its
  stereo flag is in mono.
- Commands `13` (a vibrato to one side), `21` and `22` (slides by a share of
  the frequency) and `2F` (echo and separation) did nothing. Nor, in any OctaMED
  song, did `FFE`, which stops it: 22 of the 60 end with one.

Where piste does not follow it, as the tracker cannot have done the same:

- it never stores a new tempo, and so plays on at the first one;
- it cuts command numbers to five bits on every tick but the first, and plays
  `20` to `22` as `00` to `02`, though it has code for them;
- it plays an instrument meant for a sound card a semitone high;
- it knows nothing of the finer volumes MED Soundstudio wrote on a PC, up to
  127, which piste halves.

What remains: a slide in a second command beside another is kept to a quarter
of its fineness; and on an Amiga with a floating-point unit the table would be
exact, up to three cents higher.

### MED before the modules

MED's own files, `MED\x02` (1.12), `MED\x03` (2.00) and `MED\x04` (2.10 to
3.2), are read into what MED later saved as MMD0 and played by the same code,
with the differences its players have: in 1.12 and 2.00 command `3` is the
vibrato MED 3 renumbered `5`; arpeggios run low digit, high digit, note; and
1.12 times a tick itself, at 625000 / tempo microseconds. The rules come from
MED's sources (the 1.12 and 2.00 players, 3.00's `modplayer.a`) and from the
MED 3.00 and 3.21 programs, disassembled.

UADE will not play these files. It was given them as MMD0 modules made from
them, to set against the originals in piste, period and volume on every tick
of the first 40 seconds: fifteen songs, two of them of MIDI notes alone. Its
player is OctaMED's, so arpeggios differ, and it cannot time MED 1.12's ticks,
which were checked against the source alone. With those two things set as
OctaMED has them, every period and volume agrees. The old vibrato is in none
of what was compared, and rests on the sources alone, as do some rarer
commands.

MMD files are harder to tell. OctaMED's replay routine has an arpeggio's high
digit first, then the low, then the note; MED 3.21, which saves MMD0 as well, has
the low digit first. An MMD0 song on four tracks with neither a name nor a text
is taken for MED's, and any other for OctaMED's. When OctaMED changed the order
is not known, so its earliest songs may be on the wrong side. UADE plays all of
them as OctaMED's.

### StarTrekker

StarTrekker 1.2 and 1.3 have synthetic instruments, which they save beside the
song in a file of their own: `song.mod` has a `song.mod.nt`. Each is one of four
waveforms with an envelope, a vibrato, and a pitch that falls steadily.

Version 1.3 was unpacked in a 68000 emulator, and its own routines run on 34 of
Modland's songs with such a file, for 6000 ticks (two minutes) each. On every
tick each channel's period, volume and waveform were compared with piste's: 32
songs are the same throughout, 437,000 ticks of synthetic sound among them. The
other two differ only where the sound chip is left on a word just past the end
of the song, silent in piste, which the emulator holds nothing real for. So are
libxmp's five test songs, but for the same word in one.

A replay routine for such songs that is passed around differs from the program:

- it starts a synthetic note over where the program glides to it, and the
  program glides to the note as written, whatever octave the sound is in. None
  of the 34 songs does this;
- it mirrors half a sine for the vibrato. The program's whole one has 64 at
  150 degrees where it has 63 at 30.

The program also writes a channel's pitch again on a glide with nowhere to go,
which NoiseTracker does not. And in 1.3 `Exy` no longer switches the filter: it
runs a macro the user has loaded, which songs do not hold.

What remains:

- noise is made anew on each tick from where the screen's beam happens to be, so
  piste's is as noisy but not the same;
- songs with eight channels play without these instruments, and none on Modland
  has a second file. Songs whose second file is missing play without them too:
  `01aa3f69` is silent for that in UADE as well;
- 1.2 was read only in part: its synthesiser is the same code as 1.3's, but its
  songs were run in 1.3.

### MultiTracker

MultiTracker 1.01b was played on both cards it had drivers for, with songs
from Modland and small ones that each repeat one effect, and its code read to
find out why. Before piste had its rules, the same recordings averaged 0.435
for a Sound Blaster and 0.166 for an Ultrasound; now they average 0.939 and
0.887, and stay in step to the end. (With the last two rules for the Ultrasound
below, 26 songs average 0.953. The first second or two of a Sound
Blaster recording scores low in every song: it starts with a jump in level.)
Its own ways, all heard:

- Effects run fifty times a second at any tempo, starting with the row's first
  round, so slides go further than ProTracker's. A row is a whole number of
  rounds after `F01` to `F1F`, which also takes the tempo back to its usual;
  after `F20` and up it is a time of its own, and a row may start between two
  rounds.
- `E1x` and `E2x` slide by the whole argument, so by 16 or 32 more than the
  digit says. `E5x` changes the instrument for good. Vibrato is half as deep as
  ProTracker's and tremolo a quarter, and the two share a place in the wave.
  Volumes over 64 are ignored. `Dxx` is in hexadecimal.
- An instrument with no note starts its sample again, and `9xx` works on any
  row. An instrument the song lacks is silent, and a pattern it lacks is empty.
- An Ultrasound has slightly slower rounds and coarser pitches, a logarithmic
  volume curve, and plays samples past their first 65,535 frames.
- A sample longer than 65,535 frames is one only an Ultrasound plays to its end,
  and marks a song as made on one. piste forgot this once it had the song laid
  out, unless something else told it: one song went from 0.114 to 0.960.
- On an Ultrasound a row's notes start one after another, 41 millionths of a
  second apart. A sound on two channels at once is coloured by that. Measured
  from four channels playing one sound, two on each side, at three speeds of
  PC: 52, 41 and 35, so that 29 are the card's and the rest the PC's. A 486 at
  66 MHz would be nearer 50; the recordings are of a faster one.
- There, a new tempo is heard after two of its row's sixteen parts: the card has
  taken up the old one again before the program writes the new. A song that
  goes up by one on each row was 12 ms out before.

The file does not say which card its author had. piste takes it to be an
Ultrasound if a channel is moved with `E8x` or sits anywhere but the usual
two sides, or if a sample is longer than a Sound Blaster could play, since
only there are those heard. Nor does it say which version saved it: 1.00b and
1.01b write the same number. Both programs' code was compared in part and
only one difference seen, in when `EDx` is looked at.

On an Ultrasound a sample that has run out leaves a step in the output until the
channel's next note, as in UltraTracker below, but not at its own last value:
MultiTracker lets the voice end one byte late, on the first of the sample after
it in the card's memory. In songs with samples that start away from zero these
are the loudest thing piste had wrong. Six where it matters most were recorded
again: they went from a mean of 0.905 to 0.978, and one from 0.701 to 0.983.
After the last sample is whatever the card's memory had before, which piste
takes for nothing. All 68 songs tried on the card were recorded again: the mean
went from 0.954 to 0.965, and none is worse.

Two of the 68 songs score lower than the rest, 0.829 and 0.869, and that is the
emulator's doing. DOSBox-X works out the card's output two frames at a time,
so a note starts up to two of them early or late, a tenth of a millisecond. One
song is of short bright clicks, each of which matches by itself at 0.94 to 1.00
where it is; the other has four channels play one sound at once, and what comes
of that hangs on single frames.

What remains:

- on an Ultrasound, where in a row its first round of effects falls. It
  depends on how fast the PC answered an interrupt, and can move a slide by one
  round;
- how far apart a real Ultrasound put the sides.

### The Sound Blaster's eight bits

Scream Tracker 2 and 3, MultiTracker and Composer 669 mixed in the eight bits
an early Sound Blaster took. `Player::set_eight_bit` (on in traqueur, off by
default in piste) does so with their own arithmetic: a table for each volume,
a sum for each side, and what brings that down to a byte. Scream Tracker 3's is
from st3play; the others' was read from Scream Tracker 2.3, MultiTracker 1.01b
and Composer 669 1.3. How it compares, in short windows each lined up by itself:

| Tracker | Against | Bytes the same in full | in eight bits |
| --- | --- | --- | --- |
| Scream Tracker 3 | st3play, three songs | 2% to 11% | 46% to 96% |
| Composer 669 | a model using the program's own table, one song | 0% | 57% |

Where they part, a voice is a fraction of a sample earlier or later; where all
the voices line up, every byte agrees. Four more Scream Tracker songs could not
be lined up this way, with or without the eight bits. One MultiTracker song was
compared with a recording: in its quiet moments piste was 7 to 12 dB short of
treble above 3 kHz, and is now 1 to 6.

Scream Tracker 2's was long unconfirmed: recordings came out the same either way.
They had been of the PC's own speaker, which 2.3 plays through until its setup is
told otherwise. On a Sound Blaster a tone at 14 volumes from 1 to 64 has the
level piste gives it at every one, to 0.02 of a byte's step, where 16 bits have
the quietest at 0.30 and not 0.50. All 24 songs recorded there are closer with
the eight bits, over all and above 4 kHz.

Composer 669's table is lower the quieter the voice, which pushes its whole side
down a little: a fault of the program's, and kept.

### Scream Tracker 2

Scream Tracker 2.3 was played the same way, at first through the PC's speaker by
mistake: 20 songs from Modland, on which the mean went from 0.416 to 0.939. Then 24
on a Sound Blaster, which it gives 15,909 samples a second as well: 0.988 to
0.998, but for one of 0.962, whose 365 KB of samples were too much for a PC of
640 KB, so that some were missing. The program is packed, so its code was read
in memory, beside 2.21's and 2.24's. What it does, all heard:

- A slide with `E` or `F` lasts only while its rows do. On the second tick of
  the next row with neither, the pitch goes back to the note's. A `G` that is
  broken off jumps to its note.
- An arpeggio plays the lower digit's note before the upper's, and where one
  would be a B it finds the word after its table: a note near 600 Hz. That is
  a fault, but it is in songs people made with it (Modland has several).
- `G` and `H` with no value use the last; `K` slides the volume and has no
  vibrato. Tremor starts with its silence.
- An instrument with no note starts its sample over. After a cut, a note
  needs an instrument to be heard. `C` always goes to the top of a pattern.
- A tempo takes effect from the row's second tick, and a loop starts again
  exactly at its start.

The file does not say whether 2.2 or 2.3 saved it: both write 2.21. piste
plays them all as 2.3, the last. By their code, 2.21 and 2.24 differ in a
tick (2% shorter), vibrato (twice as deep), slides (they last), and values of
0 (nothing), and 2.21 has no arpeggio. This has only been read. Older files,
from versions before 2.2, play as they did before and have not been compared.

What remains:

- 2.3 has another fault, heard and left out: a note cut on channel 3 starts
  channel 2's sample again. None of 60 songs has a cut, and 2.2 does not do it;
- the rate it mixed at, which depended on its owner's settings. piste takes
  what 2.3 starts with.

### X-Tracker

X-Tracker 1.03 was played on an Ultrasound, the card its manual advises, over
the first minute of 23 songs from Modland. The mean correlation is 0.976, and
only one song is below 0.945. That one, at 0.837, is full of fast hi-hats: two
recordings of X-Tracker itself, made at different processor speeds, agree on it
no better (0.804). Small songs with one effect to a row were recorded as well,
and the program's code read. Heard:

- A song has a row rate, in quarters of a row a second, and no ticks as such.
  An effect goes its whole way in a row at any speed, in as many steps as there
  is time for: 64 for the slowest songs, one for the fastest.
- A track has three effects at once, on its instrument, its note and its
  volume, and a row has one more. A 0 in any column is nothing written there.
- Pitch goes in sixteenths of a semitone, and in the card's own steps. The
  more tracks the largest pattern has, the lower the rate the card plays at.
- Tracks are at the right and the left by turns. A sample starts and stops on
  a short ramp, and one that is let go stands still while it fades.
- A sample can be turned around, let out of its loop, or started from further
  in. Turned around before its loop, it comes in again at the loop's end.
- The tracks of a row start one after another, as the program tells the card
  of each: 60 millionths of a second for a note, and 34 more if another was
  sounding. (Eight notes at once were heard 58 apart on average, and 85 where
  others were sounding, though the emulator only places them to within 68.)
  Without this, and with the card's rate rounded, the same songs averaged
  0.935.

Only read, not heard apart from the rest: X-Tracker smooths the seam of each
loop, in 8-bit samples.

What remains:

- those starting times rest on how long the emulator takes over a word to the
  card, a millionth of a second. A real PC's bus was about as slow, but this
  was not measured;
- the emulator's card is not quite a real one in volume and panning. piste
  keeps to the card's own curves, as for Scream Tracker 3; with the emulator's
  instead, the mean is 0.979;
- 16-bit samples, which 1.03 cannot play. They are read as the format's
  description has them;
- files from before version 5 of the format, read by the description alone:
  of 90 taken from Modland none was older. Nor was the Sound Blaster driver
  tried;
- samples kept in a library beside the song are silent, with a warning.

### PolyTracker

PolyTracker 2.03, which saved all 101 of Modland's songs, plays on a Gravis
Ultrasound only. Its player was read in full from memory, and 26 songs picked
at random were recorded from their start for 48 seconds, with four small ones
that go through its rarer effects. (One of the 26 is left out: it has 3 MB of
samples, and the card held 1.) The mean went from 0.413 to 0.677, and stayed
there, it seemed by chance: the ticks start on the PC's timer, 150 times a
second. But that was the emulator, which ended volume ramps only on the next
thousandth of a second. Recorded again with its mixing sample-accurate, the
songs average 0.960, and show three things that had been hidden:

- where the first tick falls is not chance: the count starts anew with the
  song, and the first tick is played with one step of the timer already in it.
  All nine songs tried, but for two that hardly mind, fit best there;
- to start a note takes its ramp, a frame of the card's more, and 30 millionths
  of a second;
- a voice that goes on changes its pitch when its channel's turn comes, after
  the notes started before it. An arpeggio on a short loop goes out of step
  otherwise: that song went from 0.838 to 0.926.

The small songs were not recorded again. They averaged 0.96 to 0.99, from 0.36
to 0.66.

Heard in the small songs, as well as read:

- A tick lasts a whole number of 150ths of a second, so at most tempos they
  are uneven.
- `E5x`, and the note slides `13` to `16`, play a semitone higher than asked.
- `Exx` and `Fxx` share a memory, and the three volume slides another. Vibrato
  moves on the first tick too, and its place in the wave is never reset.
- `11` changes the volume in even steps where Scream Tracker's doubles.
- `EDx` starts its note a tick earlier than elsewhere, so 0 and 1 are no delay.
- `ECx` only takes the volume to 0: a volume on the next row brings the sound
  back, and many songs gate their chords that way. piste ended the note.
- A change of main volume reaches the channels before it only when they next
  change their own.
- `17` starts a sample backwards on every tick. An empty sample leaves the last
  one sounding.
- `Dxx` is in hexadecimal, and does nothing on a pattern's last row. All
  channels share one loop, which from the last row goes to the next pattern. A
  break past row 63 plays one empty row.
- To start a note it first ramps the channel's last one down, and waits for
  that. So the more notes start at once, the later the last of them.
- A ping-pong loop plays its last frame twice as it turns, like its first:
  Impulse Tracker's, which piste had lent it, turn a frame sooner. Over a long
  note that is heard as pitch. Two songs that lean on such loops went from 0.914
  and 0.920 to 0.990 and 0.975.

Read, but not picked out in a recording: offsets count bytes in 16-bit samples
too.

What remains:

- sounds a card with less memory would have had to leave out.

### Composer 669

Composer 669 1.3 was played on a Sound Blaster Pro, with 26 of Modland's 172
songs picked at random, each for its first 46 seconds, and a small one made
to try its effects at their edges. (It
runs only from plain DOS with Num Lock on.) It goes into protected mode, so its
code was read from memory while it played. The mean went from 0.464 to 0.982,
and the small song from 0.450 to 0.982. What it does, read from
that code, which the recordings bear out:

- A tick is two buffers of 350 frames, 32.2 ms, and every effect moves on every
  tick, the row's first too. On a plain Sound Blaster it is the same.
- A pitch is how far two frames go through the sample, in 256ths, so 42.5 Hz
  to a step. Slides go by odd numbers of them: 1, 3, 5. They last until the
  channel's next note or effect; a volume does not end them.
- A slide to a note stops there, unless it was already within one tick's slide:
  then it goes on past. The cell's instrument is ignored.
- `d` raises a note until the next effect, which takes that back first.
- A vibrato goes to one side of the note only and back, on alternate ticks:
  down, or up after an odd number of vibrato ticks on that channel.
- The volumes are even, and the channels all the way to the sides. The program's
  manual has the odd ones on the left; DOSBox-X has them on the right, and piste
  follows the manual.
- A loop starts again exactly at its start, which puts short ones out of tune,
  and one that ends past its sample is no loop.

What remains:

- two of the above that no test singled out: the instrument ignored in a slide
  to a note, and the vibrato that goes up;
- its mixing, in eight bits and with no smoothing. The lowest score is a quiet
  song of short loops; with that mixing copied it goes from 0.863 to 0.950;
- a pitch taken below nothing, which plays backwards into whatever sample is
  before it in memory. By the code's rules 12 of the 172 songs do it, most for
  a few seconds. piste stands still.

### UNIS 669

UNIS 669 1.10 is another program, for the Ultrasound, with effects of its own.
Its player was read from its code, and played on DOSBox-X's Ultrasound: the two
songs known to be from it, for 87 seconds each, and two small ones made to try
each note, volume and effect. The means went from 0.14 and 0.27 to 0.938 and
0.907. (In the small ones, pitches were compared a row at a time.) The emulator has
to be set to sample-accurate mixing: otherwise it moves the card's volume ramps
once a millisecond, and the program, which waits for them, plays too slowly.

- A tick is 10.56 ms by the card's timer, and a table gives the ticks to a row
  for each tempo, from 1 to 48.
- Pitches are in units of 1/46 of a step of the card's, about 0.94 Hz. Slides go
  by 14 on every tick, slides to a note by 56, and a vibrato follows a wave of 13
  steps. Effects last until a note or another effect.
- A slide to a note starts the sample again, at the old pitch.
- `h` starts a note again five times, and `g` moves it a step of 16 to a side.
- The timer's calls are lost while it waits for the card. In one song three rows
  wait for 99.6% of a tick: recorded on emulated PCs of five speeds, these and no
  others lost a tick or did not, 9 times in 15. piste counts a little time for the
  rest of the program's work, so they do. In a recording where all three did it
  keeps step throughout, at 0.96. The other song has 0.968, and 0.983 below 2 kHz.
- A note waits for its voice to fade out and for the volume to come back, so
  notes on a row start one after another. The timer's calls meanwhile are lost,
  which makes rows with many notes longer.
- The first and last 32 bytes of a sample are not heard, a loop is 64 bytes
  shorter than it says, and samples under 64 bytes do not play.
- One that runs out leaves its last value in the output, as in UltraTracker
  below. Over the songs' first 46 seconds, recorded again, this took them from
  0.944 and 0.946 to 0.962 and 0.967.

What remains: in 87 seconds one of the songs comes to be a tick out once, on a
row where the wait is as long as a tick to within a few of the card's frames.

### DigiTrakker

DigiTrakker 3.2 was played on an Ultrasound, the only card its versions before
3.0 knew. All 61 of Modland's songs were recorded for about 50 seconds from
their start. Five are left out because nothing was heard: they have
994 KB of samples or more, and the card held 1 MB. Three more come from
version 2.3, and are compared with that instead. For the other 53 the mean went
from 0.560 to 0.905.

As with PolyTracker, ticks start on the PC's timer, here 500 times a second, and
where the first falls is chance. piste takes the middle. Given the start that
suits each recording best, out of 13 tried, the mean is 0.973 and the lowest
0.901.

The program's player and loader were read in full from memory. Four small songs
that go through its effects, 86 seconds in all, were recorded too. Heard in
those, unless it says otherwise:

- Both of a cell's effects act. (piste kept one, and dropped the other.) Each
  column has effects of its own, with memories of their own.
- Each sample of an instrument has its own envelopes, fade and vibrato. A
  key-off starts the fade on the same tick. An instrument the song lacks turns
  the volume off.
- Periods are the same for every sample, and the card's own steps follow. The
  more channels a song has, the lower the rate the card plays at.
- An arpeggio goes base, high, low. Vibrato and tremolo move on the first tick
  too, and their place in the wave is never reset.
- `EFx` starts the sample again even without a note. `ECx` only takes the volume
  to 0, and comes by the row's last tick at the latest.
- In a delayed row (`EEx`) slides are played again each time.
- `E6x` without a start goes to the top of its pattern. `B00` goes to where the
  song starts over, and a jump past the end is none.
- A tempo of 0 stops the song. Some end that way, or with a tempo of 1: piste
  used to play on at 32. (Read.)
- A loop to a sample's very end leaves its last value out. (Read.)
- Notes that start together wait until the card has been told of every channel:
  40 millionths of a second for each note, and 7 to 11 for each channel without
  one. This is counted from the code, at a millionth for each word, as for
  X-Tracker. With it, the densest song went from 0.70 to 0.88 in a passage where
  the timer's start made no difference. A note that goes on changes its pitch in
  the same turn, so arpeggios on short loops stay in step: of eight songs
  recorded again, one went from 0.924 to 0.946 for it, and none got worse.

One of the 53, `07e418f4`, scored 0.93 with passages far lower, and was gone
into. Four recordings of it in 3.2 and one in 3.1 match one another from 0.89 to
0.97, and piste 0.85 to 0.93; given the start of the timer that suits each of
the four in 3.2, 0.94 to 0.95. What is left is mostly three and a half seconds
of bright percussion with nothing beside it, where two recordings with the same
start fall to 0.62 as well. Below 2 kHz piste has 0.99 there, and is never more
than three frames off: the emulator makes the card's sound two frames at a time.

Version 2.3 plays only whole ticks a second: 146 beats a minute are 58, not
58.4. Files say whether they are from before 2.99, and those get this. In 2.3
itself its three songs score 0.991, 0.738 and 0.590, from 0.457, 0.186 and 0.147,
and 0.991, 0.926 and 0.769 with their best start. The last two are the same
song, whose fast arpeggios on very short loops part at the least difference.
Version 2.2 has the same rule in its code, but would not start in the emulator.
Its two songs were compared with 3.2 only.

Its ping-pong loops turn as PolyTracker's do, not as Impulse Tracker's: a song
with many went from 0.972 to 0.996. (piste has Imago Orpheus and the other
formats that play by Impulse Tracker's rules do the same, which no recording
has shown yet.)

What remains:

- versions 2.99 to 3.2 write the same files, and all get 3.2's rules. By its
  notes, 3.1 changed `EDx` without a note, `EEx` beside other effects and the
  timer. These earlier versions were not run;
- `E8x` can also make a plain loop turn back on itself, or the reverse. piste
  only takes samples out of their loops, and back. None of the 61 songs needs
  more;
- an envelope number past the last one, likewise in none of them;
- the Sound Blaster, which 3.0 added, was not compared;
- the emulator pans twice as far as the card's manual says, as noted above.

### UltraTracker

UltraTracker plays on a Gravis Ultrasound only, and each file says which
version of the format it is. Of Modland's 91 songs, 44 are of version 4, which
UltraTracker 1.6 and 1.61 save, and 33 of version 3, which 1.5 saves; 12 are of
version 1 and two of version 2, from programs that were not found. 1.5, 1.6 and
1.61 were each read from memory. The players of 1.6 and 1.61 are the same,
instruction for instruction; 1.5's is another. The same version 3 song scores
0.98 against 1.5 and 0.54 against 1.6, so piste plays version 4 as 1.6 does
and the rest as 1.5 does.

Twenty-seven songs were recorded for 46 seconds, 14 of version 4 in 1.61 and
the rest (two of version 1, 11 of version 3) in 1.5, and a small one of 63
cases that goes through every effect, in both. The recordings were made with
DOSBox-X's mixing set to be sample-accurate: earlier ones, where a volume ramp
ended only on the next thousandth of a second, put piste at 0.838 for version 4
for want of it. Now the mean is 0.945 for version 4 and 0.957 for the others.
In the small song nearly every fiftieth of a second matches by itself.

A sample that runs out leaves its last value in the output, at the voice's
volume, until the channel's next note. That is the card's doing: "all voices are
being summed in to the final output, even if they are not running", says
Gravis's own manual, and a program has to turn a voice down to be rid of it.
UltraTracker, PolyTracker, DigiTrakker and UNIS 669 do not, so samples that end away from
zero leave steps, which are heard as thumps. In the five UltraTracker songs
recorded where it matters most, what is slower than 30 Hz now matches the
recording at 0.93 to 0.99, from 0.12 to 0.69 without it, and one went from 0.859
to 0.945 as a whole. In the DigiTrakker song it went from 0.59 to 0.94, and in
two of PolyTracker's from 0.84 and 0.95 to 0.93 and 0.99. X-Tracker and
Farandole Composer do turn theirs down: recordings of them have no such steps. (A card's output lets a steady level fade away. piste keeps it, as the
listener's own sound card does the same.)

Heard in the small song, as well as read. In both versions:

- The card's volumes are logarithmic. A new one is meant to be there at once,
  but a sixteenth of the last is added to where its ramp begins, which for a
  loud one comes round to nothing: those come in over about 5 ms.
- A note's finetune is in hertz, whatever its pitch.
- `9xx` counts 1,024 frames of a sample, or as many bytes of a 16-bit one if it
  loops.
- `5xx` plays a sample backwards, or without its loop, and `5xC` lets it out of
  its loop.

In both, a row's notes start one after another, 45 millionths of a second
apart, each once the program has seen to the ones before. Measured channel by
channel, as MultiTracker's were. Of ten songs recorded again, nine come closer
for it and one, which hardly has two notes at once, stays as it was: one goes
from 0.915 to 0.996, and the two that had stood out, from 0.895 to 0.956 and from
0.861 to 0.914. The latter pans its notes hard to the sides, and with the
emulator's balance (below) comes to 0.922.

In 1.5 a tempo, or a speed of 0, starts the timer afresh when the program comes
to it. By then it has drawn the row and waited for the last note of each channel
so far to stop, so the row is that much longer, and songs with a tempo in every
pattern drifted by 9 ms in 46 seconds without it. The drawing takes 0.75 ms,
found from the recordings, on the fast PC the emulator was set to; a slower one
would take longer. This took the 13 songs from 0.933 to 0.957, and one from 0.80
to 0.95.

And where they differ:

| | 1.5 | 1.6 and 1.61 |
|---|---|---|
| A tick | the PC's timer, a whole number of times a second | the card's, in steps of 0.32 ms |
| A new tempo | at once, starting the timer afresh | a tick later |
| Pitches | whole periods | eight times finer, from a table for each sample |
| Slides without a number | nothing | the last, up and down sharing it |
| Fine slides and volumes | the first tick | the second |
| Arpeggio | from the second tick, and the note stays where it ends | from the first, and it goes back |
| Tremolo, and delayed rows (`E8x`) | none | |
| `5x2` with a loop | once through, backwards | goes round backwards |

What remains:

- how long the program took on the machine a song was made on. piste takes a
  fast PC's time to draw a row in 1.5 and to start a note, and nothing for the
  rest of its work;
- versions 1 and 2. Version 1's volumes are on another scale, and 1.5 has the
  table to convert them; that 1.5's rules are otherwise those of the programs
  that saved them is assumed;
- the emulator's balance, which takes twice as much off the far side as the
  card's is said to. piste keeps to the latter, as for Scream Tracker 3;
- two things read but not copied: a break past row 63 plays what lies after the
  pattern, and `E90` before any other number stops the program.

### Farandole Composer

Farandole Composer plays on a Gravis Ultrasound only. Its files do not say
which version saved them: all 37 of Modland's have the same number in the
header, and every version writes it. Two use effects that came with 0.94 and
0.95; the rest could be from any. 1.00, a rewrite, was read from memory and is
the one piste follows.

All 37 were recorded in it for 46 seconds, and a small song of 71 cases that
goes through every effect. The program waits for one volume ramp to end before
it tells the card of the next, so the notes of a row come in one after another,
and rows with many are late for the timer's next call. The first recordings
could not show when: DOSBox-X ended a ramp only on the next thousandth of a
second, and the mean was 0.560. With its mixing set to be sample-accurate the
same piste came to 0.825 (34 of the songs), and with two things those
recordings showed, to 0.923 (all 37), 30 songs at 0.9 or more:

- a ramp is over a whole frame of the card's after the one it gets there in;
- the program takes a while over a row before its first note, about 270,000
  instructions: 0.9 ms on the fast PC the emulator was set to, and 10 ms when
  one song was recorded at the speed of a 486. It decides whether a crowded row
  runs past one call of the timer or two. piste takes 0.9 ms, which is less than
  most musicians' machines would have.

The lowest, 2862bbfb, has a tempo effect on every row, and each starts the timer
afresh once the program gets to it, so the least difference adds up.

The small song was played in 0.96 and 0.94 as well, and the same rules hold for
both, down to the notes that are out of tune, but for three things none of the
37 songs shows: 0.94 lacks the effects that came later; in 0.96 a `Cx` without
a note silences the channel; and in 0.94 a note repeated faster than its row
has room for goes on sounding. 0.92 and 0.93 were not played.

Read, and heard in the small song:

- The timer is called four times a row, for 128 divided by the tempo, plus the
  fine tempo. It counts to 65,535 at most, so slower tempos have the count
  halved and a call or more added, and are not in proportion. `04` puts that
  right and `05` puts it back.
- Notes come from a table that is not quite in tune.
- A note without a volume is silent, and the volume column sets the level.
- `1x` and `2x` are heard a call after the row starts, `Bx` stays until the
  next, and `5x` sets the depth of every channel's vibrato.
- A slide to a louder volume, when it ends, also ends a slide to a note.

Read only:

- A pattern ends with the row after the one its header names. One the file
  lacks is 64 blank rows, which five songs end with.
- A sample loops if its loop ends at 5 or later, whatever its flag says. No
  song has the two disagree.
- `03` stops the note.

What remains:

- how long the program took on the machine a song was made on, which its file
  does not say;
- the emulator's balance, as for UltraTracker;
- two things read but not copied: a blank pattern whose length is not 64
  comes back as 64 rows, and one whose header names row 255 never ends.

### Imago Orpheus

Imago Orpheus 1.00, the only version its authors let out, was run in DOSBox-X
with a Sound Blaster 16 at 44,100 Hz, and its player read from the program. It
has two effects to a cell and rules of its own for nearly everything, so its
songs have their own player. Nine are known, all at Modland and all by one
author; each was recorded for a minute and more, as were three small songs that
go through every effect, and through jumps, breaks and loops.

By the rules of its Sound Blaster mixer piste comes to between 0.964 and 0.995,
0.987 on average, where it had 0.758 (0.558 to 0.869). In the small songs, but
for slides past where its arithmetic wraps, what is left is the grain of eight
bits.

That is not quite what piste plays for all of them. The mixer has no filter,
plays 16-bit samples as noise and ping-pong loops as plain ones; the manual
recommends an AWE32, which has all three, and which DOSBox-X does not imitate.
Five songs need it, and play by what the program tells that card. Held against
the Sound Blaster all the same, those still come closer than before:

| Song | Before | Now | By the mixer's rules |
|---|---|---|---|
| 12444b54, Arthur | 0.869 | 0.988 | the same |
| 2f660ad0, Wormhole | 0.645 | 0.995 | the same |
| 9eacf283, Chronologie | 0.755 | 0.990 | the same |
| c5585866, Fortified 2 | 0.814 | 0.993 | the same |
| 3a006045, Behind the Mountains | 0.864 | 0.949 | 0.987 |
| 64415c6c, Astaris | 0.808 | 0.943 | 0.989 |
| 8404c71e, Space Music | 0.569 | 0.770 | 0.964 |
| d11f62ba, Astaris in 16 bits | 0.821 | 0.940 | 0.988 |
| d7b2b278, Spheric Modulations | 0.793 | 0.880 | 0.994 |

The last three were recorded with their samples turned into eight bits and
their ping-pong loops written out, as the mixer can play nothing else. (Of
these the last column is from the first 28 seconds, the others from 68.) As they
are, they were played on a Gravis Ultrasound, where notes start a millisecond or
so apart and pitches are coarser, and score about 0.58, 0.59 and 0.73 with that
card's tempo and pitches put in, where they had 0.28, 0.26 and 0.32. A small
song of 16-bit and ping-pong samples matches there row by row, nearly all of
them above 0.95.

3a006045 was saved with every channel but the first turned off, and the program
plays it so. piste turns them on, as OpenMPT does, and so did the recording.

Read, and heard in the small songs:

- Each column of effects remembers one number for all of them.
- A vibrato moves as the row starts too, and a fine one is then as deep as the
  other.
- A volume between 1 and 64 loses one on its way to the mixer.
- A fade-out goes by the lower byte of its rate, and never slower than 256 a
  tick, an error that makes slow ones fast.
- An offset stays for the notes after it, until an instrument number, and one
  past the end comes back in by the loop's length.
- An arpeggio counts in Amiga periods in linear songs too, out of tune.
- A break past the end of the next pattern leaves that one out.
- The mixer starts a loop exactly at its start, which puts short ones out of
  tune.

One thing heard is left out: the mixer has the two sides the wrong way round,
except for a channel wholly on one of them. piste has them as the pan board
shows them, and as the Gravis Ultrasound plays them.

Read only: all that is the AWE32's, which is where its filter closes, how much
resonance a step is, its finer pitches and the timer that calls the player.

What remains:

- the AWE32's chorus and reverb, which all nine songs set for their channels;
- the filter's real response, which nothing here could be held against;
- periods slid past zero, which the mixer plays as noise of another kind.

### Future Composer

Future Composer's own 68000 replay routines (1.3 and 1.4) are run in the same
emulator, and the period, volume and sample of each voice compared with
piste's on every tick. Over the first 30,000 ticks of 51 songs, one from the
set at hand and 50 taken at random from Modland, all 5,054,875 voice-ticks
agree.

In one thing piste leaves the routines on purpose: 7 of 31 songs from 1.4 play
a sound past the end of their tables. The program itself (version 1.4,
Superions, 1990) leaves the empty sounds at the end of a table out when it
saves, and clears the tables before it loads, so to whoever wrote the song
that was an empty sound, all zeros. The routines play the bytes that follow
the table instead, which can be heard as a hiccup. A pattern past its table is
taken as empty in the same way. For the comparison the tables were filled out
with zeros for the routines too.

An empty sound is a rest. Every note switches its channel's DMA off, and only
a sound that starts a waveform (0xE2 or 0xE9) switches it on again; 0xE4 only
names the next one. Registers alone do not show this: the periods and volumes
agreed while piste went on with the last waveform. So the same 51 songs, 40
seconds of each, are also played through UADE, which emulates the whole
machine, and its four channels compared with piste's as sound: in none is a
channel heard for two ticks or more in one and silent in the other.

From 1.4 each voice ends its own pattern, so the four can stand on different
rows. The pattern view follows the first voice: its orders and rows are the
song's, and the other voices' notes are laid in at the row where they are
heard. Where a later pass of the song differs from the first, an end marker
closes the first pass, which is the song's length, and the others follow it to
loop within.

Not compared: how long the sound chip takes to start a waveform of the same
length as the last. Not known: what the original plays when a sample is empty,
or for a table entry of 1.3 that depends on where it was loaded.

### The Amiga's sound chip

Paula asks for its data a word (two samples) ahead. What has been asked for is
looked at once a scan line, and each channel has its own slot in the next line
at which its word is read. piste follows this for songs of up to four
channels, by the state machine and slots in WinUAE's source, which has this
where UADE, branched off long before, does not:

- a note is heard one or two scan lines (64 to 128 microseconds) after it is
  asked for, once its first two words are in;
- at periods under about 124 a word can come too late, and the last one is
  played again; no channel gets through more than two samples a line, which is
  as fast as period 113.5.

Nothing in 156 songs (33 MODs, 73 of other Amiga formats, 50 of Future
Composer's; a minute of each) sounds or falls silent for it but for a tick
or two at a time, where a sample ends or a waveform changes just after a tick, not just
before.

Not checked: WinUAE itself has not been run against it, only read. Not
followed: how long each replay routine keeps a channel switched off before a
note, about half a millisecond in ProTracker's, and the bytes a channel plays
on for in that time.

### ChibiTracker

ChibiTracker writes Impulse Tracker files and plays them its own way. Its
source was built without its interface, and its player's pitch, level, panning,
sample and position for each voice compared with piste's on every tick.

On the three songs of its making that were found (40,576, 24,457 and 858,382
voice-ticks) pitch, level and sample agree throughout. Positions in the sample
drift apart over held notes (434, 232 and 243,244 voice-ticks by more than
0.2%), probably from its coarser resampling steps, which piste does not copy;
the random panning of the third differs on 20.

Effects and instrument settings those songs do not use were compared on small
generated files, of a few thousand voice-ticks each. These agree throughout:
`Axx` to `Dxx`, `Hxy` to `Kxy`, `Mxx`, `Rxy`, `Txx` to `Xxx`, `Zxx`, `S1x` to
`S7x`, `S8x`, `SCx`, `SEx`, `SFx`, new note actions and duplicate checks, and
instrument panning, pitch-pan separation and filter. What differs:

- `Exx` pushed below hearing (piste goes on playing very low), `Sxx` offsets
  and `SAy` past the end of a sample, and an `SDx` delay as long as the row or
  longer, after which ChibiTracker leaves the channel stuck until another `SDx`;
- shorter delays, by a tick here and there;
- synthetic envelopes with loops, carry and switches together (panning by a
  step or two, a few dozen voice-ticks of level and pitch), and samples'
  automatic vibrato on 13 of 4,899;
- the rest is in how the two are read: a sample named beside a glide, voices
  its mixer has already stopped, and a panning slide on a channel that had a
  panning set before its first note.

Read from the source and not ported: its panning law (under 0.4% from piste's
with default settings), a volume-column glide with no instrument number whose
note changes sample, which way a ping-pong sample runs after an offset past its
end, and its reverb and chorus, which the three songs send nothing to.

## Before a change to the player goes in

- List the voices of every song it touches before and after (`examples/voices.rs`)
  and read where they part. "Agrees with the original routine" is not enough:
  a note that appears, or that leaps where it did not, needs a reason.
- A song that names something its file does not hold (an instrument, sample,
  pattern or sequence past the end of a table) is a case where the replay
  routine and the tracker may differ. What the tracker had there when the song
  was written is what counts, not the bytes that happen to follow.

## Against libopenmpt

Where no original player can be run, libopenmpt is the reference. Each
file is scored on waveform correlation; the table counts files at 0.95 or
more.

| Set | 0.95 or more |
|---|---|
| Core corpus, all formats | 197 / 246 |
| DigiBooster Pro | 81 / 88 (every real song) |
| OctaMED | 73 / 101 |
| DigiBooster 1 | 73 / 73, before it followed the tracker (see above) |

What the core corpus misses are:

- **25 MODs.** piste keeps ProTracker's own timing (see above), so these
  slowly drift out of step with libopenmpt.
- **XM, IT and S3M files** where piste follows the original players.

Most remaining misses in the other sets are libxmp's deliberately broken
loader tests.

### OctaMED, with libxmp deciding

For the three OctaMED files where piste and libopenmpt part ways, libxmp
was asked for a third opinion. libxmp is another independent player, not
the original. Both players were scored against libxmp on sixth-octave
spectra:

- **Agrees with piste:** mmd3-4ch_theme, by a wide margin (0.965 against
  0.835).
- **Neither:** the other two score alike (within 0.02) for both
  players.
- **Agrees with libopenmpt:** none.

### Other formats, with libxmp deciding

The same check was run on every file in 21 other formats where piste and
libopenmpt differ (below 0.95):

- **Agrees with piste:** 3 files.
- **Neither:** 48 files.
- **Agrees with libopenmpt:** 4 files.
  - Three are ProTracker 3.6 and 4.0 MODs saved with a `.ptm` ending.
    piste keeps the Amiga's timing for them, as it does for every
    four-channel Amiga MOD.
  - The fourth, a Scream Tracker 2 song, plays poorly against libxmp in
    both players.

One DigiBooster 1 song, where libxmp and libopenmpt agreed against
piste, led to two changes: only ProTracker's own MODs take ProTracker's
period table, and DigiBooster 1 got a vibrato wave of its own. The second was
wrong, as the tracker showed. That two players agree does not make them right:
one may have it from the other.

## Speed

On an Apple-silicon Mac, a release build renders the core corpus, up to
two minutes of each song, at these speeds:

| Format | Times real time |
|---|---|
| MOD | 1,300 |
| XM | 2,400 |
| IT | 1,300 to 1,450 (it varies from run to run) |
| S3M | 3,900 |

The slowest single song, a many-channel MOD, still renders at 520 times
real time.
