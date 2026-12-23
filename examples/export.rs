//! Development tool: exports a module's audio without the app, whole or each
//! channel to a file of its own, or its samples, or the song as MIDI.
//!
//! `cargo run --release --example export -- <module> <folder> [wav|flac|mp3|aac|vorbis|opus|samples|midi] [split]`

use traqueur::config::Config;
use traqueur::export::{self, Choice, Kind, Progress};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(module), Some(folder)) = (args.next(), args.next()) else {
        eprintln!("usage: export <module> <folder> [wav|flac|mp3|aac|vorbis|opus|samples|midi] [split]");
        std::process::exit(2);
    };
    let format = args.next().unwrap_or_default();
    let song = std::path::Path::new(&folder).join("export.mid");
    match format.as_str() {
        "samples" => {
            let samples = traqueur::track::samples(module.as_ref()).expect("samples");
            let made = export::save_all(folder.as_ref(), "samples", &samples).expect("save");
            println!("{} samples to {}", samples.len(), made.display());
            return;
        }
        "midi" => {
            let track = traqueur::track::load(module.as_ref(), 1).expect("load").info;
            std::fs::write(&song, piste::midi::export(&track.song)).expect("save");
            println!("{}", song.display());
            return;
        }
        _ => {}
    }
    let kind = Some(format).and_then(|label| Kind::from_label(&label)).unwrap_or(Kind::Wav);
    let mut config = Config::default();
    config.export.bits = 24;
    let track = traqueur::track::load(module.as_ref(), 1).expect("load").info;
    let choice = Choice { split: args.next().is_some(), ..Choice::whole(&track.used) };
    let parts = choice.parts(&track.used);
    let started = std::time::Instant::now();
    let made = export::render_all(
        &track.song,
        &parts,
        folder.as_ref(),
        "export",
        config.render_settings(1.0, 1.0),
        config.export.encoding(kind),
        &Progress::default(),
    );
    match made {
        Ok(seconds) => println!("{} files, {seconds:.1} s of song, in {:.1?}", parts.len(), started.elapsed()),
        Err(error) => {
            eprintln!("failed: {error}");
            std::process::exit(1);
        }
    }
}
