//! Provides libopenmpt.
//!
//! By default the copy under `vendor/libopenmpt` is compiled and linked
//! statically. It carries a small patch that records what each pattern
//! channel adds to the mix, which is what drives the per-channel
//! oscilloscopes, and it needs nothing from the system but a C++ compiler.
//!
//! With `--no-default-features --features system-libopenmpt` the system's
//! libopenmpt is used instead (and the oscilloscopes show the master bus):
//!   1. `LIBOPENMPT_LIB_DIR` (and optionally `LIBOPENMPT_STATIC=1`),
//!   2. pkg-config (`libopenmpt`),
//!   3. vcpkg on Windows (`vcpkg install libopenmpt`).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "vendored-libopenmpt")]
    vendored();
    #[cfg(all(feature = "system-libopenmpt", not(feature = "vendored-libopenmpt")))]
    system();
    #[cfg(not(any(feature = "vendored-libopenmpt", feature = "system-libopenmpt")))]
    compile_error!("enable either the `vendored-libopenmpt` or the `system-libopenmpt` feature");
}

#[cfg(feature = "vendored-libopenmpt")]
fn vendored() {
    use std::path::{Path, PathBuf};

    let root = Path::new("vendor/libopenmpt");
    println!("cargo:rerun-if-changed=vendor/libopenmpt");

    fn sources(directory: &Path, extension: &str) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|found| found == extension))
            .collect();
        found.sort();
        found
    }

    // The same lists as libopenmpt's own Makefile.
    let directories = [
        "src/openmpt/all",
        "src/openmpt/base",
        "src/openmpt/logging",
        "src/openmpt/random",
        "src/openmpt/fileformat_base",
        "src/openmpt/soundbase",
        "src/openmpt/soundfile_data",
        "common",
        "soundlib",
        "soundlib/plugins",
        "soundlib/plugins/dmo",
        "sounddsp",
        "libopenmpt",
    ];

    let configure = |build: &mut cc::Build| {
        build
            .include(root)
            .include(root.join("src"))
            .include(root.join("common"))
            .include(root.join("include"))
            .define("LIBOPENMPT_BUILD", None)
            // Bundled fallbacks for zlib, mpg123 and vorbis, so compressed
            // modules (MO3, OXM, ...) load without any system libraries.
            .define("MPT_WITH_MINIZ", None)
            .define("MPT_WITH_MINIMP3", None)
            .define("MPT_WITH_STBVORBIS", None)
            .define("STB_VORBIS_NO_PULLDATA_API", None)
            .define("STB_VORBIS_NO_STDIO", None)
            // The mixer is the hot path: always optimise it, whatever the
            // profile of the Rust code around it.
            .opt_level(3)
            .debug(false)
            .warnings(false);
        // On macOS, a GNU `ar` ahead of Apple's in PATH (Homebrew binutils)
        // writes archives whose members Apple's linker refuses to read.
        let apple = std::env::var("CARGO_CFG_TARGET_VENDOR").as_deref() == Ok("apple");
        if apple && std::env::var_os("AR").is_none() && Path::new("/usr/bin/ar").exists() {
            build.archiver("/usr/bin/ar");
        }
    };

    let mut cxx = cc::Build::new();
    configure(&mut cxx);
    cxx.cpp(true).std("c++20");
    for directory in directories {
        cxx.files(sources(&root.join(directory), "cpp"));
    }
    cxx.compile("openmpt");

    let mut c = cc::Build::new();
    configure(&mut c);
    c.file(root.join("include/miniz/miniz.c"))
        .file(root.join("include/minimp3/minimp3.c"))
        .file(root.join("include/stb_vorbis/stb_vorbis.c"));
    c.compile("openmpt_codecs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        for library in ["ole32", "rpcrt4"] {
            println!("cargo:rustc-link-lib={library}");
        }
    }
}

#[cfg(all(feature = "system-libopenmpt", not(feature = "vendored-libopenmpt")))]
fn system() {
    println!("cargo:rerun-if-env-changed=LIBOPENMPT_LIB_DIR");
    println!("cargo:rerun-if-env-changed=LIBOPENMPT_STATIC");

    if let Ok(dir) = std::env::var("LIBOPENMPT_LIB_DIR") {
        let kind = if std::env::var("LIBOPENMPT_STATIC").is_ok_and(|v| v != "0") {
            "static"
        } else {
            "dylib"
        };
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib={kind}=openmpt");
        return;
    }

    match pkg_config::Config::new().atleast_version("0.5.0").probe("libopenmpt") {
        Ok(_) => {}
        Err(error) => {
            #[cfg(windows)]
            {
                let _ = &error;
                if vcpkg::find_package("libopenmpt").is_ok() {
                    return;
                }
                panic!(
                    "libopenmpt not found. Install it with `vcpkg install libopenmpt`, set \
                     LIBOPENMPT_LIB_DIR, or build with the default `vendored-libopenmpt` feature."
                );
            }
            #[cfg(not(windows))]
            panic!(
                "libopenmpt not found via pkg-config ({error}).\n\
                 macOS:  brew install libopenmpt pkg-config\n\
                 Debian: apt install libopenmpt-dev pkg-config\n\
                 Fedora: dnf install libopenmpt-devel\n\
                 Arch:   pacman -S libopenmpt\n\
                 Or set LIBOPENMPT_LIB_DIR, or build with the default \
                 `vendored-libopenmpt` feature."
            );
        }
    }
}
