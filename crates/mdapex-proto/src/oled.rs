//! The 128×40 monochrome OLED: 1 bit per pixel, 16 bytes per row, most significant bit leftmost.
//!
//! This is the packing of the image stored in a profile (PROTOCOL.md, "OLED", ✅ from a captured
//! slot). [`Frame`] holds one such image and converts to and from 8-bit images:
//! - [`fit_luma`] scales a grey image of any size into 128×40, keeping its aspect ratio;
//! - [`luma_from_rgba`] turns RGBA pixels into grey;
//! - [`Frame::from_luma_threshold`] and [`Frame::from_luma_dithered`] turn a 128×40 grey image
//!   into a frame;
//! - [`Frame::to_rgba`] draws a frame back out, for a preview.
//!
//! Nothing here panics on any input: wrong sizes come back as an [`ImageError`].

use std::fmt;

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 40;
pub const FRAME_LEN: usize = WIDTH * HEIGHT / 8;
/// Bytes per pixel row.
pub const ROW_LEN: usize = WIDTH / 8;
/// Pixels in a frame (the length of a 128×40 grey image).
pub const PIXELS: usize = WIDTH * HEIGHT;

/// Whether the pixel at `(x, y)` is lit. Out-of-range coordinates are dark.
pub fn pixel(frame: &[u8; FRAME_LEN], x: usize, y: usize) -> bool {
    if x >= WIDTH || y >= HEIGHT {
        return false;
    }
    frame[y * (WIDTH / 8) + x / 8] & (0x80 >> (x % 8)) != 0
}

/// Render a frame as text, two pixel rows per line using half-block characters.
pub fn to_text(frame: &[u8; FRAME_LEN]) -> String {
    let mut out = String::with_capacity((WIDTH + 1) * HEIGHT / 2 * 3);
    for y in (0..HEIGHT).step_by(2) {
        for x in 0..WIDTH {
            out.push(match (pixel(frame, x, y), pixel(frame, x, y + 1)) {
                (false, false) => ' ',
                (true, false) => '▀',
                (false, true) => '▄',
                (true, true) => '█',
            });
        }
        out.push('\n');
    }
    out
}

/// White, opaque: the usual colour of a lit pixel in [`Frame::to_rgba`].
pub const LIT_WHITE: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
/// Black, opaque: the usual colour of a dark pixel in [`Frame::to_rgba`].
pub const UNLIT_BLACK: [u8; 4] = [0x00, 0x00, 0x00, 0xFF];
/// Grey level at and above which [`Frame::from_luma_threshold`] lights a pixel, if in doubt.
pub const DEFAULT_THRESHOLD: u8 = 128;

/// An image that cannot be converted.
#[derive(Debug, PartialEq, Eq)]
pub enum ImageError {
    /// The pixel buffer has the wrong number of bytes for the size given.
    Length { expected: usize, got: usize },
    /// A width or height of zero, or a size whose byte count does not fit in memory.
    Dimensions { width: usize, height: usize },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::Length { expected, got } => {
                write!(f, "image has {got} bytes, expected {expected}")
            }
            ImageError::Dimensions { width, height } => {
                write!(f, "image size {width}×{height} is not usable")
            }
        }
    }
}

impl std::error::Error for ImageError {}

/// Byte count of a `width × height` image with `bytes_per_pixel`, or an error for a zero or
/// overflowing size.
fn image_len(width: usize, height: usize, bytes_per_pixel: usize) -> Result<usize, ImageError> {
    let bad = ImageError::Dimensions { width, height };
    if width == 0 || height == 0 {
        return Err(bad);
    }
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(bytes_per_pixel))
        .ok_or(bad)
}

fn check_len(data: &[u8], expected: usize) -> Result<(), ImageError> {
    if data.len() != expected {
        return Err(ImageError::Length {
            expected,
            got: data.len(),
        });
    }
    Ok(())
}

/// One 128×40 OLED image, packed as the keyboard stores it in a profile: row-major, 16 bytes
/// per row, the most significant bit is the leftmost pixel, 1 = lit.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Frame {
    bytes: [u8; FRAME_LEN],
}

impl Default for Frame {
    fn default() -> Frame {
        Frame::blank()
    }
}

impl From<[u8; FRAME_LEN]> for Frame {
    fn from(bytes: [u8; FRAME_LEN]) -> Frame {
        Frame { bytes }
    }
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Frame")
            .field("lit", &self.lit_count())
            .finish_non_exhaustive()
    }
}

impl Frame {
    /// Every pixel dark.
    pub const fn blank() -> Frame {
        Frame {
            bytes: [0; FRAME_LEN],
        }
    }

    /// A frame from its 640 packed bytes (for example a profile's stored image).
    pub fn from_slice(bytes: &[u8]) -> Result<Frame, ImageError> {
        let bytes: [u8; FRAME_LEN] = bytes.try_into().map_err(|_| ImageError::Length {
            expected: FRAME_LEN,
            got: bytes.len(),
        })?;
        Ok(Frame { bytes })
    }

    /// The 640 packed bytes, as stored in a profile.
    pub fn as_bytes(&self) -> &[u8; FRAME_LEN] {
        &self.bytes
    }

    /// Whether the pixel at `(x, y)` is lit. Out-of-range coordinates are dark.
    pub fn get(&self, x: usize, y: usize) -> bool {
        pixel(&self.bytes, x, y)
    }

    /// Light or darken the pixel at `(x, y)`. Returns `false` (and changes nothing) when the
    /// coordinates are outside the screen.
    pub fn set(&mut self, x: usize, y: usize, lit: bool) -> bool {
        if x >= WIDTH || y >= HEIGHT {
            return false;
        }
        let byte = &mut self.bytes[y * ROW_LEN + x / 8];
        let bit = 0x80 >> (x % 8);
        if lit {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
        true
    }

    /// Number of lit pixels.
    pub fn lit_count(&self) -> usize {
        self.bytes.iter().map(|b| b.count_ones() as usize).sum()
    }

    /// A frame from a 128×40 grey image (one byte per pixel, row-major, 0 = black): a pixel is
    /// lit when its grey level is at least `threshold`. A threshold of 0 lights every pixel.
    pub fn from_luma_threshold(luma: &[u8], threshold: u8) -> Result<Frame, ImageError> {
        check_len(luma, PIXELS)?;
        let mut f = Frame::blank();
        for (i, &v) in luma.iter().enumerate() {
            if v >= threshold {
                f.set(i % WIDTH, i / WIDTH, true);
            }
        }
        Ok(f)
    }

    /// A frame from a 128×40 grey image with Floyd–Steinberg error diffusion, so that mid greys
    /// become a pattern with the same average brightness. Pixels are scanned left to right, top
    /// to bottom; a pixel is lit when its grey level plus the error carried to it is at least 128.
    pub fn from_luma_dithered(luma: &[u8]) -> Result<Frame, ImageError> {
        check_len(luma, PIXELS)?;
        let mut f = Frame::blank();
        // Error carried into the current and the next row, in sixteenths of a grey level, with
        // one spare column on each side so the edges need no special case. Values are kept in
        // sixteenths too, and each pixel's error is split so that the four shares add up to it
        // exactly: nothing is lost to rounding.
        let mut this_row = [0i32; WIDTH + 2];
        let mut next_row = [0i32; WIDTH + 2];
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                let value = (luma[y * WIDTH + x] as i32 * 16 + this_row[x + 1]).clamp(0, 255 * 16);
                let lit = value >= 128 * 16;
                f.set(x, y, lit);
                let err = value - if lit { 255 * 16 } else { 0 };
                // 7/16 to the right, 3/16 below left, 5/16 below, 1/16 below right; the share
                // below takes whatever rounding leaves over.
                let share = |n: i32| (err * n + 8).div_euclid(16);
                let (right, below_left, below_right) = (share(7), share(3), share(1));
                this_row[x + 2] += right;
                next_row[x] += below_left;
                next_row[x + 1] += err - right - below_left - below_right;
                next_row[x + 2] += below_right;
            }
            this_row = next_row;
            next_row = [0; WIDTH + 2];
        }
        Ok(f)
    }

    /// The frame as 128×40 RGBA pixels (row-major, 4 bytes each), lit pixels in `lit` and dark
    /// ones in `unlit`. [`LIT_WHITE`] and [`UNLIT_BLACK`] give the usual white on black.
    pub fn to_rgba(&self, lit: [u8; 4], unlit: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(PIXELS * 4);
        for y in 0..HEIGHT {
            for x in 0..WIDTH {
                out.extend_from_slice(if self.get(x, y) { &lit } else { &unlit });
            }
        }
        out
    }

    /// Render as text, two pixel rows per line (see [`to_text`]).
    pub fn to_text(&self) -> String {
        to_text(&self.bytes)
    }
}

/// Grey levels of an RGBA image (4 bytes per pixel, row-major). Uses the Rec. 601 weights and
/// treats transparency as black, the colour of a dark OLED pixel.
pub fn luma_from_rgba(rgba: &[u8], width: usize, height: usize) -> Result<Vec<u8>, ImageError> {
    check_len(rgba, image_len(width, height, 4)?)?;
    Ok(rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let grey = (299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32 + 500) / 1000;
            ((grey * p[3] as u32 + 127) / 255) as u8
        })
        .collect())
}

/// Scale a grey image of any size into the 128×40 screen: the aspect ratio is kept, the picture
/// is centred and the bars left over are black. Shrinking averages each block of source pixels
/// (a box filter); enlarging repeats pixels (nearest neighbour). Returns 128×40 grey levels,
/// ready for [`Frame::from_luma_threshold`] or [`Frame::from_luma_dithered`].
pub fn fit_luma(luma: &[u8], width: usize, height: usize) -> Result<Vec<u8>, ImageError> {
    check_len(luma, image_len(width, height, 1)?)?;
    // Size of the picture on the screen; u128 so that no product can overflow.
    let (w, h) = (width as u128, height as u128);
    let (sw, sh) = (WIDTH as u128, HEIGHT as u128);
    let (dw, dh) = if w * sh >= h * sw {
        (sw, ((h * sw + w / 2) / w).clamp(1, sh))
    } else {
        (((w * sh + h / 2) / h).clamp(1, sw), sh)
    };
    let (ox, oy) = ((sw - dw) / 2, (sh - dh) / 2);
    // Source range `[start, end)` behind destination pixel `d` of `dn`, along a side of `n`.
    // Enlarging takes the one source pixel under the centre of `d`, so that a scale that is not
    // a whole number still repeats pixels rather than blending neighbours into grey seams.
    let span = |d: u128, dn: u128, n: u128| {
        if dn > n {
            let start = ((2 * d + 1) * n / (2 * dn)).min(n - 1);
            return (start as usize, start as usize + 1);
        }
        let start = d * n / dn;
        let end = ((d + 1) * n).div_ceil(dn).max(start + 1).min(n);
        (start as usize, end as usize)
    };
    let mut out = vec![0u8; PIXELS];
    for dy in 0..dh {
        let (y0, y1) = span(dy, dh, h);
        for dx in 0..dw {
            let (x0, x1) = span(dx, dw, w);
            let mut sum: u128 = 0;
            for row in luma[y0 * width..y1 * width].chunks_exact(width) {
                sum += row[x0..x1].iter().map(|&v| v as u128).sum::<u128>();
            }
            let count = ((y1 - y0) * (x1 - x0)) as u128;
            out[(oy + dy) as usize * WIDTH + (ox + dx) as usize] =
                ((sum + count / 2) / count) as u8;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msb_is_leftmost() {
        let mut f = [0u8; FRAME_LEN];
        f[0] = 0x80;
        f[16] = 0x01;
        assert!(pixel(&f, 0, 0));
        assert!(!pixel(&f, 1, 0));
        assert!(pixel(&f, 7, 1));
        assert!(!pixel(&f, 200, 0));
    }

    #[test]
    fn text_has_twenty_lines() {
        assert_eq!(to_text(&[0; FRAME_LEN]).lines().count(), HEIGHT / 2);
    }

    fn only(x: usize, y: usize) -> Frame {
        let mut f = Frame::blank();
        assert!(f.set(x, y, true));
        f
    }

    #[test]
    fn bit_order() {
        // (0,0) is bit 7 of byte 0; (8,0) starts byte 1; (0,1) starts byte 16 (16 bytes a row).
        let cases = [
            ((0, 0), 0, 0x80),
            ((7, 0), 0, 0x01),
            ((8, 0), 1, 0x80),
            ((0, 1), 16, 0x80),
            ((127, 39), 639, 0x01),
        ];
        for ((x, y), byte, bit) in cases {
            let f = only(x, y);
            let mut expected = [0u8; FRAME_LEN];
            expected[byte] = bit;
            assert_eq!(f.as_bytes(), &expected, "pixel ({x},{y})");
            assert!(f.get(x, y));
            assert_eq!(f.lit_count(), 1);
        }
    }

    #[test]
    fn set_and_get() {
        let mut f = Frame::blank();
        assert!(!f.set(WIDTH, 0, true));
        assert!(!f.set(0, HEIGHT, true));
        assert_eq!(f, Frame::blank());
        assert!(f.set(3, 2, true));
        assert!(f.set(4, 2, true));
        assert!(f.set(3, 2, false));
        assert!(!f.get(3, 2) && f.get(4, 2));
        assert!(!f.get(usize::MAX, usize::MAX));
    }

    #[test]
    fn bytes_round_trip() {
        let bytes: [u8; FRAME_LEN] = std::array::from_fn(|i| (i * 37 + 11) as u8);
        let f = Frame::from(bytes);
        assert_eq!(f.as_bytes(), &bytes);
        assert_eq!(Frame::from_slice(&bytes).unwrap(), f);
        assert_eq!(f.to_text(), to_text(&bytes));
        assert_eq!(
            Frame::from_slice(&bytes[1..]),
            Err(ImageError::Length {
                expected: FRAME_LEN,
                got: FRAME_LEN - 1
            })
        );
        assert!(Frame::from_slice(&[]).is_err());
    }

    #[test]
    fn rgba_round_trip() {
        let bytes: [u8; FRAME_LEN] = std::array::from_fn(|i| (i * 101 + 7) as u8);
        let f = Frame::from(bytes);
        let rgba = f.to_rgba(LIT_WHITE, UNLIT_BLACK);
        assert_eq!(rgba.len(), PIXELS * 4);
        assert_eq!(
            &rgba[..4],
            if f.get(0, 0) {
                &LIT_WHITE
            } else {
                &UNLIT_BLACK
            }
        );
        let luma = luma_from_rgba(&rgba, WIDTH, HEIGHT).unwrap();
        assert!(luma.iter().all(|&v| v == 0 || v == 255));
        assert_eq!(
            Frame::from_luma_threshold(&luma, DEFAULT_THRESHOLD).unwrap(),
            f
        );
        assert_eq!(
            Frame::from_luma_dithered(&luma).unwrap(),
            f,
            "pure black and white need no dithering"
        );
        // Custom colours land on the right pixels.
        let red = [0xFF, 0, 0, 0xFF];
        let clear = [0, 0, 0, 0];
        let one = only(1, 0).to_rgba(red, clear);
        assert_eq!(&one[..8], &[0, 0, 0, 0, 0xFF, 0, 0, 0xFF]);
    }

    #[test]
    fn all_black_and_all_white() {
        let black = vec![0u8; PIXELS];
        let white = vec![255u8; PIXELS];
        assert_eq!(
            Frame::from_luma_threshold(&black, DEFAULT_THRESHOLD)
                .unwrap()
                .lit_count(),
            0
        );
        assert_eq!(
            Frame::from_luma_threshold(&white, DEFAULT_THRESHOLD)
                .unwrap()
                .lit_count(),
            PIXELS
        );
        assert_eq!(Frame::from_luma_dithered(&black).unwrap().lit_count(), 0);
        assert_eq!(
            Frame::from_luma_dithered(&white).unwrap().lit_count(),
            PIXELS
        );
        assert!(
            Frame::from_luma_threshold(&white, 255)
                .unwrap()
                .as_bytes()
                .iter()
                .all(|&b| b == 0xFF)
        );
        assert_eq!(Frame::default(), Frame::blank());
    }

    #[test]
    fn threshold_edges() {
        let grey = |v: u8| vec![v; PIXELS];
        assert_eq!(
            Frame::from_luma_threshold(&grey(127), 128)
                .unwrap()
                .lit_count(),
            0
        );
        assert_eq!(
            Frame::from_luma_threshold(&grey(128), 128)
                .unwrap()
                .lit_count(),
            PIXELS
        );
        assert_eq!(
            Frame::from_luma_threshold(&grey(0), 0).unwrap().lit_count(),
            PIXELS
        );
        assert_eq!(
            Frame::from_luma_threshold(&grey(254), 255)
                .unwrap()
                .lit_count(),
            0
        );
        // One bright pixel at (9, 3) lights exactly that bit.
        let mut luma = grey(0);
        luma[3 * WIDTH + 9] = 200;
        assert_eq!(Frame::from_luma_threshold(&luma, 128).unwrap(), only(9, 3));
    }

    #[test]
    fn dithered_mid_grey_is_half_lit() {
        for (v, lo, hi) in [(128u8, 0.47, 0.53), (64, 0.22, 0.28), (192, 0.72, 0.78)] {
            let lit = Frame::from_luma_dithered(&vec![v; PIXELS])
                .unwrap()
                .lit_count() as f64
                / PIXELS as f64;
            assert!(lit > lo && lit < hi, "grey {v}: {lit}");
        }
        // The pattern is spread out: no row of mid grey is all lit or all dark.
        let f = Frame::from_luma_dithered(&vec![128; PIXELS]).unwrap();
        for row in f.as_bytes().chunks(ROW_LEN) {
            assert!(row.iter().any(|&b| b != 0) && row.iter().any(|&b| b != 0xFF));
        }
    }

    #[test]
    fn dithering_keeps_the_average() {
        let lit = |v: u8| {
            Frame::from_luma_dithered(&vec![v; PIXELS])
                .unwrap()
                .lit_count()
        };
        // A mid-grey field lights about half the pixels.
        let half = lit(128) as f64 / PIXELS as f64;
        assert!((half - 0.5).abs() < 0.01, "mid grey: {half}");
        // No error is lost to rounding, so the lit count stays within 1% of the screen of what
        // the grey level asks for (the rest leaks off the edges).
        for v in [2u8, 3, 5, 10, 16, 32, 64, 192, 224, 240, 250, 253] {
            let expected = v as f64 * PIXELS as f64 / 255.0;
            let got = lit(v) as f64;
            assert!(
                (got - expected).abs() < 0.01 * PIXELS as f64,
                "grey {v}: {got} lit, expected {expected}"
            );
        }
        // Near-black still lights something and near-white still leaves something dark; dividing
        // each share by 16 and dropping the remainder lost all of it.
        assert!(lit(2) > 0);
        assert!(lit(253) < PIXELS);
    }

    #[test]
    fn wrong_sizes_are_errors() {
        for len in [0, 1, PIXELS - 1, PIXELS + 1, PIXELS * 4] {
            let data = vec![0u8; len];
            let e = ImageError::Length {
                expected: PIXELS,
                got: len,
            };
            assert_eq!(Frame::from_luma_threshold(&data, 128), Err(e));
            assert!(Frame::from_luma_dithered(&data).is_err());
        }
        assert_eq!(
            fit_luma(&[], 0, 5),
            Err(ImageError::Dimensions {
                width: 0,
                height: 5
            })
        );
        assert_eq!(
            fit_luma(&[], 5, 0),
            Err(ImageError::Dimensions {
                width: 5,
                height: 0
            })
        );
        assert_eq!(
            fit_luma(&[], 1, 1),
            Err(ImageError::Length {
                expected: 1,
                got: 0
            })
        );
        assert!(fit_luma(&[0; 4], usize::MAX, 2).is_err());
        assert!(luma_from_rgba(&[0; 3], 1, 1).is_err());
        assert!(luma_from_rgba(&[], usize::MAX / 2, 3).is_err());
        assert!(luma_from_rgba(&[], 0, 0).is_err());
        assert!(
            !ImageError::Dimensions {
                width: 0,
                height: 0
            }
            .to_string()
            .is_empty()
        );
    }

    #[test]
    fn rgba_to_luma() {
        // White, black, red, transparent white, half-transparent white.
        let px = [
            255, 255, 255, 255, 0, 0, 0, 255, 255, 0, 0, 255, 255, 255, 255, 0, 255, 255, 255, 128,
        ];
        assert_eq!(luma_from_rgba(&px, 5, 1).unwrap(), vec![255, 0, 76, 0, 128]);
    }

    #[test]
    fn fit_keeps_exact_size() {
        let luma: Vec<u8> = (0..PIXELS).map(|i| (i * 7) as u8).collect();
        assert_eq!(fit_luma(&luma, WIDTH, HEIGHT).unwrap(), luma);
    }

    #[test]
    fn fit_shrinks_with_a_box_filter() {
        // 256×80 checkerboard of single pixels: every 2×2 block averages to mid grey.
        let luma: Vec<u8> = (0..256 * 80)
            .map(|i| if (i % 256 + i / 256) % 2 == 0 { 0 } else { 255 })
            .collect();
        let out = fit_luma(&luma, 256, 80).unwrap();
        assert!(out.iter().all(|&v| v == 128), "{:?}", &out[..4]);
    }

    #[test]
    fn fit_letterboxes_and_keeps_aspect() {
        // Wide: 128×10 white → full width, 10 rows in the middle (rows 15..25).
        let out = fit_luma(&[255; 128 * 10], 128, 10).unwrap();
        for y in 0..HEIGHT {
            let expected = if (15..25).contains(&y) { 255 } else { 0 };
            assert!(
                out[y * WIDTH..(y + 1) * WIDTH]
                    .iter()
                    .all(|&v| v == expected),
                "row {y}"
            );
        }
        // Square: 1×1 white → a 40×40 block, centred (columns 44..84).
        let out = fit_luma(&[255], 1, 1).unwrap();
        for (i, &v) in out.iter().enumerate() {
            assert_eq!(
                v,
                if (44..84).contains(&(i % WIDTH)) {
                    255
                } else {
                    0
                },
                "pixel {i}"
            );
        }
        // Very tall: 4×400, left half white → one column (never zero), averaged to mid grey.
        let tall: Vec<u8> = (0..4 * 400)
            .map(|i| if i % 4 < 2 { 255 } else { 0 })
            .collect();
        let out = fit_luma(&tall, 4, 400).unwrap();
        let lit: Vec<usize> = (0..WIDTH).filter(|&x| out[x] != 0).collect();
        assert_eq!(lit, vec![63]);
        assert!((0..HEIGHT).all(|y| out[y * WIDTH + 63] == 128));
    }

    #[test]
    fn fit_enlarges_without_grey_seams() {
        // 7×1 stripes stretched to 128×18 (rows 11..29): 128/7 is not a whole number.
        let stripes: Vec<u8> = (0..7).map(|x| if x % 2 == 0 { 255 } else { 0 }).collect();
        let out = fit_luma(&stripes, 7, 1).unwrap();
        assert!(
            out.iter().all(|&v| v == 0 || v == 255),
            "grey pixel in {out:?}"
        );
        // Every source column shows up, in order, as runs of 18 or 19 pixels.
        let row = &out[20 * WIDTH..21 * WIDTH];
        let mut runs = vec![(row[0], 0usize)];
        for &v in row {
            match runs.last_mut() {
                Some((last, n)) if *last == v => *n += 1,
                _ => runs.push((v, 1)),
            }
        }
        assert_eq!(
            runs.iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![255, 0, 255, 0, 255, 0, 255]
        );
        assert!(runs.iter().all(|r| (18..=19).contains(&r.1)), "{runs:?}");
        // A 7×7 checkerboard enlarged to 40×40: still only black and white.
        let board: Vec<u8> = (0..49)
            .map(|i| if (i % 7 + i / 7) % 2 == 0 { 255 } else { 0 })
            .collect();
        let out = fit_luma(&board, 7, 7).unwrap();
        assert!(out.iter().all(|&v| v == 0 || v == 255));
    }

    #[test]
    fn fit_never_panics() {
        // A spread of awkward sizes, with matching and mismatching buffers.
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        for _ in 0..200 {
            let w = (next() % 300) as usize;
            let h = (next() % 120) as usize;
            let data: Vec<u8> = (0..w * h).map(|_| next() as u8).collect();
            if let Ok(out) = fit_luma(&data, w, h) {
                assert_eq!(out.len(), PIXELS);
                Frame::from_luma_dithered(&out).unwrap();
            }
            assert!(fit_luma(&data, w + 1, h).is_err());
            let rgba: Vec<u8> = (0..w * h * 4).map(|_| next() as u8).collect();
            if let Ok(l) = luma_from_rgba(&rgba, w, h) {
                assert_eq!(l.len(), w * h);
            }
        }
    }
}
