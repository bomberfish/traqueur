//! Offline rendering to a WAV file.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use piste::{Player, Song};

use crate::audio::RenderSettings;

const RATE: u32 = 48_000;
/// Songs that never end (or claim not to) are cut off here.
const MAX_SECONDS: f64 = 3600.0;

/// Renders the song to a 16-bit stereo WAV at 48 kHz. `progress` receives
/// the completed share in thousandths. Returns the length in seconds.
pub fn wav(song: &Arc<Song>, path: &Path, settings: RenderSettings, progress: &AtomicU32) -> Result<f64, String> {
    let mut player = Player::new(song.clone(), RATE);
    settings.apply(&mut player);
    player.set_repeat(false);
    let duration = (song.duration() / settings.tempo.max(0.05)).clamp(0.1, MAX_SECONDS);

    let file = File::create(path).map_err(|error| error.to_string())?;
    let mut out = BufWriter::new(file);
    let write = |out: &mut BufWriter<File>, bytes: &[u8]| out.write_all(bytes).map_err(|error| error.to_string());

    // Placeholder header; sizes are patched in at the end.
    write(&mut out, &[0u8; 44])?;

    const BLOCK: usize = 4096;
    let mut left = vec![0f32; BLOCK];
    let mut right = vec![0f32; BLOCK];
    let mut bytes = Vec::with_capacity(BLOCK * 4);
    let mut frames_total: u64 = 0;
    // A deterministic triangular dither keeps quiet fades clean at 16 bits.
    let mut state = 0x2545_f491u32;
    let mut noise = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as f32 / u32::MAX as f32
    };
    loop {
        let frames = player.render(&mut left, &mut right, None);
        if frames == 0 {
            break;
        }
        bytes.clear();
        for (left, right) in left[..frames].iter().zip(&right[..frames]) {
            for sample in [left, right] {
                let dither = noise() - noise();
                let value = (sample * 32767.0 + dither).round().clamp(-32768.0, 32767.0) as i16;
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        write(&mut out, &bytes)?;
        frames_total += frames as u64;
        let seconds = frames_total as f64 / RATE as f64;
        progress.store(((seconds / duration).min(1.0) * 1000.0) as u32, Ordering::Relaxed);
        if frames < BLOCK || seconds >= MAX_SECONDS {
            break;
        }
    }

    let data_bytes = (frames_total * 4).min(u32::MAX as u64 - 36) as u32;
    let mut header = Vec::with_capacity(44);
    header.extend_from_slice(b"RIFF");
    header.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    header.extend_from_slice(b"WAVEfmt ");
    header.extend_from_slice(&16u32.to_le_bytes());
    header.extend_from_slice(&1u16.to_le_bytes()); // PCM
    header.extend_from_slice(&2u16.to_le_bytes()); // channels
    header.extend_from_slice(&RATE.to_le_bytes());
    header.extend_from_slice(&(RATE * 4).to_le_bytes()); // bytes per second
    header.extend_from_slice(&4u16.to_le_bytes()); // block align
    header.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    header.extend_from_slice(b"data");
    header.extend_from_slice(&data_bytes.to_le_bytes());
    out.seek(SeekFrom::Start(0)).map_err(|error| error.to_string())?;
    write(&mut out, &header)?;
    out.flush().map_err(|error| error.to_string())?;
    Ok(frames_total as f64 / RATE as f64)
}
