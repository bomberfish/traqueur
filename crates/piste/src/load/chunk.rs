//! A forgiving cursor for chunked formats, and helpers their loaders share.
//!
//! [`Reader`](crate::load::reader::Reader) fails a read that runs off the
//! end, which suits fixed headers. Inside the chunks of the later formats
//! libopenmpt carries on instead: a value that is not wholly there reads as
//! zero without moving the cursor, text and skips take what there is. Files
//! with short chunks exist, and loading them the same way needs the same
//! rule, so [`Data`] has it.

use crate::load::reader::{Pcm, decode_text};
use crate::module::{Loop, LoopKind, Module, ORDER_SKIP, Pattern};

/// A cursor over a chunk whose reads never fail.
#[derive(Clone, Copy, Default)]
pub(crate) struct Data<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Data<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Data<'a> {
        Data { data, pos: 0 }
    }

    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len() - self.pos
    }

    pub(crate) fn can_read(&self, count: usize) -> bool {
        self.remaining() >= count
    }

    /// Moves to an absolute offset, or to the end if that is nearer.
    pub(crate) fn seek(&mut self, pos: usize) {
        self.pos = pos.min(self.data.len());
    }

    pub(crate) fn skip(&mut self, count: usize) {
        self.seek(self.pos.saturating_add(count));
    }

    /// Everything from the cursor on, without moving.
    pub(crate) fn rest(&self) -> &'a [u8] {
        &self.data[self.pos..]
    }

    /// Exactly `count` bytes, or `None` (and no movement) if there are fewer.
    pub(crate) fn exact(&mut self, count: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(count)?;
        let bytes = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(bytes)
    }

    /// Up to `count` bytes.
    pub(crate) fn take(&mut self, count: usize) -> &'a [u8] {
        let end = self.pos.saturating_add(count).min(self.data.len());
        let bytes = &self.data[self.pos..end];
        self.pos = end;
        bytes
    }

    /// Up to `count` bytes as a cursor of their own.
    pub(crate) fn sub(&mut self, count: usize) -> Data<'a> {
        Data::new(self.take(count))
    }

    pub(crate) fn u8(&mut self) -> u8 {
        self.exact(1).map_or(0, |b| b[0])
    }

    pub(crate) fn u16le(&mut self) -> u16 {
        self.exact(2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    pub(crate) fn u24le(&mut self) -> u32 {
        self.exact(3).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], 0]))
    }

    pub(crate) fn u32le(&mut self) -> u32 {
        self.exact(4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A text field of up to `width` bytes: to the first NUL, trailing
    /// spaces trimmed, code page 437.
    pub(crate) fn text(&mut self, width: usize) -> String {
        decode_text(self.take(width))
    }

    /// A space-padded text field: NULs inside it read as spaces.
    pub(crate) fn padded_text(&mut self, width: usize) -> String {
        padded_text(self.take(width))
    }
}

/// Decodes a space-padded field, in which a NUL does not end the text.
pub(crate) fn padded_text(bytes: &[u8]) -> String {
    let end = bytes.iter().rposition(|byte| *byte != 0 && *byte != b' ').map_or(0, |last| last + 1);
    let spaced: Vec<u8> = bytes[..end].iter().map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
    decode_text(&spaced)
}

/// Decodes a song message whose lines end in the byte `line_end`.
pub(crate) fn message(bytes: &[u8], line_end: u8) -> String {
    let end = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
    let mut text = String::new();
    for line in bytes[..end].split(|byte| *byte == line_end) {
        if !text.is_empty() {
            text.push('\n');
        }
        let spaced: Vec<u8> = line.iter().map(|byte| if *byte == 0 { b' ' } else { *byte }).collect();
        text.push_str(&decode_text(&spaced));
    }
    text.trim_end().to_string()
}

/// Decodes a song message whose line ends are not known in advance: CR LF
/// pairs, lone CRs or lone LFs all end a line.
pub(crate) fn message_auto(bytes: &[u8]) -> String {
    let end = bytes.iter().rposition(|byte| *byte != 0).map_or(0, |last| last + 1);
    let mut unified = Vec::with_capacity(end);
    let mut index = 0;
    while index < end {
        match bytes[index] {
            b'\r' => {
                unified.push(b'\n');
                if bytes.get(index + 1) == Some(&b'\n') {
                    index += 1;
                }
            }
            byte => unified.push(byte),
        }
        index += 1;
    }
    message(&unified, b'\n')
}

/// A sample loop as libopenmpt sanitises it: the end is pulled inside the
/// sample, and a loop that is then empty is no loop.
pub(crate) fn sample_loop(enabled: bool, ping_pong: bool, start: u32, end: u32, frames: usize) -> Loop {
    let end = end.min(frames.min(u32::MAX as usize) as u32);
    if !enabled || start >= end {
        return Loop::default();
    }
    Loop { kind: if ping_pong { LoopKind::PingPong } else { LoopKind::Forward }, start, end }
}

/// Stores patterns loaded by index, where the file may have left gaps.
/// A gap becomes a placeholder of one empty row, and orders naming it (or
/// a placeholder at the end, which is dropped) become [`ORDER_SKIP`]:
/// libopenmpt skips such orders.
pub(crate) fn store_patterns(module: &mut Module, mut slots: Vec<Option<Pattern>>, keep: usize) {
    while slots.len() > keep && matches!(slots.last(), Some(None)) {
        slots.pop();
    }
    for order in module.orders.iter_mut() {
        if matches!(slots.get(*order as usize), Some(None)) {
            *order = ORDER_SKIP;
        }
    }
    let channels = module.channels;
    module.patterns = slots
        .into_iter()
        .map(|slot| slot.unwrap_or_else(|| Pattern { rows: 1, cells: vec![Default::default(); channels] }))
        .collect();
}

/// Clears keymap entries that name a sample the module does not have.
pub(crate) fn drop_missing_samples(module: &mut Module) {
    let count = module.samples.len();
    for instrument in module.instruments.iter_mut() {
        for entry in instrument.keymap.iter_mut() {
            if entry.1 as usize > count {
                entry.1 = 0;
            }
        }
    }
}

/// Samples up to this long are padded with silence if the file is short,
/// as libopenmpt does; longer ones are cut to the data present.
const PAD_FREELY: usize = 0x40000;
/// The longest sample libopenmpt accepts, in frames.
pub(crate) const MAX_SAMPLE_FRAMES: usize = 0x1000_0000;

/// Limits how much silence a module's samples may be padded with, so a
/// small file cannot ask for gigabytes.
pub(crate) struct PadBudget(usize);

impl PadBudget {
    pub(crate) fn new() -> PadBudget {
        PadBudget(1 << 22)
    }

    /// How many of `wanted` frames may exist when only `present` have data.
    pub(crate) fn grant(&mut self, wanted: usize, present: usize) -> usize {
        if wanted <= present {
            return wanted;
        }
        let padding = (wanted - present).min(self.0);
        self.0 -= padding;
        present + padding
    }
}

/// Decodes `frames` frames of PCM from the start of `bytes`, which may be
/// short. Returns the left and right channels (see [`Pcm::decode`]); they
/// may be shorter than asked for when data is missing.
pub(crate) fn decode_pcm(pcm: Pcm, bytes: &[u8], frames: usize, budget: &mut PadBudget) -> (Vec<i16>, Vec<i16>) {
    let frames = frames.min(MAX_SAMPLE_FRAMES);
    let frame_bytes = pcm.byte_len(1);
    let present = (bytes.len() / frame_bytes).min(frames);
    let frames = if frames > PAD_FREELY { present } else { budget.grant(frames, present) };
    pcm.decode(&bytes[..bytes.len().min(pcm.byte_len(frames))], frames)
}

/// Reads a sample's PCM data at the cursor and moves past it.
pub(crate) fn read_pcm(source: &mut Data, pcm: Pcm, frames: usize, budget: &mut PadBudget) -> (Vec<i16>, Vec<i16>) {
    let frames = frames.min(MAX_SAMPLE_FRAMES);
    let decoded = decode_pcm(pcm, source.rest(), frames, budget);
    source.skip(pcm.byte_len(frames));
    decoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_reads_give_zero_and_stay_put() {
        let mut data = Data::new(&[1, 2, 3]);
        assert_eq!(data.u16le(), 0x0201);
        assert_eq!(data.u16le(), 0);
        assert_eq!(data.pos(), 2);
        assert_eq!(data.u8(), 3);
        assert_eq!(data.u8(), 0);
        data.skip(usize::MAX);
        assert_eq!(data.remaining(), 0);
        assert_eq!(data.take(4), &[] as &[u8]);
        assert!(data.exact(1).is_none());
    }

    #[test]
    fn text_helpers() {
        assert_eq!(padded_text(b"ab\0cd  \0"), "ab cd");
        assert_eq!(padded_text(b"\0\0  "), "");
        assert_eq!(message(b"one\rtwo \r\0\0", b'\r'), "one\ntwo");
    }

    #[test]
    fn messages_with_any_line_end() {
        assert_eq!(message_auto(b"a\r\nb\rc\nd\0"), "a\nb\nc\nd");
    }

    #[test]
    fn loops_are_sanitised() {
        assert_eq!(sample_loop(true, false, 2, 10, 8), Loop { kind: LoopKind::Forward, start: 2, end: 8 });
        assert_eq!(sample_loop(true, true, 8, 10, 8), Loop::default());
        assert_eq!(sample_loop(false, false, 2, 6, 8), Loop::default());
    }

    #[test]
    fn pattern_gaps() {
        let mut module = Module::new(crate::module::Format::It);
        module.channels = 2;
        module.orders = vec![0, 1, 2, 7];
        let pattern = Pattern { rows: 4, cells: vec![Default::default(); 8] };
        store_patterns(&mut module, vec![Some(pattern.clone()), None, Some(pattern), None, None], 4);
        assert_eq!(module.orders, vec![0, ORDER_SKIP, 2, 7]);
        assert_eq!(module.patterns.len(), 4);
        assert_eq!((module.patterns[1].rows, module.patterns[1].cells.len()), (1, 2));
    }

    #[test]
    fn padding_is_budgeted() {
        let mut budget = PadBudget::new();
        let pcm = Pcm::default();
        // Small samples are padded.
        assert_eq!(decode_pcm(pcm, &[1, 2], 4, &mut budget).0, vec![0x100, 0x200, 0, 0]);
        // Large ones are cut to what is there.
        assert_eq!(decode_pcm(pcm, &[1, 2], PAD_FREELY + 1, &mut budget).0.len(), 2);
        // And the budget runs out.
        let mut total = 0;
        for _ in 0..40 {
            total += decode_pcm(pcm, &[], PAD_FREELY, &mut budget).0.len();
        }
        assert!(total <= 1 << 22);
    }
}
