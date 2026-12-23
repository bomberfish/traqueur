//! Finding an `ffmpeg` executable, what it can encode with, and the
//! arguments for each encoder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use super::bit_rate;
use crate::config::{VideoCodec, VideoConfig, VideoFormat, VideoQuality};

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
        VideoCodec::Prores => "prores",
    }
}

/// The encoders to try for `codec`, best first, of those `listed`: the
/// platform's hardware encoders (VideoToolbox on macOS; NVENC, Quick Sync
/// or VA-API elsewhere), then the software ones that may ship in an LGPL
/// build (OpenH264) before those that may not (x264, x265), then any other
/// encoder for the codec. A `fast` export on macOS has x264 first: at its
/// quicker settings it outruns Apple's encoder, which does some 230 frames
/// of 1080p a second.
pub fn candidates(codec: VideoCodec, fast: bool, listed: &[Listed]) -> Vec<String> {
    let preferred: &[&str] = match (codec, cfg!(target_os = "macos")) {
        (VideoCodec::H264, true) if fast => &["libx264", "h264_videotoolbox", "libopenh264"],
        (VideoCodec::H264, true) => &["h264_videotoolbox", "libopenh264", "libx264"],
        (VideoCodec::H264, false) => &["h264_nvenc", "h264_qsv", "h264_vaapi", "libopenh264", "libx264"],
        (VideoCodec::Hevc, true) => &["hevc_videotoolbox", "libx265"],
        (VideoCodec::Hevc, false) => &["hevc_nvenc", "hevc_qsv", "hevc_vaapi", "libx265"],
        (VideoCodec::Prores, true) => &["prores_videotoolbox", "prores_ks", "prores"],
        (VideoCodec::Prores, false) => &["prores_ks", "prores"],
    };
    let has = |name: &str| listed.iter().any(|encoder| encoder.name == name);
    let mut chosen: Vec<String> = preferred.iter().filter(|name| has(name)).map(|name| name.to_string()).collect();
    for encoder in listed {
        // Apple's hardware encoders are no use elsewhere.
        let foreign = !cfg!(target_os = "macos") && encoder.name.ends_with("_videotoolbox");
        if encoder.video && encoder.codec == codec_id(codec) && !foreign && !chosen.contains(&encoder.name) {
            chosen.push(encoder.name.clone());
        }
    }
    chosen
}

/// Whether asking for a `fast` export would change anything.
pub fn fast_helps(options: &VideoConfig, listed: &[Listed]) -> bool {
    let first = |fast: bool| {
        let encoder = candidates(options.codec, fast, listed).into_iter().next()?;
        Some(encoder_args(&encoder, &VideoConfig { fast, ..options.clone() }))
    };
    first(true) != first(false)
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
    let rate = bit_rate(options);
    let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let mut args = strings(&["-c:v", encoder]);
    let prores_profile = match options.quality {
        VideoQuality::Low => "1",
        VideoQuality::Standard => "2",
        VideoQuality::High => "3",
    };
    match encoder {
        "prores_videotoolbox" | "prores_ks" | "prores" | "prores_aw" => {
            args.extend(strings(&["-profile:v", prores_profile, "-vendor", "apl0"]));
        }
        "libx264" | "libx265" => {
            let crf = match (encoder, options.quality) {
                ("libx264", VideoQuality::Low) => "26",
                ("libx264", VideoQuality::Standard) => "20",
                ("libx264", VideoQuality::High) => "16",
                (_, VideoQuality::Low) => "30",
                (_, VideoQuality::Standard) => "25",
                (_, VideoQuality::High) => "21",
            };
            // On thin lines over a flat background "superfast" is as good as
            // the slower ones; it only spends more bits.
            let preset = if options.fast { "superfast" } else { "medium" };
            args.extend(strings(&["-preset", preset, "-crf", crf]));
        }
        name if name.ends_with("_nvenc") => {
            args.extend(strings(&["-preset", if options.fast { "p1" } else { "p5" }, "-rc", "vbr"]));
            args.extend(["-b:v".into(), format!("{rate}k"), "-maxrate".into(), format!("{}k", rate * 2)]);
        }
        name => {
            args.extend(["-b:v".into(), format!("{rate}k")]);
            if options.fast && name.ends_with("_qsv") {
                args.extend(strings(&["-preset", "veryfast"]));
            }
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

/// The AAC encoder to use of those `listed`: Apple's AudioToolbox where
/// there is one, else FFmpeg's own.
pub fn audio_encoder(listed: &[Listed]) -> &'static str {
    let has = |name: &str| listed.iter().any(|encoder| !encoder.video && encoder.name == name);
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
        assert_eq!(audio_encoder(&listed), aac);
        assert_eq!(audio_encoder(&listed[..9]), "aac");
    }

    #[test]
    fn hardware_first_then_openh264_then_x264_then_the_rest() {
        let listed = parse_encoders(LISTING);
        let h264 = candidates(VideoCodec::H264, false, &listed);
        if cfg!(target_os = "macos") {
            assert_eq!(h264, ["h264_videotoolbox", "libopenh264", "libx264", "h264_nvenc", "h264_v4l2m2m"]);
            assert_eq!(candidates(VideoCodec::Prores, false, &listed), ["prores_ks", "prores"]);
            assert_eq!(candidates(VideoCodec::H264, true, &listed)[0], "libx264");
        } else {
            assert_eq!(h264, ["h264_nvenc", "libopenh264", "libx264", "h264_v4l2m2m"]);
        }
        assert!(candidates(VideoCodec::Hevc, false, &[]).is_empty());
    }

    #[test]
    fn fast_is_offered_where_it_does_something() {
        let listed = parse_encoders(LISTING);
        let options = VideoConfig::default();
        assert!(fast_helps(&options, &listed));
        // Nothing is faster than the only encoder there is.
        let prores = VideoConfig { codec: VideoCodec::Prores, ..options.clone() };
        assert!(!fast_helps(&prores, &listed));
        assert!(!fast_helps(&options, &[]));
        let x264 = encoder_args("libx264", &VideoConfig { fast: true, ..options });
        assert!(x264.windows(2).any(|pair| pair == ["-preset", "superfast"]));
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
