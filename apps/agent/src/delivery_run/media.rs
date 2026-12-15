//! Media a delivery sends and reads: the report's `media` list goes to the thread over
//! `team.media` in parts, and `/sandbox/media` is refreshed when a member's message reaches
//! the session (accepted decision 622a0587, sections 4.3.3 and 5.3).
use super::{Effects, Input, Progress, Report, file, refused_because, single_slashes};
use crate::client::StudioClient;
use crate::sandbox_media::{self, NewItem};
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use std::path::Path;

/// The largest file Studio takes: a 50 MiB video (an image is refused above 10 MiB there).
const MEDIA_BYTES: u64 = 50 << 20;
/// Media items one report sends.
const MEDIA_ITEMS: usize = 8;
/// The largest part Studio takes (`team_work/delivery_media.rs`).
const PART_BYTES: u64 = 1 << 20;
/// Where a refresh writes the new tree before it replaces `/sandbox/media`.
const NEXT: &str = "/sandbox/.media-next";

/// The media type from the file's first bytes, for the types Studio takes. Studio checks
/// the bytes again and refuses a mismatch.
fn media_type(bytes: &[u8]) -> Option<&'static str> {
    let starts = |prefix: &[u8]| bytes.starts_with(prefix);
    if starts(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if starts(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if starts(b"GIF87a") || starts(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && starts(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        Some("video/mp4")
    } else if starts(&[0x1a, 0x45, 0xdf, 0xa3]) {
        Some("video/webm")
    } else if is_page(bytes) {
        Some(PAGE)
    } else {
        None
    }
}

/// The type of a page: text output (a test run, a benchmark, a log) saved as one `.html`
/// file, or a chart or table.
const PAGE: &str = "text/html";

/// One HTML page, as Studio reads it: after a byte-order mark and white space it starts
/// with `<!doctype html` or `<html`.
fn is_page(bytes: &[u8]) -> bool {
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let Some(start) = text.iter().position(|byte| !byte.is_ascii_whitespace()) else {
        return false;
    };
    let head = text[start..text.len().min(start + 14)].to_ascii_lowercase();
    head.starts_with(b"<!doctype html") || head.starts_with(b"<html")
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// Sends one file: `begin` (a retry finds the same item and the parts Studio holds),
/// the parts Studio does not have, then `finish`. Only a ready item yields an id.
async fn send<E: Effects>(
    effects: &E,
    operation: String,
    entry: &Value,
    bytes: Vec<u8>,
) -> anyhow::Result<String> {
    use base64::Engine;
    let media_type = media_type(&bytes)
        .context("it is not a PNG, JPEG, WebP or GIF image, an MP4 or WebM video, or text output saved as one .html page")?;
    let mut begin = json!({"action": "begin", "operationId": operation,
        "mediaType": media_type, "size": bytes.len(), "sha256": sha256(&bytes),
        "caption": entry["caption"]});
    for field in ["side", "pair"] {
        if !entry[field].is_null() {
            begin[field] = entry[field].clone();
        }
    }
    let started = effects.media(begin).await?;
    let media = started["mediaId"]
        .as_str()
        .context("Studio named no media item")?
        .to_owned();
    if started["state"] == "ready" {
        return Ok(media);
    }
    let part = started["partBytes"]
        .as_u64()
        .filter(|size| (1..=PART_BYTES).contains(size))
        .context("Studio named no usable part size")?;
    let received: Vec<u64> = started["received"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    for (index, chunk) in bytes.chunks(part as usize).enumerate() {
        if received.contains(&(index as u64)) {
            continue;
        }
        effects
            .media(json!({"action": "part", "mediaId": media, "index": index,
                "data": base64::engine::general_purpose::STANDARD.encode(chunk)}))
            .await?;
    }
    let finished = effects
        .media(json!({"action": "finish", "mediaId": media}))
        .await?;
    ensure!(
        finished["state"] == "ready",
        "Studio did not finish the upload"
    );
    Ok(media)
}

/// A working image is independent of the numbered walkthrough. Retaking the final
/// before/after pair must never replace it. Studio validates the image on finish.
pub(super) async fn working_image<E: Effects>(
    effects: &E,
    round: &str,
    bytes: Vec<u8>,
    caption: &str,
) -> anyhow::Result<String> {
    // Retries resume the same upload. A corrected PNG after a refusal, or a new
    // round using the same filename, must not collide with the original bytes.
    let operation = format!(
        "working-{}-{}",
        &sha256(round.as_bytes())[..32],
        &sha256(&bytes)[..32]
    );
    let entry = json!({"caption": format!("Work in progress · {}", caption.trim())});
    send(effects, operation, &entry, bytes).await
}

/// Sends the report's media to the thread, in order. Returns one line for each item that
/// was not attached, with its file and why. A file must be in the screenshots directory, as
/// a screenshot must; Studio owns the caption, side, pair and size rules, and its refusal is
/// the reason. The id of each page sent (text output) is added to `evidence`, so the raise
/// shows it on the change as it shows the screenshots.
pub(super) async fn attach<E: Effects>(
    effects: &E,
    input: &Input,
    progress: &Progress,
    report: &Report,
    evidence: &mut Vec<String>,
) -> Vec<String> {
    let entries = match &report.media {
        Value::Null => &[][..],
        Value::Array(entries) => entries.as_slice(),
        _ => return vec!["- The report's media is not a list, so none was attached.".into()],
    };
    let mut unattached = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let path = entry["path"].as_str();
        let sent = async {
            ensure!(
                index < MEDIA_ITEMS,
                "a report sends at most {MEDIA_ITEMS} media items"
            );
            ensure!(
                entry.is_object(),
                "it is not an object with a path and a caption"
            );
            let path = path.context("it names no file path")?;
            let bytes = file(&effects.screenshots(), Path::new(path), MEDIA_BYTES)?;
            let operation = format!("{}:media:{}:{index}", input.operation_id, progress.turns);
            let page = is_page(&bytes);
            let id = send(effects, operation, entry, bytes).await?;
            Ok::<_, anyhow::Error>(page.then_some(id))
        }
        .await;
        if let Ok(Some(id)) = &sent {
            evidence.push(id.clone());
        }
        if let Err(error) = sent {
            let name = path.map_or_else(|| format!("media item {}", index + 1), str::to_owned);
            unattached.push(single_slashes(&format!(
                "- {name}: {}",
                refused_because(&error, "media")
            )));
        }
    }
    unattached
}

/// Refreshes `/sandbox/media` and says what is new, for a turn that carries a member's
/// message. A refresh that fails never holds up the turn.
pub(super) async fn refresh<E: Effects>(effects: &E, status: &Value) -> Option<String> {
    match effects.refresh_media().await {
        Ok(new) => sandbox_media::note(status["threadId"].as_str(), &new),
        Err(error) => {
            tracing::warn!(failure = %format!("{error:#}"), "The thread's media were not refreshed");
            None
        }
    }
}

/// Writes the thread's current media beside `/sandbox/media`, reusing the files it has,
/// and swaps it in.
pub(super) async fn refresh_tree(client: &StudioClient) -> anyhow::Result<Vec<NewItem>> {
    let layout = client
        .execute("team.media", json!({"action": "layout"}))
        .await?;
    let next = Path::new(NEXT);
    sandbox_media::remove(next)?;
    let root = Path::new(sandbox_media::ROOT);
    let reuse = root.is_dir().then_some(root);
    let written = sandbox_media::write(next, layout, reuse, |media, rendition, offset| {
        client.execute(
            "team.media",
            json!({"action": "read", "mediaId": media, "rendition": rendition, "offset": offset}),
        )
    })
    .await;
    let written = match written {
        Ok(written) => written,
        Err(error) => {
            let _ = sandbox_media::remove(next);
            return Err(error);
        }
    };
    sandbox_media::replace(root, next)?;
    Ok(written.new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_type_comes_from_the_bytes() {
        assert_eq!(media_type(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(media_type(&[0xff, 0xd8, 0xff, 0xe0]), Some("image/jpeg"));
        assert_eq!(media_type(b"GIF89a.."), Some("image/gif"));
        assert_eq!(media_type(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(media_type(b"\0\0\0\x20ftypisom"), Some("video/mp4"));
        // Text output saved as a page is evidence a sandbox can send.
        assert_eq!(
            media_type(b"<!doctype html><pre>test a ... ok</pre>"),
            Some(PAGE)
        );
        assert_eq!(
            media_type(b"\xEF\xBB\xBF\n <HTML><pre>ok</pre>"),
            Some(PAGE)
        );
        assert_eq!(media_type(b"test a ... ok"), None);
        assert_eq!(media_type(b"<svg xmlns='x'/>"), None);
        assert_eq!(media_type(&[0x1a, 0x45, 0xdf, 0xa3, 0]), Some("video/webm"));
        assert_eq!(media_type(b"<svg></svg>"), None);
    }
}
