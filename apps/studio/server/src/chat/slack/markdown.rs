//! Markdown to Slack `mrkdwn` and Block Kit `table` conversion for 2-way thread sync
//! and Slack message surfaces.
//!
//! Fixes three formatting issues that occur when Hamster Markdown comments sync to Slack:
//! 1. GFM pipe tables render via Slack's native Block Kit `table` block (up to 1 per message,
//!    within Slack's row/column/character limits), with a clean bulleted-row `mrkdwn` fallback
//!    for additional or oversized tables.
//! 2. Markdown links with backtick labels (e.g. `` [`submission:e091ebce`](https://...) ``)
//!    convert cleanly to clickable Slack `<url|label>` links.
//! 3. Bold wrapping inline code (e.g. `` **`48.2`** ``, `` **`-86%` / `-89%`** ``) never leaves
//!    stray `*` or `**` characters hugging backticks in Slack `mrkdwn`.

use serde_json::{Value, json};

use super::super::media::Image;
use super::super::thread_list;

/// Slack's hard limit for a single Block Kit `table` block (including the header row).
pub(crate) const MAX_TABLE_ROWS: usize = 100;
/// Slack's hard limit for columns in a Block Kit `table` block.
pub(crate) const MAX_TABLE_COLS: usize = 20;
/// Conservative aggregate character cap across all cells in a Block Kit `table` block
/// (Slack's hard limit is 10,000 characters across all table cells in a message).
pub(crate) const MAX_TABLE_CHARS: usize = 9_500;
/// Maximum characters in a Slack Block Kit `section` `mrkdwn` text field.
const MAX_SECTION_CHARS: usize = 3_000;
/// Maximum Block Kit blocks Slack accepts in one message.
pub(crate) const MAX_BLOCKS: usize = 50;

/// Column alignment parsed from a GFM table delimiter row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ColumnAlign {
    Left,
    Center,
    Right,
}

impl ColumnAlign {
    fn as_slack_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Center => "center",
            Self::Right => "right",
        }
    }
}

/// A parsed GFM pipe table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GfmTable {
    pub(crate) headers: Vec<String>,
    pub(crate) alignments: Vec<ColumnAlign>,
    pub(crate) rows: Vec<Vec<String>>,
}

/// A top-level Markdown segment outside or inside a GFM table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MdSegment {
    Prose(String),
    Table(GfmTable),
}

/// Rendered Slack payload for a Hamster thread comment.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RenderedComment {
    /// Block Kit blocks when the comment has an attribution `context` block, a native `table`
    /// block, or inline images. `None` when plain Slack `mrkdwn` suffices (no attribution, no
    /// table block, and no images) or when the rendered message exceeds Slack's 50-block limit.
    pub(crate) blocks: Option<Vec<Value>>,
    /// Pre-formatted Slack `mrkdwn` text (used for text-only posts, notifications, and
    /// fallback if Slack refuses `blocks`). All GFM tables use the bulleted-row fallback here.
    pub(crate) fallback_mrkdwn: String,
}

/// Converts GFM Markdown into Slack `mrkdwn`, fixing backtick-labeled links, bold wrapping
/// inline code, and converting GFM pipe tables into bulleted-row fallbacks.
///
/// Preserves fenced code blocks (` ```...``` `), inline code spans (`` `...` ``), and
/// already-formatted Slack entities/links without double-escaping.
pub(crate) fn gfm_to_slack_mrkdwn(input: &str) -> String {
    let cleaned = strip_quote_indents(input);
    let segments = parse_gfm_segments(&cleaned);
    let mut out = String::with_capacity(cleaned.len());
    for (idx, segment) in segments.iter().enumerate() {
        if idx > 0 && !out.ends_with('\n') {
            out.push('\n');
        }
        match segment {
            MdSegment::Prose(text) => {
                out.push_str(&convert_prose_to_mrkdwn(text));
            }
            MdSegment::Table(table) => {
                out.push_str(&format_table_as_bullets(table, false));
            }
        }
    }
    out
}

/// Converts untrusted user/agent GFM Markdown into Slack `mrkdwn`: escapes `&`, `<`, `>` and
/// neutralizes broadcast mentions (`@channel`, `@here`, `@everyone`) outside code spans and valid
/// Markdown links, while converting `**bold**`, `__bold__`, `~~strike~~`, `[label](url)`, and GFM
/// pipe tables cleanly.
pub(crate) fn gfm_to_slack_mrkdwn_untrusted(input: &str) -> String {
    let cleaned = strip_quote_indents(input);
    let segments = parse_gfm_segments(&cleaned);
    let mut out = String::with_capacity(cleaned.len());
    for (idx, segment) in segments.iter().enumerate() {
        if idx > 0 && !out.ends_with('\n') {
            out.push('\n');
        }
        match segment {
            MdSegment::Prose(text) => {
                out.push_str(&convert_comment_prose(text));
            }
            MdSegment::Table(table) => {
                out.push_str(&format_table_as_bullets(table, true));
            }
        }
    }
    out
}

/// Truncates Slack `mrkdwn` to at most `max_chars` Unicode scalar values without cutting inside
/// inline code spans (`` `...` ``), fenced code blocks (```` ```...``` ````), Slack tokens
/// (`<url|label>`, `<@U...>`, `<!date^...>`), HTML entities (`&amp;`, `&lt;`, `&gt;`), or leaving
/// unmatched emphasis delimiters (`*`, `_`, `~`).
///
/// When a cut falls inside an atomic token (`<...>`, HTML entity) or an inline code span / code
/// fence with preceding content, backs out before the opening delimiter. When a cut falls inside
/// an open emphasis span (`*...*`, `_..._`, `~...~`), closes the open delimiters in reverse order
/// before appending `…` (or backs out if the span had no inner content).
pub(crate) fn truncate_mrkdwn(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }

    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut chars_so_far = 0usize;
    // Open emphasis stack: (byte_offset_of_opening_delim, delimiter_char)
    let mut emphasis: Vec<(usize, char)> = Vec::new();
    let mut cut_byte = 0usize;
    let mut cut_emphasis: Vec<(usize, char)> = Vec::new();

    while i < bytes.len() {
        // Reserve 1 char for `…` plus 1 char per currently open emphasis delimiter.
        let overhead = emphasis.len() + 1;
        if chars_so_far + overhead >= max_chars {
            break;
        }

        // Newline resets Slack inline emphasis (emphasis never crosses lines).
        if bytes[i] == b'\n' {
            emphasis.clear();
            let next_chars = chars_so_far + 1;
            if next_chars < max_chars {
                i += 1;
                chars_so_far = next_chars;
                cut_byte = i;
                cut_emphasis.clear();
                continue;
            }
            break;
        }

        // Fenced code block: ```...```
        if bytes[i..].starts_with(b"```") {
            let after_open = &text[i + 3..];
            if let Some(rel_close) = after_open.find("```") {
                let end = i + 3 + rel_close + 3;
                let span_chars = text[i..end].chars().count();
                if chars_so_far + span_chars + overhead <= max_chars {
                    i = end;
                    chars_so_far += span_chars;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    continue;
                }
            }
            // Fence does not fit: back out before ``` if we already have content.
            if cut_byte > 0 {
                break;
            }
            // Fence starts at index 0: take what fits and close with ``` + ….
            if max_chars < 7 {
                return "…".to_owned();
            }
            let budget = max_chars - 7; // ``` + inner + ``` + …
            let inner: String = text[i + 3..].chars().take(budget).collect();
            let trimmed = inner.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
            if trimmed.is_empty() {
                return "…".to_owned();
            }
            return format!("```{trimmed}```…");
        }

        // Inline code span: `...` (same line only).
        if bytes[i] == b'`' {
            let line_end = text[i + 1..].find('\n').map_or(bytes.len(), |n| i + 1 + n);
            if let Some(rel_close) = text[i + 1..line_end].find('`')
                && rel_close > 0
            {
                let end = i + 1 + rel_close + 1;
                let span_chars = text[i..end].chars().count();
                if chars_so_far + span_chars + overhead <= max_chars {
                    i = end;
                    chars_so_far += span_chars;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    continue;
                }
                // Does not fit: back out before ` if we have preceding content.
                if cut_byte > 0 {
                    break;
                }
                // Starts at index 0: truncate inside code span and close ` before ….
                let budget = max_chars.saturating_sub(3); // ` + inner + ` + …
                let inner: String = text[i + 1..i + 1 + rel_close]
                    .chars()
                    .take(budget)
                    .collect();
                let trimmed =
                    inner.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
                if trimmed.is_empty() {
                    return "…".to_owned();
                }
                return format!("`{trimmed}`…");
            }
            // Unclosed backtick: if we have preceding content and the rest won't fit, stop before
            // the stray backtick so we never emit a dangling `….
            if cut_byte > 0 {
                break;
            }
        }

        // Slack `<...>` token (`<url|label>`, `<@U...>`, `<!date^...>`, `<#C...>`).
        if bytes[i] == b'<' {
            let line_end = text[i + 1..].find('\n').map_or(bytes.len(), |n| i + 1 + n);
            if let Some(rel_close) = text[i + 1..line_end].find('>') {
                let end = i + 1 + rel_close + 1;
                let token_chars = text[i..end].chars().count();
                if chars_so_far + token_chars + overhead <= max_chars {
                    i = end;
                    chars_so_far += token_chars;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    continue;
                }
                // Never slice inside a Slack token: back out before `<`.
                break;
            }
        }

        // HTML entities (`&amp;`, `&lt;`, `&gt;`) treated atomically.
        if bytes[i] == b'&'
            && let Some(entity_len) = ["&amp;", "&lt;", "&gt;"]
                .iter()
                .find(|e| text[i..].starts_with(**e))
                .map(|e| e.len())
        {
            if chars_so_far + entity_len + overhead <= max_chars {
                i += entity_len;
                chars_so_far += entity_len;
                cut_byte = i;
                cut_emphasis = emphasis.clone();
                continue;
            }
            break;
        }

        // Slack inline emphasis delimiters: `*`, `_`, `~`.
        if matches!(bytes[i], b'*' | b'_' | b'~') {
            let delim = bytes[i] as char;
            let prev = text[..i].chars().next_back();
            let next = text[i + 1..].chars().next();

            // Check if this closes the top-most open emphasis delimiter.
            if emphasis.last().is_some_and(|&(_, d)| d == delim)
                && prev.is_some_and(|c| !c.is_whitespace() && c != delim)
                && next.is_none_or(|c| !c.is_alphanumeric())
            {
                // Closing reduces overhead by 1, so it fits whenever `chars_so_far + overhead <= max_chars`.
                if chars_so_far + emphasis.len() < max_chars {
                    emphasis.pop();
                    i += 1;
                    chars_so_far += 1;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    continue;
                }
                break;
            }

            // Check if this opens a real emphasis span (must have a matching closer on the same
            // line so stray `*` in `2 * 3` or `_` in `snake_case` is never treated as emphasis).
            let valid_open_before = prev.is_none_or(|c| !c.is_alphanumeric() && c != '\\');
            let valid_open_after = next.is_some_and(|c| !c.is_whitespace() && c != delim);
            if valid_open_before
                && valid_open_after
                && !emphasis.iter().any(|&(_, d)| d == delim)
                && has_matching_emphasis_closer(text, i + 1, delim)
            {
                // Need room for opening delim + at least 1 inner char + closing delim + ….
                if chars_so_far + 1 + (emphasis.len() + 1) + 1 < max_chars {
                    emphasis.push((i, delim));
                    i += 1;
                    chars_so_far += 1;
                    // Do not update `cut_byte` yet — wait until at least one inner char is emitted.
                    continue;
                }
                break;
            }
        }

        let ch = text[i..].chars().next().unwrap();
        let next_chars = chars_so_far + 1;
        if next_chars + emphasis.len() < max_chars {
            i += ch.len_utf8();
            chars_so_far = next_chars;
            cut_byte = i;
            cut_emphasis = emphasis.clone();
        } else {
            break;
        }
    }

    finalize_truncated_mrkdwn(text, cut_byte, cut_emphasis)
}

/// Returns whether `delim` (`*`, `_`, `~`) has a valid Slack closing delimiter later on the same
/// line (outside inline code spans and `<...>` tokens).
fn has_matching_emphasis_closer(text: &str, start: usize, delim: char) -> bool {
    let bytes = text.as_bytes();
    let line_end = text[start..].find('\n').map_or(bytes.len(), |n| start + n);
    let mut i = start;
    while i < line_end {
        if bytes[i] == b'`'
            && let Some(rel) = text[i + 1..line_end].find('`')
            && rel > 0
        {
            i = i + 1 + rel + 1;
            continue;
        }
        if bytes[i] == b'<'
            && let Some(rel) = text[i + 1..line_end].find('>')
        {
            i = i + 1 + rel + 1;
            continue;
        }
        if bytes[i] == delim as u8 {
            let prev = text[..i].chars().next_back();
            let next = text[i + 1..line_end].chars().next();
            if prev.is_some_and(|c| !c.is_whitespace() && c != delim)
                && next.is_none_or(|c| !c.is_alphanumeric())
            {
                return true;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

/// Trims trailing whitespace/zero-width spaces, drops any empty open emphasis spans, closes
/// remaining open emphasis spans in reverse order, and appends `…`.
fn finalize_truncated_mrkdwn(
    text: &str,
    mut cut_byte: usize,
    mut open: Vec<(usize, char)>,
) -> String {
    loop {
        let trimmed =
            text[..cut_byte].trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
        cut_byte = trimmed.len();
        if let Some(&(open_pos, delim)) = open.last()
            && cut_byte <= open_pos + delim.len_utf8()
        {
            cut_byte = open_pos;
            open.pop();
            continue;
        }
        break;
    }

    let mut out = String::with_capacity(cut_byte + open.len() + 3);
    out.push_str(&text[..cut_byte]);
    for &(_, delim) in open.iter().rev() {
        out.push(delim);
    }
    out.push('…');
    out
}

/// Checks whether byte offset `i` is at the start of a line with at most 3 leading spaces.
fn is_fence_line_start(text: &str, i: usize) -> bool {
    let line_start = text[..i].rfind('\n').map_or(0, |p| p + 1);
    let indent = &text[line_start..i];
    indent.len() <= 3 && indent.bytes().all(|b| b == b' ')
}

/// Checks whether a single line (without trailing `\n`) is a valid CommonMark closing fence
/// for `fence_byte` (`b'`'` or `b'~'`) of at least `fence_len` characters.
fn is_closing_fence_line(line: &str, fence_byte: u8, fence_len: usize) -> bool {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let bytes = line.as_bytes();
    let indent = bytes.iter().take_while(|&&b| b == b' ').count();
    if indent > 3 {
        return false;
    }
    let rest = &bytes[indent..];
    let run = rest.iter().take_while(|&&b| b == fence_byte).count();
    if run < fence_len {
        return false;
    }
    rest[run..].iter().all(|&b| b == b' ' || b == b'\t')
}

/// Finds the byte offset of the first exact run of `count` backticks in `s` (not part of a
/// longer run of backticks).
fn find_exact_backtick_run(s: &str, count: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'`' {
            let run = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            if run == count {
                return Some(pos);
            }
            pos += run;
        } else {
            pos += 1;
        }
    }
    None
}

/// A parsed multi-line CommonMark fenced code block starting at `start`.
struct MultiLineFence {
    fence_byte: u8,
    fence_len: usize,
    /// Byte offset of the `\n` ending the opening fence line.
    open_nl: usize,
    /// Byte offset where the body starts (`open_nl + 1`).
    body_start: usize,
    /// Byte offset where the body ends (start of closing fence line if closed, else `text.len()`).
    body_end: usize,
    /// Byte offset right after the closing fence line (before its `\n`, or EOF), if closed.
    block_end: Option<usize>,
}

/// Parses a multi-line CommonMark fenced code block (` ``` ` or `~~~`, >= 3 chars) at byte
/// offset `start`. Returns `None` if `start` is not a valid multi-line fence opening.
fn parse_multiline_fence_at(text: &str, start: usize) -> Option<MultiLineFence> {
    let bytes = text.as_bytes();
    let fence_byte = *bytes.get(start)?;
    if fence_byte != b'`' && fence_byte != b'~' {
        return None;
    }
    let fence_len = bytes[start..]
        .iter()
        .take_while(|&&b| b == fence_byte)
        .count();
    if fence_len < 3 || !is_fence_line_start(text, start) {
        return None;
    }
    let open_nl = start + fence_len + text[start + fence_len..].find('\n')?;
    let info = text[start + fence_len..open_nl]
        .strip_suffix('\r')
        .unwrap_or(&text[start + fence_len..open_nl]);
    // CommonMark: backtick fence info strings cannot contain backticks.
    if fence_byte == b'`' && info.contains('`') {
        return None;
    }

    let body_start = open_nl + 1;
    let mut pos = body_start;
    while pos <= bytes.len() {
        let line_end = text[pos..].find('\n').map_or(bytes.len(), |n| pos + n);
        let line = &text[pos..line_end];
        if is_closing_fence_line(line, fence_byte, fence_len) {
            return Some(MultiLineFence {
                fence_byte,
                fence_len,
                open_nl,
                body_start,
                body_end: pos,
                block_end: Some(line_end),
            });
        }
        if line_end == bytes.len() {
            break;
        }
        pos = line_end + 1;
    }

    Some(MultiLineFence {
        fence_byte,
        fence_len,
        open_nl,
        body_start,
        body_end: bytes.len(),
        block_end: None,
    })
}

/// Selects a bounded, non-empty preview of a fenced code block's body within `body_budget`
/// UTF-16 code units. Prefers complete lines; falls back to a UTF-8/UTF-16 char-boundary
/// prefix of the first non-whitespace line when it overflows. Returns `None` if no meaningful
/// content fits safely.
fn truncate_fenced_body(
    body: &str,
    body_budget: usize,
    fence_byte: u8,
    fence_len: usize,
) -> Option<String> {
    if body_budget == 0 || body.is_empty() {
        return None;
    }

    let raw = body.strip_suffix('\n').unwrap_or(body);
    let mut lines: Vec<&str> = Vec::new();
    let mut used_u16 = 0usize;

    for line in raw.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let line_u16 = line.encode_utf16().count();
        let needed = if lines.is_empty() {
            line_u16
        } else {
            1 + line_u16
        };
        if used_u16 + needed <= body_budget {
            lines.push(line);
            used_u16 += needed;
        } else {
            break;
        }
    }

    // Drop trailing blank/whitespace-only lines so the closing fence follows real content.
    while lines.last().is_some_and(|l| {
        l.trim_matches(|c: char| c.is_whitespace() || c == '\u{200b}')
            .is_empty()
    }) {
        lines.pop();
    }

    if !lines.is_empty() {
        return Some(lines.join("\n"));
    }

    // No complete non-whitespace line fit: take a UTF-16-safe char-boundary prefix of the
    // first non-whitespace line against the full `body_budget`.
    let first_non_ws = raw
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .find(|l| {
            !l.trim_matches(|c: char| c.is_whitespace() || c == '\u{200b}')
                .is_empty()
        })?;

    let mut prefix = String::new();
    let mut prefix_u16 = 0usize;
    for ch in first_non_ws.chars() {
        let w = ch.len_utf16();
        if prefix_u16 + w > body_budget {
            break;
        }
        prefix.push(ch);
        prefix_u16 += w;
    }

    let trimmed = prefix.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
    if trimmed.is_empty() || is_closing_fence_line(trimmed, fence_byte, fence_len) {
        return None;
    }

    Some(trimmed.to_owned())
}

/// Truncates GFM Markdown (as sent to Slack `markdown` blocks or `bounded_answer` previews) to at
/// most `max_utf16` UTF-16 code units (matching Slack's `js_length` limit) without cutting inside
/// Markdown links `[label](url)`, Slack `<url|label>` tokens, inline code spans, HTML entities,
/// or leaving unmatched `**`/`__`/`~~`/`*`/`_`/`~` spans.
///
/// Oversized multi-line fenced code blocks (` ``` ` or `~~~`) are shortened on a line boundary
/// (or UTF-16-safe char boundary if the first content line overflows) and closed cleanly with a
/// matching closing fence before `\n…` when enough budget remains for meaningful content;
/// otherwise we safely back out before the opening fence.
pub(crate) fn truncate_markdown_utf16(text: &str, max_utf16: usize) -> String {
    if max_utf16 == 0 {
        return String::new();
    }
    if text.encode_utf16().count() <= max_utf16 {
        return text.to_owned();
    }
    if max_utf16 == 1 {
        return "…".to_owned();
    }

    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut utf16_so_far = 0usize;
    // Open emphasis stack: (byte_offset_of_opening_delim, delimiter_str)
    let mut emphasis: Vec<(usize, &'static str)> = Vec::new();
    let mut cut_byte = 0usize;
    let mut cut_emphasis: Vec<(usize, &'static str)> = Vec::new();
    // True when `text[..cut_byte]` (after trimming trailing whitespace) ends on a closing fence
    // line, so finalization must separate `…` onto its own line (`\n…`) instead of breaking the
    // closing fence (` ```… `).
    let mut cut_ends_with_fence = false;

    let closing_utf16 =
        |stack: &[(usize, &'static str)]| -> usize { stack.iter().map(|(_, d)| d.len()).sum() };

    while i < bytes.len() {
        let overhead = closing_utf16(&emphasis) + 1; // closing delims + `…`
        if utf16_so_far + overhead >= max_utf16 {
            break;
        }

        // Newline resets inline emphasis.
        if bytes[i] == b'\n' {
            emphasis.clear();
            let extra = usize::from(cut_ends_with_fence);
            if utf16_so_far + 1 + 1 + extra <= max_utf16 {
                i += 1;
                utf16_so_far += 1;
                cut_byte = i;
                cut_emphasis.clear();
                continue;
            }
            break;
        }

        // Multi-line fenced code block: ``` or ~~~ (>= 3 chars) at line start.
        if (bytes[i] == b'`' || bytes[i] == b'~')
            && let Some(fence) = parse_multiline_fence_at(text, i)
        {
            if let Some(block_end) = fence.block_end {
                let span_u16 = text[i..block_end].encode_utf16().count();
                // Reserve 1 UTF-16 unit for `\n` before `…` in case truncation happens right after this fence.
                if utf16_so_far + span_u16 + overhead < max_utf16 {
                    i = block_end;
                    utf16_so_far += span_u16;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = true;
                    continue;
                }
            }

            // Overflowing (closed or unclosed) multi-line fenced code block: try emitting a
            // shortened, cleanly closed preview `<prefix><open_line>\n<preview>\n<close>\n…`.
            let open_line = text[i..fence.open_nl]
                .strip_suffix('\r')
                .unwrap_or(&text[i..fence.open_nl]);
            let open_line_u16 = open_line.encode_utf16().count();
            // Fixed cost: prefix + open_line + "\n" + "\n" + close_fence + "\n" + "…".
            let fixed_u16 = utf16_so_far + open_line_u16 + 4 + fence.fence_len;
            if let Some(body_budget) = max_utf16.checked_sub(fixed_u16)
                && let Some(preview_body) = truncate_fenced_body(
                    &text[fence.body_start..fence.body_end],
                    body_budget,
                    fence.fence_byte,
                    fence.fence_len,
                )
            {
                let close_fence = &text[i..i + fence.fence_len];
                let mut out = String::with_capacity(
                    i + open_line.len() + 1 + preview_body.len() + 1 + close_fence.len() + 4,
                );
                out.push_str(&text[..i]);
                out.push_str(open_line);
                out.push('\n');
                out.push_str(&preview_body);
                out.push('\n');
                out.push_str(close_fence);
                out.push_str("\n…");
                return out;
            }

            // Not enough budget for opening fence + meaningful content + closing fence:
            // fall back to safe back-out before the opening fence.
            if cut_byte > 0 {
                break;
            }
            return "…".to_owned();
        }

        // Single-line / unclosed `~~~` fence at line start without `\n`: never fall through to
        // `~~` strikethrough.
        if bytes[i..].starts_with(b"~~~") && is_fence_line_start(text, i) {
            if cut_byte > 0 {
                break;
            }
            return "…".to_owned();
        }

        // Single-line / inline backtick fence: ```...``` (>= 3 backticks).
        if bytes[i..].starts_with(b"```") {
            let fence_len = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            let fence_delim = &text[i..i + fence_len];
            let after_open = &text[i + fence_len..];
            let rel_close = find_exact_backtick_run(after_open, fence_len);
            if let Some(rel_close) = rel_close {
                let end = i + fence_len + rel_close + fence_len;
                let span_u16 = text[i..end].encode_utf16().count();
                if utf16_so_far + span_u16 + overhead <= max_utf16 {
                    i = end;
                    utf16_so_far += span_u16;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = false;
                    continue;
                }
            }
            if cut_byte > 0 {
                break;
            }
            let min_needed = 2 * fence_len + 1; // open + close + `…`
            if max_utf16 <= min_needed {
                return "…".to_owned();
            }
            let budget = max_utf16 - min_needed;
            let inner_src = match rel_close {
                Some(rc) => &after_open[..rc],
                None => after_open,
            };
            let mut inner = String::new();
            let mut used = 0usize;
            for ch in inner_src.chars() {
                let w = ch.len_utf16();
                if used + w > budget {
                    break;
                }
                inner.push(ch);
                used += w;
            }
            let trimmed =
                inner.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}' || c == '`');
            return if trimmed.is_empty() || find_exact_backtick_run(trimmed, fence_len).is_some() {
                "…".to_owned()
            } else {
                format!("{fence_delim}{trimmed}{fence_delim}…")
            };
        }

        // Inline code span: `...` (same line only).
        if bytes[i] == b'`' {
            let line_end = text[i + 1..].find('\n').map_or(bytes.len(), |n| i + 1 + n);
            if let Some(rel_close) = text[i + 1..line_end].find('`')
                && rel_close > 0
            {
                let end = i + 1 + rel_close + 1;
                let span_u16 = text[i..end].encode_utf16().count();
                if utf16_so_far + span_u16 + overhead <= max_utf16 {
                    i = end;
                    utf16_so_far += span_u16;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = false;
                    continue;
                }
                if cut_byte > 0 {
                    break;
                }
                let budget = max_utf16.saturating_sub(3);
                let mut inner = String::new();
                let mut used = 0usize;
                for ch in text[i + 1..i + 1 + rel_close].chars() {
                    let w = ch.len_utf16();
                    if used + w > budget {
                        break;
                    }
                    inner.push(ch);
                    used += w;
                }
                let trimmed =
                    inner.trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
                return if trimmed.is_empty() {
                    "…".to_owned()
                } else {
                    format!("`{trimmed}`…")
                };
            }
            if cut_byte > 0 {
                break;
            }
        }

        // Markdown link: `[label](url)` — atomic so we never slice mid-URL.
        if bytes[i] == b'['
            && let Some((_, _, consumed)) = parse_markdown_link_at(&text[i..])
        {
            let end = i + consumed;
            let link_u16 = text[i..end].encode_utf16().count();
            if utf16_so_far + link_u16 + overhead <= max_utf16 {
                i = end;
                utf16_so_far += link_u16;
                cut_byte = i;
                cut_emphasis = emphasis.clone();
                cut_ends_with_fence = false;
                continue;
            }
            // Never slice mid-link or mid-URL: back out before `[`.
            break;
        }

        // Slack `<...>` token (`<url|label>`, `<@U...>`, `<!date^...>`).
        if bytes[i] == b'<' {
            let line_end = text[i + 1..].find('\n').map_or(bytes.len(), |n| i + 1 + n);
            if let Some(rel_close) = text[i + 1..line_end].find('>') {
                let end = i + 1 + rel_close + 1;
                let token_u16 = text[i..end].encode_utf16().count();
                if utf16_so_far + token_u16 + overhead <= max_utf16 {
                    i = end;
                    utf16_so_far += token_u16;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = false;
                    continue;
                }
                break;
            }
        }

        // HTML entities (`&amp;`, `&lt;`, `&gt;`) treated atomically.
        if bytes[i] == b'&'
            && let Some(entity_len) = ["&amp;", "&lt;", "&gt;"]
                .iter()
                .find(|e| text[i..].starts_with(**e))
                .map(|e| e.len())
        {
            if utf16_so_far + entity_len + overhead <= max_utf16 {
                i += entity_len;
                utf16_so_far += entity_len;
                cut_byte = i;
                cut_emphasis = emphasis.clone();
                cut_ends_with_fence = false;
                continue;
            }
            break;
        }

        // Double-char Markdown emphasis (`**`, `__`, `~~`).
        if let Some(delim) = ["**", "__", "~~"]
            .into_iter()
            .find(|d| text[i..].starts_with(d))
        {
            let dlen = delim.len();
            if emphasis.last().is_some_and(|&(_, d)| d == delim) {
                let next_overhead = closing_utf16(&emphasis) - dlen + 1;
                if utf16_so_far + dlen + next_overhead <= max_utf16 {
                    emphasis.pop();
                    i += dlen;
                    utf16_so_far += dlen;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = false;
                    continue;
                }
                break;
            }
            let next = text[i + dlen..].chars().next();
            let line_end = text[i + dlen..]
                .find('\n')
                .map_or(bytes.len(), |n| i + dlen + n);
            let has_closer =
                find_closing_delim(&text[i + dlen..line_end], delim).is_some_and(|c| c > 0);
            if next.is_some_and(|c| !c.is_whitespace())
                && !emphasis.iter().any(|&(_, d)| d == delim)
                && has_closer
            {
                let next_overhead = closing_utf16(&emphasis) + dlen + 1;
                if utf16_so_far + dlen + 1 + next_overhead <= max_utf16 {
                    emphasis.push((i, delim));
                    i += dlen;
                    utf16_so_far += dlen;
                    continue;
                }
                break;
            }
        }

        // Single-char emphasis (`*`, `_`, `~`).
        if matches!(bytes[i], b'*' | b'_' | b'~') {
            let delim_ch = bytes[i] as char;
            let delim = match bytes[i] {
                b'*' => "*",
                b'_' => "_",
                _ => "~",
            };
            let prev = text[..i].chars().next_back();
            let next = text[i + 1..].chars().next();

            if emphasis.last().is_some_and(|&(_, d)| d == delim)
                && prev.is_some_and(|c| !c.is_whitespace() && c != delim_ch)
                && next.is_none_or(|c| !c.is_alphanumeric())
            {
                let next_overhead = closing_utf16(&emphasis) - 1 + 1;
                if utf16_so_far + 1 + next_overhead <= max_utf16 {
                    emphasis.pop();
                    i += 1;
                    utf16_so_far += 1;
                    cut_byte = i;
                    cut_emphasis = emphasis.clone();
                    cut_ends_with_fence = false;
                    continue;
                }
                break;
            }

            let valid_open_before = prev.is_none_or(|c| !c.is_alphanumeric() && c != '\\');
            let valid_open_after = next.is_some_and(|c| !c.is_whitespace() && c != delim_ch);
            if valid_open_before
                && valid_open_after
                && !emphasis.iter().any(|&(_, d)| d == delim)
                && has_matching_emphasis_closer(text, i + 1, delim_ch)
            {
                let next_overhead = closing_utf16(&emphasis) + 1 + 1;
                if utf16_so_far + 1 + 1 + next_overhead <= max_utf16 {
                    emphasis.push((i, delim));
                    i += 1;
                    utf16_so_far += 1;
                    continue;
                }
                break;
            }
        }

        let ch = text[i..].chars().next().unwrap();
        let w = ch.len_utf16();
        let is_ws = ch.is_whitespace() || ch == '\u{200b}';
        let extra = usize::from(cut_ends_with_fence && is_ws);
        if utf16_so_far + w + overhead + extra <= max_utf16 {
            i += ch.len_utf8();
            utf16_so_far += w;
            cut_byte = i;
            cut_emphasis = emphasis.clone();
            if !is_ws {
                cut_ends_with_fence = false;
            }
        } else {
            break;
        }
    }

    loop {
        let trimmed =
            text[..cut_byte].trim_end_matches(|c: char| c.is_whitespace() || c == '\u{200b}');
        cut_byte = trimmed.len();
        if let Some(&(open_pos, delim)) = cut_emphasis.last()
            && cut_byte <= open_pos + delim.len()
        {
            cut_byte = open_pos;
            cut_emphasis.pop();
            continue;
        }
        break;
    }

    let needs_fence_sep = cut_ends_with_fence && cut_byte > 0 && cut_emphasis.is_empty();
    let mut out = String::with_capacity(
        cut_byte + closing_utf16(&cut_emphasis) + usize::from(needs_fence_sep) + 3,
    );
    out.push_str(&text[..cut_byte]);
    for &(_, delim) in cut_emphasis.iter().rev() {
        out.push_str(delim);
    }
    if needs_fence_sep {
        out.push('\n');
    }
    out.push('…');
    out
}

/// Renders GFM Markdown into native Slack Block Kit `markdown` and `table` blocks.
///
/// Prose segments become `{"type": "markdown", "text": ...}` blocks (preserving headings, lists,
/// links, code blocks, and inline formatting natively). The first eligible GFM pipe table
/// becomes a native `{"type": "table", ...}` block; any additional or oversized tables become
/// standard Markdown bullet rows inside prose so no data is lost.
///
/// Returns `None` when total UTF-16 length across all `markdown` blocks exceeds
/// `max_markdown_utf16` (Slack's 12,000-char limit across all `markdown` blocks in one payload).
pub(crate) fn render_native_markdown_and_table_blocks(
    input: &str,
    max_markdown_utf16: usize,
) -> Option<Vec<Value>> {
    if input.trim().is_empty() {
        return Some(Vec::new());
    }
    let cleaned = strip_quote_indents(input);
    let segments = parse_gfm_segments(&cleaned);
    let has_table = segments
        .iter()
        .any(|seg| matches!(seg, MdSegment::Table(_)));
    if !has_table {
        if adam_channel_slack::limits::js_length(&cleaned) > max_markdown_utf16 {
            return None;
        }
        return Some(vec![json!({"type": "markdown", "text": cleaned})]);
    }

    let mut blocks: Vec<Value> = Vec::new();
    let mut pending = String::new();
    let mut used_table_block = false;
    let mut total_md_utf16 = 0usize;

    let flush_markdown =
        |blocks: &mut Vec<Value>, pending: &mut String, total_md_utf16: &mut usize| -> bool {
            let chunk = std::mem::take(pending);
            let trimmed = chunk.trim_matches('\n');
            if trimmed.trim().is_empty() {
                return true;
            }
            let len = adam_channel_slack::limits::js_length(trimmed);
            *total_md_utf16 += len;
            if *total_md_utf16 > max_markdown_utf16 {
                return false;
            }
            blocks.push(json!({"type": "markdown", "text": trimmed}));
            true
        };

    for segment in &segments {
        match segment {
            MdSegment::Prose(prose) => {
                if !pending.is_empty() && !pending.ends_with('\n') {
                    pending.push('\n');
                }
                pending.push_str(prose);
            }
            MdSegment::Table(table) => {
                if !used_table_block && can_render_as_slack_table(table) {
                    if !flush_markdown(&mut blocks, &mut pending, &mut total_md_utf16) {
                        return None;
                    }
                    blocks.push(build_slack_table_block(table));
                    used_table_block = true;
                } else {
                    let bullets = format_table_as_markdown_bullets(table);
                    if !bullets.is_empty() {
                        if !pending.is_empty() {
                            if !pending.ends_with('\n') {
                                pending.push('\n');
                            }
                            pending.push('\n');
                        }
                        pending.push_str(&bullets);
                    }
                }
            }
        }
    }
    if !flush_markdown(&mut blocks, &mut pending, &mut total_md_utf16) {
        return None;
    }
    Some(blocks)
}

/// Formats a GFM table as standard Markdown bullet rows for inclusion inside a Slack `markdown`
/// block (used for second/subsequent or oversized tables that exceed Slack's single-table or
/// row/column/character limits).
fn format_table_as_markdown_bullets(table: &GfmTable) -> String {
    let headers: Vec<String> = table.headers.iter().map(|h| plain_cell_text(h)).collect();
    let mut lines = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let cells: Vec<&str> = row.iter().map(|c| c.trim()).collect();
        if cells.is_empty() {
            continue;
        }
        if cells.len() == 1 {
            if !cells[0].is_empty() {
                lines.push(format!("- {}", cells[0]));
            }
            continue;
        }
        let first = cells[0];
        let mut pairs = Vec::new();
        for (idx, val) in cells.iter().enumerate().skip(1) {
            if val.is_empty() {
                continue;
            }
            let header = headers.get(idx).map(String::as_str).unwrap_or("");
            if header.is_empty() {
                pairs.push((*val).to_owned());
            } else {
                pairs.push(format!("{header}: {val}"));
            }
        }
        if !first.is_empty() {
            let lead =
                if first.starts_with("**") || first.starts_with('`') || first.starts_with('[') {
                    first.to_owned()
                } else {
                    format!("**{first}**")
                };
            if pairs.is_empty() {
                lines.push(format!("- {lead}"));
            } else {
                lines.push(format!("- {lead} — {}", pairs.join(" · ")));
            }
        } else if !pairs.is_empty() {
            lines.push(format!("- {}", pairs.join(" · ")));
        }
    }
    lines.join("\n")
}

/// Formats a pre-escaped (and optionally hyperlinked) Slack `mrkdwn` attribution line for a
/// muted Slack `context` block, bolding a clean leading actor name and separating it from the
/// action with ` · ` (e.g. `*Max Tuzzolino* · commented on the thread`).
///
/// Falls back to the trimmed attribution text unchanged if no known action verb is found or if
/// the leading actor name contains formatting or link characters (`*`, `\n`, `\r`, `<`, `>`).
pub(crate) fn format_context_descriptor_mrkdwn(mrkdwn: &str) -> String {
    const VERB_PREFIXES: &[&str] = &[
        " commented",
        " shared ",
        " added ",
        " raised ",
        " merged ",
        " dropped ",
        " rejected ",
        " accepted ",
        " retired ",
        " brought ",
        " revised ",
        " proposed ",
        " fixed ",
        " asked ",
        " took ",
        " replied to ",
        " messaged ",
        " claimed ",
        " answered",
    ];
    let trimmed = mrkdwn.trim();
    // Only search before any `<url|label>` link so a verb inside a title never steals the split.
    let search_head = trimmed.split('<').next().unwrap_or(trimmed);
    let split_at = VERB_PREFIXES
        .iter()
        .filter_map(|verb| search_head.find(verb))
        .min();
    if let Some(idx) = split_at {
        let actor = trimmed[..idx].trim();
        let action = trimmed[idx..].trim_start();
        let actor_is_clean =
            !actor.is_empty() && !actor.contains(['*', '\n', '\r', '<', '>']);
        if actor_is_clean && !action.is_empty() {
            return format!("*{actor}* · {action}");
        }
    }
    trimmed.to_owned()
}

fn context_mrkdwn_block(mrkdwn: &str) -> Value {
    json!({
        "type": "context",
        "elements": [{
            "type": "mrkdwn",
            "text": mrkdwn,
        }],
    })
}

/// Formats a Hamster thread comment (optional plain-text attribution line, Markdown `body`,
/// optional inline `images`, and optional `other` attachment Markdown links) into Slack
/// Block Kit blocks (`context` attribution descriptor + full-contrast `section` body blocks +
/// native `table` / `image` blocks where eligible) plus a clean Slack `mrkdwn` fallback.
pub(crate) fn format_comment_for_slack(
    attribution: Option<&str>,
    body: &str,
    images: &[Image],
    other: &str,
) -> RenderedComment {
    let escaped_attr = attribution
        .map(strip_quote_indents)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let escaped = thread_list::mrkdwn_escape_text(&s);
            // Leave room for `*actor* · ` formatting while staying within Slack's 3,000-char limit.
            if escaped.chars().count() > MAX_SECTION_CHARS.saturating_sub(4) {
                thread_list::fit_slack(&escaped, MAX_SECTION_CHARS.saturating_sub(4))
            } else {
                escaped
            }
        });
    format_comment_for_slack_with_mrkdwn_attribution(escaped_attr.as_deref(), body, images, other)
}

/// Formats a Hamster thread comment whose `attribution_mrkdwn` is already escaped Slack `mrkdwn`
/// (for example, a hyperlinked change or proposal descriptor `<url|title>`).
///
/// Emits a muted Slack `context` block for `attribution_mrkdwn` above full-contrast `section`
/// block(s) for the comment body (plus eligible native `table` / `image` blocks), capped at
/// `MAX_BLOCKS`. Preserves `fallback_mrkdwn` for notifications, `initial_comment`, and
/// `refused_blocks` fallback.
pub(crate) fn format_comment_for_slack_with_mrkdwn_attribution(
    attribution_mrkdwn: Option<&str>,
    body: &str,
    images: &[Image],
    other: &str,
) -> RenderedComment {
    let clean_attr = attribution_mrkdwn
        .map(strip_quote_indents)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let fallback_attr = clean_attr.as_deref().map(|s| format!("_{s}_"));

    let cleaned_body = strip_quote_indents(body);
    let segments = parse_gfm_segments(&cleaned_body);
    let other_mrkdwn = if other.is_empty() {
        String::new()
    } else {
        gfm_to_slack_mrkdwn(other)
    };

    // Build fallback mrkdwn (all tables rendered as bulleted rows, plain text without quote indents).
    let mut fallback_body_parts: Vec<String> = Vec::new();
    for segment in &segments {
        match segment {
            MdSegment::Prose(text) => {
                let converted = convert_comment_prose(text);
                let trimmed = converted.trim_matches('\n');
                if !trimmed.is_empty() {
                    fallback_body_parts.push(trimmed.to_owned());
                }
            }
            MdSegment::Table(table) => {
                let bullets = format_table_as_bullets(table, true);
                if !bullets.is_empty() {
                    fallback_body_parts.push(bullets);
                }
            }
        }
    }
    let fallback_body = fallback_body_parts.join("\n\n");
    let mut fallback_mrkdwn = match (&fallback_attr, fallback_body.is_empty()) {
        (Some(attr), false) => format!("{attr}\n{fallback_body}"),
        (Some(attr), true) => attr.clone(),
        (None, false) => fallback_body,
        (None, true) => String::new(),
    };
    if !other_mrkdwn.is_empty() {
        fallback_mrkdwn.push_str(&other_mrkdwn);
    }

    // Emit Block Kit blocks whenever we have an attribution context descriptor, an eligible
    // native table, or inline images.
    let has_eligible_table = segments.iter().any(|seg| match seg {
        MdSegment::Table(t) => can_render_as_slack_table(t),
        MdSegment::Prose(_) => false,
    });
    if clean_attr.is_none() && !has_eligible_table && images.is_empty() {
        return RenderedComment {
            blocks: None,
            fallback_mrkdwn,
        };
    }

    let mut blocks: Vec<Value> = Vec::new();
    if let Some(attr) = &clean_attr {
        let descriptor = format_context_descriptor_mrkdwn(attr);
        if descriptor.chars().count() > MAX_SECTION_CHARS {
            return RenderedComment {
                blocks: None,
                fallback_mrkdwn,
            };
        }
        blocks.push(context_mrkdwn_block(&descriptor));
    }

    let mut pending_text = String::new();
    let mut used_table_block = false;

    for segment in &segments {
        match segment {
            MdSegment::Prose(text) => {
                let converted = convert_comment_prose(text);
                let trimmed = converted.trim_matches('\n');
                if trimmed.is_empty() {
                    continue;
                }
                if !pending_text.is_empty() {
                    pending_text.push('\n');
                }
                pending_text.push_str(trimmed);
            }
            MdSegment::Table(table) => {
                if !used_table_block && can_render_as_slack_table(table) {
                    flush_section_blocks(&mut blocks, &mut pending_text);
                    blocks.push(build_slack_table_block(table));
                    used_table_block = true;
                } else {
                    let bullets = format_table_as_bullets(table, true);
                    if !bullets.is_empty() {
                        if !pending_text.is_empty() {
                            pending_text.push_str("\n\n");
                        }
                        pending_text.push_str(&bullets);
                    }
                }
            }
        }
    }

    if !other_mrkdwn.is_empty() {
        pending_text.push_str(&other_mrkdwn);
    }
    flush_section_blocks(&mut blocks, &mut pending_text);

    for image in images {
        blocks.push(super::image_block(image));
    }

    if blocks.is_empty() || blocks.len() > MAX_BLOCKS {
        return RenderedComment {
            blocks: None,
            fallback_mrkdwn,
        };
    }

    RenderedComment {
        blocks: Some(blocks),
        fallback_mrkdwn,
    }
}

/// Flushes accumulated `mrkdwn` text into one or more Slack `section` blocks, splitting on
/// newline boundaries so every `section` stays within Slack's 3,000-character limit.
fn flush_section_blocks(blocks: &mut Vec<Value>, pending: &mut String) {
    let text = std::mem::take(pending);
    if text.trim().is_empty() {
        return;
    }
    for chunk in split_section_chunks(&text, MAX_SECTION_CHARS) {
        blocks.push(json!({
            "type": "section",
            "text": {"type": "mrkdwn", "text": chunk},
        }));
    }
}

fn split_section_chunks(text: &str, max_chars: usize) -> Vec<String> {
    if text.chars().count() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;

    for line in text.lines() {
        let line_len = line.chars().count();
        if line_len > max_chars {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_len = 0;
            }
            let mut slice = String::new();
            let mut slice_len = 0usize;
            for ch in line.chars() {
                if slice_len == max_chars {
                    chunks.push(std::mem::take(&mut slice));
                    slice_len = 0;
                }
                slice.push(ch);
                slice_len += 1;
            }
            if !slice.is_empty() {
                current = slice;
                current_len = slice_len;
            }
            continue;
        }
        let added = if current.is_empty() {
            line_len
        } else {
            line_len + 1
        };
        if current_len + added > max_chars {
            chunks.push(std::mem::take(&mut current));
            current.push_str(line);
            current_len = line_len;
        } else {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
            current_len += added;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn detect_fence_open(line: &str) -> Option<(u8, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let after_indent = &line[leading_spaces..];
    if after_indent.starts_with("```") {
        let run = after_indent.bytes().take_while(|&b| b == b'`').count();
        let info = after_indent[run..]
            .strip_suffix('\r')
            .unwrap_or(&after_indent[run..]);
        if !info.contains('`') {
            return Some((b'`', run));
        }
    }
    if after_indent.starts_with("~~~") {
        let run = after_indent.bytes().take_while(|&b| b == b'~').count();
        return Some((b'~', run));
    }
    None
}

/// Strips leading Slack/Markdown blockquote markers (`>`, `> `, nested `> > `) from every line
/// outside fenced code blocks (` ``` ` / `~~~`), keeping fenced code blocks and inline `>` intact.
pub(crate) fn strip_quote_indents(input: &str) -> String {
    if !input.contains('>') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut in_fence = false;
    let mut fence_byte = b'`';
    let mut fence_len = 3usize;
    for (idx, line) in input.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        if !in_fence {
            if let Some((fb, fl)) = detect_fence_open(line) {
                in_fence = true;
                fence_byte = fb;
                fence_len = fl;
                out.push_str(line);
                continue;
            }
            let trimmed = line.trim_start_matches([' ', '\t']);
            if trimmed.starts_with('>') {
                let mut rest = trimmed;
                while let Some(after) = rest.strip_prefix('>') {
                    rest = after
                        .strip_prefix(' ')
                        .or_else(|| after.strip_prefix('\t'))
                        .unwrap_or(after);
                    rest = rest.trim_start_matches([' ', '\t']);
                }
                out.push_str(rest);
            } else {
                out.push_str(line);
            }
        } else {
            if is_closing_fence_line(line, fence_byte, fence_len) {
                in_fence = false;
            }
            out.push_str(line);
        }
    }
    out
}

/// Checks whether `text` contains a non-fenced line starting with `>` (after optional spaces/tabs),
/// which Slack renders as a vertical quote indent.
#[cfg(test)]
fn first_leading_quote_line(text: &str) -> Option<String> {
    if !text.contains('>') {
        return None;
    }
    let mut in_fence = false;
    let mut fence_byte = b'`';
    let mut fence_len = 3usize;
    for line in text.split('\n') {
        if !in_fence {
            if let Some((fb, fl)) = detect_fence_open(line) {
                in_fence = true;
                fence_byte = fb;
                fence_len = fl;
                continue;
            }
            if line.trim_start_matches([' ', '\t']).starts_with('>') {
                return Some(line.to_owned());
            }
        } else if is_closing_fence_line(line, fence_byte, fence_len) {
            in_fence = false;
        }
    }
    None
}

/// Inspects any outgoing Slack API payload (`chat.postMessage`, `chat.update`, `views.open`,
/// `views.update`, `chat.unfurl`, or a Block Kit array) and returns a diagnostic string if it
/// contains a `rich_text_quote` block or a non-fenced leading `>` quote line.
#[cfg(test)]
pub(crate) fn find_quote_indent(payload: &Value) -> Option<String> {
    find_quote_indent_at(payload, "$")
}

#[cfg(test)]
fn find_quote_indent_at(value: &Value, path: &str) -> Option<String> {
    match value {
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                if let Some(found) = find_quote_indent_at(item, &format!("{path}[{idx}]")) {
                    return Some(found);
                }
            }
            None
        }
        Value::Object(map) => {
            let block_type = map.get("type").and_then(Value::as_str);
            if block_type == Some("rich_text_quote") {
                return Some(format!("{path}: rich_text_quote block"));
            }
            // Check formatted Slack text fields: top-level `markdown_text`/`text` on messages
            // and attachments, `markdown` blocks, and `mrkdwn` text objects.
            let check_text_field = matches!(block_type, Some("markdown" | "mrkdwn"))
                || (block_type.is_none()
                    && (map.contains_key("channel")
                        || map.contains_key("channel_id")
                        || map.contains_key("blocks")
                        || map.contains_key("markdown_text")
                        || map.contains_key("initial_comment")
                        || map.contains_key("fallback")
                        || path == "$"));
            if check_text_field {
                for key in ["markdown_text", "text", "initial_comment"] {
                    if let Some(text) = map.get(key).and_then(Value::as_str)
                        && let Some(line) = first_leading_quote_line(text)
                    {
                        return Some(format!("{path}.{key}: leading quote line {line:?}"));
                    }
                }
            }
            for (key, child) in map {
                if matches!(key.as_str(), "text" | "markdown_text" | "initial_comment")
                    && child.is_string()
                {
                    continue;
                }
                if let Some(found) = find_quote_indent_at(child, &format!("{path}.{key}")) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// GFM pipe table parser
// ---------------------------------------------------------------------------

/// Splits Markdown into alternating `Prose` and `Table` segments, ignoring pipes inside
/// fenced code blocks (` ``` ` or `~~~`).
pub(crate) fn parse_gfm_segments(input: &str) -> Vec<MdSegment> {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut segments: Vec<MdSegment> = Vec::new();
    let mut prose_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;
    let mut fence_byte = b'`';
    let mut fence_len = 3usize;
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        if !in_fence {
            let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
            if leading_spaces <= 3 {
                let after_indent = &line[leading_spaces..];
                if after_indent.starts_with("```") {
                    let run = after_indent.bytes().take_while(|&b| b == b'`').count();
                    let info = after_indent[run..]
                        .strip_suffix('\r')
                        .unwrap_or(&after_indent[run..]);
                    if !info.contains('`') {
                        in_fence = true;
                        fence_byte = b'`';
                        fence_len = run;
                        prose_lines.push(line);
                        i += 1;
                        continue;
                    }
                }
                if after_indent.starts_with("~~~") {
                    in_fence = true;
                    fence_byte = b'~';
                    fence_len = after_indent.bytes().take_while(|&b| b == b'~').count();
                    prose_lines.push(line);
                    i += 1;
                    continue;
                }
            }
            // Check for GFM table: header row + delimiter row + at least 1 data row.
            if i + 2 < lines.len()
                && let Some((headers, alignments)) = parse_table_header(lines[i], lines[i + 1])
            {
                let mut rows: Vec<Vec<String>> = Vec::new();
                let mut j = i + 2;
                while j < lines.len() {
                    let row_line = lines[j];
                    let row_trimmed = row_line.trim();
                    if row_trimmed.is_empty()
                        || row_trimmed.starts_with("```")
                        || row_trimmed.starts_with("~~~")
                        || !row_trimmed.contains('|')
                    {
                        break;
                    }
                    let mut cells = split_table_row(row_line);
                    if cells.is_empty() {
                        break;
                    }
                    normalize_row_len(&mut cells, headers.len());
                    rows.push(cells);
                    j += 1;
                }
                if !rows.is_empty() {
                    flush_prose(&mut segments, &mut prose_lines);
                    segments.push(MdSegment::Table(GfmTable {
                        headers,
                        alignments,
                        rows,
                    }));
                    i = j;
                    continue;
                }
            }
            prose_lines.push(line);
            i += 1;
        } else {
            prose_lines.push(line);
            if is_closing_fence_line(line, fence_byte, fence_len) {
                in_fence = false;
            }
            i += 1;
        }
    }
    flush_prose(&mut segments, &mut prose_lines);
    segments
}

fn flush_prose(segments: &mut Vec<MdSegment>, prose_lines: &mut Vec<&str>) {
    if prose_lines.is_empty() {
        return;
    }
    let joined = prose_lines.join("\n");
    prose_lines.clear();
    segments.push(MdSegment::Prose(joined));
}

fn parse_table_header(
    header_line: &str,
    delim_line: &str,
) -> Option<(Vec<String>, Vec<ColumnAlign>)> {
    if !header_line.contains('|') || !delim_line.contains('|') {
        return None;
    }
    let headers = split_table_row(header_line);
    let delims = split_table_row(delim_line);
    if headers.is_empty() || headers.len() != delims.len() {
        return None;
    }
    let mut alignments = Vec::with_capacity(delims.len());
    for cell in &delims {
        let align = parse_delimiter_cell(cell)?;
        alignments.push(align);
    }
    Some((headers, alignments))
}

fn parse_delimiter_cell(cell: &str) -> Option<ColumnAlign> {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return None;
    }
    let left_colon = trimmed.starts_with(':');
    let right_colon = trimmed.ends_with(':');
    let inner = trimmed.strip_prefix(':').unwrap_or(trimmed);
    let inner = inner.strip_suffix(':').unwrap_or(inner);
    if inner.is_empty() || !inner.chars().all(|c| c == '-') {
        return None;
    }
    Some(match (left_colon, right_colon) {
        (true, true) => ColumnAlign::Center,
        (false, true) => ColumnAlign::Right,
        _ => ColumnAlign::Left,
    })
}

/// Splits a GFM pipe-table row into trimmed cells, preserving `\|` escapes, inline code
/// spans (`` `a | b` ``), and Markdown links (`[a | b](url)`).
fn split_table_row(line: &str) -> Vec<String> {
    let mut s = line.trim();
    if let Some(stripped) = s.strip_prefix('|') {
        s = stripped;
    }
    // Strip unescaped trailing `|`.
    if s.ends_with('|') && !ends_with_escaped_pipe(s) {
        s = &s[..s.len() - 1];
    }

    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = s.chars().peekable();
    let mut in_code = false;
    let mut bracket_depth = 0usize;

    while let Some(c) = chars.next() {
        if c == '\\' && !in_code {
            if chars.peek() == Some(&'|') {
                chars.next();
                current.push('|');
                continue;
            }
            current.push(c);
            continue;
        }
        if c == '`' {
            in_code = !in_code;
            current.push(c);
            continue;
        }
        if !in_code {
            if c == '[' {
                bracket_depth += 1;
            } else if c == ']' && bracket_depth > 0 {
                bracket_depth -= 1;
            } else if c == '|' && bracket_depth == 0 {
                cells.push(current.trim().to_owned());
                current.clear();
                continue;
            }
        }
        current.push(c);
    }
    cells.push(current.trim().to_owned());
    cells
}

fn ends_with_escaped_pipe(s: &str) -> bool {
    let without_pipe = &s[..s.len() - 1];
    let backslashes = without_pipe
        .chars()
        .rev()
        .take_while(|&c| c == '\\')
        .count();
    backslashes % 2 == 1
}

fn normalize_row_len(row: &mut Vec<String>, cols: usize) {
    if row.len() < cols {
        row.resize(cols, String::new());
    } else if row.len() > cols {
        let extra = row.split_off(cols);
        if let Some(last) = row.last_mut() {
            for item in extra {
                if !item.is_empty() {
                    if !last.is_empty() {
                        last.push_str(" | ");
                    }
                    last.push_str(&item);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Native Slack Block Kit `table` block builder
// ---------------------------------------------------------------------------

/// Whether `table` fits within Slack's native Block Kit `table` constraints.
pub(crate) fn can_render_as_slack_table(table: &GfmTable) -> bool {
    let cols = table.headers.len();
    let total_rows = 1 + table.rows.len();
    if cols == 0 || cols > MAX_TABLE_COLS || table.rows.is_empty() || total_rows > MAX_TABLE_ROWS {
        return false;
    }
    let total_chars: usize = table
        .headers
        .iter()
        .map(|h| plain_cell_text(h).chars().count().max(1))
        .sum::<usize>()
        + table
            .rows
            .iter()
            .flat_map(|row| row.iter())
            .map(|cell| plain_cell_text(cell).chars().count().max(1))
            .sum::<usize>();
    total_chars <= MAX_TABLE_CHARS
}

/// Builds a Slack Block Kit `"type": "table"` block from a parsed `GfmTable`.
pub(crate) fn build_slack_table_block(table: &GfmTable) -> Value {
    let column_settings: Vec<Value> = table
        .alignments
        .iter()
        .map(|align| {
            json!({
                "align": align.as_slack_str(),
                "is_wrapped": true,
            })
        })
        .collect();

    let mut slack_rows: Vec<Value> = Vec::with_capacity(1 + table.rows.len());

    // Header row: plain raw_text cells (Slack renders row 0 as bold headers automatically).
    let header_cells: Vec<Value> = table
        .headers
        .iter()
        .map(|h| {
            let text = sanitize_raw_cell(&plain_cell_text(h));
            json!({
                "type": "raw_text",
                "text": if text.is_empty() { " ".to_owned() } else { text },
            })
        })
        .collect();
    slack_rows.push(Value::Array(header_cells));

    // Data rows: raw_text for plain cells, rich_text for formatted/linked cells.
    for row in &table.rows {
        let cells: Vec<Value> = row.iter().map(|cell| build_table_cell(cell)).collect();
        slack_rows.push(Value::Array(cells));
    }

    json!({
        "type": "table",
        "column_settings": column_settings,
        "rows": slack_rows,
    })
}

/// Strips Markdown delimiters from a cell to produce clean plain text (used for header cells
/// and character-budget calculation).
fn plain_cell_text(cell: &str) -> String {
    let elements = parse_rich_text_elements(cell);
    let mut out = String::new();
    for el in elements {
        match el {
            RichElem::Text { text, .. } => out.push_str(&text),
            RichElem::Link { text, url, .. } => {
                if text.is_empty() {
                    out.push_str(&url);
                } else {
                    out.push_str(&text);
                }
            }
        }
    }
    out.trim().to_owned()
}

fn sanitize_raw_cell(text: &str) -> String {
    neutralize_broadcasts(text)
}

fn build_table_cell(cell: &str) -> Value {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return json!({"type": "raw_text", "text": " "});
    }
    let elements = parse_rich_text_elements(trimmed);
    if elements.is_empty() {
        return json!({"type": "raw_text", "text": " "});
    }
    // Use simpler `raw_text` when the cell is a single unstyled text run.
    if elements.len() == 1
        && let RichElem::Text { text, style } = &elements[0]
        && style.is_empty()
    {
        let safe = sanitize_raw_cell(text);
        return json!({
            "type": "raw_text",
            "text": if safe.is_empty() { " ".to_owned() } else { safe },
        });
    }

    let rich_elements: Vec<Value> = elements
        .into_iter()
        .filter_map(|el| match el {
            RichElem::Text { text, style } => {
                let safe = sanitize_raw_cell(&text);
                if safe.is_empty() {
                    return None;
                }
                let mut obj = serde_json::Map::new();
                obj.insert("type".into(), json!("text"));
                obj.insert("text".into(), json!(safe));
                if let Some(style_val) = style.to_json() {
                    obj.insert("style".into(), style_val);
                }
                Some(Value::Object(obj))
            }
            RichElem::Link { url, text, style } => {
                let safe = sanitize_raw_cell(&text);
                let mut obj = serde_json::Map::new();
                obj.insert("type".into(), json!("link"));
                obj.insert("url".into(), json!(url));
                if !safe.is_empty() {
                    obj.insert("text".into(), json!(safe));
                }
                if let Some(style_val) = style.to_json() {
                    obj.insert("style".into(), style_val);
                }
                Some(Value::Object(obj))
            }
        })
        .collect();

    if rich_elements.is_empty() {
        return json!({"type": "raw_text", "text": " "});
    }

    json!({
        "type": "rich_text",
        "elements": [{
            "type": "rich_text_section",
            "elements": rich_elements,
        }],
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RichStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
}

impl RichStyle {
    fn is_empty(self) -> bool {
        !self.bold && !self.italic && !self.strike && !self.code
    }

    fn to_json(self) -> Option<Value> {
        if self.is_empty() {
            return None;
        }
        let mut map = serde_json::Map::new();
        if self.bold {
            map.insert("bold".into(), json!(true));
        }
        if self.italic {
            map.insert("italic".into(), json!(true));
        }
        if self.strike {
            map.insert("strike".into(), json!(true));
        }
        if self.code {
            map.insert("code".into(), json!(true));
        }
        Some(Value::Object(map))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RichElem {
    Text {
        text: String,
        style: RichStyle,
    },
    Link {
        url: String,
        text: String,
        style: RichStyle,
    },
}

fn parse_rich_text_elements(input: &str) -> Vec<RichElem> {
    let mut out = Vec::new();
    parse_rich_text_into(input, RichStyle::default(), &mut out);
    // Coalesce adjacent text elements with identical style.
    let mut merged: Vec<RichElem> = Vec::with_capacity(out.len());
    for el in out {
        if let (
            Some(RichElem::Text {
                text: prev_text,
                style: prev_style,
            }),
            RichElem::Text { text, style },
        ) = (merged.last_mut(), &el)
            && *prev_style == *style
        {
            prev_text.push_str(text);
            continue;
        }
        merged.push(el);
    }
    merged
}

fn parse_rich_text_into(input: &str, style: RichStyle, out: &mut Vec<RichElem>) {
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut plain_start = 0usize;

    let flush_plain = |start: usize, end: usize, out: &mut Vec<RichElem>| {
        if end > start {
            out.push(RichElem::Text {
                text: input[start..end].to_owned(),
                style,
            });
        }
    };

    while i < bytes.len() {
        // Inline code span: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = input[i + 1..].find('`')
            && rel_end > 0
        {
            flush_plain(plain_start, i, out);
            let mut code_style = style;
            code_style.code = true;
            out.push(RichElem::Text {
                text: input[i + 1..i + 1 + rel_end].to_owned(),
                style: code_style,
            });
            i = i + 1 + rel_end + 1;
            plain_start = i;
            continue;
        }

        // Markdown link: [label](url) (including [`code`](url))
        if bytes[i] == b'['
            && let Some((label, url, consumed)) = parse_markdown_link_at(&input[i..])
        {
            flush_plain(plain_start, i, out);
            let (clean_label, is_code) = strip_link_label_code(&label);
            let mut link_style = style;
            if is_code {
                link_style.code = true;
            }
            out.push(RichElem::Link {
                url,
                text: clean_label,
                style: link_style,
            });
            i += consumed;
            plain_start = i;
            continue;
        }

        // Bold: **...**
        if bytes[i..].starts_with(b"**")
            && let Some(close) = find_closing_delim(&input[i + 2..], "**")
            && close > 0
        {
            flush_plain(plain_start, i, out);
            let mut bold_style = style;
            bold_style.bold = true;
            parse_rich_text_into(&input[i + 2..i + 2 + close], bold_style, out);
            i = i + 2 + close + 2;
            plain_start = i;
            continue;
        }

        // Bold: __...__ (only at word boundaries)
        if bytes[i..].starts_with(b"__")
            && is_delim_boundary_before(input, i)
            && let Some(close) = find_closing_delim(&input[i + 2..], "__")
            && close > 0
            && is_delim_boundary_after(input, i + 2 + close + 2)
        {
            flush_plain(plain_start, i, out);
            let mut bold_style = style;
            bold_style.bold = true;
            parse_rich_text_into(&input[i + 2..i + 2 + close], bold_style, out);
            i = i + 2 + close + 2;
            plain_start = i;
            continue;
        }

        // Strikethrough: ~~...~~
        if bytes[i..].starts_with(b"~~")
            && let Some(close) = find_closing_delim(&input[i + 2..], "~~")
            && close > 0
        {
            flush_plain(plain_start, i, out);
            let mut strike_style = style;
            strike_style.strike = true;
            parse_rich_text_into(&input[i + 2..i + 2 + close], strike_style, out);
            i = i + 2 + close + 2;
            plain_start = i;
            continue;
        }

        let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    flush_plain(plain_start, input.len(), out);
}

fn strip_link_label_code(label: &str) -> (String, bool) {
    let trimmed = label.trim();
    if let Some(inner) = trimmed.strip_prefix('`').and_then(|s| s.strip_suffix('`'))
        && !inner.is_empty()
        && !inner.contains('`')
    {
        return (inner.to_owned(), true);
    }
    let cleaned = label.replace('`', "").replace("**", "").replace("__", "");
    (cleaned, false)
}

// ---------------------------------------------------------------------------
// Bulleted-row fallback for GFM tables
// ---------------------------------------------------------------------------

/// Renders a GFM table as a clean bulleted list in Slack `mrkdwn`.
pub(crate) fn format_table_as_bullets(table: &GfmTable, sanitize_untrusted: bool) -> String {
    let headers: Vec<String> = table
        .headers
        .iter()
        .map(|h| {
            let plain = plain_cell_text(h);
            if sanitize_untrusted {
                sanitize_mrkdwn_text(&plain)
            } else {
                escape_mrkdwn_control(&plain)
            }
        })
        .collect();

    let mut lines = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let formatted_cells: Vec<String> = row
            .iter()
            .map(|cell| {
                let raw = if sanitize_untrusted {
                    convert_comment_prose_line(cell)
                } else {
                    convert_inline_markdown_line(cell)
                };
                raw.trim().to_owned()
            })
            .collect();

        if formatted_cells.is_empty() {
            continue;
        }

        if formatted_cells.len() == 1 {
            let val = &formatted_cells[0];
            if !val.is_empty() {
                lines.push(format!("• {val}"));
            }
            continue;
        }

        let first = &formatted_cells[0];
        let mut pairs = Vec::new();
        for (idx, val) in formatted_cells.iter().enumerate().skip(1) {
            if val.is_empty() {
                continue;
            }
            let header = headers.get(idx).map(String::as_str).unwrap_or("");
            if header.is_empty() {
                pairs.push(val.clone());
            } else {
                pairs.push(format!("{header}: {val}"));
            }
        }

        if !first.is_empty() {
            let lead = if first.contains('`') || first.contains('<') || first.starts_with('*') {
                first.clone()
            } else {
                format!("*{first}*")
            };
            if pairs.is_empty() {
                lines.push(format!("• {lead}"));
            } else {
                lines.push(format!("• {lead} — {}", pairs.join(" · ")));
            }
        } else if !pairs.is_empty() {
            lines.push(format!("• {}", pairs.join(" · ")));
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Prose & inline Markdown -> Slack `mrkdwn`
// ---------------------------------------------------------------------------

/// Converts prose (which may contain fenced code blocks) for general `gfm_to_slack_mrkdwn`.
fn convert_prose_to_mrkdwn(input: &str) -> String {
    map_outside_code_fences(input, |segment| {
        segment
            .split('\n')
            .map(convert_inline_markdown_line)
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// Converts untrusted comment prose (sanitizing Slack mentions/entities outside code/links,
/// escaping `<`/`>`/`&` inside closed code fences, and sanitizing unclosed code fences so
/// untrusted input cannot bypass mention/link neutralization).
fn convert_comment_prose(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let convert_segment = |segment: &str| {
        segment
            .split('\n')
            .map(convert_comment_prose_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    while let Some(start) = rest.find("```") {
        if start > 0 {
            out.push_str(&convert_segment(&rest[..start]));
        }
        let after_open = &rest[start + 3..];
        if let Some(end) = after_open.find("```") {
            let fence_end = start + 3 + end + 3;
            out.push_str(&escape_mrkdwn_control_preserving_entities(
                &rest[start..fence_end],
            ));
            rest = &rest[fence_end..];
        } else {
            // Unclosed code fence in untrusted input: Slack does not treat it as a code block,
            // so sanitize it normally instead of passing raw tokens through.
            out.push_str(&convert_segment(&rest[start..]));
            return out;
        }
    }
    if !rest.is_empty() {
        out.push_str(&convert_segment(rest));
    }
    out
}

/// Runs `f` on every non-fenced region while keeping fenced code blocks (` ``` ` or `~~~`)
/// verbatim.
fn map_outside_code_fences(input: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut seg_start = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() {
        if (bytes[pos] == b'`' || bytes[pos] == b'~')
            && let Some(fence) = parse_multiline_fence_at(input, pos)
        {
            if pos > seg_start {
                out.push_str(&f(&input[seg_start..pos]));
            }
            let end = fence.block_end.unwrap_or(bytes.len());
            out.push_str(&input[pos..end]);
            pos = end;
            seg_start = pos;
            continue;
        }

        if bytes[pos..].starts_with(b"```") {
            let fence_len = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            let after_open = &input[pos + fence_len..];
            if pos > seg_start {
                out.push_str(&f(&input[seg_start..pos]));
            }
            if let Some(rel_close) = find_exact_backtick_run(after_open, fence_len) {
                let end = pos + fence_len + rel_close + fence_len;
                out.push_str(&input[pos..end]);
                pos = end;
                seg_start = pos;
                continue;
            }
            // Unclosed code fence: leave the rest verbatim.
            out.push_str(&input[pos..]);
            return out;
        }

        let ch = input[pos..].chars().next().unwrap();
        pos += ch.len_utf8();
    }

    if seg_start < bytes.len() {
        out.push_str(&f(&input[seg_start..]));
    }
    out
}

/// Sanitizes untrusted Slack tokens in a single comment line (outside inline code spans and
/// valid Markdown links), then converts inline Markdown to Slack `mrkdwn`.
fn convert_comment_prose_line(line: &str) -> String {
    // Pass 1: replace valid `[label](url)` links (including backtick labels) with `<url|label>`,
    // preserve inline code spans `` `...` ``, and sanitize mentions/entities in surrounding text.
    let with_links = transform_links_and_sanitize(line, true);
    // Pass 2: convert bold (`**`, `__`), bold/italic hugging backticks, and `~~` strikethrough
    // while keeping inline code spans and `<url|label>` tokens intact.
    convert_emphasis_and_strike(&with_links)
}

/// Converts a single line of already-safe GFM Markdown to Slack `mrkdwn`.
fn convert_inline_markdown_line(line: &str) -> String {
    let with_links = transform_links_and_sanitize(line, false);
    convert_emphasis_and_strike(&with_links)
}

/// Single-pass scanner that:
/// - Leaves inline code spans `` `...` `` untouched (so `` `[not](https://x)` `` stays code).
/// - Converts Markdown links `[label](url)` — including `` [`code`](url) `` — into `<url|label>`.
/// - When `sanitize_untrusted` is true, escapes `&`, `<`, `>` and neutralizes broadcast
///   mentions (`@channel`, `@here`, `@everyone`) in non-code, non-link text.
fn transform_links_and_sanitize(line: &str, sanitize_untrusted: bool) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;
    let mut text_start = 0usize;

    let flush_text = |start: usize, end: usize, out: &mut String| {
        if end > start {
            let slice = &line[start..end];
            if sanitize_untrusted {
                out.push_str(&sanitize_mrkdwn_text(slice));
            } else {
                out.push_str(slice);
            }
        }
    };

    while i < bytes.len() {
        // Already-formatted Slack `<http(s)://url|label>` link in trusted input: preserve verbatim
        // so brackets or punctuation inside the label are never re-parsed as Markdown.
        if !sanitize_untrusted
            && bytes[i] == b'<'
            && (line[i + 1..].starts_with("https://") || line[i + 1..].starts_with("http://"))
            && let Some(rel_end) = line[i + 1..].find('>')
            && !line[i + 1..i + 1 + rel_end].contains('\n')
        {
            flush_text(text_start, i, &mut out);
            out.push_str(&line[i..i + 1 + rel_end + 1]);
            i = i + 1 + rel_end + 1;
            text_start = i;
            continue;
        }

        // Inline code span: `...`
        if bytes[i] == b'`'
            && let Some(rel_end) = line[i + 1..].find('`')
            && rel_end > 0
        {
            flush_text(text_start, i, &mut out);
            let span = &line[i..i + 1 + rel_end + 1];
            if sanitize_untrusted {
                out.push_str(&escape_mrkdwn_control_preserving_entities(span));
            } else {
                out.push_str(span);
            }
            i = i + 1 + rel_end + 1;
            text_start = i;
            continue;
        }

        // Markdown link: [label](url)
        if bytes[i] == b'['
            && let Some((label, url, consumed)) = parse_markdown_link_at(&line[i..])
        {
            flush_text(text_start, i, &mut out);
            let clean_label = format_slack_link_label(&label);
            out.push('<');
            out.push_str(&url);
            out.push('|');
            out.push_str(&clean_label);
            out.push('>');
            i += consumed;
            text_start = i;
            continue;
        }

        let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    flush_text(text_start, line.len(), &mut out);
    out
}

/// Parses a Markdown link `[label](url)` starting at byte 0 of `input`.
/// Supports inline backtick spans inside `label` (e.g. `` [`submission:e091ebce`](https://...) ``)
/// and balanced parentheses in `url`. Rejects URLs with Slack control characters (`<`, `>`, `|`)
/// or non-HTTP(S) schemes.
fn parse_markdown_link_at(input: &str) -> Option<(String, String, usize)> {
    let rest = input.strip_prefix('[')?;
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    let mut in_code = false;
    let mut close_bracket = None;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            return None;
        }
        if b == b'`' {
            in_code = !in_code;
            i += 1;
            continue;
        }
        if !in_code {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'[' {
                return None;
            }
            if b == b']' {
                close_bracket = Some(i);
                break;
            }
        }
        i += 1;
    }

    let label_end = close_bracket?;
    let label = &rest[..label_end];
    if label.trim().is_empty() {
        return None;
    }

    let after_bracket = &rest[label_end + 1..];
    let url_part = after_bracket.strip_prefix('(')?;

    let mut paren_depth = 0usize;
    let mut url_end = None;
    for (idx, ch) in url_part.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '|') {
            return None;
        }
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                if paren_depth == 0 {
                    url_end = Some(idx);
                    break;
                }
                paren_depth -= 1;
            }
            _ => {}
        }
    }

    let url_end = url_end?;
    let url = &url_part[..url_end];
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.len() <= 8 {
        return None;
    }

    // Total bytes consumed from `input`: `[` + label + `](` + url + `)`
    let consumed = 1 + label_end + 2 + url_end + 1;
    Some((label.to_owned(), url.to_owned(), consumed))
}

/// Cleans a Markdown link label for Slack `<url|label>`:
/// - Strips backticks (backticks inside `<url|...>` break or clutter Slack link rendering).
/// - Replaces `|` with `¦`.
/// - Single-escapes `&`, `<`, `>` without double-escaping existing entities.
/// - Neutralizes broadcast mentions (`@channel`, `@here`, `@everyone`).
fn format_slack_link_label(label: &str) -> String {
    let stripped = label.replace('`', "");
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if collapsed.is_empty() {
        label.trim().to_owned()
    } else {
        collapsed
    };
    let neutralized = neutralize_broadcasts(&base).replace('|', "¦");
    escape_mrkdwn_control_preserving_entities(&neutralized)
}

/// Converts `**...**`, `__...__`, `*`code`*`, and `~~...~~` into Slack `mrkdwn` while
/// ensuring `*` never hugs a backtick and inline code / `<url|label>` tokens stay intact.
fn convert_emphasis_and_strike(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0usize;

    while i < bytes.len() {
        // Inline code span: emit verbatim.
        if bytes[i] == b'`'
            && let Some(rel_end) = line[i + 1..].find('`')
            && rel_end > 0
        {
            out.push_str(&line[i..i + 1 + rel_end + 1]);
            i = i + 1 + rel_end + 1;
            continue;
        }

        // Slack `<url|label>` token: emit verbatim.
        if bytes[i] == b'<'
            && let Some(rel_end) = line[i + 1..].find('>')
        {
            out.push_str(&line[i..i + 1 + rel_end + 1]);
            i = i + 1 + rel_end + 1;
            continue;
        }

        // Bold `**...**` (may wrap inline code spans like **`48.2`** or **`-86%` / `-89%`**).
        if bytes[i..].starts_with(b"**")
            && let Some(close) = find_closing_delim(&line[i + 2..], "**")
            && close > 0
        {
            let inner = &line[i + 2..i + 2 + close];
            out.push_str(&format_bold_inner(inner));
            i = i + 2 + close + 2;
            continue;
        }

        // Bold `__...__` at word boundaries.
        if bytes[i..].starts_with(b"__")
            && is_delim_boundary_before(line, i)
            && let Some(close) = find_closing_delim(&line[i + 2..], "__")
            && close > 0
            && is_delim_boundary_after(line, i + 2 + close + 2)
        {
            let inner = &line[i + 2..i + 2 + close];
            out.push_str(&format_bold_inner(inner));
            i = i + 2 + close + 2;
            continue;
        }

        // Single-star italic/bold hugging ONLY an inline code span: *`code`* -> `code`.
        if bytes[i] == b'*'
            && !bytes[i..].starts_with(b"**")
            && bytes.get(i + 1) == Some(&b'`')
            && let Some(rel_end) = line[i + 2..].find('`')
            && rel_end > 0
            && bytes.get(i + 2 + rel_end + 1) == Some(&b'*')
            && bytes.get(i + 2 + rel_end + 2) != Some(&b'*')
        {
            out.push_str(&line[i + 1..i + 2 + rel_end + 1]);
            i = i + 2 + rel_end + 2;
            continue;
        }

        // Strikethrough `~~...~~`.
        if bytes[i..].starts_with(b"~~")
            && let Some(close) = find_closing_delim(&line[i + 2..], "~~")
            && close > 0
        {
            let inner = &line[i + 2..i + 2 + close];
            out.push('~');
            out.push_str(&convert_emphasis_and_strike(inner));
            out.push('~');
            i = i + 2 + close + 2;
            continue;
        }

        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Formats the content inside `**...**` or `__...__` for Slack `mrkdwn`.
///
/// If `inner` contains no inline code spans, emits `*{inner}*`.
/// If `inner` contains inline code spans (e.g. `` `48.2` ``, `` `-86%` / `-89%` ``,
/// `` use `foo` here ``), keeps code spans unwrapped so `*` never hugs a backtick, and only
/// wraps non-code word-bearing segments that are separated from backticks by whitespace.
fn format_bold_inner(inner: &str) -> String {
    if !inner.contains('`') {
        let converted = convert_emphasis_and_strike(inner);
        return format!("*{converted}*");
    }

    // Split `inner` into alternating NonCode and Code segments.
    #[derive(Clone, Copy)]
    enum Part<'a> {
        Code(&'a str),
        NonCode(&'a str),
    }

    let mut parts = Vec::new();
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    let mut text_start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`'
            && let Some(rel_end) = inner[i + 1..].find('`')
            && rel_end > 0
        {
            if i > text_start {
                parts.push(Part::NonCode(&inner[text_start..i]));
            }
            parts.push(Part::Code(&inner[i..i + 1 + rel_end + 1]));
            i = i + 1 + rel_end + 1;
            text_start = i;
            continue;
        }
        let ch_len = inner[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    if text_start < inner.len() {
        parts.push(Part::NonCode(&inner[text_start..]));
    }

    let mut out = String::with_capacity(inner.len() + 4);
    for (idx, part) in parts.iter().enumerate() {
        match *part {
            Part::Code(code) => out.push_str(code),
            Part::NonCode(text) => {
                let converted = convert_emphasis_and_strike(text);
                let trimmed = converted.trim();
                let has_words = trimmed.chars().any(|c| c.is_alphanumeric() || c == '<');
                if !has_words {
                    out.push_str(&converted);
                    continue;
                }
                let lead_ws = &converted[..converted.len() - converted.trim_start().len()];
                let trail_ws = &converted[converted.trim_end().len()..];
                let prev_is_code = idx > 0 && matches!(parts[idx - 1], Part::Code(_));
                let next_is_code = idx + 1 < parts.len() && matches!(parts[idx + 1], Part::Code(_));
                // Only wrap in `*...*` if neither side directly hugs an adjacent backtick.
                if (prev_is_code && lead_ws.is_empty()) || (next_is_code && trail_ws.is_empty()) {
                    out.push_str(&converted);
                } else {
                    out.push_str(lead_ws);
                    out.push('*');
                    out.push_str(trimmed);
                    out.push('*');
                    out.push_str(trail_ws);
                }
            }
        }
    }
    out
}

/// Finds the byte offset of the matching closing `delim` (e.g. `**`, `__`, `~~`) in `input`,
/// skipping over inline code spans (`` `...` ``) and Slack `<url|label>` tokens.
fn find_closing_delim(input: &str, delim: &str) -> Option<usize> {
    let bytes = input.as_bytes();
    let dbytes = delim.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            return None;
        }
        if bytes[i] == b'`'
            && let Some(rel_end) = input[i + 1..].find('`')
            && rel_end > 0
        {
            i = i + 1 + rel_end + 1;
            continue;
        }
        if bytes[i] == b'<'
            && let Some(rel_end) = input[i + 1..].find('>')
        {
            i = i + 1 + rel_end + 1;
            continue;
        }
        if bytes[i..].starts_with(dbytes) {
            return Some(i);
        }
        let ch_len = input[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    None
}

fn is_delim_boundary_before(input: &str, pos: usize) -> bool {
    if pos == 0 {
        return true;
    }
    input[..pos]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

fn is_delim_boundary_after(input: &str, pos: usize) -> bool {
    if pos >= input.len() {
        return true;
    }
    input[pos..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_')
}

// ---------------------------------------------------------------------------
// Sanitization helpers
// ---------------------------------------------------------------------------

fn is_broadcast_word(rest: &str) -> bool {
    const WORDS: [&str; 3] = ["channel", "here", "everyone"];
    WORDS.iter().any(|word| {
        rest.get(..word.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(word))
            && rest[word.len()..]
                .chars()
                .next()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric())
    })
}

fn neutralize_broadcasts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (idx, c) in text.char_indices() {
        out.push(c);
        if c == '@' && is_broadcast_word(&text[idx + 1..]) {
            out.push('\u{200b}');
        }
    }
    out
}

/// Sanitizes untrusted text for Slack `mrkdwn`: neutralizes `@channel`/`@here`/`@everyone`
/// and escapes `&`, `<`, `>` (with `\u{200b}` after `&lt;` so `<!channel>` / `<@U123>` cannot
/// fire), without breaking Markdown links or double-escaping existing entities.
fn sanitize_mrkdwn_text(text: &str) -> String {
    let no_broadcast = neutralize_broadcasts(text);
    escape_mrkdwn_control_preserving_entities(&no_broadcast)
}

fn escape_mrkdwn_control(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;\u{200b}"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

fn escape_mrkdwn_control_preserving_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("&amp;") {
            out.push_str("&amp;");
            i += 5;
        } else if rest.starts_with("&lt;") {
            out.push_str("&lt;");
            i += 4;
        } else if rest.starts_with("&gt;") {
            out.push_str("&gt;");
            i += 4;
        } else {
            let ch = rest.chars().next().unwrap();
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => {
                    if rest[1..].starts_with('\u{200b}') {
                        out.push_str("&lt;");
                    } else {
                        out.push_str("&lt;\u{200b}");
                    }
                }
                '>' => out.push_str("&gt;"),
                _ => out.push(ch),
            }
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_markdown_link_with_backtick_label() {
        let input = "Landed in [`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce) today.";
        assert_eq!(
            gfm_to_slack_mrkdwn(input),
            "Landed in <https://foundry.tryhamster.com/changes/e091ebce|submission:e091ebce> today."
        );
    }

    #[test]
    fn converts_bold_wrapped_backtick_link() {
        let input =
            "See **[`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce)**.";
        assert_eq!(
            gfm_to_slack_mrkdwn(input),
            "See *<https://foundry.tryhamster.com/changes/e091ebce|submission:e091ebce>*."
        );
    }

    #[test]
    fn leaves_markdown_link_inside_code_span_untouched() {
        let input = "Example: `[not a link](https://example.com)` stays code.";
        assert_eq!(gfm_to_slack_mrkdwn(input), input);
    }

    #[test]
    fn fixes_bold_wrapping_inline_code_without_stray_asterisks() {
        assert_eq!(gfm_to_slack_mrkdwn("**`48.2`**"), "`48.2`");
        assert_eq!(
            gfm_to_slack_mrkdwn("**`48.2`** / `37.5`"),
            "`48.2` / `37.5`"
        );
        assert_eq!(
            gfm_to_slack_mrkdwn("(**`-86%` / `-89%`**)"),
            "(`-86%` / `-89%`)"
        );
        assert_eq!(
            gfm_to_slack_mrkdwn("**use `foo` here**"),
            "*use* `foo` *here*"
        );
        assert_eq!(gfm_to_slack_mrkdwn("*`48.2`*"), "`48.2`");
        assert_eq!(gfm_to_slack_mrkdwn("__`48.2`__"), "`48.2`");
        assert_eq!(gfm_to_slack_mrkdwn("**plain bold**"), "*plain bold*");
        assert_eq!(
            gfm_to_slack_mrkdwn("keep_snake__case__here"),
            "keep_snake__case__here"
        );
    }

    #[test]
    fn phase4_wave2_comment_renders_native_table_and_clean_prose() {
        let comment = "\
Phase 4 Wave 2 landed in [`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce) — cold-start latency dropped **`48.2`** / `37.5` ms (**`-86%` / `-89%`**).

| Metric | Before | After | Delta | Target | Status |
| :--- | ---: | ---: | ---: | ---: | :--- |
| P50 cold start | `340ms` | **`48.2`** | **`-86%`** | `<100ms` | Pass |
| P99 cold start | `350ms` | `37.5` | **`-89%`** | `<100ms` | Pass |

Full trace in [`submission:e091ebce`](https://foundry.tryhamster.com/changes/e091ebce).";

        let rendered =
            format_comment_for_slack(Some("Edwin Chow commented on the thread"), comment, &[], "");

        let blocks = rendered.blocks.expect("must emit blocks for native table");
        assert_eq!(
            blocks.len(),
            4,
            "context + section + table + trailing section: {blocks:?}"
        );

        // Block 0: muted attribution context descriptor
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            "*Edwin Chow* · commented on the thread"
        );

        // Block 1: leading prose (full-contrast section, no quote indent)
        assert_eq!(blocks[1]["type"], "section");
        let lead_text = blocks[1]["text"]["text"].as_str().unwrap();
        assert!(!lead_text.contains("\n> "));
        assert!(
            lead_text
                .contains("<https://foundry.tryhamster.com/changes/e091ebce|submission:e091ebce>")
        );
        assert!(lead_text.contains("`48.2` / `37.5` ms (`-86%` / `-89%`)"));
        assert!(!lead_text.contains("**"), "no raw **: {lead_text}");
        assert!(
            !lead_text.contains("[`"),
            "no raw markdown link: {lead_text}"
        );

        // Block 2: native Slack `table` block
        assert_eq!(blocks[2]["type"], "table");
        let rows = blocks[2]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].as_array().unwrap().len(), 6);
        assert_eq!(rows[0][0]["type"], "raw_text");
        assert_eq!(rows[0][0]["text"], "Metric");
        // Bold+code cell uses rich_text with bold + code style (no literal asterisks)
        assert_eq!(rows[1][2]["type"], "rich_text");
        let cell_el = &rows[1][2]["elements"][0]["elements"][0];
        assert_eq!(cell_el["text"], "48.2");
        assert_eq!(cell_el["style"]["bold"], true);
        assert_eq!(cell_el["style"]["code"], true);

        let col_settings = blocks[2]["column_settings"].as_array().unwrap();
        assert_eq!(col_settings.len(), 6);
        assert_eq!(col_settings[0]["align"], "left");
        assert_eq!(col_settings[1]["align"], "right");
        assert_eq!(col_settings[0]["is_wrapped"], true);

        // Block 3: trailing prose (plain text, no quote indent)
        assert_eq!(blocks[3]["type"], "section");
        let tail_text = blocks[3]["text"]["text"].as_str().unwrap();
        assert_eq!(
            tail_text,
            "Full trace in <https://foundry.tryhamster.com/changes/e091ebce|submission:e091ebce>."
        );
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert_eq!(
            find_quote_indent(&json!({"text": rendered.fallback_mrkdwn})),
            None
        );

        // Fallback mrkdwn uses bulleted rows and has no raw pipes or stray asterisks.
        assert!(!rendered.fallback_mrkdwn.contains("| Metric |"));
        assert!(
            rendered
                .fallback_mrkdwn
                .contains("• *P50 cold start* — Before: `340ms` · After: `48.2` · Delta: `-86%`")
        );
        assert!(!rendered.fallback_mrkdwn.contains("**"));
    }

    #[test]
    fn multiple_tables_use_native_block_for_first_and_bullets_for_second() {
        let comment = "\
First table:

| A | B |
| --- | --- |
| 1 | 2 |

Second table:

| C | D |
| --- | --- |
| 3 | 4 |";

        let rendered = format_comment_for_slack(Some("Ann commented"), comment, &[], "");
        let blocks = rendered.blocks.expect("blocks");
        let table_count = blocks.iter().filter(|b| b["type"] == "table").count();
        assert_eq!(
            table_count, 1,
            "Slack allows at most 1 table block per message"
        );
        let last_text = blocks.last().unwrap()["text"]["text"].as_str().unwrap();
        assert!(
            last_text.contains("• *3* — D: 4"),
            "second table must fall back to bullets: {last_text}"
        );
    }

    #[test]
    fn oversized_table_falls_back_to_bullets_with_no_table_block() {
        let mut comment = String::from("| H1 | H2 |\n| --- | --- |\n");
        for i in 0..105 {
            comment.push_str(&format!("| row-{i} | val-{i} |\n"));
        }
        let rendered = format_comment_for_slack(Some("Ann commented"), &comment, &[], "");
        let blocks = rendered
            .blocks
            .as_ref()
            .expect("attributed comment emits context + section blocks");
        assert_eq!(blocks[0]["type"], "context");
        assert!(
            !blocks.iter().any(|b| b["type"] == "table"),
            "over 100 rows cannot use native table block"
        );
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert!(rendered.fallback_mrkdwn.contains("• *row-0* — H2: val-0"));
        assert!(
            rendered
                .fallback_mrkdwn
                .contains("• *row-104* — H2: val-104")
        );
    }

    #[test]
    fn pipes_inside_fenced_code_block_are_not_parsed_as_table() {
        let comment = "```\n| A | B |\n| --- | --- |\n| 1 | 2 |\n```";
        let rendered = format_comment_for_slack(Some("Ann commented"), comment, &[], "");
        let blocks = rendered
            .blocks
            .as_ref()
            .expect("attributed comment emits context + section blocks");
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(blocks[1]["type"], "section");
        assert!(!blocks.iter().any(|b| b["type"] == "table"));
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert!(rendered.fallback_mrkdwn.contains("| A | B |"));
    }

    #[test]
    fn sanitizes_mentions_and_html_in_comments_without_breaking_links() {
        let comment =
            "Ping <!channel> @here <@U123> and see [`doc`](https://foundry.tryhamster.com/d/1) <x>";
        let rendered = format_comment_for_slack(Some("Ann commented"), comment, &[], "");
        let blocks = rendered
            .blocks
            .as_ref()
            .expect("attributed comment emits context + section blocks");
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(blocks[0]["elements"][0]["text"], "*Ann* · commented");
        assert_eq!(blocks[1]["type"], "section");
        let section_text = blocks[1]["text"]["text"].as_str().unwrap();
        assert!(!section_text.contains("<!channel>"));
        assert!(!section_text.contains("<@U123>"));
        assert!(!section_text.contains("@here"));
        assert!(section_text.contains("<https://foundry.tryhamster.com/d/1|doc>"));
        assert!(section_text.contains("&lt;\u{200b}x&gt;"));
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        let text = &rendered.fallback_mrkdwn;
        assert!(!text.contains("<!channel>"));
        assert!(!text.contains("<@U123>"));
        assert!(!text.contains("@here"));
        assert!(text.contains("<https://foundry.tryhamster.com/d/1|doc>"));
        assert!(text.contains("&lt;\u{200b}x&gt;"));
        assert_eq!(find_quote_indent(&json!({"text": text})), None);
    }

    #[test]
    fn attributed_plain_comment_emits_context_above_section_with_zero_quote_indents() {
        let rendered = format_comment_for_slack(
            Some("Max Tuzzolino commented on the thread"),
            "> Quoted line\nShipped `v2` with **clean** hierarchy.",
            &[],
            "",
        );
        let blocks = rendered
            .blocks
            .expect("attributed plain comment must emit blocks");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0]["type"], "context");
        assert_eq!(
            blocks[0]["elements"][0]["text"],
            "*Max Tuzzolino* · commented on the thread"
        );
        assert_eq!(blocks[1]["type"], "section");
        assert_eq!(
            blocks[1]["text"]["text"],
            "Quoted line\nShipped `v2` with *clean* hierarchy."
        );
        assert_eq!(
            rendered.fallback_mrkdwn,
            "_Max Tuzzolino commented on the thread_\nQuoted line\nShipped `v2` with *clean* hierarchy."
        );
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert_eq!(
            find_quote_indent(&json!({"text": rendered.fallback_mrkdwn})),
            None
        );

        // Unattributed plain prose still short-circuits to blocks: None.
        let unattributed = format_comment_for_slack(None, "Plain text only", &[], "");
        assert!(unattributed.blocks.is_none());
        assert_eq!(unattributed.fallback_mrkdwn, "Plain text only");
    }

    #[test]
    fn context_descriptor_formats_clean_actor_and_handles_links_and_long_text() {
        assert_eq!(
            format_context_descriptor_mrkdwn(
                "Edwin Chow commented on the change <https://foundry.tryhamster.com/c/1|Fix shared state>"
            ),
            "*Edwin Chow* · commented on the change <https://foundry.tryhamster.com/c/1|Fix shared state>"
        );
        assert_eq!(
            format_context_descriptor_mrkdwn("A*B commented on the thread"),
            "A*B commented on the thread"
        );
        assert_eq!(
            format_context_descriptor_mrkdwn("The change <https://example.com|Fix> is published"),
            "The change <https://example.com|Fix> is published"
        );

        let long_attr = format!("{} commented on the thread", "x".repeat(4_000));
        let rendered = format_comment_for_slack(Some(&long_attr), "Body", &[], "");
        let blocks = rendered.blocks.expect("truncated long attribution still fits");
        assert_eq!(blocks[0]["type"], "context");
        assert!(
            blocks[0]["elements"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= MAX_SECTION_CHARS
        );
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
    }

    #[test]
    fn gfm_to_slack_mrkdwn_untrusted_converts_bold_lists_and_does_not_duplicate_prose_before_fence()
    {
        let input = "**What was broken**\n1. **Long ask:** timed out\n- **The bug:** missed `<!channel>`\n```rust\nlet x = **raw**;\n```\nAfter **fence**";
        let out = gfm_to_slack_mrkdwn_untrusted(input);
        assert!(out.contains("*What was broken*"), "{out}");
        assert!(out.contains("1. *Long ask:* timed out"), "{out}");
        assert!(out.contains("- *The bug:* missed"), "{out}");
        assert!(out.contains("After *fence*"), "{out}");
        // Prose before the fence must appear exactly once and never raw.
        assert_eq!(out.matches("What was broken").count(), 1, "{out}");
        assert!(!out.contains("**What was broken**"), "{out}");
        assert!(!out.contains("**Long ask:**"), "{out}");
        assert!(!out.contains("**The bug:**"), "{out}");
        // Fenced code block stays verbatim.
        assert!(out.contains("```rust\nlet x = **raw**;\n```"), "{out}");

        // Unclosed fence in untrusted input must still neutralize Slack mentions/links.
        let unclosed = "``` <!channel> <https://evil.example|click>";
        let safe_unclosed = gfm_to_slack_mrkdwn_untrusted(unclosed);
        assert!(!safe_unclosed.contains("<!channel>"), "{safe_unclosed}");
        assert!(
            !safe_unclosed.contains("<https://evil.example|click>"),
            "{safe_unclosed}"
        );

        // Leading code fence with tiny budget must still honor max_chars / max_utf16.
        assert!(truncate_mrkdwn("```abcdef```", 5).chars().count() <= 5);
        assert!(
            truncate_markdown_utf16("```abcdef```", 5)
                .encode_utf16()
                .count()
                <= 5
        );
    }

    #[test]
    fn truncate_mrkdwn_backs_out_of_inline_code_links_and_entities_and_closes_emphasis() {
        // Inline code span at the boundary: backs out before ` instead of leaving `` `read… ``.
        let code = "Reads the setup state from `read /` and caches it";
        let cut_code = truncate_mrkdwn(code, 33);
        assert_eq!(cut_code, "Reads the setup state from…");
        assert!(cut_code.chars().count() <= 33);

        // Inline code starting at index 0 closes cleanly before ….
        let leading_code = "`very_long_identifier_name`";
        let cut_leading = truncate_mrkdwn(leading_code, 12);
        assert_eq!(cut_leading, "`very_long`…");
        assert!(cut_leading.chars().count() <= 12);

        // Open bold span closes before ….
        let bold = "*This is bold text that gets cut mid sentence*";
        let cut_bold = truncate_mrkdwn(bold, 25);
        assert_eq!(cut_bold, "*This is bold text that*…");
        assert!(cut_bold.chars().count() <= 25);

        // Slack `<url|label>` token backs out before `<`.
        let link = "See <https://foundry.tryhamster.com/threads/123|this thread> for details";
        let cut_link = truncate_mrkdwn(link, 15);
        assert_eq!(cut_link, "See…");
        assert!(!cut_link.contains('<'));

        // Identifiers with underscores and math `*` are NOT treated as emphasis spans.
        let snake = "snake_case_identifier_name_here";
        let cut_snake = truncate_mrkdwn(snake, 15);
        assert_eq!(cut_snake, "snake_case_ide…");
        assert!(!cut_snake.ends_with("_…"));

        let math = "compute 2 * 3 + 4 + 5 + 6";
        let cut_math = truncate_mrkdwn(math, 14);
        assert!(!cut_math.ends_with("*…"), "{cut_math}");

        // HTML entities are atomic and never sliced mid-entity.
        let entity = "foo &lt;bar&gt;";
        let cut_entity = truncate_mrkdwn(entity, 7);
        assert_eq!(cut_entity, "foo…");
    }

    #[test]
    fn truncate_markdown_utf16_never_cuts_mid_markdown_link_or_url() {
        let input = "Evidence: the cached lesson index stays out of git in a fresh checkout · [your link](https://foundry.tryhamster.com/threads/3b48d328-c317-4647-8d10-0bb227283b91) and more text";
        // Cut right in the middle of the URL.
        let cut = truncate_markdown_utf16(input, 102);
        assert!(
            !cut.contains("[your link](") && !cut.contains("https://foundry.try"),
            "must back out before `[label](url)` instead of leaking broken markdown: {cut}"
        );
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.encode_utf16().count() <= 102, "{cut}");

        // Cut inside `**bold**` closes `**` cleanly.
        let bold = "Summary: **important rollout detail that gets truncated here**";
        let cut_bold = truncate_markdown_utf16(bold, 30);
        assert!(cut_bold.ends_with("**…"), "{cut_bold}");
        assert!(cut_bold.encode_utf16().count() <= 30, "{cut_bold}");
    }

    #[test]
    fn truncate_markdown_utf16_emits_shortened_closed_diff_preview_after_intro() {
        // Reproduces live Slack DM QA (T6): ~360-char intro followed by an ~8 KB fenced diff block
        // exceeding `PREVIEW_MAX = 6_000` UTF-16 code units.
        let intro = "Here is the diff from the latest rollout pass. It updates the preview truncation path so oversized fenced code blocks emit a bounded, cleanly closed preview instead of backing out before the fence and leaving only the intro prose. All span-aware guarantees for links, inline code, emphasis, and UTF-16 surrogate pairs remain intact across Slack surfaces.";
        assert!(
            intro.len() >= 340 && intro.len() <= 380,
            "intro len={}",
            intro.len()
        );

        let mut diff_lines = Vec::new();
        for idx in 0..160 {
            diff_lines.push(format!(
                "-old line {idx:03}: **keep raw** [link](https://example.com/{idx})"
            ));
            diff_lines.push(format!(
                "+new line {idx:03}: `keep_code_{idx}` & <stay_verbatim>"
            ));
        }
        let full = format!("{intro}\n\n```diff\n{}\n```", diff_lines.join("\n"));
        assert!(full.len() > 8_000, "full len={}", full.len());

        let preview = truncate_markdown_utf16(&full, 6_000);
        let preview_u16 = preview.encode_utf16().count();
        assert!(preview_u16 <= 6_000, "exceeded max_utf16: {preview_u16}");
        assert!(
            preview_u16 > 5_800,
            "should fill most of the 6_000 budget instead of backing out to intro: {preview_u16}"
        );
        assert!(preview.starts_with(intro), "{preview}");
        assert!(preview.contains("\n\n```diff\n-old line 000:"), "{preview}");
        assert!(
            preview.ends_with("\n```\n…"),
            "closing fence must sit on its own line before `…`: tail={:?}",
            &preview[preview.len().saturating_sub(40)..]
        );
        // Must have cut cleanly on a line boundary (last line before closing fence is complete).
        let before_close = preview.strip_suffix("\n```\n…").unwrap();
        let last_line = before_close.rsplit('\n').next().unwrap();
        assert!(
            last_line.ends_with(')') || last_line.ends_with('>'),
            "expected line-boundary cut, got: {last_line:?}"
        );

        // Slack `gfm_to_slack_mrkdwn` renders the truncated preview cleanly with the fence intact
        // and the trailing "Read the full answer" link outside the code block.
        let with_footer = format!(
            "{preview}\n\n[Read the full answer in Hamster](https://foundry.tryhamster.com/#system&conversation=00000000-0000-0000-0000-000000000001)"
        );
        let rendered = gfm_to_slack_mrkdwn(&with_footer);
        assert!(
            rendered.contains("```diff\n-old line 000: **keep raw**"),
            "{rendered}"
        );
        assert!(
            rendered.contains("<https://foundry.tryhamster.com/#system&conversation=00000000-0000-0000-0000-000000000001|Read the full answer in Hamster>"),
            "footer link must render outside the closed code fence: {rendered}"
        );
    }

    #[test]
    fn truncate_markdown_utf16_handles_tilde_fences_unclosed_and_4_backticks() {
        // Closed `~~~rust` fence.
        let tilde = "Intro **bold**\n\n~~~rust\nlet a = **raw**;\nlet b = ~~stay~~;\nlet c = 3;\nlet d = 4;\n~~~";
        let cut = truncate_markdown_utf16(tilde, 60);
        assert!(cut.encode_utf16().count() <= 60, "{cut}");
        assert!(cut.contains("~~~rust\nlet a = **raw**;"), "{cut}");
        assert!(cut.ends_with("\n~~~\n…"), "{cut}");
        // `gfm_to_slack_mrkdwn` converts intro bold but leaves `~~~` body verbatim.
        let mrkdwn = gfm_to_slack_mrkdwn(&cut);
        assert!(
            mrkdwn.starts_with("Intro *bold*\n\n~~~rust\nlet a = **raw**;"),
            "{mrkdwn}"
        );
        assert!(mrkdwn.ends_with("\n~~~\n…"), "{mrkdwn}");

        // Unclosed `~~~` fence at EOF.
        let unclosed = "Intro\n~~~diff\n- line one\n+ line two\n+ line three\n+ line four";
        let cut_unclosed = truncate_markdown_utf16(unclosed, 45);
        assert!(cut_unclosed.encode_utf16().count() <= 45, "{cut_unclosed}");
        assert!(
            cut_unclosed.contains("~~~diff\n- line one"),
            "{cut_unclosed}"
        );
        assert!(cut_unclosed.ends_with("\n~~~\n…"), "{cut_unclosed}");

        // 4-backtick fence containing inner 3-backtick lines must not close early.
        let four =
            "Docs:\n````markdown\n```rust\nfn demo() {}\n```\nmore text that overflows\n````";
        let cut_four = truncate_markdown_utf16(four, 55);
        assert!(cut_four.encode_utf16().count() <= 55, "{cut_four}");
        assert!(
            cut_four.contains("````markdown\n```rust\nfn demo() {}"),
            "{cut_four}"
        );
        assert!(cut_four.ends_with("\n````\n…"), "{cut_four}");

        // Unclosed `~~~` without any newline must not panic or fall through to `~~`.
        let no_nl = "Intro\n~~~rust_no_newline_here";
        let cut_no_nl = truncate_markdown_utf16(no_nl, 12);
        assert_eq!(cut_no_nl, "Intro…");
        assert!(cut_no_nl.encode_utf16().count() <= 12);
    }

    #[test]
    fn truncate_markdown_utf16_handles_emoji_surrogate_pairs_in_fenced_block() {
        // Each emoji is 2 UTF-16 code units (surrogate pair) and 4 UTF-8 bytes.
        // Single huge line 1 forces UTF-16-safe char-boundary truncation inside the fence.
        let emojis = "🚀😀🧪".repeat(20); // 120 UTF-16 units
        let input = format!("Log:\n```\n{emojis}\n```");
        // Prefix "Log:\n" (5) + "```" (3) + "\n" (1) + "\n" (1) + "```" (3) + "\n" (1) + "…" (1) = 15 fixed.
        // Budget 22 -> body_budget = 7 -> fits 3 emojis (6 UTF-16 units), must NOT split the 4th!
        let cut = truncate_markdown_utf16(&input, 22);
        assert!(
            cut.encode_utf16().count() <= 22,
            "u16={}: {cut:?}",
            cut.encode_utf16().count()
        );
        assert_eq!(cut, "Log:\n```\n🚀😀🧪\n```\n…");

        // Multi-line block with emoji: cuts cleanly on line boundary.
        let multi = "Log:\n```\n🚀 line 1\n😀 line 2\n🧪 line 3\n```";
        let cut_multi = truncate_markdown_utf16(multi, 28);
        assert!(cut_multi.encode_utf16().count() <= 28, "{cut_multi:?}");
        assert_eq!(cut_multi, "Log:\n```\n🚀 line 1\n```\n…");
    }

    #[test]
    fn truncate_markdown_utf16_backs_out_cleanly_on_tiny_budget_or_empty_fence() {
        // Tiny remaining budget after intro: cannot fit opening fence + content + closing fence.
        let input = "Short intro.\n\n```diff\n- old\n+ new\n```";
        // "Short intro.\n\n" = 14, "```diff" = 7, fixed = 14 + 7 + 4 + 3 = 28 -> need >= 29 for 1 char.
        for limit in [15, 20, 27, 28] {
            let cut = truncate_markdown_utf16(input, limit);
            assert_eq!(cut, "Short intro.…", "limit={limit}");
            assert!(cut.encode_utf16().count() <= limit, "limit={limit}");
            assert!(
                !cut.contains("```"),
                "must not emit partial/empty fence at limit={limit}: {cut}"
            );
        }
        // At limit 29, 1 char (`-`) fits inside the closed fence preview.
        let cut_29 = truncate_markdown_utf16(input, 29);
        assert!(cut_29.encode_utf16().count() <= 29, "{cut_29:?}");
        assert_eq!(cut_29, "Short intro.\n\n```diff\n-\n```\n…");

        // Fence at index 0 with tiny budget returns `…` cleanly.
        let leading = "```diff\n- old\n+ new\n```";
        for limit in [1, 5, 10, 14] {
            let cut = truncate_markdown_utf16(leading, limit);
            assert_eq!(cut, "…", "limit={limit}");
            assert!(cut.encode_utf16().count() <= limit);
        }

        // Leading blank lines before an overflowing line still produce a preview using full budget.
        let leading_blanks = "Note:\n```\n\n   \nvery_long_first_real_line_here\n```";
        let cut_blanks = truncate_markdown_utf16(leading_blanks, 26);
        assert!(cut_blanks.encode_utf16().count() <= 26, "{cut_blanks:?}");
        assert_eq!(cut_blanks, "Note:\n```\nvery_long_\n```\n…");

        // Fitting fence followed by a later overflowing link keeps closing fence on its own line.
        let fitting_then_link =
            "```rust\nlet x = 1;\n```\n[very long link label](https://example.com/very/long/path)";
        let cut_after_fence = truncate_markdown_utf16(fitting_then_link, 30);
        assert!(
            cut_after_fence.encode_utf16().count() <= 30,
            "{cut_after_fence:?}"
        );
        assert_eq!(cut_after_fence, "```rust\nlet x = 1;\n```\n…");

        // Pathological char-boundary prefix that would form a closing fence backs out safely.
        let tricky = "Intro\n```\n```not_a_closer_very_long_line\n```";
        // Prefix "Intro\n" (6) + "```" (3) + 4 + 3 = 16 fixed; limit 19 -> body_budget = 3 -> "```"
        let cut_tricky = truncate_markdown_utf16(tricky, 19);
        assert_eq!(cut_tricky, "Intro…");
        assert!(cut_tricky.encode_utf16().count() <= 19);

        // Single-line backtick fence must not merge a trailing backtick into the closing delimiter.
        let inline_bt = "```foo`bar_very_long```";
        let cut_inline_bt = truncate_markdown_utf16(inline_bt, 11);
        assert_eq!(cut_inline_bt, "```foo```…");
        assert!(cut_inline_bt.encode_utf16().count() <= 11);
    }

    #[test]
    fn strip_quote_indents_removes_leading_quotes_and_preserves_fenced_code_and_inline_gt() {
        let input = "\
Demo teammate wrote:
> Please add a delay.
>> Nested quote
>
```sh
> prompt inside code block
```
Latency: 10 > 5 and a -> b";
        let stripped = strip_quote_indents(input);
        assert_eq!(
            stripped,
            "\
Demo teammate wrote:
Please add a delay.
Nested quote

```sh
> prompt inside code block
```
Latency: 10 > 5 and a -> b"
        );
        assert_eq!(find_quote_indent(&json!({"markdown_text": stripped})), None);
    }

    #[test]
    fn find_quote_indent_detects_quote_blocks_and_leading_gt_lines() {
        assert!(
            find_quote_indent(&json!({
                "blocks": [{
                    "type": "rich_text",
                    "elements": [{"type": "rich_text_quote", "elements": [{"type": "text", "text": "Quoted"}]}]
                }]
            }))
            .is_some()
        );
        assert!(
            find_quote_indent(&json!({
                "channel": "C1",
                "text": "Header\n> Quoted line"
            }))
            .is_some()
        );
        assert!(
            find_quote_indent(&json!({
                "channel": "C1",
                "markdown_text": "  > Indented quote"
            }))
            .is_some()
        );
        assert!(
            find_quote_indent(&json!({
                "view": {
                    "type": "modal",
                    "blocks": [{"type": "markdown", "text": "> Modal quote"}]
                }
            }))
            .is_some()
        );
        assert!(
            find_quote_indent(&json!({
                "blocks": [{"type": "section", "text": {"type": "mrkdwn", "text": "> Section quote"}}]
            }))
            .is_some()
        );
        // Clean payloads including inline `>` and fenced code `>` pass.
        assert_eq!(
            find_quote_indent(&json!({
                "channel": "C1",
                "blocks": [
                    {"type": "markdown", "text": "Demo teammate wrote: Please add a delay.\n\n```\n> code\n```\n\n10 > 5"}
                ]
            })),
            None
        );
    }

    #[test]
    fn native_markdown_and_table_blocks_never_emit_quote_indents() {
        let input = "\
Summary:
> Quoted requirement from teammate.

| Metric | Value |
| --- | ---: |
| P95 | 120ms |";
        let blocks = render_native_markdown_and_table_blocks(input, 12_000).expect("blocks");
        assert_eq!(find_quote_indent(&json!({"blocks": blocks})), None);
        assert_eq!(blocks[0]["type"], "markdown");
        assert!(
            blocks[0]["text"]
                .as_str()
                .unwrap()
                .contains("Quoted requirement from teammate.")
        );
        assert!(!blocks[0]["text"].as_str().unwrap().contains("\n> "));
        assert_eq!(blocks[1]["type"], "table");
    }

    #[test]
    fn escaped_brackets_in_media_caption_still_convert_to_clickable_slack_link() {
        let input = "\
**Interactive prototypes** (sign in to Hamster to open):
• [Thread \\[original\\] layout: 3-column view](https://s.example/api/v1/media/11111111-1111-1111-1111-111111111111)";
        let mrkdwn = gfm_to_slack_mrkdwn(input);
        assert!(
            mrkdwn
                .contains("<https://s.example/api/v1/media/11111111-1111-1111-1111-111111111111|"),
            "escaped bracket caption must still render as clickable Slack link: {mrkdwn}"
        );
    }
}
