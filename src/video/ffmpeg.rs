//! Finding an `ffmpeg` executable, what it can encode with, and the
//! arguments for each encoder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use super::bit_rate;
use crate::config::{VideoCodec, VideoConfig, VideoFormat, VideoPreset, VideoQuality, VideoRate};

const EXECUTABLE: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

/// The `ffmpeg` to use: the one `configured` (a path, or empty), else one
/// next to traqueur's own executable, else the first on the `PATH`. Apps
/// started from the macOS Finder get a bare `PATH`, so Homebrew's and
/// MacPorts' usual places are tried after it there.
pub fn locate(configured: &str) -> Option<PathBuf> {
    if !configured.trim().is_empty() {
        let path = PathBuf::from(configured.trim());
        return path.is_file().then_some(path);
    }
    let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(EXECUTABLE)));
    let path = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect::<Vec<_>>()).unwrap_or_default();
    let usual: &[&str] =
        if cfg!(target_os = "macos") { &["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] } else { &[] };
    beside
        .into_iter()
        .chain(path.into_iter().map(|dir| dir.join(EXECUTABLE)))
        .chain(usual.iter().map(|dir| Path::new(dir).join(EXECUTABLE)))
        .find(|candidate| candidate.is_file())
}

/// The first line of `ffmpeg -version` without its copyright, as
/// "ffmpeg version 8.0", asked once per executable.
pub fn version(ffmpeg: &Path) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(version) = cache.lock().ok().and_then(|cache| cache.get(ffmpeg).cloned()) {
        return version;
    }
    let version = run(ffmpeg, &["-hide_banner", "-version"]).and_then(|text| {
        let line = text.lines().next()?;
        Some(line.split(" Copyright").next().unwrap_or(line).trim().to_string())
    });
    if let Ok(mut cache) = cache.lock() {
        cache.insert(ffmpeg.to_path_buf(), version.clone());
    }
    version
}

/// Runs `ffmpeg` with `args` and returns what it printed, if it ran.
fn run(ffmpeg: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new(ffmpeg);
    command.args(args).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console flashing up from the app.
        command.creation_flags(0x0800_0000);
    }
    let output = command.output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// One encoder `ffmpeg -encoders` lists: its name, the codec it makes and
/// whether that is video (else audio).
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub name: String,
    pub codec: String,
    pub video: bool,
}

/// Parses the output of `ffmpeg -encoders`: after a dashed line, one
/// encoder per line as ` V....D name  Description (codec id)`, with `A`
/// first for audio; an encoder whose name is its codec's leaves the codec
/// out.
pub fn parse_encoders(text: &str) -> Vec<Listed> {
    text.lines()
        .skip_while(|line| !line.trim_start().starts_with("---"))
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let flags = words.next()?;
            let video = flags.starts_with('V');
            if !video && !flags.starts_with('A') {
                return None;
            }
            let name = words.next()?.to_string();
            let codec = line
                .rsplit_once("(codec ")
                .and_then(|(_, rest)| rest.split(')').next())
                .map_or_else(|| name.clone(), str::to_string);
            Some(Listed { name, codec, video })
        })
        .collect()
}

/// The encoders `ffmpeg` has, asked once per executable.
pub fn encoders(ffmpeg: &Path) -> Vec<Listed> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<Listed>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(listed) = cache.lock().ok().and_then(|cache| cache.get(ffmpeg).cloned()) {
        return listed;
    }
    let listed = run(ffmpeg, &["-hide_banner", "-encoders"]).map(|text| parse_encoders(&text)).unwrap_or_default();
    if let Ok(mut cache) = cache.lock() {
        cache.insert(ffmpeg.to_path_buf(), listed.clone());
    }
    listed
}

/// FFmpeg's name for a codec.
fn codec_id(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
        VideoCodec::Vp8 => "vp8",
        VideoCodec::Vp9 => "vp9",
        VideoCodec::Av1 => "av1",
        VideoCodec::Prores => "prores",
    }
}

/// What a hardware encoder's name ends with, best first: Apple's
/// VideoToolbox, NVIDIA's NVENC, Intel's Quick Sync, AMD's AMF, Linux's
/// VA-API, and V4L2 as small boards have.
const HARDWARE: &[&str] = &["_videotoolbox", "_nvenc", "_qsv", "_amf", "_vaapi", "_v4l2m2m"];

fn is_hardware(encoder: &str) -> bool {
    HARDWARE.iter().any(|kind| encoder.ends_with(kind))
}

/// The hardware encoders among those `ffmpeg` has that work on this
/// machine, asked once per executable. A build lists what it was made with,
/// whatever the machine has, so each is given a few frames to encode.
pub fn hardware(ffmpeg: &Path) -> Vec<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Vec<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(working) = cache.lock().ok().and_then(|cache| cache.get(ffmpeg).cloned()) {
        return working;
    }
    let ours = VideoCodec::ALL.map(codec_id);
    let listed: Vec<Listed> = encoders(ffmpeg)
        .into_iter()
        .filter(|encoder| encoder.video && is_hardware(&encoder.name) && ours.contains(&encoder.codec.as_str()))
        .collect();
    let working: Vec<String> = std::thread::scope(|scope| {
        let trials: Vec<_> = listed.iter().map(|encoder| scope.spawn(|| works(ffmpeg, &encoder.name))).collect();
        let worked: Vec<bool> = trials.into_iter().map(|trial| trial.join().unwrap_or(false)).collect();
        listed.iter().zip(worked).filter(|(_, worked)| *worked).map(|(encoder, _)| encoder.name.clone()).collect()
    });
    if let Ok(mut cache) = cache.lock() {
        cache.insert(ffmpeg.to_path_buf(), working.clone());
    }
    working
}

/// Whether `encoder` gets through a few frames.
fn works(ffmpeg: &Path, encoder: &str) -> bool {
    let mut args: Vec<String> = ["-hide_banner", "-v", "error"].map(String::from).to_vec();
    args.extend(input_args(encoder));
    args.extend(["-f", "lavfi", "-i", "color=gray:s=640x480:r=30", "-frames:v", "8", "-vf"].map(String::from));
    args.extend([filter(encoder), "-c:v".into(), encoder.into(), "-b:v".into(), "1M".into()]);
    args.extend(["-f", "null", "-"].map(String::from));
    run(ffmpeg, &args.iter().map(String::as_str).collect::<Vec<_>>()).is_some()
}

/// The encoders to try for `codec`, best first: with `on_chip`, those of
/// the `hardware` that `works`; then the ones in software `listed`.
pub fn candidates(codec: VideoCodec, on_chip: bool, listed: &[Listed], works: &[String]) -> Vec<String> {
    let id = codec_id(codec);
    let mut chosen = Vec::new();
    if on_chip {
        for kind in HARDWARE {
            let name = format!("{id}{kind}");
            if works.contains(&name) {
                chosen.push(name);
            }
        }
    }
    let preferred: &[&str] = match codec {
        VideoCodec::H264 => &["libx264", "libopenh264"],
        VideoCodec::Hevc => &["libx265"],
        VideoCodec::Vp8 => &["libvpx"],
        VideoCodec::Vp9 => &["libvpx-vp9"],
        VideoCodec::Av1 => &["libsvtav1", "libaom-av1", "librav1e"],
        VideoCodec::Prores => &["prores_ks", "prores"],
    };
    let has = |name: &&&str| listed.iter().any(|encoder| encoder.name == **name);
    chosen.extend(preferred.iter().filter(has).map(|name| name.to_string()));
    for encoder in listed {
        // (Those for a graphics chip through Vulkan or Windows' Media
        // Foundation want a way of their own, and x264's other one is RGB.)
        let odd = is_hardware(&encoder.name)
            || ["_vulkan", "_mf", "_omx", "rgb"].iter().any(|kind| encoder.name.ends_with(kind));
        if encoder.video && encoder.codec == id && !odd && !chosen.contains(&encoder.name) {
            chosen.push(encoder.name.clone());
        }
    }
    chosen
}

/// Whether a graphics chip here encodes the codec.
pub fn on_chip(codec: VideoCodec, works: &[String]) -> bool {
    !candidates(codec, true, &[], works).is_empty()
}

/// Whether the encoder can be told how long to take.
pub fn has_presets(encoder: &str) -> bool {
    preset_args(encoder, VideoPreset::Medium).is_some()
}

/// The arguments for a preset, matched to x264's by how the encoders do
/// for speed.
fn preset_args(encoder: &str, preset: VideoPreset) -> Option<Vec<String>> {
    let of = |numbers: [i32; 9]| numbers[preset as usize].to_string();
    let args: Vec<String> = match encoder {
        "libx264" | "libx265" => vec!["-preset".into(), preset.label().into()],
        "libvpx" | "libvpx-vp9" => {
            // The two quickest are the encoder's settings for live pictures.
            let live = matches!(preset, VideoPreset::UltraFast | VideoPreset::SuperFast);
            let deadline = if live { "realtime" } else { "good" };
            vec!["-deadline".into(), deadline.into(), "-cpu-used".into(), of([8, 6, 5, 4, 3, 2, 1, 0, 0])]
        }
        "libsvtav1" => vec!["-preset".into(), of([12, 11, 10, 9, 8, 7, 5, 4, 2])],
        "libaom-av1" => vec!["-cpu-used".into(), of([8, 7, 6, 6, 5, 4, 3, 2, 1])],
        "librav1e" => vec!["-speed".into(), of([10, 9, 8, 7, 6, 5, 4, 3, 2])],
        _ => return None,
    };
    Some(args)
}

/// The arguments that hold the encoder to a bit rate or a quality.
fn rate_args(encoder: &str, options: &VideoConfig) -> Vec<String> {
    let rate = bit_rate(options);
    let quality = options.quality();
    // The rate factors of the ready-made qualities, for the encoders that
    // have one. The others go by bit rate.
    let factor = match (options.codec, quality) {
        (_, VideoQuality::Custom) => (options.rate == VideoRate::Crf).then(|| options.crf()),
        _ if is_hardware(encoder) => None,
        (codec, _) => {
            let [low, standard, high] = match codec {
                VideoCodec::H264 | VideoCodec::Prores => [26, 20, 16],
                VideoCodec::Hevc => [30, 25, 21],
                VideoCodec::Vp8 => [24, 16, 8],
                VideoCodec::Vp9 => [38, 31, 24],
                VideoCodec::Av1 => [40, 32, 24],
            };
            Some(match quality {
                VideoQuality::Low => low,
                VideoQuality::High => high,
                _ => standard,
            })
        }
    };
    let constant = quality == VideoQuality::Custom && options.rate == VideoRate::Cbr;
    let k = |rate: u64| format!("{rate}k");
    let args: Vec<(&str, String)> = if let Some(crf) = factor {
        match encoder {
            "libx264" | "libx265" | "libsvtav1" => vec![("-crf", crf.to_string())],
            // (libvpx stays under the bit rate as well; for VP8 it has to
            // have one.)
            "libvpx" => vec![("-crf", crf.to_string()), ("-b:v", k(super::roomy_rate(options)))],
            "libvpx-vp9" | "libaom-av1" => vec![("-crf", crf.to_string()), ("-b:v", "0".into())],
            "librav1e" => vec![("-qp", (crf * 4).to_string())],
            // Apple's scale is from 1 to 100, the best.
            name if name.ends_with("_videotoolbox") => vec![("-q:v", (100 - crf * 7 / 4).max(1).to_string())],
            name if name.ends_with("_nvenc") => {
                vec![("-rc", "vbr".into()), ("-cq", crf.max(1).to_string()), ("-b:v", "0".into())]
            }
            name if name.ends_with("_qsv") => vec![("-global_quality", crf.max(1).to_string())],
            name if name.ends_with("_amf") => {
                vec![("-rc", "cqp".into()), ("-qp_i", crf.to_string()), ("-qp_p", crf.to_string())]
            }
            name if name.ends_with("_vaapi") => {
                // (VA-API counts to 255 for the newer codecs.)
                let wide = matches!(options.codec, VideoCodec::Vp9 | VideoCodec::Av1);
                vec![("-rc_mode", "CQP".into()), ("-global_quality", (if wide { crf * 4 } else { crf }).max(1).to_string())]
            }
            _ => vec![("-b:v", k(super::roomy_rate(options)))],
        }
    } else if constant {
        let mut args = vec![("-b:v", k(rate)), ("-minrate", k(rate)), ("-maxrate", k(rate)), ("-bufsize", k(rate * 2))];
        match encoder {
            "libx264" => args.push(("-x264-params", "nal-hrd=cbr".into())),
            "libsvtav1" => args = vec![("-b:v", k(rate)), ("-svtav1-params", "rc=2:pred-struct=1".into())],
            name if name.ends_with("_videotoolbox") => args = vec![("-b:v", k(rate)), ("-constant_bit_rate", "1".into())],
            name if name.ends_with("_nvenc") || name.ends_with("_amf") => args.push(("-rc", "cbr".into())),
            name if name.ends_with("_vaapi") => args.push(("-rc_mode", "CBR".into())),
            _ => {}
        }
        args
    } else {
        match encoder {
            "libsvtav1" => vec![("-b:v", k(rate))],
            name if name.ends_with("_videotoolbox") => vec![("-b:v", k(rate))],
            name => {
                let mut args = vec![("-b:v", k(rate)), ("-maxrate", k(rate * 2)), ("-bufsize", k(rate * 4))];
                if name.ends_with("_nvenc") {
                    args.push(("-rc", "vbr".into()));
                }
                args
            }
        }
    };
    args.into_iter().flat_map(|(name, value)| [name.to_string(), value]).collect()
}

/// Arguments placed before the inputs, for `encoder`.
pub fn input_args(encoder: &str) -> Vec<String> {
    if encoder.ends_with("_vaapi") {
        let device = std::env::var("TRAQUEUR_VAAPI_DEVICE").unwrap_or_else(|_| "/dev/dri/renderD128".into());
        vec!["-vaapi_device".into(), device]
    } else {
        Vec::new()
    }
}

/// The filter that turns the piped Y'CbCr (BT.709, limited range) into the
/// layout `encoder` takes, uploaded to the GPU for VA-API.
pub fn filter(encoder: &str) -> String {
    let format = match encoder {
        "prores_videotoolbox" => "p210le",
        "prores_ks" | "prores" | "prores_aw" => "yuv422p10le",
        name if name.ends_with("_qsv") || name.ends_with("_vaapi") => "nv12",
        _ => "yuv420p",
    };
    let upload = if encoder.ends_with("_vaapi") { ",hwupload" } else { "" };
    format!("format={format}{upload}")
}

/// Encoder options for `encoder` making `options`.
pub fn encoder_args(encoder: &str, options: &VideoConfig) -> Vec<String> {
    let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let mut args = strings(&["-c:v", encoder]);
    if options.codec == VideoCodec::Prores {
        let profile = match options.quality() {
            VideoQuality::Low => "1",
            VideoQuality::Standard | VideoQuality::Custom => "2",
            VideoQuality::High => "3",
        };
        args.extend(strings(&["-profile:v", profile, "-vendor", "apl0"]));
    } else {
        args.extend(preset_args(encoder, options.preset).unwrap_or_default());
        if encoder.ends_with("_nvenc") {
            args.extend(strings(&["-preset", "p5"]));
        }
        args.extend(rate_args(encoder, options));
        if matches!(encoder, "libvpx-vp9" | "libaom-av1") {
            // Rows at once, or they keep to a core or two.
            args.extend(strings(&["-row-mt", "1"]));
        }
        if encoder.starts_with("libvpx") {
            // VP8's threads spin while they wait for each other: on a busy
            // machine more than two are many times slower.
            let cores = std::thread::available_parallelism().map_or(4, |cores| cores.get());
            let most = if encoder == "libvpx" { 2 } else { 16 };
            args.extend(["-threads".into(), cores.min(most).to_string()]);
        }
    }
    if options.codec != VideoCodec::Prores {
        // A keyframe every two seconds, for seeking.
        args.extend(["-g".into(), (options.fps * 2).to_string()]);
    }
    if options.codec == VideoCodec::Hevc && options.container() != VideoFormat::Mkv {
        // The tag Apple's players want for HEVC in MP4 and MOV.
        args.extend(strings(&["-tag:v", "hvc1"]));
    }
    args.extend(strings(&[
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-color_range",
        "tv",
    ]));
    args
}

/// The encoder for the sound, of those `listed`: AAC with Apple's
/// AudioToolbox where there is one, else FFmpeg's own; and what WebM takes,
/// Opus or else Vorbis.
pub fn audio_encoder(format: VideoFormat, listed: &[Listed]) -> &'static str {
    let has = |name: &str| listed.iter().any(|encoder| !encoder.video && encoder.name == name);
    if format == VideoFormat::WebM {
        return if has("libopus") || !has("libvorbis") { "libopus" } else { "libvorbis" };
    }
    if cfg!(target_os = "macos") && has("aac_at") { "aac_at" } else { "aac" }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = "Encoders:
 V..... = Video
 ------
 V....D libx264              libx264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V....D libopenh264          OpenH264 H.264 / AVC / MPEG-4 AVC / MPEG-4 part 10 (codec h264)
 V....D h264_videotoolbox    VideoToolbox H.264 Encoder (codec h264)
 V....D h264_nvenc           NVIDIA NVENC H.264 encoder (codec h264)
 V....D h264_v4l2m2m         V4L2 mem2mem H.264 encoder wrapper (codec h264)
 V....D hevc_videotoolbox    VideoToolbox H.265 Encoder (codec hevc)
 VF...D prores               Apple ProRes
 VFS... prores_ks            Apple ProRes (iCodec Pro) (codec prores)
 A....D aac                  AAC (Advanced Audio Coding)
 A..... aac_at               aac (AudioToolbox) (codec aac)
";

    #[test]
    fn encoders_are_listed_with_their_codecs() {
        let listed = parse_encoders(LISTING);
        assert_eq!(listed.len(), 10, "{listed:?}");
        assert_eq!(listed[0], Listed { name: "libx264".into(), codec: "h264".into(), video: true });
        assert_eq!(listed[6], Listed { name: "prores".into(), codec: "prores".into(), video: true });
        assert_eq!(listed[9], Listed { name: "aac_at".into(), codec: "aac".into(), video: false });
        let aac = if cfg!(target_os = "macos") { "aac_at" } else { "aac" };
        assert_eq!(audio_encoder(VideoFormat::Mp4, &listed), aac);
        assert_eq!(audio_encoder(VideoFormat::Mkv, &listed[..9]), "aac");
        assert_eq!(audio_encoder(VideoFormat::WebM, &listed), "libopus");
    }

    #[test]
    fn hardware_is_tried_first_where_it_works_and_only_if_wanted() {
        let listed = parse_encoders(LISTING);
        let works = ["h264_nvenc".to_string(), "hevc_nvenc".into()];
        assert_eq!(candidates(VideoCodec::H264, true, &listed, &works), ["h264_nvenc", "libx264", "libopenh264"]);
        // Listed is not the same as there.
        assert_eq!(candidates(VideoCodec::H264, true, &listed, &[]), ["libx264", "libopenh264"]);
        assert_eq!(candidates(VideoCodec::H264, false, &listed, &works), ["libx264", "libopenh264"]);
        assert_eq!(candidates(VideoCodec::Prores, true, &listed, &works), ["prores_ks", "prores"]);
        assert!(candidates(VideoCodec::Vp9, true, &listed, &works).is_empty());
        assert!(on_chip(VideoCodec::Hevc, &works) && !on_chip(VideoCodec::Av1, &works));
    }

    fn has(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|found| found == pair)
    }

    #[test]
    fn presets_reach_each_encoder_in_its_own_numbers() {
        let args = |encoder: &str, preset| encoder_args(encoder, &VideoConfig { preset, ..VideoConfig::default() });
        assert!(has(&args("libx264", VideoPreset::VerySlow), ["-preset", "veryslow"]));
        assert!(has(&args("libsvtav1", VideoPreset::UltraFast), ["-preset", "12"]));
        assert!(has(&args("libvpx-vp9", VideoPreset::SuperFast), ["-deadline", "realtime"]));
        assert!(has(&args("libvpx-vp9", VideoPreset::Medium), ["-cpu-used", "2"]));
        assert!(has_presets("libaom-av1") && !has_presets("libopenh264") && !has_presets("h264_videotoolbox"));
    }

    #[test]
    fn custom_quality_holds_to_what_was_asked() {
        let custom = |rate| VideoConfig { quality: VideoQuality::Custom, rate, kbps: 3000, crf: 60, ..VideoConfig::default() };
        let args = encoder_args("libx264", &custom(VideoRate::Cbr));
        assert!(has(&args, ["-b:v", "3000k"]) && has(&args, ["-minrate", "3000k"]) && has(&args, ["-maxrate", "3000k"]));
        assert!(has(&encoder_args("h264_videotoolbox", &custom(VideoRate::Cbr)), ["-constant_bit_rate", "1"]));
        assert!(has(&encoder_args("libx264", &custom(VideoRate::Vbr)), ["-b:v", "3000k"]));
        // 51 is the most H.264 knows, and VP9 knows 63.
        let args = encoder_args("libx264", &custom(VideoRate::Crf));
        assert!(has(&args, ["-crf", "51"]) && !args.contains(&"-b:v".into()));
        assert!(has(&encoder_args("h264_videotoolbox", &custom(VideoRate::Crf)), ["-q:v", "11"]));
        let vp9 = VideoConfig { codec: VideoCodec::Vp9, ..custom(VideoRate::Crf) };
        let args = encoder_args("libvpx-vp9", &vp9);
        assert!(has(&args, ["-crf", "60"]) && has(&args, ["-b:v", "0"]));
        // ProRes has its own ways.
        let prores = VideoConfig { codec: VideoCodec::Prores, ..custom(VideoRate::Cbr) };
        assert!(has(&encoder_args("prores_ks", &prores), ["-profile:v", "2"]));
    }

    #[test]
    fn hevc_has_the_tag_apple_s_players_want() {
        for encoder in ["libx265", "hevc_videotoolbox", "hevc_nvenc"] {
            for (format, tagged) in [(VideoFormat::Mp4, true), (VideoFormat::Mov, true), (VideoFormat::Mkv, false)] {
                let args = encoder_args(encoder, &VideoConfig { codec: VideoCodec::Hevc, format, ..VideoConfig::default() });
                assert_eq!(has(&args, ["-tag:v", "hvc1"]), tagged, "{encoder} {format:?}");
            }
        }
    }

    #[test]
    fn arguments_suit_each_encoder() {
        let options = VideoConfig::default();
        assert_eq!(bit_rate(&options), 9953);
        let args = encoder_args("h264_videotoolbox", &options);
        assert!(args.windows(2).any(|pair| pair == ["-b:v", "9953k"]));
        assert!(filter("h264_vaapi").ends_with("format=nv12,hwupload"));
        assert_eq!(input_args("h264_vaapi")[0], "-vaapi_device");
        let prores = VideoConfig { codec: VideoCodec::Prores, ..options };
        let args = encoder_args("prores_videotoolbox", &prores);
        assert!(args.windows(2).any(|pair| pair == ["-profile:v", "2"]));
        assert!(!args.iter().any(|arg| arg == "-g"));
        assert!(filter("prores_videotoolbox").contains("p210le"));
    }
}
