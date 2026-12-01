//! What a media item may be: its type, decided from the bytes, and the limits.
use crate::error::{AppError, AppResult};
use image::ImageFormat;

/// The largest image, in bytes.
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 << 20;
/// The largest video, in bytes.
pub(crate) const MAX_VIDEO_BYTES: u64 = 50 << 20;
/// The largest HTML page, in bytes. It stays under the 2 MiB Studio-to-agent limit.
pub(crate) const MAX_HTML_BYTES: u64 = 2 << 20;
/// An image's longest side, in pixels. It guards decoding against decompression bombs.
pub(crate) const MAX_IMAGE_SIDE: u32 = 8_000;
/// A preview's longest side, in pixels.
pub(crate) const PREVIEW_SIDE: u32 = 1_600;
/// A preview JPEG's largest size, in bytes.
pub(crate) const PREVIEW_BYTES: usize = 1 << 20;
/// Live items on one thread.
pub(crate) const THREAD_ITEMS: i64 = 500;
/// Bytes of live items on one thread.
pub(crate) const THREAD_BYTES: i64 = 2 << 30;
/// A caption's length, in characters.
pub(crate) const CAPTION_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Image,
    Video,
    /// One self-contained HTML page, shown isolated (decision 8ca7f39e, see `html`).
    Html,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Html => "html",
        }
    }
}

/// The media types an item may have. SVG (it can carry script), HEIC and audio-only files
/// are not media; other files stay chat attachments. HTML is media only because it is
/// served isolated (`html`): its scripts run in a sandboxed frame with an opaque origin, so
/// they never reach Studio or the viewer's session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaType {
    Png,
    Jpeg,
    Webp,
    Gif,
    Mp4,
    Webm,
    Html,
}

impl MediaType {
    const ALL: [Self; 7] = [
        Self::Png,
        Self::Jpeg,
        Self::Webp,
        Self::Gif,
        Self::Mp4,
        Self::Webm,
        Self::Html,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
            Self::Mp4 => "video/mp4",
            Self::Webm => "video/webm",
            Self::Html => "text/html",
        }
    }

    /// The file name extension an item of this type is placed with on disk.
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Html => "html",
        }
    }

    /// A declared type such as a `Content-Type` value; parameters are ignored.
    pub(crate) fn parse(declared: &str) -> Option<Self> {
        let essence = declared
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        Self::ALL.into_iter().find(|kind| kind.as_str() == essence)
    }

    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Mp4 | Self::Webm => Kind::Video,
            Self::Html => Kind::Html,
            _ => Kind::Image,
        }
    }

    pub(crate) fn max_bytes(self) -> u64 {
        match self.kind() {
            Kind::Image => MAX_IMAGE_BYTES,
            Kind::Video => MAX_VIDEO_BYTES,
            Kind::Html => MAX_HTML_BYTES,
        }
    }

    pub(crate) fn image_format(self) -> Option<ImageFormat> {
        match self {
            Self::Png => Some(ImageFormat::Png),
            Self::Jpeg => Some(ImageFormat::Jpeg),
            Self::Webp => Some(ImageFormat::WebP),
            Self::Gif => Some(ImageFormat::Gif),
            Self::Mp4 | Self::Webm | Self::Html => None,
        }
    }
}

const UNSUPPORTED: &str = "Studio cannot show this file. Send a PNG, JPEG, WebP or GIF image, an MP4 or WebM video, or a chart, table or prototype as one .html file that starts with <!doctype html>.";

/// The item's type, decided from its bytes. The declared type is never trusted.
pub(crate) fn sniff(bytes: &[u8]) -> AppResult<MediaType> {
    if bytes.is_empty() {
        return Err(AppError::Invalid(
            "The file is empty. Send the file again.".into(),
        ));
    }
    if let Some(found) = iso_media(bytes) {
        return found;
    }
    // Before the text check below: an HTML page may hold inline SVG.
    if let Some(found) = html_page(bytes) {
        return found;
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return match ebml_doc_type(bytes) {
            Some(b"webm") => Ok(MediaType::Webm),
            _ => Err(AppError::Invalid(
                "Studio shows WebM, not other Matroska video. Export the video as WebM or MP4."
                    .into(),
            )),
        };
    }
    match crate::workspace::attachments::classify(bytes, "", "The file") {
        Ok("image/png") => Ok(MediaType::Png),
        Ok("image/jpeg") => Ok(MediaType::Jpeg),
        Ok("image/webp") => Ok(MediaType::Webp),
        Ok("image/gif") => Ok(MediaType::Gif),
        Ok(text) if text.starts_with("text/") && is_svg(bytes) => Err(AppError::Invalid(
            "Studio does not show SVG images. Export the image as PNG.".into(),
        )),
        _ => Err(AppError::Invalid(UNSUPPORTED.into())),
    }
}

/// One HTML page: UTF-8 text that starts, after a byte-order mark and white space, with
/// `<!doctype html` or `<html`. None when the bytes do not start that way.
fn html_page(bytes: &[u8]) -> Option<AppResult<MediaType>> {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = text.iter().position(|byte| !byte.is_ascii_whitespace())?;
    let head = text[start..text.len().min(start + 14)].to_ascii_lowercase();
    if !(head.starts_with(b"<!doctype html") || head.starts_with(b"<html")) {
        return None;
    }
    if std::str::from_utf8(text).is_err() {
        return Some(Err(AppError::Invalid(
            "Save the .html file as UTF-8 text, then upload it again.".into(),
        )));
    }
    Some(Ok(MediaType::Html))
}

/// HEIF still images, which share the ISO base media file format with MP4.
const HEIF_BRANDS: [&[u8; 4]; 12] = [
    b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"hevm", b"hevs", b"mif1", b"msf1",
    b"avif", b"avis",
];
const MP4_BRANDS: [&[u8; 4]; 13] = [
    b"isom", b"iso2", b"iso3", b"iso4", b"iso5", b"iso6", b"iso8", b"iso9", b"mp41", b"mp42",
    b"avc1", b"dash", b"mmp4",
];

/// An ISO base media file (`ftyp` box first): MP4 video, or a refused HEIC or QuickTime file.
/// None when the bytes do not start with an `ftyp` box.
fn iso_media(bytes: &[u8]) -> Option<AppResult<MediaType>> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = size.clamp(12, 256).min(bytes.len());
    let major: &[u8] = &bytes[8..12];
    // Compatible brands follow the major brand and its minor version.
    let (compatible, _) = bytes.get(16..end).unwrap_or_default().as_chunks::<4>();
    if HEIF_BRANDS.iter().any(|brand| major == brand.as_slice()) {
        return Some(Err(AppError::Invalid(
            "Studio does not show HEIC or AVIF images. Export the image as JPEG or PNG.".into(),
        )));
    }
    if major == b"qt  " {
        return Some(Err(AppError::Invalid(
            "Studio does not show QuickTime video. Export the video as MP4.".into(),
        )));
    }
    let mp4 = |brand: &[u8]| MP4_BRANDS.iter().any(|known| brand == known.as_slice());
    if mp4(major) || compatible.iter().any(|brand| mp4(brand)) {
        return Some(Ok(MediaType::Mp4));
    }
    Some(Err(AppError::Invalid(UNSUPPORTED.into())))
}

/// The EBML header's DocType (`webm`, `matroska`), from its first 64 bytes.
fn ebml_doc_type(bytes: &[u8]) -> Option<&[u8]> {
    let head = &bytes[..bytes.len().min(64)];
    let at = head.windows(2).position(|pair| pair == [0x42, 0x82])? + 2;
    let size = *head.get(at)?;
    // A one-byte EBML size has its top bit set; DocType values are short.
    if size & 0x80 == 0 {
        return None;
    }
    let length = usize::from(size & 0x7F);
    head.get(at + 1..at + 1 + length)
}

fn is_svg(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).to_ascii_lowercase();
    head.contains("<svg")
}

/// A caption: one line of plain text, at most [`CAPTION_CHARS`] characters, trimmed. It is
/// also the alt text, and every surface escapes it as content.
pub(crate) fn caption(text: &str) -> AppResult<&str> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > CAPTION_CHARS || text.chars().any(char::is_control)
    {
        return Err(AppError::Invalid(
            "Caption the item with one line of plain text, at most 200 characters.".into(),
        ));
    }
    Ok(text)
}

/// A before/after pair key: lowercase letters, digits and hyphens, at most 40 characters.
pub(crate) fn pair(key: &str) -> AppResult<&str> {
    let valid = (1..=40).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !key.starts_with('-');
    if !valid {
        return Err(AppError::Invalid(
            "Name the pair with up to 40 lowercase letters, digits and hyphens.".into(),
        ));
    }
    Ok(key)
}

/// A SHA-256 digest as 64 hexadecimal characters, in lowercase.
pub(crate) fn sha256(digest: &str) -> AppResult<String> {
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::Invalid(
            "Give the file's SHA-256 digest as 64 hexadecimal characters.".into(),
        ));
    }
    Ok(digest.to_ascii_lowercase())
}

/// A commit SHA (40 or 64 hexadecimal characters), in lowercase.
pub(crate) fn head_sha(sha: &str) -> AppResult<String> {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::Invalid(
            "Give the change's head as a full commit SHA.".into(),
        ));
    }
    Ok(sha.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + 4 * compatible.len();
        let mut bytes = (size as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"ftyp");
        bytes.extend_from_slice(major);
        bytes.extend_from_slice(&[0, 0, 2, 0]);
        for brand in compatible {
            bytes.extend_from_slice(*brand);
        }
        bytes.extend_from_slice(b"\0\0\0\x08free");
        bytes
    }

    fn ebml(doc_type: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01];
        bytes.extend_from_slice(&[0x42, 0x82, 0x80 | doc_type.len() as u8]);
        bytes.extend_from_slice(doc_type);
        bytes
    }

    #[test]
    fn images_and_video_are_told_from_their_bytes() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest").unwrap(), MediaType::Png);
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap(), MediaType::Jpeg);
        assert_eq!(sniff(b"GIF89a....").unwrap(), MediaType::Gif);
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 ").unwrap(), MediaType::Webp);
        assert_eq!(
            sniff(&ftyp(b"isom", &[b"isom", b"avc1"])).unwrap(),
            MediaType::Mp4
        );
        assert_eq!(sniff(&ftyp(b"mp42", &[])).unwrap(), MediaType::Mp4);
        // An MP4 whose major brand is unknown still lists an MP4 brand as compatible.
        assert_eq!(sniff(&ftyp(b"XAVC", &[b"mp42"])).unwrap(), MediaType::Mp4);
        assert_eq!(sniff(&ebml(b"webm")).unwrap(), MediaType::Webm);
    }

    #[test]
    fn svg_heic_quicktime_matroska_and_other_files_are_refused() {
        let refused = |bytes: &[u8]| match sniff(bytes) {
            Err(AppError::Invalid(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(
            refused(b"<?xml version='1.0'?><svg xmlns='http://www.w3.org/2000/svg'/>")
                .contains("SVG")
        );
        assert!(refused(&ftyp(b"heic", &[b"mif1", b"heic"])).contains("HEIC"));
        assert!(refused(&ftyp(b"avif", &[b"mif1"])).contains("AVIF"));
        assert!(refused(&ftyp(b"qt  ", &[b"qt  "])).contains("QuickTime"));
        assert!(refused(&ftyp(b"M4A ", &[b"M4A "])).contains("MP4 or WebM"));
        assert!(refused(&ebml(b"matroska")).contains("WebM"));
        assert!(refused(b"%PDF-1.7\n").contains("PNG, JPEG"));
        assert!(refused(b"hello").contains("PNG, JPEG"));
        assert!(refused(b"PK\x03\x04").contains("PNG, JPEG"));
        assert!(refused(b"").contains("empty"));
    }

    #[test]
    fn an_html_page_is_told_from_its_bytes_and_other_text_is_refused() {
        for page in [
            &b"<!DOCTYPE html><html><body><svg><rect/></svg></body></html>"[..],
            b"\xEF\xBB\xBF\n  <!doctype HTML>\n<p>Hi</p>",
            b"<html lang=\"en\"><script>alert(1)</script></html>",
        ] {
            assert_eq!(sniff(page).unwrap(), MediaType::Html, "{page:?}");
        }
        let refused = |bytes: &[u8]| match sniff(bytes) {
            Err(AppError::Invalid(message)) => message,
            other => panic!("{other:?}"),
        };
        assert!(refused(b"<!doctype html><p>\xFF\xFE</p>").contains("UTF-8"));
        // Text that is not a page: a fragment, XML or plain words.
        assert!(refused(b"<p>Not a page</p>").contains(".html file"));
        assert!(refused(b"<?xml version='1.0'?><html/>").contains(".html file"));
        assert!(refused(b"just words").contains(".html file"));
        assert!(refused(b"<svg xmlns='http://www.w3.org/2000/svg'/>").contains("SVG"));
        assert_eq!(
            MediaType::parse("text/html; charset=utf-8"),
            Some(MediaType::Html)
        );
        assert_eq!(MediaType::Html.kind(), Kind::Html);
        assert_eq!(MediaType::Html.max_bytes(), 2 * 1024 * 1024);
        assert_eq!(MediaType::Html.extension(), "html");
        assert_eq!(MediaType::Html.image_format(), None);
    }

    #[test]
    fn declared_types_and_limits() {
        assert_eq!(
            MediaType::parse("Image/PNG; charset=x"),
            Some(MediaType::Png)
        );
        assert_eq!(MediaType::parse("image/svg+xml"), None);
        assert_eq!(MediaType::parse("video/quicktime"), None);
        assert_eq!(MediaType::Png.max_bytes(), 10 * 1024 * 1024);
        assert_eq!(MediaType::Webm.max_bytes(), 50 * 1024 * 1024);
        assert_eq!(MediaType::Mp4.kind(), Kind::Video);
        assert_eq!(MediaType::Gif.image_format(), Some(ImageFormat::Gif));
    }

    #[test]
    fn captions_pairs_and_digests() {
        assert_eq!(
            caption("  The plan picker on a phone ").unwrap(),
            "The plan picker on a phone"
        );
        assert!(caption("two\nlines").is_err());
        assert!(caption("   ").is_err());
        assert!(caption(&"é".repeat(200)).is_ok());
        assert!(caption(&"é".repeat(201)).is_err());
        assert_eq!(pair("settings-2").unwrap(), "settings-2");
        for bad in ["", "-a", "A", "a b", &"a".repeat(41)] {
            assert!(pair(bad).is_err(), "{bad:?}");
        }
        assert_eq!(sha256(&"AB".repeat(32)).unwrap(), "ab".repeat(32));
        assert!(sha256("abc").is_err());
        assert!(head_sha(&"a".repeat(40)).is_ok());
        assert!(head_sha("abc1234").is_err());
    }
}
