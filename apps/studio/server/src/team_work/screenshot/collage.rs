//! The image an assistant gets with a delivered thread: its screenshots side by side, each
//! under its label, as one JPEG small enough for a tool result (claude.ai keeps about
//! 150,000 characters of one; two 1 MiB PNGs in base64 are 2.8 million).
use image::{
    DynamicImage, ImageFormat, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder,
    imageops,
};
use std::io::Cursor;

/// Each screenshot's width: a pair is 1024 px wide.
const SHARE: u32 = 488;
const PAD: u32 = 16;
/// The space above each screenshot that holds its label.
const BAND: u32 = 40;
/// A taller screenshot, such as a full page, shows its top.
const MAX_HEIGHT: u32 = 600;
/// Each 5×7 glyph pixel is a 4×4 block.
const SCALE: u32 = 4;
const INK: Rgb<u8> = Rgb([31, 35, 40]);
const PAPER: Rgb<u8> = Rgb([255, 255, 255]);
/// The JPEG's target size: its base64, about 87,000 characters, leaves the rest of a tool
/// result to the thread's status.
const BUDGET: usize = 64 * 1024;

/// `shots` (label, PNG) left to right in one JPEG within the budget. A screenshot that can't
/// be decoded within the limits is left out; None when none is left or even the smallest
/// JPEG is over the budget. A screenshot is never enlarged.
pub(super) fn stitch(shots: &[(&str, Vec<u8>)]) -> image::ImageResult<Option<Vec<u8>>> {
    let mut panels = Vec::with_capacity(shots.len());
    for (label, png) in shots {
        // A small PNG can hold a huge blank image: bound what decoding may allocate. 192 MiB
        // holds a 2880 px wide retina page 16,384 px tall.
        let mut reader = ImageReader::with_format(Cursor::new(png), ImageFormat::Png);
        let mut limits = Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(192 * 1024 * 1024);
        reader.limits(limits);
        let shot = match reader.decode() {
            Ok(shot) => shot,
            Err(error) => {
                tracing::warn!(label, %error, "A thread screenshot is left out of its image");
                continue;
            }
        };
        let width = shot.width().min(SHARE);
        let height = (u64::from(shot.height()) * u64::from(width) / u64::from(shot.width()))
            .clamp(1, MAX_HEIGHT.into()) as u32;
        // Only the rows that stay after scaling are scaled, straight from the decoded image.
        let rows = (u64::from(height) * u64::from(shot.width()))
            .div_ceil(u64::from(width))
            .min(shot.height().into()) as u32;
        let top = imageops::crop_imm(&shot, 0, 0, shot.width(), rows);
        let scaled = imageops::resize(&*top, width, height, imageops::FilterType::Triangle);
        panels.push((*label, DynamicImage::ImageRgba8(scaled).to_rgb8()));
    }
    if panels.is_empty() {
        return Ok(None);
    }
    let tallest = panels
        .iter()
        .map(|(_, panel)| panel.height())
        .max()
        .unwrap_or(0);
    let wide = PAD + panels.len() as u32 * (SHARE + PAD);
    let mut canvas = RgbImage::from_pixel(wide, PAD + BAND + tallest + PAD, PAPER);
    for (index, (label, panel)) in panels.iter().enumerate() {
        let left = PAD + index as u32 * (SHARE + PAD);
        write(&mut canvas, left, PAD, label);
        imageops::replace(&mut canvas, panel, left.into(), (PAD + BAND).into());
    }
    // The best quality, then the largest size (in quarters), that fits the budget.
    let mut jpeg = Vec::new();
    for (quarters, quality) in [(4, 80), (4, 60), (4, 40), (3, 50), (2, 50), (2, 30)] {
        let smaller;
        let image = if quarters == 4 {
            &canvas
        } else {
            let (width, height) = (
                canvas.width() * quarters / 4,
                canvas.height() * quarters / 4,
            );
            smaller = imageops::resize(&canvas, width, height, imageops::FilterType::Triangle);
            &smaller
        };
        jpeg.clear();
        JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(image)?;
        if jpeg.len() <= BUDGET {
            return Ok(Some(jpeg));
        }
    }
    Ok(None)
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

    /// A light page of flat cards or, with `text`, of a 14 px line of "words" every 32 px.
    fn png(width: u32, height: u32, text: bool) -> Vec<u8> {
        let shot = RgbImage::from_fn(width, height, |x, y| {
            let ink = if text {
                y % 32 < 14 && (x / 9) % 6 != 0
            } else {
                (y / 120) % 2 == 1 && (x / 160) % 2 == 1
            };
            if ink {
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
        let jpeg = stitch(&[
            ("Before", png(1440, 900, false)),
            ("After", png(1440, 900, false)),
        ])
        .unwrap()
        .expect("fits the budget");
        let image = decoded(&jpeg);
        // Each half is 488 wide: 1440×900 scales to 488×305.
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
        assert!(jpeg.len() <= BUDGET, "{} bytes", jpeg.len());
    }

    #[test]
    fn one_screenshot_stands_alone_and_full_pages_show_their_tops() {
        let image = decoded(
            &stitch(&[("After", png(1440, 900, false))])
                .unwrap()
                .unwrap(),
        );
        assert_eq!(
            image.dimensions(),
            (PAD + 488 + PAD, PAD + BAND + 305 + PAD)
        );
        assert!(inked(&image, PAD, PAD + 5 * 6 * SCALE), "After is written");
        assert!(!inked(&image, PAD + 5 * 6 * SCALE, PAD + 488));
        let pages = stitch(&[
            ("Before", png(1440, 4000, true)),
            ("After", png(1440, 4000, true)),
        ])
        .unwrap()
        .expect("two pages of text still fit the budget, smaller if need be");
        let (width, height) = decoded(&pages).dimensions();
        assert!(pages.len() <= BUDGET && [1024, 768, 512].contains(&width));
        assert_eq!(height, (PAD + BAND + MAX_HEIGHT + PAD) * width / 1024);
    }

    #[test]
    fn a_small_screenshot_is_not_enlarged_and_a_broken_or_huge_one_is_left_out() {
        let image = decoded(
            &stitch(&[
                ("Before", png(320, 200, false)),
                ("After", png(320, 200, false)),
            ])
            .unwrap()
            .unwrap(),
        );
        assert_eq!(image.dimensions(), (1024, PAD + BAND + 200 + PAD));
        let broken = b"\x89PNG\r\n\x1a\nbroken".to_vec();
        let kept = stitch(&[("Before", broken.clone()), ("After", png(320, 200, false))])
            .unwrap()
            .expect("the After alone");
        assert_eq!(
            decoded(&kept).dimensions(),
            (PAD + 488 + PAD, PAD + BAND + 200 + PAD)
        );
        assert_eq!(stitch(&[("Before", broken)]).unwrap(), None);
        assert_eq!(
            stitch(&[("Before", png(4097, 8, false))]).unwrap(),
            None,
            "too wide"
        );
    }
}
