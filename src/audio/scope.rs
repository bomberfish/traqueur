//! Circular sample history for the oscilloscopes, addressed by absolute
//! output frame so readers can ask for "the window ending at the playhead".

/// Samples of history kept per source (about 0.68 s at 48 kHz).
pub const SCOPE_CAPACITY: usize = 1 << 15;
const MASK: usize = SCOPE_CAPACITY - 1;

pub struct ScopeStore {
    pub generation: u64,
    /// One past the newest absolute frame written.
    pub end: u64,
    master: [Box<[f32]>; 2],
    /// `sides` rings per module channel; empty when channels are not tapped.
    channels: Vec<Box<[f32]>>,
    /// Two where each channel's left and right are kept, or else one.
    sides: usize,
}

fn ring() -> Box<[f32]> {
    vec![0.0; SCOPE_CAPACITY].into_boxed_slice()
}

impl ScopeStore {
    pub fn new() -> Self {
        ScopeStore { generation: 0, end: 0, master: [ring(), ring()], channels: Vec::new(), sides: 1 }
    }

    /// Starts over for a new module with `channels` tapped channels, each
    /// tapped in `stereo` or not.
    pub fn reset(&mut self, generation: u64, channels: usize, stereo: bool) {
        self.generation = generation;
        self.sides = if stereo { 2 } else { 1 };
        self.channels.resize_with(channels * self.sides, ring);
        for ring in &mut self.channels {
            ring.fill(0.0);
        }
    }

    /// Appends a block. `taps` holds one plane of `stride` frames per
    /// channel, or a left and a right one where they are in stereo, of which the first `left.len()` are valid.
    pub fn write(&mut self, frame: u64, left: &[f32], right: &[f32], taps: &[f32], stride: usize) {
        let frames = left.len();
        let start = frame as usize & MASK;
        copy_in(&mut self.master[0], start, left);
        copy_in(&mut self.master[1], start, right);
        for (ring, plane) in self.channels.iter_mut().zip(taps.chunks_exact(stride.max(1))) {
            copy_in(ring, start, &plane[..frames]);
        }
        self.end = frame + frames as u64;
    }

    pub fn has_channel(&self, channel: usize) -> bool {
        channel < self.channel_count()
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len() / self.sides
    }

    /// Whether the channels are tapped in stereo.
    pub fn in_stereo(&self) -> bool {
        self.sides == 2
    }

    /// Copies the window of `out.len()` frames ending at absolute frame
    /// `end` (exclusive) from the master bus. Frames outside the stored
    /// history read as silence.
    pub fn read_master(&self, side: usize, end: u64, out: &mut [f32]) {
        self.read(&self.master[side], end, out);
    }

    /// Like [`Self::read_master`] for one side of a channel; both sides are
    /// the same where the channels are tapped in mono. Returns `false` when
    /// the channel is not tapped.
    pub fn read_channel(&self, channel: usize, side: usize, end: u64, out: &mut [f32]) -> bool {
        match self.channels.get(channel * self.sides + side.min(self.sides - 1)) {
            Some(ring) => {
                self.read(ring, end, out);
                true
            }
            _ => {
                out.fill(0.0);
                false
            }
        }
    }

    fn read(&self, ring: &[f32], end: u64, out: &mut [f32]) {
        let oldest = self.end.saturating_sub(SCOPE_CAPACITY as u64) as i64;
        let newest = self.end as i64;
        let first = end as i64 - out.len() as i64;
        for (offset, sample) in out.iter_mut().enumerate() {
            let frame = first + offset as i64;
            *sample = if frame < oldest || frame >= newest || frame < 0 {
                0.0
            } else {
                ring[frame as usize & MASK]
            };
        }
    }
}

impl Default for ScopeStore {
    fn default() -> Self {
        Self::new()
    }
}

fn copy_in(ring: &mut [f32], start: usize, samples: &[f32]) {
    let first = samples.len().min(SCOPE_CAPACITY - start);
    ring[start..start + first].copy_from_slice(&samples[..first]);
    let rest = samples.len() - first;
    ring[..rest].copy_from_slice(&samples[first..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_side_of_a_channel_is_kept() {
        let mut store = ScopeStore::new();
        store.reset(1, 2, true);
        assert!(store.in_stereo() && store.channel_count() == 2 && !store.has_channel(2));
        let taps: Vec<f32> = [1.0, 2.0, 3.0, 4.0].into_iter().flat_map(|value| [value; 8]).collect();
        store.write(0, &[0.0; 8], &[0.0; 8], &taps, 8);
        let mut out = [0.0; 4];
        for (channel, side, value) in [(0, 0, 1.0), (0, 1, 2.0), (1, 0, 3.0), (1, 1, 4.0)] {
            assert!(store.read_channel(channel, side, 8, &mut out));
            assert_eq!(out, [value; 4]);
        }
        assert!(!store.read_channel(2, 0, 8, &mut out));

        // In mono, both sides are the one there is.
        store.reset(2, 2, false);
        assert!(!store.in_stereo() && store.channel_count() == 2);
        store.write(8, &[0.0; 8], &[0.0; 8], &taps[..16], 8);
        for side in 0..2 {
            assert!(store.read_channel(1, side, 16, &mut out));
            assert_eq!(out, [2.0; 4]);
        }
    }
}
