//! Pictures in the colours video is encoded in.

/// How colour is subsampled in [`to_yuv`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chroma {
    /// Half the width and height: `yuv420p`, for H.264 and HEVC.
    Quarter,
    /// Full resolution: `yuv444p`, for ProRes, which keeps more than 4:2:0.
    Full,
}

impl Chroma {
    /// FFmpeg's name for the planar layout [`to_yuv`] writes.
    pub fn pix_fmt(self) -> &'static str {
        match self {
            Chroma::Quarter => "yuv420p",
            Chroma::Full => "yuv444p",
        }
    }
}

/// BT.709's matrix in limited range, for components in 0..=255, in
/// fractions of 65536: whole numbers, which the compiler makes into vector
/// instructions.
const LUMA: [i32; 3] = [11_966, 40_254, 4_064];
const BLUE: [i32; 3] = [-6_596, -22_188, 28_784];
const RED: [i32; 3] = [28_784, -26_145, -2_639];

/// One component of the pixels in `sum`, that many of them added up as a
/// power of two.
fn component([r, g, b]: [i32; 3], matrix: [i32; 3], zero: i32, power: u32) -> u8 {
    let shift = 16 + power;
    ((matrix[0] * r + matrix[1] * g + matrix[2] * b + (zero << shift) + (1 << (shift - 1))) >> shift) as u8
}

/// Converts an opaque RGBA frame `width` pixels wide to 8-bit planar Y'CbCr with BT.709's matrix in
/// limited range, as video wants, into `out`. Doing this here, on the
/// painters' threads, keeps the pipe to ffmpeg narrow: 4:2:0 is three
/// eighths the size of RGBA.
pub fn to_yuv(rgba: &[u8], width: usize, chroma: Chroma, out: &mut Vec<u8>) {
    let pixels = rgba.as_chunks::<4>().0;
    let height = pixels.len() / width;
    let one = |[r, g, b, _]: [u8; 4]| [r as i32, g as i32, b as i32];
    let (across, down) = match chroma {
        Chroma::Full => (width, height),
        Chroma::Quarter => (width / 2, height / 2),
    };
    out.resize(width * height + across * down * 2, 0);
    let (luma, rest) = out.split_at_mut(width * height);
    let (blue, red) = rest.split_at_mut(across * down);
    for (out, pixel) in luma.iter_mut().zip(pixels) {
        *out = component(one(*pixel), LUMA, 16, 0);
    }
    match chroma {
        Chroma::Full => {
            for ((blue, red), pixel) in blue.iter_mut().zip(red).zip(pixels) {
                *blue = component(one(*pixel), BLUE, 128, 0);
                *red = component(one(*pixel), RED, 128, 0);
            }
        }
        Chroma::Quarter => {
            // The average of each 2 x 2 block, at its centre (as MPEG-1
            // sites chroma; close enough to MPEG-2's left siting for lines
            // this fine).
            let lines = blue.chunks_exact_mut(across).zip(red.chunks_exact_mut(across));
            for ((blue, red), rows) in lines.zip(pixels.chunks_exact(width * 2)) {
                let (upper, lower) = rows.split_at(width);
                let blocks = upper.as_chunks::<2>().0.iter().zip(lower.as_chunks::<2>().0);
                for ((blue, red), ([a, b], [c, d])) in blue.iter_mut().zip(red).zip(blocks) {
                    let (a, b, c, d) = (one(*a), one(*b), one(*c), one(*d));
                    let sum = [a[0] + b[0] + c[0] + d[0], a[1] + b[1] + c[1] + d[1], a[2] + b[2] + c[2] + d[2]];
                    *blue = component(sum, BLUE, 128, 2);
                    *red = component(sum, RED, 128, 2);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_convert_to_limited_range_bt709() {
        let row = [[0, 0, 0, 255], [0, 0, 0, 255], [255; 4], [255; 4]];
        let mut out = Vec::new();
        to_yuv([row, row].as_flattened().as_flattened(), 4, Chroma::Quarter, &mut out);
        // Black then white luma, then a neutral chroma sample per block.
        assert_eq!(out.len(), 8 + 2 + 2);
        assert_eq!(&out[..4], &[16, 16, 235, 235]);
        assert_eq!(&out[8..], &[128, 128, 128, 128]);
        to_yuv([[255, 0, 0, 255]; 4].as_flattened(), 2, Chroma::Full, &mut out);
        // BT.709 red: Y' 63, Cb 102, Cr 240.
        assert_eq!((out[0], out[4], out[8]), (63, 102, 240));
    }

    #[test]
    fn whole_numbers_convert_as_well_as_fractions() {
        let (kr, kb) = (0.2126f64, 0.0722f64);
        for r in (0..=255).step_by(15) {
            for g in (0..=255).step_by(15) {
                for b in (0..=255).step_by(15) {
                    let [fr, fg, fb] = [r, g, b].map(|part| part as f64);
                    let y = kr * fr + (1.0 - kr - kb) * fg + kb * fb;
                    let wanted = [
                        16.0 + y * 219.0 / 255.0,
                        128.0 + (fb - y) / (2.0 * (1.0 - kb)) * 224.0 / 255.0,
                        128.0 + (fr - y) / (2.0 * (1.0 - kr)) * 224.0 / 255.0,
                    ];
                    let found = [(LUMA, 16), (BLUE, 128), (RED, 128)]
                        .map(|(matrix, zero)| component([r, g, b], matrix, zero, 0) as f64);
                    for (found, wanted) in found.iter().zip(wanted) {
                        assert!((found - wanted).abs() < 0.51, "{r} {g} {b}: {found} for {wanted}");
                    }
                }
            }
        }
    }
}
