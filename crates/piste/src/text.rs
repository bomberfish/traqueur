//! Pattern cells as text, for display.

use crate::module::{Cell, Format, NOTE_CUT, NOTE_FADE, NOTE_OFF, VolCmd};

/// Characters in a formatted cell: `C-5 01v64 A0F`.
pub const CELL_WIDTH: usize = 13;

/// What each character of a formatted cell is, for colouring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Class {
    /// Padding between columns.
    Space = b' ',
    /// A placeholder dot in an empty column.
    Empty = b'.',
    Note = b'n',
    /// Key-off, note cut and note fade.
    Special = b'm',
    Instrument = b'i',
    VolumeEffect = b'u',
    VolumeValue = b'v',
    Effect = b'e',
    Parameter = b'f',
}

const NOTE_NAMES: [&[u8; 2]; 12] =
    [b"C-", b"C#", b"D-", b"D#", b"E-", b"F-", b"F#", b"G-", b"G#", b"A-", b"A#", b"B-"];
const HEX: &[u8; 16] = b"0123456789ABCDEF";
const LETTERS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// The letter a format shows for an effect number, if the cell has one.
pub fn effect_letter(format: Format, cell: &Cell) -> Option<u8> {
    match format {
        Format::Mod | Format::Xm => {
            // (Effects beyond the letters, which converted formats use,
            // show as a question mark.)
            (cell.effect != 0 || cell.param != 0).then(|| LETTERS.get(cell.effect as usize).copied().unwrap_or(b'?'))
        }
        // 28 is `\`, OpenMPT's sliding `Zxx`; effects beyond the letters
        // that converted formats use show as a question mark.
        Format::S3m | Format::It => match cell.effect {
            1..=26 | 28 => Some(b'@' + cell.effect),
            crate::module::EFFECT_NOTE_SLIDE_UP.. => Some(b'?'),
            _ => None,
        },
    }
}

/// Formats a cell as fixed-width text with a class for each character.
pub fn format_cell(format: Format, cell: &Cell) -> ([u8; CELL_WIDTH], [Class; CELL_WIDTH]) {
    let mut text = *b"... .. .. ...";
    let mut class = [Class::Empty; CELL_WIDTH];
    for index in [3, 6, 9] {
        class[index] = Class::Space;
    }

    match cell.note {
        1..=120 => {
            let note = cell.note - 1;
            let name = NOTE_NAMES[(note % 12) as usize];
            text[0] = name[0];
            text[1] = name[1];
            text[2] = b'0' + note / 12;
            class[..3].fill(Class::Note);
        }
        NOTE_OFF => {
            text[..3].copy_from_slice(b"===");
            class[..3].fill(Class::Special);
        }
        NOTE_CUT => {
            text[..3].copy_from_slice(b"^^^");
            class[..3].fill(Class::Special);
        }
        NOTE_FADE => {
            text[..3].copy_from_slice(b"~~~");
            class[..3].fill(Class::Special);
        }
        _ => {}
    }

    if cell.instrument != 0 {
        text[4] = HEX[(cell.instrument >> 4) as usize];
        text[5] = HEX[(cell.instrument & 15) as usize];
        class[4..6].fill(Class::Instrument);
    }

    let letter = match cell.vol_cmd {
        VolCmd::None => None,
        VolCmd::Volume => Some(b'v'),
        VolCmd::Panning => Some(b'p'),
        VolCmd::SlideUp => Some(b'c'),
        VolCmd::SlideDown => Some(b'd'),
        VolCmd::FineUp => Some(b'a'),
        VolCmd::FineDown => Some(b'b'),
        VolCmd::VibratoSpeed => Some(b'u'),
        VolCmd::VibratoDepth => Some(b'h'),
        VolCmd::PanSlideLeft => Some(b'l'),
        VolCmd::PanSlideRight => Some(b'r'),
        VolCmd::TonePorta => Some(b'g'),
        VolCmd::PortaUp => Some(b'f'),
        VolCmd::PortaDown => Some(b'e'),
        // OpenMPT's letter for it.
        VolCmd::Offset => Some(b'o'),
    };
    if let Some(letter) = letter {
        text[6] = letter;
        text[7] = b'0' + (cell.vol / 10).min(9);
        text[8] = b'0' + cell.vol % 10;
        class[6] = Class::VolumeEffect;
        class[7..9].fill(Class::VolumeValue);
    }

    if let Some(letter) = effect_letter(format, cell) {
        text[10] = letter;
        text[11] = HEX[(cell.param >> 4) as usize];
        text[12] = HEX[(cell.param & 15) as usize];
        class[10] = Class::Effect;
        class[11..13].fill(Class::Parameter);
    }

    (text, class)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_format_like_a_tracker() {
        let cell = Cell { note: 61, instrument: 0x1C, vol_cmd: VolCmd::Volume, vol: 64, effect: 1, param: 0x0F };
        let (text, class) = format_cell(Format::It, &cell);
        assert_eq!(&text, b"C-5 1Cv64 A0F");
        assert_eq!(class[0], Class::Note);
        assert_eq!(class[6], Class::VolumeEffect);
        assert_eq!(class[10], Class::Effect);

        let (text, _) = format_cell(Format::Xm, &Cell { effect: 0, param: 0x37, ..Cell::default() });
        assert_eq!(&text, b"... .. .. 037");
        let (text, _) = format_cell(Format::Mod, &Cell::default());
        assert_eq!(&text, b"... .. .. ...");
        let (text, class) = format_cell(Format::It, &Cell { note: NOTE_OFF, ..Cell::default() });
        assert_eq!(&text[..3], b"===");
        assert_eq!(class[0], Class::Special);
    }
}
