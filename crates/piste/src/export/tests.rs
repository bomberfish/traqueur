use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::mp4::{AtomData, AtomIdent};
use lofty::tag::{ItemKey, Tag};

use super::*;
use crate::module::{Cell, Format, Loop, LoopKind, Module, Pattern, Sample};

/// Sixteen rows of a sine note at speed 6 and 125 beats per minute: 1.92
/// seconds.
const LENGTH: f64 = 1.92;

fn song() -> Arc<Song> {
    Song::new(module())
}

fn module() -> Module {
    let mut module = Module::new(Format::It);
    module.channels = 1;
    module.channel_settings = vec![Default::default()];
    module.title = "Export Test".into();
    module.message = "Line one\r\nLine two  \r\n".into();
    module.tracker = "Impulse Tracker 2.14".into();
    module.format_name = "Impulse Tracker IT".into();
    let sine: Vec<i16> = (0..64).map(|i| ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 20000.0) as i16).collect();
    module.samples.push(Sample {
        data: sine,
        loop_: Loop { kind: LoopKind::Forward, start: 0, end: 64 },
        c5_speed: 8363,
        volume: 64,
        global_volume: 64,
        ..Sample::default()
    });
    let mut cells = vec![Cell::default(); 16];
    cells[0] = Cell { note: 61, instrument: 1, ..Cell::default() };
    module.patterns.push(Pattern { rows: 16, cells });
    module.orders = vec![0];
    module
}

fn path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("piste-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Exports the test song and checks what every format shares: the length
/// reported, the length the file's headers give, and the standard tags.
fn export_as(encoding: Encoding) -> (PathBuf, f64) {
    let song = song();
    let path = path(&format!("test.{}", encoding.extension()));
    let mut player = Player::new(song.clone(), 44_100);
    let mut metadata = Metadata::from_song(&song);
    metadata.artist = "Somebody".into();
    metadata.track = Some(3);
    let mut last = 0.0;
    let seconds =
        export(&mut player, &path, &encoding, &metadata, &mut |done| last = done, &AtomicBool::new(false)).unwrap();
    assert!((seconds - LENGTH).abs() < 0.01, "{seconds}");
    assert_eq!(last, 1.0);

    let tagged = lofty::read_from_path(&path).unwrap();
    let length = tagged.properties().duration().as_secs_f64();
    // Lossy encoders may count their own padding in the length.
    assert!((length - LENGTH).abs() < 0.08, "{:?}: {length}", encoding.kind());
    for tag in tagged.tags() {
        check_standard(tag, encoding.kind());
    }
    assert!(!tagged.tags().is_empty());
    (path, seconds)
}

fn check_standard(tag: &Tag, kind: Kind) {
    assert_eq!(tag.get_string(ItemKey::TrackTitle), Some("Export Test"), "{kind:?} {:?}", tag.tag_type());
    assert_eq!(tag.get_string(ItemKey::TrackArtist), Some("Somebody"), "{kind:?}");
    assert_eq!(tag.get_string(ItemKey::Comment), Some("Line one\nLine two"), "{kind:?} {:?}", tag.tag_type());
    assert_eq!(tag.get_string(ItemKey::TrackNumber), Some("3"), "{kind:?} {:?}", tag.tag_type());
    // ID3v2 has one frame (TSSE) for the encoder and its settings, which
    // lofty reads back as the settings.
    let encoder = tag.get_string(ItemKey::EncoderSoftware).or(tag.get_string(ItemKey::EncoderSettings));
    assert_eq!(encoder, Some("piste"), "{kind:?} {:?}", tag.tag_type());
}

fn check_vorbis_extras(comments: &lofty::ogg::tag::VorbisComments) {
    assert_eq!(comments.get("TRACKER"), Some("Impulse Tracker 2.14"));
    assert_eq!(comments.get("MODULE_FORMAT"), Some("Impulse Tracker IT"));
}

fn check_id3v2_extras(tag: &lofty::id3::v2::Id3v2Tag) {
    assert_eq!(tag.get_user_text("TRACKER"), Some("Impulse Tracker 2.14"));
    assert_eq!(tag.get_user_text("MODULE_FORMAT"), Some("Impulse Tracker IT"));
}

#[test]
fn wav_at_16_and_24_bits() {
    for depth in [Depth::Sixteen, Depth::TwentyFour] {
        let (path, seconds) = export_as(Encoding::Wav(Wav { depth }));
        let reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!((spec.channels, spec.sample_rate), (2, RATE));
        assert_eq!(spec.bits_per_sample, if depth == Depth::Sixteen { 16 } else { 24 });
        assert_eq!(reader.duration() as u64, (seconds * RATE as f64).round() as u64);
        let peak = hound::WavReader::open(&path)
            .unwrap()
            .into_samples::<i32>()
            .map(|sample| sample.unwrap().unsigned_abs())
            .max()
            .unwrap();
        assert!(peak > 1000, "silent: {peak}");

        let file = lofty::iff::wav::WavFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
        assert!(file.riff_info().is_some());
        check_id3v2_extras(file.id3v2().unwrap());
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn flac() {
    for depth in [Depth::Sixteen, Depth::TwentyFour] {
        let (path, seconds) = export_as(Encoding::Flac(Flac { depth, level: 5 }));
        let file = lofty::flac::FlacFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
        let properties = file.properties();
        assert_eq!(properties.bit_depth(), if depth == Depth::Sixteen { 16 } else { 24 });
        // The stream header holds the exact number of samples.
        assert_eq!(properties.duration().as_secs_f64(), seconds);
        check_vorbis_extras(file.vorbis_comments().unwrap());
        // The smallest and largest block, in the stream header: the same,
        // or players would take the blocks to be numbered by sample.
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"fLaC");
        assert_eq!(bytes[8..10], bytes[10..12]);
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn mp3() {
    for quality in [Mp3::Vbr(0), Mp3::Cbr(192)] {
        let (path, seconds) = export_as(Encoding::Mp3(quality));
        let file = lofty::mpeg::MpegFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
        check_id3v2_extras(file.id3v2().unwrap());
        // The LAME header has the frames of the file, and how much of them
        // is not sound: between them, the length to the sample.
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(4).position(|four| four == b"Xing" || four == b"Info").unwrap();
        let big = |at: usize, count: usize| bytes[at..at + count].iter().fold(0usize, |sum, byte| sum << 8 | *byte as usize);
        let (frames, unheard) = (big(at + 8, 4), big(at + 141, 3));
        let samples = frames * 1152 - (unheard >> 12) - (unheard & 0xFFF);
        assert_eq!(samples, (seconds * RATE as f64).round() as usize);
        if let Mp3::Cbr(kbps) = quality {
            // Worked out from the file's size, so a little over.
            assert!(file.properties().audio_bitrate().abs_diff(kbps) <= 4, "{}", file.properties().audio_bitrate());
        }
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn aac_in_m4a() {
    for quality in [Aac::Bitrate(256), Aac::Vbr(4)] {
        let (path, _) = export_as(Encoding::Aac(quality));
        let file = lofty::mp4::Mp4File::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
        let ilst = file.ilst().unwrap();
        let freeform = |name: &str| {
            let ident = AtomIdent::Freeform { mean: "com.apple.iTunes".into(), name: name.to_string().into() };
            match ilst.get(&ident)?.data().next()? {
                AtomData::UTF8(text) => Some(text.clone()),
                _ => None,
            }
        };
        assert_eq!(freeform("TRACKER").as_deref(), Some("Impulse Tracker 2.14"));
        let gapless = freeform("iTunSMPB").unwrap();
        let fields: Vec<&str> = gapless.split_whitespace().collect();
        assert_eq!(u64::from_str_radix(fields[3], 16).unwrap(), (LENGTH * RATE as f64).round() as u64);

        // The index comes before the sound, so adding tags moved the
        // sound along: the chunk offset must still point at its start.
        let bytes = std::fs::read(&path).unwrap();
        let find = |name: &[u8]| bytes.windows(4).position(|window| window == name).unwrap();
        let (moov, mdat, stco) = (find(b"moov"), find(b"mdat"), find(b"stco"));
        assert!(moov < mdat);
        let offset = u32::from_be_bytes(bytes[stco + 12..stco + 16].try_into().unwrap()) as usize;
        assert_eq!(offset, mdat + 4);
        // Where the sound begins is said for players without that tag too,
        // with what Apple's want beside it.
        let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        let (elst, delay) = (find(b"elst"), u32::from_str_radix(fields[1], 16).unwrap());
        assert!(delay >= 1024);
        assert_eq!((word(elst + 12), word(elst + 16)), ((LENGTH * 1000.0).ceil() as u32, delay));
        assert_eq!(&bytes[find(b"sbgp") + 8..][..4], b"roll");
        assert_eq!(word(find(b"tkhd") + 24), word(elst + 12));
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn vorbis() {
    let (path, _) = export_as(Encoding::Vorbis(Vorbis::default()));
    let file = lofty::ogg::VorbisFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
    check_vorbis_extras(file.vorbis_comments());
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn opus_pre_skip_and_granule_positions() {
    let (path, seconds) = export_as(Encoding::Opus(Opus::default()));
    let file = lofty::ogg::OpusFile::read_from(&mut File::open(&path).unwrap(), ParseOptions::new()).unwrap();
    check_vorbis_extras(file.vorbis_comments());

    let bytes = std::fs::read(&path).unwrap();
    let head = bytes.windows(8).position(|window| window == b"OpusHead").unwrap();
    let pre_skip = u16::from_le_bytes([bytes[head + 10], bytes[head + 11]]) as i64;
    assert!(pre_skip > 0);
    // Every page's granule position, in order.
    let granules: Vec<i64> = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, window)| *window == b"OggS")
        .map(|(at, _)| i64::from_le_bytes(bytes[at + 6..at + 14].try_into().unwrap()))
        .collect();
    assert_eq!(&granules[..2], [0, 0], "headers on pages of their own");
    assert!(granules.windows(2).all(|pair| pair[0] <= pair[1]), "{granules:?}");
    // The last one marks the end of the sound, after the pre-skip.
    let frames = (seconds * RATE as f64).round() as i64;
    assert_eq!(*granules.last().unwrap(), pre_skip + frames);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn cancelling_stops_and_removes_the_file() {
    for kind in Kind::ALL {
        let song = song();
        let path = path(&format!("cancelled.{}", kind.extension()));
        let mut player = Player::new(song.clone(), RATE);
        let cancel = AtomicBool::new(false);
        let mut calls = 0;
        let result = export(
            &mut player,
            &path,
            &kind.default_encoding(),
            &Metadata::from_song(&song),
            &mut |_| {
                calls += 1;
                cancel.store(true, Ordering::Relaxed);
            },
            &cancel,
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{kind:?}: {result:?}");
        assert_eq!(calls, 1);
        assert!(!path.exists(), "{kind:?}");

        // What was there before is still there.
        std::fs::write(&path, b"before").unwrap();
        let metadata = Metadata::from_song(&song);
        let result = export(&mut player, &path, &kind.default_encoding(), &metadata, &mut |_| {}, &cancel);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
        std::fs::remove_file(&path).unwrap();
        let left = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten();
        let unfinished = left.filter(|entry| entry.path().extension().is_some_and(|end| end == "part"));
        // (Other tests are exporting at the same time.)
        assert!(unfinished.count() < 8);
    }
}

#[test]
fn extensions_and_labels() {
    for kind in Kind::ALL {
        assert_eq!(Kind::from_extension(kind.extension()), Some(kind));
        assert_eq!(Kind::from_label(kind.label()), Some(kind));
        assert_eq!(kind.default_encoding().kind(), kind);
    }
    assert_eq!(Kind::from_path(Path::new("song.M4A")), Some(Kind::Aac));
    assert_eq!(Kind::from_path(Path::new("song.oga")), Some(Kind::Vorbis));
    assert_eq!(Encoding::from_path(Path::new("x.mp3")), Some(Encoding::Mp3(Mp3::Vbr(0))));
    assert_eq!(Kind::from_path(Path::new("song.xm")), None);
    assert_eq!(Kind::from_path(Path::new("song")), None);
}

#[test]
fn metadata_from_the_module() {
    let metadata = Metadata::from_song(&song());
    assert_eq!(metadata.title, "Export Test");
    assert_eq!(metadata.comment, "Line one\nLine two");
    assert_eq!(metadata.encoder, "piste");
    assert_eq!(
        metadata.extra,
        [
            ("TRACKER".to_string(), "Impulse Tracker 2.14".to_string()),
            ("MODULE_FORMAT".to_string(), "Impulse Tracker IT".to_string())
        ]
    );
}

#[test]
fn an_export_to_memory_is_the_file() {
    for encoding in [Encoding::Wav(Wav::default()), Encoding::Flac(Flac::default()), Encoding::Opus(Opus::default())] {
        let song = song();
        let metadata = Metadata::from_song(&song);
        let path = path(&format!("memory.{}", encoding.extension()));
        let mut player = Player::new(song.clone(), RATE);
        export(&mut player, &path, &encoding, &metadata, &mut |_| {}, &AtomicBool::new(false)).unwrap();
        let mut exporter = Exporter::new(Player::new(song, RATE), &encoding, metadata).unwrap();
        while exporter.step().unwrap().is_some() {}
        let (bytes, seconds) = exporter.finish().unwrap();
        assert!((seconds - LENGTH).abs() < 0.01);
        // A WAV file's ID3v2 fields come in any order, after the sound.
        let sound = |bytes: &[u8]| {
            let end = (0..bytes.len()).find(|at| bytes[*at..].starts_with(b"ID3 ")).unwrap_or(bytes.len());
            bytes[..end].to_vec()
        };
        let file = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), file.len());
        assert!(sound(&bytes) == sound(&file), "{:?}", encoding.kind());
    }
}

#[test]
fn aac_packets_make_a_tagged_file() {
    let song = song();
    let mut file = AacFile::new().unwrap();
    for _ in 0..94 {
        // A silent stereo packet.
        file.packet(&[0x21, 0x10, 0x04, 0x60, 0x8c, 0x1c]).unwrap();
    }
    let bytes = file.finish(1024, 92_160, &Metadata::from_song(&song)).unwrap();
    let path = path("packets.m4a");
    std::fs::write(&path, bytes).unwrap();
    let tagged = lofty::read_from_path(&path).unwrap();
    assert!((tagged.properties().duration().as_secs_f64() - 94.0 * 1024.0 / 48_000.0).abs() < 0.01);
    assert_eq!(tagged.primary_tag().unwrap().get_string(ItemKey::TrackTitle), Some("Export Test"));
}

/// Each channel by itself, added up, is the whole song.
#[test]
fn channels_exported_apart_add_up() {
    let mut module = module();
    module.channels = 2;
    module.channel_settings = vec![Default::default(); 2];
    let mut cells = vec![Cell::default(); 32];
    cells[0] = Cell { note: 61, instrument: 1, ..Cell::default() };
    cells[9] = Cell { note: 68, instrument: 1, ..Cell::default() };
    module.patterns = vec![Pattern { rows: 16, cells }];
    let song = Song::new(module);
    let render = |muted: Option<usize>| {
        let mut player = Player::new(song.clone(), RATE);
        if let Some(channel) = muted {
            player.set_muted(channel, true);
        }
        let mut rendering = Rendering::new(&mut player);
        let mut sound = Vec::new();
        while let Some((left, _)) = rendering.block(&mut player) {
            sound.extend_from_slice(left);
        }
        sound
    };
    let (whole, first, second) = (render(None), render(Some(1)), render(Some(0)));
    assert!(whole.len() == first.len() && whole.len() == second.len());
    assert!(second.iter().any(|value| value.abs() > 0.05));
    for ((whole, first), second) in whole.iter().zip(&first).zip(&second) {
        assert!((whole - first - second).abs() < 1e-5);
    }
}
