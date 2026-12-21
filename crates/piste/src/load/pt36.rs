//! ProTracker 3.6 IFF modules (`.pt36`): an ordinary ProTracker module
//! wrapped in an IFF `FORM` of type `MODL`, with the song's name, tempo
//! and a comment in chunks of their own.
//!
//! The `PTDT` chunk is handed to the MOD loader; the `INFO` chunk then
//! overrides its title and, when the song is timed by the CIA timer
//! rather than the screen refresh, its tempo.

use crate::load::amiga;
use crate::load::amigakit::{Cursor, text};
use crate::load::reader::{LoadError, Result};
use crate::module::Module;

pub fn load(data: &[u8]) -> Result<Module> {
    let mut file = Cursor::new(data);
    let Some(header) = file.take(12) else { return Err(LoadError::NotThisFormat) };
    if &header[..4] != b"FORM" || &header[8..12] != b"MODL" {
        return Err(LoadError::NotThisFormat);
    }

    let mut module: Option<Module> = None;
    let mut version = String::new();
    let mut info: Option<&[u8]> = None;
    let mut comment: Option<Cursor> = None;
    let mut first = true;
    while file.can_read(8) {
        let id = file.array::<4>();
        // Sizes include the chunk's own header, and the first one the
        // form's type as well.
        let size = (file.u32be() as usize).wrapping_sub(if first { 12 } else { 8 });
        first = false;
        let start = file.pos();
        let mut chunk = file.chunk(size);
        if chunk.len() == 0 {
            break;
        }
        match &id {
            b"VERS" => {
                chunk.skip(4);
                if chunk.take(2) == Some(b"PT") && size > 6 {
                    version = text(chunk.take_lenient(size - 6));
                }
            }
            b"INFO" => info = chunk.take(64),
            b"CMNT" => comment = Some(chunk),
            b"PTDT" if module.is_none() => {
                // Files with samples over 64K understate this chunk's
                // size, but it is the last one, so everything up to the
                // largest it could be is the module.
                let end = start.saturating_add(size).saturating_add(65536 * 31).min(data.len());
                // Only the signed 31-sample format is wrapped this way.
                module = data.get(start..end).and_then(|body| amiga::load(body).ok()).filter(|module| module.type_name == "mod");
                if let (Some(module), Some(body)) = (module.as_mut(), data.get(start..end)) {
                    // ProTracker 3.6's own signature: a song that stays
                    // within the Amiga's notes and has no sample that
                    // would freeze ProTracker is held to its pitch range.
                    let amiga_notes = module.patterns.iter().flat_map(|pattern| &pattern.cells).all(|cell| cell.note == 0 || (49..=84).contains(&cell.note));
                    let frozen = body.get(20..950).is_some_and(|headers| {
                        headers.chunks(30).any(|header| header[22..24] != [0, 0] && header[28..30] == [0, 0])
                    });
                    if body.get(1080..1084) == Some(b"PATT") && amiga_notes && !frozen {
                        module.amiga_limits = true;
                    }
                }
            }
            _ => {}
        }
    }
    let Some(mut module) = module else { return Err(LoadError::Invalid("no module inside")) };

    if version.is_empty() {
        version = "3.6".to_string();
    }
    module.tracker = format!("ProTracker {version}");
    if let Some(info) = info {
        let word = |at: usize| u16::from_be_bytes([info[at], info[at + 1]]);
        let (tempo, flags) = (word(40), word(42));
        // Timed by the screen refresh unless this flag is set, in which
        // case the tempo is the song's.
        let vblank = flags & 0x100 == 0;
        if tempo != 0 && !vblank {
            module.initial_tempo = tempo as u32;
        }
        if info[0] != 0 {
            module.title = text(&info[..32]);
        }
    }
    if let Some(mut comment) = comment {
        // The author's name, then the text in lines of 40 characters.
        comment.skip(32);
        let lines: Vec<String> = comment.rest().chunks(40).map(|line| text(line).trim_end().to_string()).collect();
        module.message = lines.join("\n").trim_end().to_string();
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::module::Format;

    fn chunk(id: &[u8; 4], body: &[u8], extra: usize) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&((body.len() + 8 + extra) as u32).to_be_bytes());
        out.extend_from_slice(body);
        out
    }

    /// A one-pattern module signed `M.K.` with one sample.
    fn module() -> Vec<u8> {
        let mut file = vec![0u8; 1084];
        file[..5].copy_from_slice(b"inner");
        file[20..24].copy_from_slice(b"beep");
        file[42..44].copy_from_slice(&4u16.to_be_bytes());
        file[45] = 64;
        file[46..50].copy_from_slice(&[0, 0, 0, 1]);
        file[950] = 1;
        file[1080..1084].copy_from_slice(b"M.K.");
        let mut pattern = vec![0u8; 1024];
        pattern[..4].copy_from_slice(&[0x01, 0xAC, 0x10, 0x00]);
        file.extend(pattern);
        file.extend([1, 2, 3, 4, 5, 6, 7, 8]);
        file
    }

    fn tiny(flags: u16) -> Vec<u8> {
        let mut file = b"FORM\0\0\0\0MODL".to_vec();
        file.extend(chunk(b"VERS", b"\0\0\0\0PT3.61", 4));
        let mut info = [0u8; 64];
        info[..5].copy_from_slice(b"outer");
        info[40..42].copy_from_slice(&140u16.to_be_bytes());
        info[42..44].copy_from_slice(&flags.to_be_bytes());
        file.extend(chunk(b"INFO", &info, 0));
        let mut comment = [b' '; 32 + 80];
        comment[32..37].copy_from_slice(b"hello");
        comment[72..77].copy_from_slice(b"world");
        file.extend(chunk(b"CMNT", &comment, 0));
        file.extend(chunk(b"PTDT", &module(), 0));
        file
    }

    #[test]
    fn loads_the_wrapped_module() {
        let module = load(&tiny(0x100)).unwrap();
        assert_eq!((module.format, module.type_name.as_str()), (Format::Mod, "mod"));
        assert_eq!((module.tracker.as_str(), module.title.as_str()), ("ProTracker 3.61", "outer"));
        assert_eq!(module.initial_tempo, 140);
        assert_eq!(module.message, "hello\nworld");
        assert_eq!((module.channels, module.patterns.len()), (4, 1));
        assert_eq!(module.patterns[0].cells[0].note, 61);
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0x600, 0x700, 0x800]);
        // Timed by the screen refresh: the tempo field is not used.
        assert_eq!(load(&tiny(0)).unwrap().initial_tempo, 125);
    }

    #[test]
    fn truncated_files_still_load() {
        let file = tiny(0x100);
        let module = load(&file[..file.len() - 3]).unwrap();
        assert_eq!(module.samples[0].data, [0x100, 0x200, 0x300, 0x400, 0x500, 0, 0, 0]);
        for length in 0..file.len() {
            if let Ok(module) = load(&file[..length]) {
                assert!(module.patterns.iter().all(|pattern| pattern.cells.len() == pattern.rows * module.channels));
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        assert_eq!(load(b"").unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(&[0x55; 4096]).unwrap_err(), LoadError::NotThisFormat);
        assert_eq!(load(b"FORM\0\0\0\0AIFF").unwrap_err(), LoadError::NotThisFormat);
        assert!(matches!(load(b"FORM\0\0\0\0MODL"), Err(LoadError::Invalid(_))));
    }
}
