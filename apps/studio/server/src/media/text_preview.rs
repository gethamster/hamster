//! Pure-Rust synchronous preview rasterizer for poster-less HTML media.
//!
//! When an HTML media item has no explicit `poster`:
//! - Plain `<pre>` text-output pages (`media.py text` or delivery sandbox dumps with no
//!   interactive/rich tags) use the fast `<pre>` path and render verbatim wrapped monospace lines.
//! - Styled HTML pages (validation reports with headings, cards, tables, lists, paragraphs, or
//!   pages containing `<style>`, `<script>`, `<svg>`, `<canvas>`, etc.) strip non-visible blocks
//!   and extract readable structured text into the same bounded light-theme JPEG summary card.
//! - A page of one embedded (`data:`) picture and little text shows that picture, checked as an
//!   uploaded image is. No address from a page is ever fetched.
//! - A page with nothing readable has no preview: chat apps show its caption and link.
//!
//! Tags are read as a browser reads them, whatever their length, so none reaches the text.

use super::{kind, store::PREVIEW_BOUNDS};
use crate::team_work::screenshot::jpeg;
use base64::Engine;
use fontdue::{Font, FontSettings, Metrics};
use image::{Rgb, RgbImage};
use std::collections::HashMap;
use std::sync::LazyLock;

/// Embedded JetBrains Mono Regular (SIL OFL 1.1; see `fonts/OFL.txt`).
const FONT_BYTES: &[u8] = include_bytes!("fonts/JetBrainsMono-Regular.ttf");

static FONT: LazyLock<Font> = LazyLock::new(|| {
    Font::from_bytes(FONT_BYTES, FontSettings::default())
        .expect("embedded JetBrainsMono-Regular.ttf must parse")
});

/// Fixed preview card width in pixels.
const CARD_WIDTH: u32 = 1000;
/// Maximum rendered body lines before truncating with a footer summary.
const MAX_LINES: usize = 40;
/// Maximum monospace columns per rendered body line.
const MAX_COLS: usize = 100;
/// Maximum header title characters before truncating with an ellipsis.
const MAX_TITLE_CHARS: usize = 92;
/// The most text, in characters, a page may hold and still be shown as its one picture.
const LITTLE_TEXT_CHARS: usize = 280;
/// Beside text, a picture narrower than this is an icon, not the page's content.
const MIN_PICTURE_WIDTH: u32 = 200;
/// Minimum card height so one-line outputs still look like a balanced card.
const MIN_CARD_HEIGHT: u32 = 120;

const PAD_X: u32 = 34;
const BODY_PAD_Y: u32 = 22;
const HEADER_HEIGHT: u32 = 44;
const LINE_HEIGHT: u32 = 22;
const FOOTER_GAP: u32 = 8;

const BODY_FONT_SIZE: f32 = 15.5;
const HEADER_FONT_SIZE: f32 = 14.0;

const BG_COLOR: Rgb<u8> = Rgb([255, 255, 255]);
const HEADER_BG_COLOR: Rgb<u8> = Rgb([246, 248, 250]);
const BORDER_COLOR: Rgb<u8> = Rgb([208, 215, 222]);
const HEADER_TEXT_COLOR: Rgb<u8> = Rgb([36, 41, 47]);
const BODY_TEXT_COLOR: Rgb<u8> = Rgb([31, 35, 40]);
const FOOTER_TEXT_COLOR: Rgb<u8> = Rgb([87, 96, 106]);

/// HTML tags that indicate an interactive, graphic, or non-plain-text page rather than a
/// `<pre>` text-output dump. Checked case-insensitively on raw HTML tags.
const NON_TEXT_TAGS: &[&str] = &[
    "canvas", "svg", "script", "iframe", "video", "audio", "object", "embed", "table", "img",
    "form",
];

/// Extracted text-output HTML content ready for bounded rasterization.
#[derive(Debug, PartialEq, Eq)]
struct ExtractedText<'a> {
    title: Option<String>,
    lines: Vec<String>,
    omitted_lines: usize,
    /// The `src` of the page's one embedded picture, when the page holds little text.
    picture: Option<&'a str>,
}

/// Renders a JPEG preview for a poster-less HTML page, or returns `None` when the HTML is not
/// valid UTF-8 or has neither visible text nor one embedded picture.
pub(crate) fn render(html_bytes: &[u8], caption: &str) -> Option<Vec<u8>> {
    let extracted = extract(html_bytes, caption)?;
    let has_text = !extracted.lines.is_empty();
    if let Some(picture) = extracted.picture.and_then(|src| fit_picture(src, has_text)) {
        return Some(picture);
    }
    if !has_text {
        return None;
    }
    let card = rasterize_card(&extracted);
    match jpeg::fit_rgb_image(&card, &PREVIEW_BOUNDS, kind::PREVIEW_BYTES) {
        Ok(fitted) => fitted,
        Err(error) => {
            tracing::warn!(%error, "Failed to encode HTML preview JPEG");
            None
        }
    }
}

/// An embedded picture as a preview JPEG. It is untrusted: its type comes from its bytes, and it
/// must pass an uploaded image's limits. `None` for anything but a base64 `data:` image.
fn fit_picture(src: &str, beside_text: bool) -> Option<Vec<u8>> {
    let (header, data) = src.trim_start().split_once(',')?;
    let header = header.to_ascii_lowercase();
    if !header.starts_with("data:image/") || !header.ends_with(";base64") {
        return None;
    }
    let data: String = data.split_ascii_whitespace().collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()?;
    let found = kind::sniff(&bytes).ok()?;
    let format = found.image_format()?;
    if bytes.len() as u64 > found.max_bytes() {
        return None;
    }
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format);
    let (width, height) = reader.into_dimensions().ok()?;
    if width.max(height) > kind::MAX_IMAGE_SIDE || (beside_text && width < MIN_PICTURE_WIDTH) {
        return None;
    }
    jpeg::fit_image(&bytes, format, &PREVIEW_BOUNDS, kind::PREVIEW_BYTES).ok()?
}

/// Extracts a bounded set of wrapped lines plus an optional header title from an HTML page.
///
/// Plain `<pre>` text-output pages without [`NON_TEXT_TAGS`] use the verbatim `<pre>` fast-path.
/// All other HTML pages fall back to structured text extraction (stripping `<script>`, `<style>`,
/// `<noscript>`, `<template>`, `<svg>`, `<canvas>`, and comments).
fn extract<'a>(html_bytes: &'a [u8], caption: &str) -> Option<ExtractedText<'a>> {
    let raw = std::str::from_utf8(html_bytes).ok()?;
    let html = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let title = extract_title(html, caption);

    if !has_non_text_tag(html)
        && let Some(pre_body) = extract_tag_inner(html, "pre")
    {
        let (lines, omitted_lines) = extract_bounded_lines(pre_body);
        if !lines.is_empty() && !lines.iter().all(|line| line.trim().is_empty()) {
            return Some(ExtractedText {
                title,
                lines,
                omitted_lines,
                picture: None,
            });
        }
    }

    let (lines, omitted_lines, picture) = extract_structured_lines(html);
    let chars: usize = lines.iter().map(|line| line.chars().count()).sum();
    let picture = picture.filter(|_| omitted_lines == 0 && chars <= LITTLE_TEXT_CHARS);
    (!lines.is_empty() || picture.is_some()).then_some(ExtractedText {
        title,
        lines,
        omitted_lines,
        picture,
    })
}

/// Returns `true` if `html` contains any raw opening tag from [`NON_TEXT_TAGS`].
/// Escaped text inside `<pre>` uses `&lt;...&gt;` rather than raw `<`, so it is unaffected.
fn has_non_text_tag(html: &str) -> bool {
    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            break;
        };
        i += rel + 1;
        if i >= bytes.len() {
            break;
        }
        // Skip HTML comments (`<!-- ... -->`) so commented notes don't false-positive.
        if bytes[i..].starts_with(b"!--") {
            if let Some(end) = find_ascii_subslice(&bytes[i + 3..], b"-->") {
                i += 3 + end + 3;
                continue;
            } else {
                break;
            }
        }
        for tag in NON_TEXT_TAGS {
            let t = tag.as_bytes();
            if bytes.len() >= i + t.len()
                && bytes[i..i + t.len()].eq_ignore_ascii_case(t)
                && matches!(
                    bytes.get(i + t.len()),
                    None | Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
                )
            {
                return true;
            }
        }
    }
    false
}

/// Extracts the inner slice between the first `<tag...>` and its matching `</tag>` (ASCII
/// case-insensitive).
fn extract_tag_inner<'a>(html: &'a str, tag: &str) -> Option<&'a str> {
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut i = 0;
    let content_start = loop {
        let rel = bytes[i..].iter().position(|&b| b == b'<')?;
        i += rel + 1;
        if bytes.len() >= i + tag_bytes.len()
            && bytes[i..i + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            && matches!(
                bytes.get(i + tag_bytes.len()),
                Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
            )
        {
            break find_tag_end(bytes, i)? + 1;
        }
    };

    let mut j = content_start;
    while j < bytes.len() {
        let rel = bytes[j..].iter().position(|&b| b == b'<')?;
        let tag_start = j + rel;
        let after_lt = tag_start + 1;
        if bytes.get(after_lt) == Some(&b'/') {
            let name_start = after_lt + 1;
            if bytes.len() >= name_start + tag_bytes.len()
                && bytes[name_start..name_start + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            {
                let mut k = name_start + tag_bytes.len();
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'>') {
                    return Some(&html[content_start..tag_start]);
                }
            }
        }
        j = after_lt;
    }
    None
}

fn find_ascii_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Chooses the header title: `<title>` if present and meaningful (not just the generic `"Output"`
/// default when a more descriptive `caption` is available), otherwise `caption`.
fn extract_title(html: &str, caption: &str) -> Option<String> {
    let raw_title = extract_tag_inner(html, "title")
        .map(|inner| decode_entities(&strip_inner_tags(inner)))
        .map(|decoded| collapse_single_line(&decoded))
        .filter(|s| !s.is_empty());
    let clean_caption = collapse_single_line(caption);
    let chosen = match raw_title {
        Some(title) if !(title.eq_ignore_ascii_case("output") && !clean_caption.is_empty()) => {
            title
        }
        _ if !clean_caption.is_empty() => clean_caption,
        Some(title) => title,
        None => return None,
    };
    Some(truncate_chars(&chosen, MAX_TITLE_CHARS))
}

fn collapse_single_line(input: &str) -> String {
    let mut out = String::new();
    let mut in_space = false;
    for ch in input.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !out.is_empty() {
                in_space = true;
            }
        } else {
            if in_space {
                out.push(' ');
                in_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let mut out = String::new();
    for _ in 0..max_chars {
        let Some(ch) = chars.next() else {
            return out;
        };
        out.push(ch);
    }
    if chars.next().is_some() {
        out.pop();
        out.push('…');
    }
    out
}

/// Extracts up to [`MAX_LINES`] wrapped lines (each at most [`MAX_COLS`] characters) from the
/// `<pre>` inner HTML, plus a fast count of remaining lines if truncated.
fn extract_bounded_lines(pre_inner: &str) -> (Vec<String>, usize) {
    // Tags go first: a line break or the byte budget below may fall inside one.
    let pre_inner = strip_inner_tags(pre_inner);
    let pre_inner = pre_inner.as_str();
    let mut lines: Vec<String> = Vec::with_capacity(MAX_LINES);
    let mut omitted_lines: usize = 0;

    // Split on logical lines without allocating a full decoded copy of huge inputs.
    // Strip a single leading newline immediately after `<pre>` (standard HTML `<pre>` behavior)
    // and a single trailing newline so `\n`-terminated dumps don't count an extra empty line.
    let trimmed_start = pre_inner
        .strip_prefix("\r\n")
        .or_else(|| pre_inner.strip_prefix('\n'))
        .unwrap_or(pre_inner);
    let trimmed = trimmed_start
        .strip_suffix("\r\n")
        .or_else(|| trimmed_start.strip_suffix('\n'))
        .unwrap_or(trimmed_start);

    let mut logical_iter = trimmed.split('\n');
    while let Some(raw_line) = logical_iter.next() {
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if lines.len() >= MAX_LINES {
            // Count this logical line plus remaining logical lines without decoding/allocating.
            omitted_lines += 1;
            for rest in logical_iter {
                let _ = rest;
                omitted_lines += 1;
            }
            break;
        }

        // For a single huge line (e.g. 2 MiB minified output with no newlines), bound how much
        // of the line we decode so we can never allocate megabytes or hang.
        let remaining_slots = MAX_LINES - lines.len();
        // Each character can be at most ~10 bytes as an HTML entity; cap decoded slice cleanly.
        let decode_byte_budget = (remaining_slots + 1) * MAX_COLS * 12;
        let (head, overflow_bytes) = split_utf8_prefix(raw_line, decode_byte_budget);
        let decoded = decode_entities(head);
        let expanded = expand_tabs_and_clean(&decoded);

        if expanded.is_empty() {
            lines.push(String::new());
            continue;
        }

        let mut col = 0usize;
        let mut current = String::with_capacity(MAX_COLS.min(expanded.len()));
        let mut chars = expanded.chars();
        let mut truncated_mid_line = false;
        while let Some(ch) = chars.next() {
            if col == MAX_COLS {
                lines.push(std::mem::take(&mut current));
                col = 0;
                if lines.len() >= MAX_LINES {
                    // Count remaining wrapped lines in this logical line.
                    let remaining_chars = 1 + chars.count() + overflow_bytes;
                    omitted_lines += remaining_chars.div_ceil(MAX_COLS);
                    truncated_mid_line = true;
                    break;
                }
            }
            current.push(ch);
            col += 1;
        }
        if !truncated_mid_line {
            lines.push(current);
            if overflow_bytes > 0 {
                omitted_lines += overflow_bytes.div_ceil(MAX_COLS);
                // Stop here rather than appending subsequent logical lines after a mid-line
                // truncation; count all remaining logical lines for the footer.
                for _ in logical_iter {
                    omitted_lines += 1;
                }
                break;
            }
        }
    }

    // Trim trailing blank lines only when nothing was omitted.
    if omitted_lines == 0 {
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
        }
    }

    (lines, omitted_lines)
}

/// Tags whose inner text is never visible body copy in a structured HTML summary.
const SKIP_CONTAINER_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "title", "svg", "canvas", "iframe", "object",
    "embed",
];

/// Extracts readable structured lines from general/styled HTML (headings, cards, paragraphs,
/// list items, table rows joined by ` | `, and `<pre>`/`<code>` blocks), stripping `<script>`,
/// `<style>`, `<noscript>`, `<template>`, `<svg>`, `<canvas>`, and HTML comments.
///
/// Also returns the `src` of the page's embedded picture when it has exactly one.
///
/// Strict single-pass O(N) over `html` with bounded output memory (`MAX_LINES` lines).
fn extract_structured_lines(source: &str) -> (Vec<String>, usize, Option<&str>) {
    let bytes = source.as_bytes();
    let mut pictures = 0usize;
    let mut picture = None;
    let mut collector = LineCollector::new();
    let mut i = 0usize;
    let mut pre_depth = 0usize;

    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'<') else {
            collector.push_raw_slice(&source[i..], pre_depth > 0);
            break;
        };
        if rel > 0 {
            collector.push_raw_slice(&source[i..i + rel], pre_depth > 0);
        }
        let start = i + rel;
        let after_lt = start + 1;
        if after_lt >= bytes.len() {
            break;
        }

        // HTML comment: `<!-- ... -->`
        if bytes[after_lt..].starts_with(b"!--") {
            if let Some(end) = find_ascii_subslice(&bytes[after_lt + 3..], b"-->") {
                i = after_lt + 3 + end + 3;
                continue;
            }
            // Unclosed comment: stop scanning so comment text never leaks.
            break;
        }

        let next = bytes[after_lt];
        let looks_like_tag = next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?');
        if !looks_like_tag {
            collector.push_raw_slice("<", pre_depth > 0);
            i = after_lt;
            continue;
        }

        // The page ends inside this tag: a browser shows nothing of it.
        let Some(tag_end) = find_tag_end(bytes, after_lt) else {
            break;
        };

        // Parse tag name (ASCII lowercase comparison without allocating).
        let is_closing = next == b'/';
        let name_start = if is_closing { after_lt + 1 } else { after_lt };
        let mut name_end = name_start;
        while name_end < tag_end
            && (bytes[name_end].is_ascii_alphanumeric() || bytes[name_end] == b'-')
        {
            name_end += 1;
        }
        let tag_name = &source[name_start..name_end];
        // Only `<svg/>` closes itself: a browser reads on after `<script/>` as script.
        let self_closing = bytes[tag_end - 1] == b'/' && tag_name.eq_ignore_ascii_case("svg");
        i = tag_end + 1;

        if tag_name.is_empty() {
            continue;
        }

        // Skip non-visible containers (`<script>`, `<style>`, `<svg>`, `<canvas>`, etc.).
        if !is_closing
            && !self_closing
            && SKIP_CONTAINER_TAGS
                .iter()
                .any(|skip| tag_name.eq_ignore_ascii_case(skip))
        {
            match find_closing_tag_end(bytes, i, tag_name.as_bytes()) {
                Some(after_close) => {
                    i = after_close;
                    continue;
                }
                None => break,
            }
        }

        if !is_closing
            && tag_name.eq_ignore_ascii_case("img")
            && let Some(src) = attribute(&source[name_end..tag_end], "src")
            && src
                .trim_start()
                .get(..5)
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        {
            pictures += 1;
            picture = Some(src);
        }

        if tag_name.eq_ignore_ascii_case("pre") {
            if is_closing {
                pre_depth = pre_depth.saturating_sub(1);
                collector.flush_line();
            } else {
                collector.request_blank_line();
                pre_depth += 1;
            }
            continue;
        }

        if pre_depth > 0 {
            if tag_name.eq_ignore_ascii_case("br") {
                collector.flush_line();
            }
            continue;
        }

        if tag_name.eq_ignore_ascii_case("td") || tag_name.eq_ignore_ascii_case("th") {
            if !is_closing {
                collector.start_table_cell();
            }
        } else if tag_name.eq_ignore_ascii_case("tr") {
            collector.flush_line();
        } else if tag_name.eq_ignore_ascii_case("li") {
            if is_closing {
                collector.flush_line();
            } else {
                collector.start_list_item();
            }
        } else if is_major_block_tag(tag_name) {
            if is_closing {
                collector.flush_line();
            } else {
                collector.request_blank_line();
            }
        } else if is_block_tag(tag_name) {
            collector.flush_line();
        }
    }

    let (lines, omitted_lines) = collector.finish();
    (lines, omitted_lines, picture.filter(|_| pictures == 1))
}

/// Finds the byte offset of the `>` that closes the tag whose `<` is just before `after_lt`, as a
/// browser does: a tag has no greatest length, and a `>` inside a quoted attribute value does not
/// close it. `None` when the page ends first; the caller then stops, so all scans together stay
/// O(N).
fn find_tag_end(bytes: &[u8], after_lt: usize) -> Option<usize> {
    let mut rest = bytes[after_lt..].iter().enumerate();
    let name = bytes.get(after_lt + usize::from(bytes.get(after_lt) == Some(&b'/')));
    if !name.is_some_and(u8::is_ascii_alphabetic) {
        // `<!doctype>`, `<?xml>` and `</ >` have no attributes: the first `>` closes them.
        return rest.find(|(_, b)| **b == b'>').map(|(i, _)| after_lt + i);
    }
    // A quote opens a value only right after `=`, so the one in `title=it's` does not.
    let mut value_starts = false;
    while let Some((i, &b)) = rest.next() {
        match b {
            b'>' => return Some(after_lt + i),
            b'"' | b'\'' if value_starts => {
                rest.find(|(_, end)| **end == b)?;
                value_starts = false;
            }
            _ => value_starts = b == b'=' || (value_starts && b.is_ascii_whitespace()),
        }
    }
    None
}

/// The value of attribute `name` in `tag`, the text between a tag's name and its `>`.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            return None;
        }
        // The first character always belongs to the name, so each pass moves on.
        let end = rest
            .char_indices()
            .skip(1)
            .find(|(_, c)| c.is_ascii_whitespace() || matches!(c, '/' | '='))
            .map_or(rest.len(), |(at, _)| at);
        let (key, after) = rest.split_at(end);
        let mut value = "";
        rest = after;
        if let Some(after) = after.trim_start().strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => after[1..].split_once(quote)?,
                _ => after.split_at(
                    after
                        .find(|c: char| c.is_ascii_whitespace())
                        .unwrap_or(after.len()),
                ),
            };
        }
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
}

/// Scans linearly from `start` for a matching `</tag>` (ASCII case-insensitive) and returns the
/// byte index immediately after its `>`.
fn find_closing_tag_end(bytes: &[u8], start: usize, tag_bytes: &[u8]) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        let rel = bytes[j..].iter().position(|&b| b == b'<')?;
        let after_lt = j + rel + 1;
        if bytes.get(after_lt) == Some(&b'/') {
            let name_start = after_lt + 1;
            if bytes.len() >= name_start + tag_bytes.len()
                && bytes[name_start..name_start + tag_bytes.len()].eq_ignore_ascii_case(tag_bytes)
            {
                let mut k = name_start + tag_bytes.len();
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if bytes.get(k) == Some(&b'>') {
                    return Some(k + 1);
                }
            }
        }
        j = after_lt;
    }
    None
}

fn is_major_block_tag(tag: &str) -> bool {
    [
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "table",
        "hr",
        "blockquote",
    ]
    .iter()
    .any(|name| tag.eq_ignore_ascii_case(name))
}

fn is_block_tag(tag: &str) -> bool {
    [
        "p",
        "div",
        "section",
        "article",
        "header",
        "footer",
        "main",
        "aside",
        "nav",
        "ul",
        "ol",
        "dl",
        "dt",
        "dd",
        "thead",
        "tbody",
        "tfoot",
        "caption",
        "figcaption",
        "summary",
        "details",
        "br",
    ]
    .iter()
    .any(|name| tag.eq_ignore_ascii_case(name))
}

/// Bounded accumulator for structured HTML lines.
struct LineCollector {
    lines: Vec<String>,
    omitted_lines: usize,
    current: String,
    current_has_text: bool,
    pending_space: bool,
    pending_cell_sep: bool,
    pending_bullet: bool,
    pending_blank: bool,
}

impl LineCollector {
    /// Caps per-line accumulation so a single huge paragraph never allocates megabytes.
    const MAX_ACCUM_BYTES: usize = (MAX_LINES + 1) * MAX_COLS * 4;

    fn new() -> Self {
        Self {
            lines: Vec::with_capacity(MAX_LINES),
            omitted_lines: 0,
            current: String::new(),
            current_has_text: false,
            pending_space: false,
            pending_cell_sep: false,
            pending_bullet: false,
            pending_blank: false,
        }
    }

    fn start_table_cell(&mut self) {
        if !self.current.is_empty() || self.current_has_text {
            self.pending_cell_sep = true;
            self.pending_space = false;
        }
    }

    fn start_list_item(&mut self) {
        self.flush_line();
        self.pending_bullet = true;
    }

    fn request_blank_line(&mut self) {
        self.flush_line();
        if !self.lines.is_empty() && self.lines.len() < MAX_LINES {
            self.pending_blank = true;
        }
    }

    fn push_raw_slice(&mut self, raw: &str, preserve_whitespace: bool) {
        if raw.is_empty() {
            return;
        }
        if preserve_whitespace {
            self.push_pre_raw(raw);
            return;
        }
        if self.lines.len() >= MAX_LINES {
            if raw.bytes().any(|b| !b.is_ascii_whitespace()) {
                self.current_has_text = true;
            }
            return;
        }
        // Bound entity decoding on huge single text nodes.
        let budget = Self::MAX_ACCUM_BYTES.saturating_sub(self.current.len());
        if budget == 0 {
            if raw.bytes().any(|b| !b.is_ascii_whitespace()) {
                self.current_has_text = true;
            }
            return;
        }
        let (head, overflow) = split_utf8_prefix(raw, budget.saturating_mul(3).max(MAX_COLS * 12));
        let decoded = decode_entities(head);
        for ch in decoded.chars() {
            if ch.is_whitespace() || ch.is_control() {
                if !self.current.is_empty() {
                    self.pending_space = true;
                }
                continue;
            }
            if self.current.is_empty() {
                if self.pending_blank && !self.lines.is_empty() {
                    if self.lines.len() < MAX_LINES {
                        self.lines.push(String::new());
                    }
                    self.pending_blank = false;
                    if self.lines.len() >= MAX_LINES {
                        self.current_has_text = true;
                        return;
                    }
                }
                if self.pending_bullet {
                    self.current.push_str("- ");
                    self.pending_bullet = false;
                }
                self.pending_space = false;
                self.pending_cell_sep = false;
            } else if self.pending_cell_sep {
                self.current.push_str(" | ");
                self.pending_cell_sep = false;
                self.pending_space = false;
            } else if self.pending_space {
                self.current.push(' ');
                self.pending_space = false;
            }
            if self.current.len() < Self::MAX_ACCUM_BYTES {
                self.current.push(ch);
            }
            self.current_has_text = true;
        }
        if overflow > 0 {
            self.omitted_lines += overflow.div_ceil(MAX_COLS);
        }
    }

    fn push_pre_raw(&mut self, raw: &str) {
        let mut iter = raw.split('\n').peekable();
        while let Some(part) = iter.next() {
            let part = part.strip_suffix('\r').unwrap_or(part);
            let is_last = iter.peek().is_none();
            if self.lines.len() >= MAX_LINES {
                if !part.trim().is_empty() || !is_last {
                    self.omitted_lines += 1;
                }
                continue;
            }
            let budget = Self::MAX_ACCUM_BYTES.saturating_sub(self.current.len());
            let (head, overflow) =
                split_utf8_prefix(part, budget.saturating_mul(3).max(MAX_COLS * 12));
            let decoded = decode_entities(head);
            let cleaned = expand_tabs_and_clean(&decoded);
            if !cleaned.is_empty() {
                if self.current.is_empty() && self.pending_blank && !self.lines.is_empty() {
                    if self.lines.len() < MAX_LINES {
                        self.lines.push(String::new());
                    }
                    self.pending_blank = false;
                    if self.lines.len() >= MAX_LINES {
                        self.omitted_lines += 1;
                        continue;
                    }
                }
                if self.current.len() < Self::MAX_ACCUM_BYTES {
                    self.current.push_str(&cleaned);
                }
                self.current_has_text = true;
            }
            if overflow > 0 {
                self.omitted_lines += overflow.div_ceil(MAX_COLS);
            }
            if !is_last {
                self.flush_line();
            }
        }
    }

    fn flush_line(&mut self) {
        self.pending_space = false;
        self.pending_cell_sep = false;
        self.pending_bullet = false;
        if self.lines.len() >= MAX_LINES {
            if self.current_has_text {
                self.omitted_lines += 1;
                self.current_has_text = false;
            }
            self.current.clear();
            return;
        }
        let trimmed = self.current.trim_end();
        if trimmed.is_empty() {
            self.current.clear();
            self.current_has_text = false;
            return;
        }
        let line = trimmed.to_owned();
        self.current.clear();
        self.current_has_text = false;
        self.push_wrapped_line(&line);
    }

    fn push_wrapped_line(&mut self, line: &str) {
        let mut rest = line;
        while !rest.is_empty() {
            if self.lines.len() >= MAX_LINES {
                let remaining_chars = rest.chars().count();
                self.omitted_lines += remaining_chars.div_ceil(MAX_COLS).max(1);
                break;
            }
            let (chunk, next) = split_wrapped_chunk(rest, MAX_COLS);
            self.lines.push(chunk.trim_end().to_owned());
            rest = next.trim_start();
        }
    }

    fn finish(mut self) -> (Vec<String>, usize) {
        self.flush_line();
        if self.omitted_lines == 0 {
            while self.lines.last().is_some_and(|line| line.trim().is_empty()) {
                self.lines.pop();
            }
        }
        (self.lines, self.omitted_lines)
    }
}

/// Splits `s` into a prefix of at most `max_cols` characters (preferring a word boundary in the
/// second half of the line when available) and the remaining suffix.
fn split_wrapped_chunk(s: &str, max_cols: usize) -> (&str, &str) {
    let mut last_space: Option<usize> = None;
    let half = max_cols / 2;
    for (count, (byte_idx, ch)) in s.char_indices().enumerate() {
        if count == max_cols {
            let split_at = last_space.unwrap_or(byte_idx);
            return (&s[..split_at], &s[split_at..]);
        }
        if ch == ' ' && count >= half {
            last_space = Some(byte_idx);
        }
    }
    (s, "")
}

/// Splits `s` at a UTF-8 char boundary at or before `max_bytes`, returning `(prefix, overflow_len)`.
fn split_utf8_prefix(s: &str, max_bytes: usize) -> (&str, usize) {
    if s.len() <= max_bytes {
        return (s, 0);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], s.len() - end)
}

/// Strips raw HTML tags (`<tag...>`, `</tag>`, `<!--...-->`) inside `<pre>` while leaving
/// escaped entities (`&lt;...&gt;`) and stray `<` comparisons intact. Text after a tag or comment
/// that never closes is dropped, as a browser does, which also keeps this O(N).
fn strip_inner_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while let Some(rel) = input[i..].find('<') {
        let after_lt = i + rel + 1;
        out.push_str(&input[i..after_lt - 1]);
        let end = match bytes.get(after_lt) {
            _ if bytes[after_lt..].starts_with(b"!--") => {
                find_ascii_subslice(&bytes[after_lt + 3..], b"-->")
                    .map(|end| after_lt + 3 + end + 2)
            }
            Some(b) if b.is_ascii_alphabetic() || matches!(b, b'/' | b'!' | b'?') => {
                find_tag_end(bytes, after_lt)
            }
            _ => {
                out.push('<');
                i = after_lt;
                continue;
            }
        };
        let Some(end) = end else {
            return out;
        };
        i = end + 1;
    }
    out.push_str(&input[i..]);
    out
}

/// Decodes standard named and numeric HTML character references safely.
fn decode_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == b'&') else {
            out.push_str(&input[i..]);
            break;
        };
        out.push_str(&input[i..i + rel]);
        let amp = i + rel;
        // Limit entity lookup window to 12 bytes (longest entity we decode is e.g. `&#x10FFFF;`).
        let window_end = (amp + 12).min(bytes.len());
        if let Some(semi_rel) = bytes[amp + 1..window_end].iter().position(|&b| b == b';') {
            let entity = &input[amp + 1..amp + 1 + semi_rel];
            if let Some(decoded) = decode_single_entity(entity) {
                out.push(decoded);
                i = amp + 1 + semi_rel + 1;
                continue;
            }
        }
        out.push('&');
        i = amp + 1;
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    match entity {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "mdash" => Some('—'),
        "ndash" => Some('–'),
        "hellip" => Some('…'),
        "bull" => Some('•'),
        "middot" => Some('·'),
        "rarr" => Some('→'),
        "larr" => Some('←'),
        "times" => Some('×'),
        "check" => Some('✓'),
        "copy" => Some('©'),
        "lsquo" => Some('‘'),
        "rsquo" => Some('’'),
        "ldquo" => Some('“'),
        "rdquo" => Some('”'),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                num.parse::<u32>().ok()?
            };
            let ch = char::from_u32(code)?;
            // Never emit NUL or unsafe control characters other than tab/newline.
            if ch.is_control() && !matches!(ch, '\t' | '\n' | '\r') {
                return None;
            }
            Some(ch)
        }
    }
}

/// Expands tabs to 4-column stops and removes stray control characters.
fn expand_tabs_and_clean(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else if !ch.is_control() {
            out.push(ch);
            col += 1;
        }
    }
    out
}

/// Rasterizes the extracted text onto a light-theme card (`CARD_WIDTH` px wide).
fn rasterize_card(extracted: &ExtractedText) -> RgbImage {
    let has_header = extracted.title.is_some();
    let has_footer = extracted.omitted_lines > 0;
    let header_h = if has_header { HEADER_HEIGHT } else { 0 };
    let body_h = (extracted.lines.len() as u32) * LINE_HEIGHT;
    let footer_h = if has_footer {
        FOOTER_GAP + LINE_HEIGHT
    } else {
        0
    };
    let card_height = (header_h + BODY_PAD_Y * 2 + body_h + footer_h).max(MIN_CARD_HEIGHT);

    let mut img = RgbImage::from_pixel(CARD_WIDTH, card_height, BG_COLOR);

    // Header strip background and divider.
    if has_header {
        fill_rect(&mut img, 0, 0, CARD_WIDTH, HEADER_HEIGHT, HEADER_BG_COLOR);
        fill_rect(&mut img, 0, HEADER_HEIGHT - 1, CARD_WIDTH, 1, BORDER_COLOR);
    }

    // Subtle 1px card border.
    fill_rect(&mut img, 0, 0, CARD_WIDTH, 1, BORDER_COLOR);
    fill_rect(&mut img, 0, card_height - 1, CARD_WIDTH, 1, BORDER_COLOR);
    fill_rect(&mut img, 0, 0, 1, card_height, BORDER_COLOR);
    fill_rect(&mut img, CARD_WIDTH - 1, 0, 1, card_height, BORDER_COLOR);

    let font = &*FONT;

    // Render header title if present.
    if let Some(title) = &extracted.title {
        let mut header_cache: HashMap<char, (Metrics, Vec<u8>)> = HashMap::new();
        let ascent = font
            .horizontal_line_metrics(HEADER_FONT_SIZE)
            .map(|m| m.ascent)
            .unwrap_or(HEADER_FONT_SIZE * 0.8);
        let baseline_y = ((HEADER_HEIGHT as f32 - HEADER_FONT_SIZE) * 0.5 + ascent).round() as i32;
        draw_text_line(
            &mut img,
            font,
            &mut header_cache,
            title,
            PAD_X as i32,
            baseline_y,
            HEADER_FONT_SIZE,
            HEADER_TEXT_COLOR,
            HEADER_BG_COLOR,
        );
    }

    // Render body lines with a shared per-card glyph cache.
    let mut body_cache: HashMap<char, (Metrics, Vec<u8>)> = HashMap::new();
    let body_ascent = font
        .horizontal_line_metrics(BODY_FONT_SIZE)
        .map(|m| m.ascent)
        .unwrap_or(BODY_FONT_SIZE * 0.8);
    let body_top = header_h + BODY_PAD_Y;

    for (idx, line) in extracted.lines.iter().enumerate() {
        let baseline_y =
            (body_top + (idx as u32) * LINE_HEIGHT) as i32 + body_ascent.round() as i32;
        draw_text_line(
            &mut img,
            font,
            &mut body_cache,
            line,
            PAD_X as i32,
            baseline_y,
            BODY_FONT_SIZE,
            BODY_TEXT_COLOR,
            BG_COLOR,
        );
    }

    if has_footer {
        let noun = if extracted.omitted_lines == 1 {
            "line"
        } else {
            "lines"
        };
        let footer = format!("… (+{} more {noun})", extracted.omitted_lines);
        let footer_y = (body_top + body_h + FOOTER_GAP) as i32 + body_ascent.round() as i32;
        draw_text_line(
            &mut img,
            font,
            &mut body_cache,
            &footer,
            PAD_X as i32,
            footer_y,
            BODY_FONT_SIZE,
            FOOTER_TEXT_COLOR,
            BG_COLOR,
        );
    }

    img
}

fn fill_rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, color: Rgb<u8>) {
    let x_end = (x + w).min(img.width());
    let y_end = (y + h).min(img.height());
    for py in y..y_end {
        for px in x..x_end {
            img.put_pixel(px, py, color);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_line(
    img: &mut RgbImage,
    font: &Font,
    cache: &mut HashMap<char, (Metrics, Vec<u8>)>,
    text: &str,
    start_x: i32,
    baseline_y: i32,
    font_size: f32,
    fg: Rgb<u8>,
    bg: Rgb<u8>,
) {
    let mut pen_x = start_x as f32;
    let max_x = (img.width().saturating_sub(PAD_X)) as i32;
    let img_w = img.width() as i32;
    let img_h = img.height() as i32;

    for raw_ch in text.chars() {
        let ch = if raw_ch == ' ' || font.lookup_glyph_index(raw_ch) != 0 {
            raw_ch
        } else {
            '?'
        };
        let (metrics, bitmap) = cache
            .entry(ch)
            .or_insert_with(|| font.rasterize(ch, font_size));

        let gx_base = pen_x.round() as i32 + metrics.xmin;
        let gy_base = baseline_y - metrics.height as i32 - metrics.ymin;

        if gx_base >= max_x {
            break;
        }

        if metrics.width > 0 && metrics.height > 0 {
            for row in 0..metrics.height {
                let py = gy_base + row as i32;
                if py < 0 || py >= img_h {
                    continue;
                }
                let row_offset = row * metrics.width;
                for col in 0..metrics.width {
                    let px = gx_base + col as i32;
                    if px < 0 || px >= img_w {
                        continue;
                    }
                    let cov = bitmap[row_offset + col];
                    if cov == 0 {
                        continue;
                    }
                    let blended = blend_pixel(bg, fg, cov);
                    img.put_pixel(px as u32, py as u32, blended);
                }
            }
        }

        pen_x += metrics.advance_width;
    }
}

#[inline]
fn blend_pixel(bg: Rgb<u8>, fg: Rgb<u8>, alpha: u8) -> Rgb<u8> {
    if alpha == 255 {
        return fg;
    }
    let a = u16::from(alpha);
    let inv = 255 - a;
    Rgb([
        ((u16::from(fg.0[0]) * a + u16::from(bg.0[0]) * inv) / 255) as u8,
        ((u16::from(fg.0[1]) * a + u16::from(bg.0[1]) * inv) / 255) as u8,
        ((u16::from(fg.0[2]) * a + u16::from(bg.0[2]) * inv) / 255) as u8,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn media_py_text_html(title: &str, pre_body: &str) -> Vec<u8> {
        format!(
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title><style>\
             :root{{color-scheme:light dark}}body{{margin:0;padding:12px;font:12px/1.5 ui-monospace,monospace;\
             color:#1f2328;background:#fff}}pre{{margin:0;white-space:pre-wrap;overflow-wrap:anywhere}}</style></head>\
             <body><pre>{pre_body}</pre></body></html>\n"
        )
        .into_bytes()
    }

    #[test]
    fn extracts_pre_and_decodes_html_entities() {
        let html = media_py_text_html(
            "cargo test &amp; check",
            "running 3 tests\n&lt;div class=&quot;ok&quot;&gt;it&#39;s &amp; &#x2713; &#65;&lt;/div&gt;\n<span>stray tag</span>\tindented",
        );
        let extracted = extract(&html, "fallback caption").expect("should extract");
        assert_eq!(extracted.title.as_deref(), Some("cargo test & check"));
        assert_eq!(extracted.omitted_lines, 0);
        assert_eq!(
            extracted.lines,
            vec![
                "running 3 tests",
                "<div class=\"ok\">it's & ✓ A</div>",
                "stray tag   indented",
            ]
        );
    }

    #[test]
    fn uses_caption_when_title_is_missing_or_generic_output() {
        let html = media_py_text_html("Output", "ok 42 passed");
        let extracted = extract(&html, "cargo gc test --quiet").expect("should extract");
        assert_eq!(extracted.title.as_deref(), Some("cargo gc test --quiet"));

        let no_title = b"<!doctype html><html><body><pre>plain output</pre></body></html>";
        let extracted = extract(no_title, "build log").expect("should extract");
        assert_eq!(extracted.title.as_deref(), Some("build log"));
    }

    #[test]
    fn styled_html_report_extracts_headings_cards_tables_lists_and_renders_jpeg() {
        let report = br#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>Validation Report &mdash; Slack 2-Way Sync</title>
  <style>
    body { font-family: system-ui; background: #0d1117; color: #e6edf3; }
    .card { border: 1px solid #30363d; padding: 12px; }
  </style>
</head>
<body>
  <!-- internal comment that must not appear -->
  <h1>Slack 2-Way Sync Validation</h1>
  <div class="cards">
    <div class="card"><strong>Passed:</strong> 42 / 42</div>
    <div class="card"><strong>Duration:</strong> 1.4s</div>
  </div>
  <h2>Checks</h2>
  <table>
    <thead><tr><th>Suite</th><th>Result</th><th>Time</th></tr></thead>
    <tbody>
      <tr><td>media::text_preview</td><td>PASS &check;</td><td>120ms</td></tr>
      <tr><td>chat::thread_list</td><td>PASS &check;</td><td>340ms</td></tr>
    </tbody>
  </table>
  <ul>
    <li>Inline JPEG preview served for poster-less HTML</li>
    <li>Entities decoded: &amp; &lt;tag&gt; &quot;quoted&quot; &#39;ok&#39;</li>
  </ul>
  <script>console.log("SECRET_SCRIPT_SHOULD_NOT_LEAK");</script>
  <noscript>NOSCRIPT_SHOULD_NOT_LEAK</noscript>
  <template><p>TEMPLATE_SHOULD_NOT_LEAK</p></template>
</body>
</html>"#;

        let extracted = extract(report, "fallback caption").expect("should extract report");
        assert_eq!(
            extracted.title.as_deref(),
            Some("Validation Report — Slack 2-Way Sync")
        );
        assert_eq!(extracted.omitted_lines, 0);
        let joined = extracted.lines.join("\n");
        assert!(joined.contains("Slack 2-Way Sync Validation"), "{joined}");
        assert!(joined.contains("Passed: 42 / 42"), "{joined}");
        assert!(joined.contains("Duration: 1.4s"), "{joined}");
        assert!(joined.contains("Suite | Result | Time"), "{joined}");
        assert!(
            joined.contains("media::text_preview | PASS ✓ | 120ms"),
            "{joined}"
        );
        assert!(
            joined.contains("chat::thread_list | PASS ✓ | 340ms"),
            "{joined}"
        );
        assert!(
            joined.contains("- Inline JPEG preview served for poster-less HTML"),
            "{joined}"
        );
        assert!(
            joined.contains("- Entities decoded: & <tag> \"quoted\" 'ok'"),
            "{joined}"
        );
        assert!(!joined.contains("font-family"), "CSS leaked: {joined}");
        assert!(!joined.contains("SECRET_SCRIPT"), "script leaked: {joined}");
        assert!(
            !joined.contains("NOSCRIPT_SHOULD"),
            "noscript leaked: {joined}"
        );
        assert!(
            !joined.contains("TEMPLATE_SHOULD"),
            "template leaked: {joined}"
        );
        assert!(
            !joined.contains("internal comment"),
            "comment leaked: {joined}"
        );

        let jpeg = render(report, "fallback caption").expect("should render jpeg");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]), "valid JPEG magic");
        assert!(jpeg.len() <= kind::PREVIEW_BYTES);
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .expect("valid decodable JPEG");
        assert_eq!(decoded.width(), CARD_WIDTH);
        assert!(decoded.height() <= kind::PREVIEW_SIDE);
        assert!(decoded.height() >= MIN_CARD_HEIGHT);
    }

    #[test]
    fn a_page_with_nothing_readable_has_no_preview() {
        for page in [
            "<!doctype html><html><body><canvas id=\"c\"></canvas><script>draw()</script></body></html>",
            "<!doctype html><html><head><title>Sparkline</title></head><body><svg width=\"200\"><rect width=\"100\"/></svg></body></html>",
        ] {
            assert_eq!(render(page.as_bytes(), "Latency chart"), None);
        }

        // Escaped <script> inside <pre> is plain text output and still uses the <pre> fast-path.
        let escaped_script = media_py_text_html(
            "grep output",
            "match: &lt;script&gt;alert(1)&lt;/script&gt;",
        );
        let extracted = extract(&escaped_script, "grep").expect("escaped script is text");
        assert_eq!(extracted.lines, vec!["match: <script>alert(1)</script>"]);
    }

    #[test]
    fn styled_html_with_unclosed_script_and_huge_table_stays_bounded_and_fast() {
        let unclosed_script =
            b"<!doctype html><html><body><h1>Summary</h1><p>Visible line</p><script>const secret = 1;";
        let extracted = extract(unclosed_script, "cap").expect("visible prefix extracted");
        let joined = extracted.lines.join("\n");
        assert!(joined.contains("Summary"));
        assert!(joined.contains("Visible line"));
        assert!(!joined.contains("secret"));

        let mut huge_table = String::from("<!doctype html><html><body><table>");
        for i in 0..5_000 {
            huge_table.push_str(&format!("<tr><td>row-{i:04}</td><td>ok</td></tr>"));
        }
        huge_table.push_str("</table></body></html>");
        let start = Instant::now();
        let extracted = extract(huge_table.as_bytes(), "Big table").expect("should extract");
        assert_eq!(extracted.lines.len(), MAX_LINES);
        assert!(extracted.omitted_lines > 0);
        assert!(
            start.elapsed().as_millis() < 200,
            "extracting huge HTML table took {}ms",
            start.elapsed().as_millis()
        );
    }

    #[test]
    fn renders_valid_jpeg_within_preview_bounds() {
        let html = media_py_text_html(
            "cargo gc test -p studio text_preview",
            "running 4 tests\ntest media::text_preview::tests::a ... ok\ntest media::text_preview::tests::b ... ok\n\ntest result: ok. 4 passed; 0 failed",
        );
        let jpeg = render(&html, "cargo gc test").expect("should render jpeg");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]), "valid JPEG magic");
        assert!(jpeg.len() <= kind::PREVIEW_BYTES);
        let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg)
            .expect("valid decodable JPEG");
        assert_eq!(decoded.width(), CARD_WIDTH);
        assert!(decoded.height() <= kind::PREVIEW_SIDE);
        assert!(decoded.height() >= MIN_CARD_HEIGHT);
    }

    #[test]
    fn huge_input_is_strictly_bounded_in_lines_and_fast() {
        let _ = &*FONT;
        let mut body = String::with_capacity(512 * 1024);
        for i in 0..10_000 {
            body.push_str(&format!(
                "line {i:05}: test result: ok. elapsed=1.23ms status=200 path=/api/v1/media/preview\n"
            ));
        }
        let html = media_py_text_html("large test run", &body);
        let start = Instant::now();
        let extracted = extract(&html, "large test run").expect("should extract");
        assert_eq!(extracted.lines.len(), MAX_LINES);
        assert_eq!(extracted.omitted_lines, 10_000 - MAX_LINES);
        let jpeg = render(&html, "large test run").expect("should render");
        let elapsed = start.elapsed();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(jpeg.len() <= kind::PREVIEW_BYTES);
        assert!(
            elapsed.as_millis() < 1_000,
            "rendering huge text HTML took {}ms",
            elapsed.as_millis()
        );
    }

    #[test]
    fn huge_single_line_without_newlines_is_bounded() {
        let _ = &*FONT;
        let body = "A".repeat(1_500_000);
        let html = media_py_text_html("minified", &body);
        let start = Instant::now();
        let extracted = extract(&html, "minified").expect("should extract");
        assert_eq!(extracted.lines.len(), MAX_LINES);
        assert!(extracted.omitted_lines > 0);
        assert!(extracted.lines.iter().all(|l| l.len() == MAX_COLS));
        let jpeg = render(&html, "minified").expect("should render");
        let elapsed = start.elapsed();
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
        assert!(
            elapsed.as_millis() < 1_000,
            "rendering huge single-line HTML took {}ms",
            elapsed.as_millis()
        );
    }

    /// Processor time this thread has used: unlike the clock, it stands still while other
    /// work has the machine.
    fn thread_time() -> std::time::Duration {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        #[allow(unsafe_code)]
        // SAFETY: `time` is a valid place to write the answer to.
        let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut time) };
        assert_eq!(read, 0);
        std::time::Duration::new(
            time.tv_sec.try_into().unwrap(),
            time.tv_nsec.try_into().unwrap(),
        )
    }

    #[test]
    fn adversarial_unclosed_tags_in_title_and_pre_stay_linear_time() {
        /// How much larger the second page is. Reading on to the end of the page from every
        /// tag would take this much squared.
        const GROWTH: usize = 32;
        let work = |size: usize| {
            let evil_title = "<a".repeat(6_250 * size);
            let evil_pre = format!("first line\n{}\nsecond line", "<a".repeat(1_562 * size));
            let html = media_py_text_html(&evil_title, &evil_pre);
            let start = thread_time();
            let extracted = extract(&html, "fallback").expect("should extract safely");
            let took = thread_time() - start;
            assert!(extracted.title.as_deref().unwrap().chars().count() <= MAX_TITLE_CHARS);
            assert_eq!(extracted.lines, vec!["first line"]);
            took
        };
        let (small, large) = (work(1), work(GROWTH));
        // Five times what growth in step gives, and about a sixth of the square.
        assert!(
            large < small * GROWTH as u32 * 5,
            "a page {GROWTH} times as large took {large:?} instead of {small:?}"
        );
    }

    #[test]
    fn structured_html_adversarial_unclosed_tags_and_quotes_stay_linear_time() {
        // 1. No closing `>` anywhere after `<!doctype html>`: the first `<a` reads to the end
        //    of the page and stops.
        let no_gt = format!("<!doctype html>{}", "<a".repeat(200_000));
        let start = Instant::now();
        let (lines, ..) = extract_structured_lines(&no_gt);
        assert!(lines.len() <= MAX_LINES);
        assert!(
            start.elapsed().as_millis() < 100,
            "no-gt structured HTML took {}ms",
            start.elapsed().as_millis()
        );

        // 2. Repeated `<a<a...>` windows: each window is one long tag.
        let window = format!("{}>", "<a".repeat(2_000));
        let repeated_windows = format!("<!doctype html><div>{}</div>", window.repeat(50));
        let start = Instant::now();
        let (lines, ..) = extract_structured_lines(&repeated_windows);
        assert!(lines.len() <= MAX_LINES);
        assert!(
            start.elapsed().as_millis() < 100,
            "repeated <a windows took {}ms",
            start.elapsed().as_millis()
        );

        // 3. Repeated unclosed attribute quotes: every scan starts where the last ended.
        let quoted_window = format!("{}>", "<a x=\"".repeat(2_000));
        let repeated_quotes = format!("<!doctype html><div>{}</div>", quoted_window.repeat(50));
        let start = Instant::now();
        let (lines, ..) = extract_structured_lines(&repeated_quotes);
        assert!(lines.len() <= MAX_LINES);
        assert!(
            start.elapsed().as_millis() < 200,
            "repeated unclosed quotes took {}ms",
            start.elapsed().as_millis()
        );
    }

    #[test]
    fn structured_html_handles_multibyte_utf8_adjacent_to_tags_comments_and_entities() {
        let html = "<!doctype html><html><body>\
            <h1>🚀中文“Report”</h1>\
            <p>日本語<span>🔥</span>“smart”&amp;&amp;ok&#x&#x2713;结束</p>\
            <p>Emoji🎉<!--隐藏注释-->中文</p>\
            <p>Before🚀<script>const x = '🧪秘密';</script>After“✓”</p>\
            <p>Truncated🎉<script>unclosed_secret_日本語</p>\
            </body></html>";
        let extracted = extract(html.as_bytes(), "UTF-8 report").expect("should extract UTF-8");
        let joined = extracted.lines.join("\n");
        assert!(joined.contains("🚀中文“Report”"), "{joined}");
        assert!(joined.contains("日本語🔥“smart”&&ok&#x✓结束"), "{joined}");
        assert!(joined.contains("Emoji🎉中文"), "{joined}");
        assert!(joined.contains("Before🚀After“✓”"), "{joined}");
        assert!(joined.contains("Truncated🎉"), "{joined}");
        assert!(!joined.contains("隐藏注释"), "comment leaked: {joined}");
        assert!(!joined.contains("秘密"), "script leaked: {joined}");
        assert!(
            !joined.contains("unclosed_secret"),
            "unclosed script leaked: {joined}"
        );

        let jpeg = render(html.as_bytes(), "UTF-8 report").expect("should render UTF-8 JPEG");
        assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    }

    fn picture_uri(width: u32, height: u32) -> String {
        let mut png = Vec::new();
        // Noise, so the PNG stays far larger than any tag a page usually holds.
        RgbImage::from_fn(width, height, |x, y| {
            let n = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)).to_le_bytes();
            Rgb([200, n[1], n[2]])
        })
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        let data = base64::engine::general_purpose::STANDARD.encode(png);
        format!("data:image/png;base64,{data}")
    }

    fn size(jpeg: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn a_page_of_one_embedded_picture_shows_that_picture() {
        let uri = picture_uri(640, 300);
        assert!(uri.len() > 100_000);
        let page = format!(
            "<!doctype html><title>Before, live</title><body style=\"margin:0\"><img alt=\"A > B\" style=\"max-width:100%\" src=\"{uri}\">\n<p>One short note</p>"
        );
        assert_eq!(
            size(&render(page.as_bytes(), "Before").unwrap()),
            (640, 300)
        );
        // A small icon beside text is not the page's content.
        let icon = page.replace(&uri, &picture_uri(16, 16));
        assert_eq!(
            size(&render(icon.as_bytes(), "Before").unwrap()).0,
            CARD_WIDTH
        );
        // Two pictures, or a page of text around one: the text is the preview.
        let text = "Readable words. ".repeat(40);
        for page in [
            format!("<!doctype html><p>Two</p><img src='{uri}'><img src='{uri}'>"),
            format!("<!doctype html><p>{text}</p><img src='{uri}'>"),
        ] {
            assert_eq!(size(&render(page.as_bytes(), "x").unwrap()).0, CARD_WIDTH);
        }
    }

    #[test]
    fn an_embedded_picture_is_checked_and_an_address_is_never_a_picture() {
        let html = "data:image/png;base64,PCFkb2N0eXBlIGh0bWw+PHA+SGk8L3A+";
        let svg =
            "data:image/svg+xml;base64,PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnLz4=";
        for src in [
            html,
            svg,
            "data:image/png;base64,iVBORw0KGgo=",
            "data:image/png;base64,%%%",
            "https://example.com/a.png",
            "file:///etc/passwd",
            &picture_uri(kind::MAX_IMAGE_SIDE + 1, 1),
        ] {
            let page = format!("<!doctype html><title>T</title><img src=\"{src}\">");
            assert_eq!(render(page.as_bytes(), "Caption"), None, "{src:.60}");
        }
    }

    #[test]
    fn no_tag_of_any_length_is_read_as_text() {
        let long = "QUJD".repeat(50_000);
        for tag in [
            format!("<img alt=\"a\" src=\"data:image/png;base64,{long}\">"),
            format!("<div style='background:url(data:image/png;base64,{long})'></div>"),
            format!("<a title=\"a>QUJD<b\" href={long}></a>"),
            format!("<p class=it's title=\"\n{long}\n\"></p>"),
            format!("<!-- {long} -->"),
            format!("<script/>{long}</script>"),
        ] {
            let kept = |html: &str| extract(html.as_bytes(), "").unwrap().lines.join("\n");
            for page in [
                format!("<!doctype html><p>before</p>{tag}<p>after</p>"),
                format!(
                    "<!doctype html><html><head><title>T</title><body x='>QUJD'><p>before</p>{tag}<p>after</p>"
                ),
                format!("<!doctype html><pre data-x='>QUJD'>before\n{tag}after</pre>"),
            ] {
                let text = kept(&page);
                assert!(
                    text.contains("before") && text.contains("after"),
                    "{text:.200}"
                );
                assert!(!text.contains("QUJD") && !text.contains('<'), "{text:.200}");
            }
        }
        // A page that ends inside a tag shows only what came before it, as a browser does.
        let cut = format!("<!doctype html><p>before</p><img src=\"{long}");
        assert_eq!(extract(cut.as_bytes(), "").unwrap().lines, vec!["before"]);
        let title = format!("<!doctype html><title><i x=\"{long}\">Name</i></title><p>before</p>");
        let extracted = extract(title.as_bytes(), "").unwrap();
        assert_eq!(extracted.title.as_deref(), Some("Name"));
    }
}
