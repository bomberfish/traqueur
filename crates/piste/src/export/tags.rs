//! Tags. Vorbis and Opus files get theirs from the encoder (see
//! `vorbis_comments`); the others have them written by lofty once the
//! sound is in place: RIFF INFO and ID3v2 for WAV, Vorbis comments for
//! FLAC, ID3v2 for MP3, and an iTunes `ilst` for M4A.

use lofty::config::WriteOptions;
use lofty::id3::v2::Id3v2Tag;
use lofty::iff::wav::RiffInfoList;
use lofty::io::FileLike;
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst};
use lofty::ogg::tag::VorbisComments;
use lofty::tag::{ItemKey, Tag, TagExt, TagType};

use super::codecs::Finished;
use super::{Error, Kind, Metadata};

/// Song messages are cut to this many bytes: some tag formats cap a field,
/// and no player shows more.
const LONGEST_VALUE: usize = 32_000;

/// A tag value without control characters other than line breaks, and not
/// overlong.
fn clean(value: &str) -> String {
    let mut text: String = value.chars().filter(|&c| c == '\n' || !c.is_control()).collect();
    if text.len() > LONGEST_VALUE {
        let mut end = LONGEST_VALUE;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text.trim().to_string()
}

/// A free-form field name as Vorbis comments allow: printable ASCII
/// without `=`.
fn clean_key(key: &str) -> String {
    key.chars().filter(|&c| (' '..='}').contains(&c) && c != '=').collect::<String>().trim().to_string()
}

/// The standard fields, by lofty's names for them, with their values.
fn fields(metadata: &Metadata) -> Vec<(ItemKey, String)> {
    let track = metadata.track.map(|track| track.to_string()).unwrap_or_default();
    [
        (ItemKey::TrackTitle, &metadata.title),
        (ItemKey::TrackArtist, &metadata.artist),
        (ItemKey::AlbumTitle, &metadata.album),
        (ItemKey::Comment, &metadata.comment),
        (ItemKey::RecordingDate, &metadata.date),
        (ItemKey::TrackNumber, &track),
        (ItemKey::Genre, &metadata.genre),
        (ItemKey::EncoderSoftware, &metadata.encoder),
    ]
    .into_iter()
    .map(|(key, value)| (key, clean(value)))
    .filter(|(_, value)| !value.is_empty())
    .collect()
}

fn extras(metadata: &Metadata) -> impl Iterator<Item = (String, String)> + '_ {
    metadata
        .extra
        .iter()
        .map(|(key, value)| (clean_key(key), clean(value)))
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
}

/// The standard fields as a tag of the given type.
fn generic(tag_type: TagType, metadata: &Metadata) -> Tag {
    let mut tag = Tag::new(tag_type);
    for (key, value) in fields(metadata) {
        tag.insert_text(key, value);
    }
    tag
}

/// Every tag as a Vorbis comment, for FLAC, Vorbis and Opus.
pub(super) fn vorbis_comments(metadata: &Metadata) -> Vec<(String, String)> {
    let mut comments: Vec<(String, String)> = fields(metadata)
        .into_iter()
        .filter_map(|(key, value)| Some((key.map_key(TagType::VorbisComments)?.to_string(), value)))
        .collect();
    comments.extend(extras(metadata).map(|(key, value)| (key.to_ascii_uppercase(), value)));
    comments
}

fn id3v2(metadata: &Metadata) -> Id3v2Tag {
    let mut tag = Id3v2Tag::from(generic(TagType::Id3v2, metadata));
    for (key, value) in extras(metadata) {
        tag.insert_user_text(key, value);
    }
    tag
}

/// Writes one tag. lofty looks at the file from where it is to see what
/// kind it is, which has to be the start.
fn save<F: FileLike>(tag: &impl TagExt, file: &mut F) -> Result<(), Error> {
    file.rewind()?;
    tag.save_to(file, WriteOptions::default()).map_err(|error| Error::Tags(error.to_string()))
}

/// Writes the tags into a finished file.
pub(super) fn write<F>(file: &mut F, kind: Kind, metadata: &Metadata, finished: &Finished) -> Result<(), Error>
where
    F: FileLike,
{
    match kind {
        Kind::Wav => {
            // RIFF INFO is what Windows and most editors read, but it has
            // only a few fixed fields; the ID3v2 chunk carries everything.
            save(&RiffInfoList::from(generic(TagType::RiffInfo, metadata)), file)?;
            save(&id3v2(metadata), file)?;
        }
        Kind::Mp3 => save(&id3v2(metadata), file)?,
        Kind::Flac => {
            let mut tag = VorbisComments::default();
            tag.set_vendor(String::from("piste"));
            for (key, value) in vorbis_comments(metadata) {
                tag.push(key, value);
            }
            save(&tag, file)?;
        }
        Kind::Aac => {
            if let Some((delay, _, frames)) = finished.gapless {
                let mut whole = Vec::new();
                file.rewind()?;
                file.read_to_end(&mut whole)?;
                if super::declare_delay(&mut whole, delay, frames, super::RATE).is_some() {
                    file.rewind()?;
                    file.write_all(&whole)?;
                }
            }
            let mut tag = Ilst::from(generic(TagType::Mp4Ilst, metadata));
            let mut freeform = |name: &str, value: String| {
                let ident = AtomIdent::Freeform { mean: "com.apple.iTunes".into(), name: name.to_string().into() };
                tag.insert(Atom::new(ident, AtomData::UTF8(value)));
            };
            for (key, value) in extras(metadata) {
                freeform(&key, value);
            }
            if let Some((delay, padding, frames)) = finished.gapless {
                // iTunes' gapless information: the encoder's delay, the
                // padding at the end and the length, in hexadecimal.
                let mut value = format!(" 00000000 {delay:08X} {padding:08X} {frames:016X}");
                value.push_str(&" 00000000".repeat(8));
                freeform("iTunSMPB", value);
            }
            save(&tag, file)?;
        }
        // Written by the encoder with the stream's headers.
        Kind::Vorbis | Kind::Opus => {}
    }
    Ok(())
}
