//! The image an assistant gets with a delivered thread: its screenshots side by side, each
//! under its label, as one JPEG small enough for a tool result (claude.ai keeps about
//! 150,000 characters of one; two 1 MiB PNGs in base64 are 2.8 million).
use image::{ImageFormat, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder, imageops};
use std::io::Cursor;

const WIDTH: u32 = 1024;
const PAD: u32 = 16;
/// The space above each screenshot that holds its label.
const BAND: u32 = 40;
/// A taller screenshot, such as a full page, shows its top.
const MAX_HEIGHT: u32 = 768;
/// Each 5×7 glyph pixel is a 4×4 block.
const SCALE: u32 = 4;
const INK: Rgb<u8> = Rgb([31, 35, 40]);
const PAPER: Rgb<u8> = Rgb([255, 255, 255]);
/// The JPEG's target size: its base64, about 87,000 characters, leaves the rest of a tool
/// result to the thread's status.
const BUDGET: usize = 64 * 1024;

/// `shots` (label, PNG), at least one, left to right in one JPEG. Each gets an equal share
/// of the width and is never enlarged.
pub(super) fn stitch(shots: &[(&str, Vec<u8>)]) -> image::ImageResult<Vec<u8>> {
    let count = shots.len() as u32;
    let share = (WIDTH - PAD * (count + 1)) / count;
    let mut panels = Vec::with_capacity(shots.len());
    for (label, png) in shots {
        let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_image_width = Some(8192);
        limits.max_image_height = Some(32768);
        reader.limits(limits);
        let shot = reader.decode()?.to_rgb8();
        let width = shot.width().min(share);
        let height =
            (u64::from(shot.height()) * u64::from(width) / u64::from(shot.width())).max(1) as u32;
        let scaled = imageops::resize(&shot, width, height, imageops::FilterType::Triangle);
        panels.push((
            *label,
            imageops::crop_imm(&scaled, 0, 0, width, height.min(MAX_HEIGHT)).to_image(),
        ));
    }
    let tallest = panels
        .iter()
        .map(|(_, panel)| panel.height())
        .max()
        .unwrap_or(0);
    let mut canvas = RgbImage::from_pixel(WIDTH, PAD + BAND + tallest + PAD, PAPER);
    for (index, (label, panel)) in panels.iter().enumerate() {
        let left = PAD + index as u32 * (share + PAD);
        write(&mut canvas, left, PAD, label);
        imageops::replace(&mut canvas, panel, left.into(), (PAD + BAND).into());
    }
    // The best quality that fits the budget; a screenshot too busy for any keeps the lowest.
    let mut jpeg = Vec::new();
    for quality in [80, 60, 40, 25] {
        jpeg.clear();
        JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&canvas)?;
        if jpeg.len() <= BUDGET {
            break;
        }
    }
    Ok(jpeg)
}

/// The labels' letters as 5×7 glyphs, one row per entry, leftmost pixel in bit 4.
fn glyph(letter: char) -> [u8; 7] {
    match letter {
        'A' => [
            0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001,
        ],
        'B' => [
            0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110,
        ],
        'e' => [0, 0, 0b01110, 0b10001, 0b11111, 0b10000, 0b01110],
        'f' => [
            0b00110, 0b01001, 0b01000, 0b11100, 0b01000, 0b01000, 0b01000,
        ],
        'o' => [0, 0, 0b01110, 0b10001, 0b10001, 0b10001, 0b01110],
        'r' => [0, 0, 0b10110, 0b11001, 0b10000, 0b10000, 0b10000],
        't' => [
            0b01000, 0b01000, 0b11100, 0b01000, 0b01000, 0b01001, 0b00110,
        ],
        _ => [0; 7],
    }
}

fn write(canvas: &mut RgbImage, left: u32, top: u32, text: &str) {
    for (index, letter) in text.chars().enumerate() {
        let x = left + index as u32 * 6 * SCALE;
        for (row, bits) in glyph(letter).into_iter().enumerate() {
            for column in (0..5).filter(|column| bits & (0b10000 >> column) != 0) {
                for (dx, dy) in (0..SCALE).flat_map(|dx| (0..SCALE).map(move |dy| (dx, dy))) {
                    canvas.put_pixel(x + column * SCALE + dx, top + row as u32 * SCALE + dy, INK);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A screenshot-like PNG: flat light panels with darker rows of "text".
    fn png(width: u32, height: u32) -> Vec<u8> {
        let shot = RgbImage::from_fn(width, height, |x, y| {
            if (y / 12) % 3 == 0 && (x / 7) % 5 != 0 {
                Rgb([90, 100, 120])
            } else {
                Rgb([236, 240, 246])
            }
        });
        let mut bytes = Vec::new();
        shot.write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        bytes
    }

    fn decoded(jpeg: &[u8]) -> RgbImage {
        image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8()
    }

    /// Whether a label's ink is in the band from `left` to `right`.
    fn inked(image: &RgbImage, left: u32, right: u32) -> bool {
        (left..right).any(|x| (PAD..PAD + 7 * SCALE).any(|y| image.get_pixel(x, y).0[0] < 100))
    }

    #[test]
    fn before_and_after_sit_side_by_side_under_their_labels() {
        let jpeg = stitch(&[("Before", png(1440, 900)), ("After", png(1440, 900))]).unwrap();
        let image = decoded(&jpeg);
        // Each half is (1024 - 3 × 16) / 2 = 488 wide, 1440×900 scaled to 488×305.
        assert_eq!(image.dimensions(), (1024, PAD + BAND + 305 + PAD));
        let after = PAD + 488 + PAD;
        assert!(inked(&image, PAD, PAD + 6 * 6 * SCALE), "Before is written");
        assert!(
            inked(&image, after, after + 5 * 6 * SCALE),
            "After is written"
        );
        assert!(
            !inked(&image, PAD + 6 * 6 * SCALE, after),
            "nothing else is"
        );
        assert!(
            jpeg.len() <= BUDGET,
            "a busy pair still fits the budget: {} bytes",
            jpeg.len()
        );
    }

    #[test]
    fn one_screenshot_takes_the_width_and_a_full_page_shows_its_top() {
        let image = decoded(&stitch(&[("After", png(1440, 4000))]).unwrap());
        assert_eq!(image.dimensions(), (1024, PAD + BAND + MAX_HEIGHT + PAD));
        assert!(inked(&image, PAD, PAD + 5 * 6 * SCALE));
        assert!(!inked(&image, PAD + 5 * 6 * SCALE, 1024));
    }

    #[test]
    fn a_small_screenshot_is_not_enlarged_and_a_broken_one_is_refused() {
        let image =
            decoded(&stitch(&[("Before", png(320, 200)), ("After", png(320, 200))]).unwrap());
        assert_eq!(image.dimensions(), (1024, PAD + BAND + 200 + PAD));
        assert!(stitch(&[("Before", b"\x89PNG\r\n\x1a\nbroken".to_vec())]).is_err());
    }
}
