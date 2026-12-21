# Licences of the `export` feature

piste itself is MIT. Its `export` feature (off by default) brings in the
encoder crates below. Each builds its C code from sources bundled in the crate
(none looks for system libraries or pkg-config), and the result is linked
statically into the program. What follows is a summary for whoever ships a
build with the feature on, not legal advice.

| Crate | Version | Licence | Bundled C library and its licence |
| --- | --- | --- | --- |
| `hound` | 3.5.1 | Apache-2.0 | (pure Rust) |
| `flacenc` | 0.5.1 | Apache-2.0 | (pure Rust) |
| `mp3lame-encoder`, `mp3lame-sys` | 0.3.0, 0.2.1 | LGPL-3.0 | LAME: LGPL-2.0 or later |
| `fdk-aac`, `fdk-aac-sys` | 0.8.0, 0.5.0 | MIT | Fraunhofer FDK AAC: its own licence, see below |
| `muxide` | 0.5.0 | MIT OR Apache-2.0 | (pure Rust) |
| `vorbis_rs`, `aotuv_lancer_vorbis_sys`, `ogg_next_sys` | 0.5.6, 0.1.6, 0.1.5 | BSD-3-Clause | libvorbis with the aoTuV and Lancer patches, libogg: BSD-3-Clause |
| `opus`, `opusic-sys` | 0.4.0, 0.7.9 | MIT/Apache-2.0, BSD-3-Clause | libopus: BSD-3-Clause |
| `ogg` | 0.9.2 | BSD-3-Clause | (pure Rust) |
| `lofty` | 0.26.0 | MIT OR Apache-2.0 | (pure Rust) |

Everything else they pull in is MIT, Apache-2.0, BSD, Zlib, Unlicense or
Unicode-3.0 licensed.

## What shipping a binary asks for

- **Permissive licences** (MIT, Apache-2.0, BSD-3-Clause): include each
  licence text and copyright notice with the binary, for example in an
  "about" or third-party notices file. Apache-2.0 also asks that any `NOTICE`
  file a crate carries be passed on.
- **LAME (LGPL)**: linking it statically into an MIT program is allowed, on
  condition that users can relink the program against a modified LAME. Since
  traqueur's whole source is public and builds with cargo, that is satisfied
  by pointing to the source (and to the LAME source in `mp3lame-sys`); a
  closed-source build would have to ship object files instead. The LGPL text
  must go with the binary. MP3's patents have expired.
- **Fraunhofer FDK AAC**: not an open-source licence in the OSI sense, and
  not GPL-compatible (which does not matter for an MIT program). Its terms:
  - redistribution in source and binary form is allowed without fees;
  - binary redistributions must include the complete licence text in their
    documentation, and must make the complete FDK AAC source (with any
    changes) available free of charge to recipients: the copy in
    `fdk-aac-sys` serves, if the binary points to it;
  - no copyright licence fees may be charged for the library;
  - modified versions must say so and be renamed "Third-Party Modified
    Version of the Fraunhofer FDK AAC Codec Library for Android";
  - Fraunhofer's name may not be used to promote the product;
  - **no patent licence is granted**: AAC encoding is covered by patents
    pooled by Via Licensing Alliance, and the licence says the library may
    only be used where appropriate patent licences exist. Most operating
    systems and devices carry AAC licences for their own encoders, but a
    program shipping its own encoder is not covered by them. Whoever
    distributes builds with AAC export should decide whether that needs a
    licence for them, or leave AAC out (the other five formats are
    patent-free) by building without the feature or putting AAC behind a
    feature of its own.
- **Opus, Vorbis, FLAC**: royalty-free; only the BSD and Apache notices
  above.
