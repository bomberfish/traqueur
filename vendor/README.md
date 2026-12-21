# Vendored libopenmpt

`libopenmpt/` is libopenmpt 0.8.11, from the upstream release tarball

    https://lib.openmpt.org/files/libopenmpt/src/libopenmpt-0.8.11+release.makefile.tar.gz
    sha256 ae4066f3b1d2d1dd7989d6cefd94a01a3b4c4ef486a534e4bdb3a70eaad755ca

It is under the BSD 3-clause licence (`libopenmpt/LICENSE`); the bundled
fallback codecs under `libopenmpt/include/` carry their own.

## What is here

Only what the library itself needs: `common`, `soundlib`, `sounddsp`, `src`,
`libopenmpt`, `build/svn_version`, and `include/{miniz,minimp3,stb_vorbis}`.
The player (`openmpt123`), tests, examples, plugins for other players, and the
upstream build system are left out; `build.rs` at the root of the repository
compiles the sources directly with the `cc` crate, using the same source lists
as upstream's Makefile.

## What is changed

`channel-taps.patch` is the whole difference from upstream. It adds three C
functions:

    int32_t openmpt_module_tap_enable( openmpt_module * mod, size_t capacity );
    void    openmpt_module_tap_clear( openmpt_module * mod );
    size_t  openmpt_module_tap_read( openmpt_module * mod, int32_t channel, float * dst, size_t count );

While taps are enabled, the mixer records the mono signal that each pattern
channel adds to the mix (background channels spawned by new-note actions
count towards the channel that spawned them). traqueur draws its per-channel
oscilloscopes from that, which costs no extra memory and next to no CPU; the
alternative with a stock libopenmpt is to load one copy of the module per
channel.

The taps sit before global volume, stereo separation, reverb and plugins, and
do not include the AdLib (OPL) voices of S3M files, which are synthesised
outside the sample mixer.

## Updating

Unpack a newer release tarball, copy the directories listed above over
`libopenmpt/`, and apply the patch:

    patch -p1 -d vendor/libopenmpt < vendor/channel-taps.patch

`cargo run --example probe -- some.it` checks that the taps still add up to
the mix.
