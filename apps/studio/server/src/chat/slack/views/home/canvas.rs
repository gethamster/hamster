//! A small antialiased RGBA canvas for the Home images: rounded shapes and Inter text.
//! Everything is drawn in logical points and stored at `scale` pixels per point, so the
//! images stay sharp on Retina screens after Slack scales them to the column width.
use fontdue::{Font, FontSettings};
use image::{ImageEncoder, RgbaImage, codecs::png::PngEncoder};
use std::sync::LazyLock;

/// Inter Regular and Bold (SIL OFL 1.1; see `fonts/OFL.txt`), subset to Latin-1 and a few
/// punctuation marks.
static REGULAR: LazyLock<Font> = LazyLock::new(|| load(include_bytes!("fonts/Inter-Regular.ttf")));
static BOLD: LazyLock<Font> = LazyLock::new(|| load(include_bytes!("fonts/Inter-Bold.ttf")));

fn load(bytes: &[u8]) -> Font {
    Font::from_bytes(bytes, FontSettings::default()).expect("embedded Inter must parse")
}

pub(super) type Rgba = [u8; 4];

pub(super) const fn rgb(hex: u32) -> Rgba {
    [(hex >> 16) as u8, (hex >> 8) as u8, hex as u8, 255]
}

pub(super) const fn alpha(color: Rgba, a: u8) -> Rgba {
    [color[0], color[1], color[2], a]
}

#[derive(Clone, Copy)]
pub(super) enum Weight {
    Regular,
    Bold,
}

impl Weight {
    fn font(self) -> &'static Font {
        match self {
            Self::Regular => &REGULAR,
            Self::Bold => &BOLD,
        }
    }
}

pub(super) struct Canvas {
    img: RgbaImage,
    scale: f32,
}

impl Canvas {
    pub(super) fn new(width: f32, height: f32, scale: f32) -> Self {
        let w = (width * scale).round().max(1.0) as u32;
        let h = (height * scale).round().max(1.0) as u32;
        Self {
            img: RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 0])),
            scale,
        }
    }

    pub(super) fn png(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // Encoding an in-memory RGBA buffer of the declared size cannot fail.
        let _ = PngEncoder::new(&mut out).write_image(
            self.img.as_raw(),
            self.img.width(),
            self.img.height(),
            image::ExtendedColorType::Rgba8,
        );
        out
    }

    fn blend(&mut self, x: i32, y: i32, color: Rgba, coverage: f32) {
        if x < 0 || y < 0 || x >= self.img.width() as i32 || y >= self.img.height() as i32 {
            return;
        }
        let a = (f32::from(color[3]) / 255.0) * coverage.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let dst = self.img.get_pixel_mut(x as u32, y as u32);
        let da = f32::from(dst[3]) / 255.0;
        let out_a = a + da * (1.0 - a);
        for i in 0..3 {
            let s = f32::from(color[i]);
            let d = f32::from(dst[i]);
            dst[i] = ((s * a + d * da * (1.0 - a)) / out_a.max(f32::EPSILON)).round() as u8;
        }
        dst[3] = (out_a * 255.0).round() as u8;
    }

    /// A rounded rectangle, antialiased by its signed distance.
    pub(super) fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Rgba) {
        self.shape((x, y, w, h), radius, |_, _| color);
    }

    /// A rounded rectangle filled with a diagonal blend of two colours.
    pub(super) fn gradient(
        &mut self,
        bounds: (f32, f32, f32, f32),
        radius: f32,
        from: Rgba,
        to: Rgba,
    ) {
        self.shape(bounds, radius, |fx, fy| {
            let t = (0.75 * fx + 0.25 * fy).clamp(0.0, 1.0);
            let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t) as u8;
            [
                mix(from[0], to[0]),
                mix(from[1], to[1]),
                mix(from[2], to[2]),
                mix(from[3], to[3]),
            ]
        });
    }

    fn shape(
        &mut self,
        (x, y, w, h): (f32, f32, f32, f32),
        radius: f32,
        paint: impl Fn(f32, f32) -> Rgba,
    ) {
        let s = self.scale;
        let (x0, y0, w, h) = (x * s, y * s, w * s, h * s);
        let r = (radius * s).min(w / 2.0).min(h / 2.0).max(0.0);
        let (cx, cy) = (x0 + w / 2.0, y0 + h / 2.0);
        let (hx, hy) = (w / 2.0 - r, h / 2.0 - r);
        for py in (y0.floor() as i32)..=((y0 + h).ceil() as i32) {
            for px in (x0.floor() as i32)..=((x0 + w).ceil() as i32) {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                let (ex, ey) = ((fx - cx).abs() - hx, (fy - cy).abs() - hy);
                let outside = (ex.max(0.0).powi(2) + ey.max(0.0).powi(2)).sqrt();
                let distance = outside + ex.max(ey).min(0.0) - r;
                let coverage = (0.5 - distance).clamp(0.0, 1.0);
                if coverage > 0.0 {
                    let color = paint(
                        ((fx - x0) / w.max(1.0)).clamp(0.0, 1.0),
                        ((fy - y0) / h.max(1.0)).clamp(0.0, 1.0),
                    );
                    self.blend(px, py, color, coverage);
                }
            }
        }
    }

    pub(super) fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgba) {
        self.rect(cx - r, cy - r, r * 2.0, r * 2.0, r, color);
    }

    /// A ring of `width` points around a circle.
    pub(super) fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: Rgba) {
        let s = self.scale;
        let (cx, cy, r, half) = (cx * s, cy * s, r * s, width * s / 2.0);
        let reach = r + half + 1.0;
        for py in ((cy - reach).floor() as i32)..=((cy + reach).ceil() as i32) {
            for px in ((cx - reach).floor() as i32)..=((cx + reach).ceil() as i32) {
                let d = ((px as f32 + 0.5 - cx).powi(2) + (py as f32 + 0.5 - cy).powi(2)).sqrt();
                self.blend(
                    px,
                    py,
                    color,
                    (0.5 - ((d - r).abs() - half)).clamp(0.0, 1.0),
                );
            }
        }
    }

    /// A straight line of `width` points with round ends.
    pub(super) fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: Rgba) {
        let s = self.scale;
        let (ax, ay, bx, by) = (from.0 * s, from.1 * s, to.0 * s, to.1 * s);
        let half = width * s / 2.0;
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = (dx * dx + dy * dy).max(f32::EPSILON);
        let (minx, maxx) = (ax.min(bx) - half - 1.0, ax.max(bx) + half + 1.0);
        let (miny, maxy) = (ay.min(by) - half - 1.0, ay.max(by) + half + 1.0);
        for py in (miny.floor() as i32)..=(maxy.ceil() as i32) {
            for px in (minx.floor() as i32)..=(maxx.ceil() as i32) {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                let t = (((fx - ax) * dx + (fy - ay) * dy) / len2).clamp(0.0, 1.0);
                let d = ((fx - ax - t * dx).powi(2) + (fy - ay - t * dy).powi(2)).sqrt();
                self.blend(px, py, color, (0.5 - (d - half)).clamp(0.0, 1.0));
            }
        }
    }

    pub(super) fn text_width(&self, text: &str, size: f32, weight: Weight) -> f32 {
        let font = weight.font();
        let mut width = 0.0;
        let mut previous = None;
        for ch in text.chars().map(|c| glyph(font, c)) {
            if let Some(prev) = previous {
                width += font.horizontal_kern(prev, ch, size).unwrap_or(0.0);
            }
            width += font.metrics(ch, size).advance_width;
            previous = Some(ch);
        }
        width
    }

    /// Cuts `text` with an ellipsis so it fits in `max` points.
    pub(super) fn fit(&self, text: &str, size: f32, weight: Weight, max: f32) -> String {
        if self.text_width(text, size, weight) <= max {
            return text.to_owned();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let candidate = format!("{}…", chars.iter().collect::<String>().trim_end());
            if self.text_width(&candidate, size, weight) <= max {
                return candidate;
            }
        }
        String::new()
    }

    /// Draws `text` with its baseline at `y`; returns the advance in points.
    pub(super) fn text(
        &mut self,
        (x, y): (f32, f32),
        text: &str,
        size: f32,
        weight: Weight,
        color: Rgba,
    ) -> f32 {
        let font = weight.font();
        let px_size = size * self.scale;
        let mut pen = x * self.scale;
        let baseline = (y * self.scale).round() as i32;
        let mut previous = None;
        for ch in text.chars().map(|c| glyph(font, c)) {
            if let Some(prev) = previous {
                pen += font.horizontal_kern(prev, ch, px_size).unwrap_or(0.0);
            }
            let (metrics, bitmap) = font.rasterize(ch, px_size);
            let gx = pen.round() as i32 + metrics.xmin;
            let gy = baseline - metrics.height as i32 - metrics.ymin;
            for row in 0..metrics.height {
                for col in 0..metrics.width {
                    let coverage = f32::from(bitmap[row * metrics.width + col]) / 255.0;
                    if coverage > 0.0 {
                        self.blend(gx + col as i32, gy + row as i32, color, coverage);
                    }
                }
            }
            pen += metrics.advance_width;
            previous = Some(ch);
        }
        pen / self.scale - x
    }

    pub(super) fn text_centered(
        &mut self,
        (cx, y): (f32, f32),
        text: &str,
        size: f32,
        weight: Weight,
        color: Rgba,
    ) {
        let width = self.text_width(text, size, weight);
        self.text((cx - width / 2.0, y), text, size, weight, color);
    }

    pub(super) fn text_right(
        &mut self,
        (right, y): (f32, f32),
        text: &str,
        size: f32,
        weight: Weight,
        color: Rgba,
    ) {
        let width = self.text_width(text, size, weight);
        self.text((right - width, y), text, size, weight, color);
    }
}

/// The glyph to draw for `ch`: one the subset lacks becomes a middle dot rather than a box.
fn glyph(font: &Font, ch: char) -> char {
    if ch == ' ' || font.lookup_glyph_index(ch) != 0 {
        ch
    } else {
        '·'
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fits_with_an_ellipsis_and_the_png_decodes() {
        let mut canvas = Canvas::new(120.0, 40.0, 2.0);
        canvas.rect(0.0, 0.0, 120.0, 40.0, 8.0, rgb(0x1b2233));
        let cut = canvas.fit(
            "A very long title that will not fit",
            14.0,
            Weight::Bold,
            100.0,
        );
        assert!(cut.ends_with('…'), "{cut}");
        assert!(canvas.text_width(&cut, 14.0, Weight::Bold) <= 100.0);
        canvas.text((4.0, 24.0), &cut, 14.0, Weight::Bold, rgb(0xffffff));
        let decoded = image::load_from_memory(&canvas.png()).expect("png");
        assert_eq!((decoded.width(), decoded.height()), (240, 80));
    }
}
