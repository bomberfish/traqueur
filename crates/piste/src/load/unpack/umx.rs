//! Unreal Engine packages that hold music (`.umx`): the module file is
//! stored whole inside an object of class `Music`.
//!
//! A package is a header and three tables: names, imports (the classes
//! the package refers to) and exports (its objects). Numbers in the
//! tables are mostly "compact indices", a variable-length signed format.

use crate::load::reader::Reader;
use crate::load::{LoadError, Result};

const SIGNATURE: &[u8] = &[0xC1, 0x83, 0x2A, 0x9E];
const HEADER_LEN: usize = 36;
/// Tables longer than this are not read: no music package comes close.
const MAX_ENTRIES: usize = 1 << 16;

/// A compact index: sign and "more" flags in the first byte's top bits,
/// then six bits, then seven per further byte.
fn index(reader: &mut Reader) -> Result<i32> {
    let first = reader.u8()?;
    let mut value = (first & 0x3F) as u32;
    if first & 0x40 != 0 {
        let mut shift = 6;
        loop {
            let byte = reader.u8()?;
            value |= ((byte & 0x7F) as u32) << shift;
            shift += 7;
            if byte & 0x80 == 0 || shift >= 32 {
                break;
            }
        }
    }
    let magnitude = value.min(i32::MAX as u32) as i32;
    Ok(if first & 0x80 != 0 { -magnitude } else { magnitude })
}

/// One name table entry, lower-cased.
fn name(reader: &mut Reader, version: u16) -> Result<Vec<u8>> {
    if version >= 64 {
        // A length precedes the text; the text is still NUL-terminated.
        if index(reader)? <= 0 {
            return Ok(Vec::new());
        }
    }
    let mut text = Vec::new();
    loop {
        match reader.u8()? {
            0 => break,
            byte => text.push(byte.to_ascii_lowercase()),
        }
    }
    reader.skip(4)?; // flags
    Ok(text)
}

/// Finds the first music object in an Unreal package and returns its
/// data: a module file. [`LoadError::NotThisFormat`] unless `data` starts
/// with the package signature.
pub fn unpack(data: &[u8]) -> Result<Vec<u8>> {
    if data.get(..SIGNATURE.len()) != Some(SIGNATURE) {
        return Err(LoadError::NotThisFormat);
    }
    let file = Reader::new(data);
    let mut header = file;
    header.skip(SIGNATURE.len())?;
    let version = header.u16le()?;
    let _licensee = header.u16le()?;
    let _flags = header.u32le()?;
    let name_count = header.u32le()? as usize;
    let name_offset = header.u32le()? as usize;
    let export_count = header.u32le()? as usize;
    let export_offset = header.u32le()? as usize;
    let import_count = header.u32le()? as usize;
    let import_offset = header.u32le()? as usize;
    if [name_offset, export_offset, import_offset].iter().any(|offset| *offset < HEADER_LEN)
        || [name_count, export_count, import_count].contains(&0)
    {
        return Err(LoadError::Invalid("Unreal package header"));
    }

    // A table the file ends inside of is read as far as it goes.
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut reader = file.at(name_offset)?;
    for _ in 0..name_count.min(MAX_ENTRIES) {
        match name(&mut reader, version) {
            Ok(name) => names.push(name),
            Err(_) => break,
        }
    }
    if !names.iter().any(|name| name == b"music") {
        return Err(LoadError::Unsupported("Unreal package without music"));
    }

    // The name of the class each import stands for.
    let mut classes: Vec<usize> = Vec::new();
    let mut reader = file.at(import_offset)?;
    for _ in 0..import_count.min(MAX_ENTRIES) {
        let entry = (|| -> Result<i32> {
            index(&mut reader)?; // class package
            index(&mut reader)?; // class name
            if version >= 60 {
                reader.skip(4)?; // package
            } else {
                index(&mut reader)?;
            }
            index(&mut reader)
        })();
        match entry {
            Ok(name) if name >= 0 && (name as usize) < names.len() => classes.push(name as usize),
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let mut reader = file.at(export_offset)?;
    for _ in 0..export_count.min(MAX_ENTRIES) {
        // A negative class index is an import, counted from -1.
        let class = index(&mut reader)?;
        index(&mut reader)?; // parent
        if version >= 60 {
            reader.skip(4)?; // group
        }
        let _name = index(&mut reader)?;
        reader.skip(4)?; // flags
        let size = index(&mut reader)?;
        let offset = if size > 0 { index(&mut reader)? } else { 0 };

        let class_name = (class < 0)
            .then(|| classes.get((-(class as i64) - 1) as usize))
            .flatten()
            .and_then(|name| names.get(*name));
        if class_name.map(Vec::as_slice) != Some(b"music") || size <= 0 || offset <= HEADER_LEN as i32 {
            continue;
        }
        let Some(object) = (offset as usize).checked_add(size as usize).and_then(|end| data.get(offset as usize..end))
        else {
            continue;
        };
        if let Ok(music) = music_data(object, version)
            && !music.is_empty()
        {
            return Ok(music.to_vec());
        }
    }
    Err(LoadError::Invalid("Unreal package with no readable music object"))
}

/// The module inside a music object: past the object's properties and a
/// version-dependent preamble, a compact length and the data.
fn music_data(object: &[u8], version: u16) -> Result<&[u8]> {
    let mut reader = Reader::new(object);
    if version < 40 {
        reader.skip(8)?;
    }
    if version < 60 {
        reader.skip(16)?;
    }
    // The property list: a single name, "none", in every file seen.
    index(&mut reader)?;
    if version >= 120 {
        // Unreal Tournament 2003
        index(&mut reader)?;
        reader.skip(8)?;
    } else if version >= 100 {
        // America's Army
        reader.skip(4)?;
        index(&mut reader)?;
        reader.skip(4)?;
    } else if version >= 62 {
        // Unreal Tournament
        index(&mut reader)?;
        reader.skip(4)?;
    } else {
        // Unreal
        index(&mut reader)?;
    }
    let size = index(&mut reader)?;
    if size <= 0 {
        return Err(LoadError::Invalid("Unreal music object size"));
    }
    // An object that ends early still holds a module's beginning.
    Ok(reader.bytes_lenient(size as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compact(value: i32) -> Vec<u8> {
        let mut magnitude = value.unsigned_abs();
        let mut first = (magnitude & 0x3F) as u8 | if value < 0 { 0x80 } else { 0 };
        magnitude >>= 6;
        if magnitude != 0 {
            first |= 0x40;
        }
        let mut out = vec![first];
        while magnitude != 0 {
            let mut byte = (magnitude & 0x7F) as u8;
            magnitude >>= 7;
            if magnitude != 0 {
                byte |= 0x80;
            }
            out.push(byte);
        }
        out
    }

    /// A package of the given version with one object of class `class`
    /// that wraps `payload`.
    fn package(version: u16, class: &str, payload: &[u8]) -> Vec<u8> {
        let names = ["None", class, "Song", "Engine", "Class"];
        let mut name_table = Vec::new();
        for name in names {
            if version >= 64 {
                name_table.extend(compact(name.len() as i32 + 1));
            }
            name_table.extend_from_slice(name.as_bytes());
            name_table.push(0);
            name_table.extend_from_slice(&[0; 4]);
        }
        // One import: the class, by name 1.
        let mut import_table = Vec::new();
        import_table.extend(compact(3));
        import_table.extend(compact(4));
        if version >= 60 {
            import_table.extend_from_slice(&[0; 4]);
        } else {
            import_table.extend(compact(0));
        }
        import_table.extend(compact(1));

        let mut object = Vec::new();
        if version < 40 {
            object.extend_from_slice(&[0; 8]);
        }
        if version < 60 {
            object.extend_from_slice(&[0; 16]);
        }
        object.extend(compact(0)); // property "None"
        if version >= 120 {
            object.extend(compact(0));
            object.extend_from_slice(&[0; 8]);
        } else if version >= 100 {
            object.extend_from_slice(&[0; 4]);
            object.extend(compact(0));
            object.extend_from_slice(&[0; 4]);
        } else if version >= 62 {
            object.extend(compact(0));
            object.extend_from_slice(&[0; 4]);
        } else {
            object.extend(compact(0));
        }
        object.extend(compact(payload.len() as i32));
        object.extend_from_slice(payload);

        let name_offset = HEADER_LEN;
        let import_offset = name_offset + name_table.len();
        let object_offset = import_offset + import_table.len();
        let export_offset = object_offset + object.len();
        let mut export_table = Vec::new();
        export_table.extend(compact(-1)); // class: import 0
        export_table.extend(compact(0));
        if version >= 60 {
            export_table.extend_from_slice(&[0; 4]);
        }
        export_table.extend(compact(2));
        export_table.extend_from_slice(&[0; 4]);
        export_table.extend(compact(object.len() as i32));
        export_table.extend(compact(object_offset as i32));

        let mut out = SIGNATURE.to_vec();
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&[0; 6]);
        for value in [names.len(), name_offset, 1, export_offset, 1, import_offset] {
            out.extend_from_slice(&(value as u32).to_le_bytes());
        }
        out.extend_from_slice(&name_table);
        out.extend_from_slice(&import_table);
        out.extend_from_slice(&object);
        out.extend_from_slice(&export_table);
        out
    }

    #[test]
    fn compact_indices() {
        for value in [0, 1, -1, 63, 64, -64, 8191, 8192, 1 << 20, -(1 << 27), i32::MAX] {
            let bytes = compact(value);
            assert_eq!(index(&mut Reader::new(&bytes)), Ok(value), "{value}");
        }
        assert_eq!(index(&mut Reader::new(&[0x40])), Err(LoadError::Truncated));
        // Five continuation bytes at most.
        assert!(index(&mut Reader::new(&[0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF])).is_ok());
    }

    #[test]
    fn finds_the_music_object() {
        let payload: Vec<u8> = (0..200u8).collect();
        for version in [35, 61, 62, 69, 100, 127] {
            let file = package(version, "Music", &payload);
            assert_eq!(unpack(&file).as_deref(), Ok(payload.as_slice()), "version {version}");
        }
    }

    #[test]
    fn other_packages() {
        assert_eq!(unpack(b"Extended Module: "), Err(LoadError::NotThisFormat));
        assert_eq!(unpack(SIGNATURE), Err(LoadError::Truncated));
        // A sound package: no music in it.
        let sounds = package(69, "Sound", b"RIFF....WAVE");
        assert_eq!(unpack(&sounds), Err(LoadError::Unsupported("Unreal package without music")));
    }

    #[test]
    fn damaged_packages_fail_cleanly() {
        let payload: Vec<u8> = (0..200u8).collect();
        let file = package(69, "Music", &payload);
        for len in 0..file.len() {
            assert!(unpack(&file[..len]).is_err(), "prefix {len}");
        }
        // Any single damaged byte: an error or some data, never a panic.
        for at in 0..file.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut damaged = file.clone();
                damaged[at] ^= flip;
                let _ = unpack(&damaged);
            }
        }
        // An object that claims to run past the end of the file.
        let mut file = package(69, "Music", &payload);
        let last = file.len() - 1;
        file[last] = file[last].wrapping_add(40);
        assert!(unpack(&file).is_err());
    }
}
