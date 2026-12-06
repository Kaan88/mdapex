//! The 128×40 monochrome OLED: 1 bit per pixel, 16 bytes per row, most significant bit leftmost.

pub const WIDTH: usize = 128;
pub const HEIGHT: usize = 40;
pub const FRAME_LEN: usize = WIDTH * HEIGHT / 8;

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
}
