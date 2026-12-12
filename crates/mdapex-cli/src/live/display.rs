//! Volatile OLED and RGB commands. A dry run previews the report without opening the keyboard.

use std::fs::File;
use std::io::{BufRead, BufReader, Seek};
use std::path::PathBuf;

use clap::Subcommand;
use mdapex_device::transport::ExchangeStats;
use mdapex_device::{LiveKeyboard, Transport};
use mdapex_proto::command::{self, FEATURE_LEN, OUTPUT_LEN, Rgb};
use mdapex_proto::keys::Key;
use mdapex_proto::oled::{self, DEFAULT_THRESHOLD, Frame, HEIGHT, WIDTH};

use crate::Result;

#[derive(Subcommand)]
pub enum Action {
    /// Show a temporary OLED orientation pattern (`1F 81`).
    OledTest {
        /// Send the leftmost pixel of each byte in its least significant bit.
        #[arg(long)]
        lsb_first: bool,
    },
    /// Fit a PNG image to the OLED and show it temporarily (`1F 81`).
    OledImage {
        path: PathBuf,
        /// Minimum grey level for a pixel to light (default: 128).
        #[arg(long, conflicts_with = "dither")]
        threshold: Option<u8>,
        /// Use Floyd–Steinberg dithering to show mid-tones.
        #[arg(long)]
        dither: bool,
        /// Send the leftmost pixel of each byte in its least significant bit.
        #[arg(long)]
        lsb_first: bool,
    },
    /// Return to the profile OLED image (`1F 82`).
    OledRestore,
    /// Set one key's temporary RGB colour (`40`).
    RgbKey {
        /// Key name, e.g. A, Esc or Space.
        key: String,
        /// Six hexadecimal digits, e.g. FF0000 for red.
        #[arg(value_name = "RRGGBB", value_parser = parse_rgb)]
        colour: Rgb,
    },
    /// Return to onboard lighting (`41`).
    RgbClear,
}

impl Action {
    pub(super) fn run<T: Transport>(self, kb: Option<&mut LiveKeyboard<T>>) -> Result<()> {
        let verb = if kb.is_some() {
            "sending"
        } else {
            "would send"
        };
        match self {
            Self::OledTest { lsb_first } => show_frame(&orientation_pattern(), lsb_first, kb)?,
            Self::OledImage {
                path,
                threshold,
                dither,
                lsb_first,
            } => {
                let load = || load_png(BufReader::new(File::open(&path)?), threshold, dither);
                let frame = load().map_err(|e| format!("{}: {e}", path.display()))?;
                show_frame(&frame, lsb_first, kb)?;
            }
            Self::OledRestore => {
                let r = command::oled_stop_direct_write();
                println!(
                    "{verb} (output, {OUTPUT_LEN} bytes): {} + 62 zero bytes",
                    super::hex(&r[..2])
                );
                if let Some(kb) = kb {
                    let reply = kb.restore_oled();
                    print_observed_input(kb.last_exchange());
                    let reply = reply?;
                    println!("sent 1f 82; reply {}", super::hex(&reply[..8]));
                }
            }
            Self::RgbKey { key, colour } => {
                let key = Key::from_name(&key).ok_or_else(|| format!("unknown key {key:?}"))?;
                let colours = [(key, colour)];
                let r = command::rgb_direct(&colours)?;
                println!(
                    "{verb} (feature, {FEATURE_LEN} bytes): {} + 638 zero bytes",
                    super::hex(&r[..6])
                );
                if let Some(kb) = kb {
                    let sent = kb.set_live_rgb(&colours);
                    print_observed_input(kb.last_exchange());
                    sent?;
                    println!("sent 40; keyboard still answers 90");
                }
            }
            Self::RgbClear => {
                let r = command::rgb_clear();
                println!(
                    "{verb} (output, {OUTPUT_LEN} bytes): {} + 63 zero bytes",
                    super::hex(&r[..1])
                );
                if let Some(kb) = kb {
                    let reply = kb.clear_rgb();
                    print_observed_input(kb.last_exchange());
                    let reply = reply?;
                    println!("sent 41; reply {}", super::hex(&reply));
                }
            }
        }
        Ok(())
    }
}

fn print_observed_input(stats: &ExchangeStats) {
    for (when, reports) in [
        ("queued before output", &stats.drained),
        ("while waiting for reply", &stats.strays),
        ("after matching reply", &stats.trailing),
    ] {
        for report in reports {
            println!(
                "input {when} ({} bytes) {}",
                report.len(),
                super::hex(report)
            );
        }
    }
    if let Some(error) = &stats.trailing_error {
        eprintln!("trailing input observation failed ({error})");
    }
}

fn parse_rgb(s: &str) -> std::result::Result<Rgb, String> {
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("expected six hexadecimal digits (RRGGBB)".into());
    }
    let [_, r, g, b] = u32::from_str_radix(s, 16)
        .expect("six hex digits")
        .to_be_bytes();
    Ok(Rgb { r, g, b })
}

fn orientation_pattern() -> Frame {
    let mut f = Frame::blank();
    for x in 0..WIDTH {
        f.set(x, 0, true);
        f.set(x, HEIGHT - 1, true);
    }
    for y in 0..HEIGHT {
        f.set(0, y, true);
        f.set(WIDTH - 1, y, true);
    }
    for y in 3..10 {
        for x in 2..7 {
            f.set(x, y, true);
        }
    }
    for y in 13..32 {
        f.set(8, y, true);
    }
    // An arrow pointing right, in the upper half of the display.
    for x in 28..44 {
        f.set(x, 13, true);
    }
    for d in 1..6 {
        f.set(43 - d, 13 - d, true);
        f.set(43 - d, 13 + d, true);
    }
    f
}

fn packed_frame(frame: &Frame, lsb_first: bool) -> Frame {
    if lsb_first {
        Frame::from(frame.as_bytes().map(u8::reverse_bits))
    } else {
        frame.clone()
    }
}

fn show_frame(
    frame: &Frame,
    lsb_first: bool,
    kb: Option<&mut LiveKeyboard<impl Transport>>,
) -> Result<()> {
    println!("Expected OLED image (# = lit)");
    for y in 0..HEIGHT {
        let row: String = (0..WIDTH)
            .map(|x| if frame.get(x, y) { '#' } else { '.' })
            .collect();
        println!("{row}");
    }
    let packed = packed_frame(frame, lsb_first);
    let report = command::oled_direct_write(&packed);
    let verb = if kb.is_some() {
        "sending"
    } else {
        "would send"
    };
    let packing = if lsb_first { "LSB first" } else { "MSB first" };
    println!(
        "{verb} (feature, {FEATURE_LEN} bytes): {} + {} frame bytes ({packing}) + 2 zero bytes",
        super::hex(&report[..2]),
        oled::FRAME_LEN
    );
    if let Some(kb) = kb {
        let sent = kb.set_live_oled(&packed);
        print_observed_input(kb.last_exchange());
        sent?;
        println!("sent 1f 81; keyboard still answers 90");
    }
    Ok(())
}

fn load_png(input: impl BufRead + Seek, threshold: Option<u8>, dither: bool) -> Result<Frame> {
    use png::ColorType;

    // At most 32 MiB of decoded pixels or expanded RGBA and 8 MiB of intermediate luma.
    const MAX_PIXELS: u64 = 8 * 1024 * 1024;
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let (width, height) = decoder.read_header_info()?.size();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("PNG {width}x{height} exceeds the {MAX_PIXELS}-pixel limit").into());
    }
    let mut reader = decoder.read_info()?;
    let size = reader
        .output_buffer_size()
        .ok_or("PNG is too large to decode")?;
    let mut pixels = vec![0; size];
    let info = reader.next_frame(&mut pixels)?;
    reader.finish()?;
    drop(reader);
    let (width, height) = (info.width as usize, info.height as usize);
    let pixels = &pixels[..info.buffer_size()];
    let rgba: Vec<u8>;
    let luma = match info.color_type {
        ColorType::Grayscale => oled::fit_luma(pixels, width, height)?,
        colour => {
            let rgba = match colour {
                ColorType::Rgba => pixels,
                ColorType::Rgb => {
                    rgba = pixels
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .flat_map(|&[r, g, b]| [r, g, b, 255])
                        .collect();
                    &rgba
                }
                ColorType::GrayscaleAlpha => {
                    rgba = pixels
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .flat_map(|&[grey, alpha]| [grey, grey, grey, alpha])
                        .collect();
                    &rgba
                }
                _ => return Err("expected expanded PNG pixels".into()),
            };
            oled::fit_luma(&oled::luma_from_rgba(rgba, width, height)?, width, height)?
        }
    };
    Ok(if dither {
        Frame::from_luma_dithered(&luma)?
    } else {
        Frame::from_luma_threshold(&luma, threshold.unwrap_or(DEFAULT_THRESHOLD))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn orientation_pattern_reverses_only_the_bits_within_each_byte() {
        let frame = orientation_pattern();
        assert!(frame.get(2, 3));
        assert!(!frame.get(125, 3));
        assert!(!frame.get(2, 36));
        let normal = packed_frame(&frame, false);
        let reversed = packed_frame(&frame, true);
        assert_eq!(normal.as_bytes()[13 * oled::ROW_LEN + 1], 0x80);
        assert_eq!(reversed.as_bytes()[13 * oled::ROW_LEN + 1], 0x01);
        for (&normal_byte, &reversed_byte) in normal.as_bytes().iter().zip(reversed.as_bytes()) {
            assert_eq!(normal_byte.reverse_bits(), reversed_byte);
        }
    }

    #[test]
    fn png_fits_aspect_and_composites_transparency() {
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[255, 255, 255, 0, 255, 255, 255, 255])
            .unwrap();
        writer.finish().unwrap();
        let frame = load_png(Cursor::new(png), Some(128), false).unwrap();
        // The 2:1 image fits into 80×40, with black bars 24 pixels wide on both sides.
        assert!(!frame.get(63, 0));
        assert!(frame.get(64, 0));
        assert!(frame.get(103, 39));
        assert!(!frame.get(104, 39));
        assert_eq!(frame.lit_count(), 40 * 40);
    }

    #[test]
    fn png_rejects_a_truncated_iend() {
        let mut png = Vec::new();
        let encoder = png::Encoder::new(&mut png, 1, 1);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255]).unwrap();
        writer.finish().unwrap();
        png.pop();
        assert!(load_png(Cursor::new(png), None, false).is_err());
    }

    #[test]
    fn png_rejects_oversized_dimensions_before_reading_image_data() {
        let mut png = Vec::new();
        let encoder = png::Encoder::new(&mut png, 8192, 8192);
        drop(encoder.write_header().unwrap());
        let error = load_png(Cursor::new(png), None, false).unwrap_err();
        assert!(error.to_string().contains("pixel limit"), "{error}");
    }

    #[test]
    fn rgb_requires_six_hex_digits() {
        assert_eq!(
            parse_rgb("fF0080"),
            Ok(Rgb {
                r: 255,
                g: 0,
                b: 128
            })
        );
        for bad in ["#ff0000", "ff000", "ff00000", "gg0000", "12😀"] {
            assert!(parse_rgb(bad).is_err(), "{bad}");
        }
    }
}
