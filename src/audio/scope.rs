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
    /// One ring per module channel; empty when channels are not tapped.
    channels: Vec<Box<[f32]>>,
}

fn ring() -> Box<[f32]> {
    vec![0.0; SCOPE_CAPACITY].into_boxed_slice()
}

impl ScopeStore {
    pub fn new() -> Self {
        ScopeStore { generation: 0, end: 0, master: [ring(), ring()], channels: Vec::new() }
    }

    /// Starts over for a new module with `channels` tapped channels.
    pub(super) fn reset(&mut self, generation: u64, channels: usize) {
        self.generation = generation;
        self.channels.resize_with(channels, ring);
        for ring in &mut self.channels {
            ring.fill(0.0);
        }
    }

    /// Appends a block. `taps` holds one plane of `stride` frames per
    /// channel, of which the first `left.len()` are valid.
    pub(super) fn write(&mut self, frame: u64, left: &[f32], right: &[f32], taps: &[f32], stride: usize) {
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
        channel < self.channels.len()
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Copies the window of `out.len()` frames ending at absolute frame
    /// `end` (exclusive) from the master bus. Frames outside the stored
    /// history read as silence.
    pub fn read_master(&self, side: usize, end: u64, out: &mut [f32]) {
        self.read(&self.master[side], end, out);
    }

    /// Like [`Self::read_master`] for one channel. Returns `false` when the
    /// channel is not tapped.
    pub fn read_channel(&self, channel: usize, end: u64, out: &mut [f32]) -> bool {
        match self.channels.get(channel) {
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
