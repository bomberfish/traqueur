//! Plays a module into a WAV file: `wav <song> <out.wav> [seconds]`.

use std::io::{BufWriter, Write};

const RATE: u32 = 48_000;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let (Some(from), Some(to)) = (args.next(), args.next()) else {
        return Err("usage: wav <song> <out.wav> [seconds]".into());
    };
    let limit: f64 = args.next().map_or(Ok(600.0), |seconds| seconds.parse())?;

    let song = piste::Song::load(&std::fs::read(from)?)?;
    println!("{}: {} channels, {}", song.module.title, song.module.channels, song.module.tracker);
    let seconds = song.duration().min(limit);
    let mut player = piste::Player::new(song, RATE);

    let bytes = (seconds * RATE as f64) as u32 * 4;
    let mut out = BufWriter::new(std::fs::File::create(to)?);
    out.write_all(b"RIFF")?;
    out.write_all(&(36 + bytes).to_le_bytes())?;
    out.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0")?;
    out.write_all(&RATE.to_le_bytes())?;
    out.write_all(&(RATE * 4).to_le_bytes())?;
    out.write_all(b"\x04\0\x10\0data")?;
    out.write_all(&bytes.to_le_bytes())?;

    let mut left = bytes as usize / 2;
    let mut buffer = [0i16; 2048];
    while left > 0 {
        let block = &mut buffer[..left.min(2048)];
        player.render_interleaved_i16(block);
        for value in block.iter() {
            out.write_all(&value.to_le_bytes())?;
        }
        left -= block.len();
    }
    out.flush()?;
    Ok(())
}
