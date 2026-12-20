//! Locates libopenmpt.
//!
//! Resolution order:
//!   1. `LIBOPENMPT_LIB_DIR` (and optionally `LIBOPENMPT_STATIC=1`) for manual setups.
//!   2. pkg-config (`libopenmpt`) on Unix-likes, and on Windows when available (MSYS2 etc).
//!   3. vcpkg on Windows (`vcpkg install libopenmpt`).

fn main() {
    println!("cargo:rerun-if-env-changed=LIBOPENMPT_LIB_DIR");
    println!("cargo:rerun-if-env-changed=LIBOPENMPT_STATIC");
    println!("cargo:rerun-if-changed=build.rs");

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

    let pkg = pkg_config::Config::new()
        .atleast_version("0.5.0")
        .probe("libopenmpt");
    match pkg {
        Ok(_) => return,
        Err(err) => {
            #[cfg(windows)]
            {
                let _ = &err;
                if vcpkg::find_package("libopenmpt").is_ok() {
                    return;
                }
                panic!(
                    "libopenmpt not found. Install it with `vcpkg install libopenmpt` \
                     or set LIBOPENMPT_LIB_DIR to the directory containing openmpt.lib."
                );
            }
            #[cfg(not(windows))]
            panic!(
                "libopenmpt not found via pkg-config ({err}).\n\
                 macOS:  brew install libopenmpt pkg-config\n\
                 Debian: apt install libopenmpt-dev pkg-config\n\
                 Fedora: dnf install libopenmpt-devel\n\
                 Arch:   pacman -S libopenmpt\n\
                 Or set LIBOPENMPT_LIB_DIR to the directory containing the library."
            );
        }
    }
}
