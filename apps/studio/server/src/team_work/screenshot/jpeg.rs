//! A walkthrough image as an assistant gets it with a delivered thread: one JPEG small enough
//! to share a tool result with the thread's status and the other images (claude.ai keeps
//! about 150,000 characters of one; a 1 MiB PNG in base64 is about 1.4 million).
//!
//! The same fitting makes a media item's still preview ([`fit_image`] with
//! [`crate::media`]'s bounds).
use image::{
    DynamicImage, ImageFormat, ImageReader, Limits, Rgb, RgbImage, codecs::jpeg::JpegEncoder,
    imageops,
};
use std::io::Cursor;

/// How large a fitted JPEG may be, and how large an image may be decoded to make it.
pub(crate) struct Bounds {
    /// The largest JPEG: a larger image is scaled down to fit, whole; a smaller one is never
    /// enlarged.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// A small file can hold a huge blank image: decoding refuses anything larger.
    pub(crate) decode_width: u32,
    pub(crate) decode_height: u32,
    pub(crate) decode_alloc: u64,
}

/// The largest walkthrough image sent: wide enough to read a desktop view, never taller than
/// 1.5 times that. 192 MiB of decoding holds a 2880 px wide retina page 16,384 px tall.
const WALKTHROUGH: Bounds = Bounds {
    width: 1024,
    height: 1536,
    decode_width: 4096,
    decode_height: 16384,
    decode_alloc: 192 * 1024 * 1024,
};
/// All of a thread's images together: their base64, about 87,000 characters, leaves the rest
/// of a tool result to the thread's status and the captions.
pub(crate) const BUDGET: usize = 64 * 1024;

/// `png` as a JPEG of at most `budget` bytes: the best quality, then the largest size (in
/// quarters), that fits. None when the PNG can't be decoded within the limits or even the
/// smallest JPEG is over the budget.
#[cfg(test)]
pub(super) fn fit(png: &[u8], budget: usize) -> image::ImageResult<Option<Vec<u8>>> {
    fit_image(png, ImageFormat::Png, &WALKTHROUGH, budget)
}

/// A media item's JPEG preview (or a video poster's) refitted within a walkthrough image's
/// bounds and `budget`, as [`fit_image`] does, for an agent host's tool result.
pub(crate) fn fit_preview(jpeg: &[u8], budget: usize) -> image::ImageResult<Option<Vec<u8>>> {
    fit_image(jpeg, ImageFormat::Jpeg, &WALKTHROUGH, budget)
}

/// `bytes` of `format` as a JPEG within `bounds` and `budget`, as [`fit`] does. A transparent
/// image is laid on white. The first frame of an animation stands for it.
pub(crate) fn fit_image(
    bytes: &[u8],
    format: ImageFormat,
    bounds: &Bounds,
    budget: usize,
) -> image::ImageResult<Option<Vec<u8>>> {
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(bounds.decode_width);
    limits.max_image_height = Some(bounds.decode_height);
    limits.max_alloc = Some(bounds.decode_alloc);
    reader.limits(limits);
    let shot = match reader.decode() {
        Ok(shot) => opaque(shot),
        Err(error) => {
            tracing::warn!(%error, "An image can't be decoded for its JPEG");
            return Ok(None);
        }
    };
    fit_rgb_image(&shot, bounds, budget)
}

/// `shot` as a JPEG within `bounds` and `budget`, scaling down and lowering quality until it fits.
pub(crate) fn fit_rgb_image(
    shot: &RgbImage,
    bounds: &Bounds,
    budget: usize,
) -> image::ImageResult<Option<Vec<u8>>> {
    let scale = f64::min(
        1.0,
        f64::min(
            f64::from(bounds.width) / f64::from(shot.width()),
            f64::from(bounds.height) / f64::from(shot.height()),
        ),
    );
    let mut jpeg = Vec::new();
    // Up to 8 images share the budget, so the smallest step is a quarter of the size.
    for (quarters, quality) in [
        (4, 80),
        (4, 60),
        (4, 40),
        (3, 50),
        (2, 50),
        (2, 30),
        (1, 50),
    ] {
        let factor = scale * f64::from(quarters) / 4.0;
        let (width, height) = (
            ((f64::from(shot.width()) * factor).round() as u32).max(1),
            ((f64::from(shot.height()) * factor).round() as u32).max(1),
        );
        let smaller;
        let image = if (width, height) == shot.dimensions() {
            shot
        } else {
            smaller = imageops::resize(shot, width, height, imageops::FilterType::Triangle);
            &smaller
        };
        jpeg.clear();
        JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(image)?;
        if jpeg.len() <= budget {
            return Ok(Some(jpeg));
        }
    }
    tracing::warn!(budget, "An image doesn't fit its JPEG budget");
    Ok(None)
}

/// RGB pixels, with any transparency laid on white rather than dropped to black.
fn opaque(image: DynamicImage) -> RgbImage {
    if !image.color().has_alpha() {
        return image.to_rgb8();
    }
    let rgba = image.to_rgba8();
    RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [r, g, b, a] = rgba.get_pixel(x, y).0;
        let over = |channel: u8| {
            ((u16::from(channel) * u16::from(a) + 255 * (255 - u16::from(a))) / 255) as u8
        };
        Rgb([over(r), over(g), over(b)])
    })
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

    fn size(jpeg: &[u8]) -> (u32, u32) {
        image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8()
            .dimensions()
    }

    #[test]
    fn an_image_is_scaled_down_whole_and_never_cropped_or_enlarged() {
        let desktop = fit(&png(1440, 900, false), BUDGET).unwrap().unwrap();
        assert_eq!(size(&desktop), (1024, 640));
        assert!(desktop.len() <= BUDGET);
        // A 390×844 mobile view at 2x keeps its bottom, where a cropped top would lose it.
        assert_eq!(
            size(&fit(&png(780, 1688, false), BUDGET).unwrap().unwrap()),
            (710, 1536)
        );
        assert_eq!(
            size(&fit(&png(320, 200, false), BUDGET).unwrap().unwrap()),
            (320, 200)
        );
    }

    #[test]
    fn a_busy_image_gets_smaller_until_it_fits_its_share_of_the_budget() {
        let share = BUDGET / 4;
        let page = fit(&png(1440, 900, true), share)
            .unwrap()
            .expect("a page of text fits a quarter of the budget, smaller if need be");
        assert!(page.len() <= share, "{} bytes", page.len());
        assert!(size(&page).0 <= 1024);
        assert_eq!(fit(&png(1440, 2160, true), 100).unwrap(), None);
    }

    #[test]
    fn a_broken_or_huge_image_is_left_out() {
        assert_eq!(fit(b"\x89PNG\r\n\x1a\nbroken", BUDGET).unwrap(), None);
        assert_eq!(fit(&png(4097, 8, false), BUDGET).unwrap(), None, "too wide");
    }
}
