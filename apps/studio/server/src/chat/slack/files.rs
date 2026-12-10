//! A file shared on a Slack message, read with the bot token (`files:read`).
//!
//! An image or a video that Studio already stores (PNG, JPEG, WebP, GIF, MP4, WebM,
//! within the media size limit) becomes a media item on the comment. Anything else —
//! a PDF, a file that is too large, a type Studio does not show — stays a Slack permalink
//! in the comment text. Media does not store those bytes, and this app does not take
//! `files:write`. At most eight files become media; the rest are links.

use super::super::SharedFile;
use super::api;
use crate::error::{AppError, AppResult};
use crate::media::{self, MAX_MESSAGE_MEDIA};
use serde_json::Value;

/// The private note when this app cannot read a file from Slack.
pub(crate) const NOTE_UNREADABLE: &str = "This reply has no words. Add the image on the thread in Studio. This app cannot read a file from Slack.";
/// The private note when the manifest is current but Slack still refuses the scope.
pub(crate) const NOTE_SCOPE: &str = concat!(
    "This reply has no words. Add the image on the thread in ",
    studio_core::product_name!(),
    ". An admin updates the Slack app under Settings → Organization → Agents and allows it again."
);
/// The private note when a reply that this app can read still has nothing to post.
pub(crate) const NOTE_EMPTY: &str = "This reply has no words. Send words, an image, or a file.";

/// What `files.info` and the download produced for one reply.
pub(crate) enum Fetch {
    /// The installed app has no `files:read` scope yet.
    Unreadable,
    /// Slack refused `files.info` with `missing_scope`.
    ScopeMissing,
    Read(Vec<Classified>),
}

/// One shared file after it has been read, or a link when Studio will not store it.
pub(crate) enum Classified {
    Show(StoredFile),
    Link { label: String, url: String },
}

/// Bytes Studio can store as media. `permalink` is the fallback when storing fails.
pub(crate) struct StoredFile {
    pub(crate) file_id: String,
    pub(crate) media_type: String,
    pub(crate) sha256: String,
    pub(crate) caption: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) permalink: String,
}

/// The comment a list reply becomes, before media ids exist.
pub(crate) struct PlannedComment {
    pub(crate) text: String,
    pub(crate) media: Vec<StoredFile>,
}

pub(crate) enum ReplyPlan {
    /// A private note. Nothing is posted on the thread.
    Note(&'static str),
    Post(PlannedComment),
}

/// What a list reply posts once each file is classified. A reply with no words and no
/// file the thread can show is a private note.
pub(crate) fn reply_plan(text: &str, fetch: Fetch) -> ReplyPlan {
    match fetch {
        Fetch::Unreadable => {
            if text.trim().is_empty() {
                ReplyPlan::Note(NOTE_UNREADABLE)
            } else {
                ReplyPlan::Post(plan_comment(text, Vec::new()))
            }
        }
        Fetch::ScopeMissing => {
            if text.trim().is_empty() {
                ReplyPlan::Note(NOTE_SCOPE)
            } else {
                ReplyPlan::Post(plan_comment(text, Vec::new()))
            }
        }
        Fetch::Read(files) => {
            let planned = plan_comment(text, files);
            if planned.text.trim().is_empty() && planned.media.is_empty() {
                ReplyPlan::Note(NOTE_EMPTY)
            } else {
                ReplyPlan::Post(planned)
            }
        }
    }
}

fn plan_comment(text: &str, files: Vec<Classified>) -> PlannedComment {
    let mut text = text.trim().to_owned();
    let mut media = Vec::new();
    for file in files {
        match file {
            Classified::Show(item) if media.len() < MAX_MESSAGE_MEDIA => media.push(item),
            Classified::Show(item) => append_link(&mut text, &item.caption, &item.permalink),
            Classified::Link { label, url } => append_link(&mut text, &label, &url),
        }
    }
    PlannedComment { text, media }
}

/// Adds one Markdown link. A blank or unsafe URL is left out.
pub(crate) fn append_link(text: &mut String, label: &str, url: &str) {
    let Some(line) = link_line(label, url) else {
        return;
    };
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&line);
}

/// True when Slack refused the call because the app has not been allowed `files:read`.
pub(crate) fn scope_missing(error: &AppError) -> bool {
    matches!(error, AppError::Unavailable(message) if message.contains("missing_scope"))
}

/// Reads each file with the bot token. A transport failure is returned so the event is tried
/// again. A file Slack will not serve becomes a link instead of failing the reply.
pub(crate) async fn load(token: &str, files: &[SharedFile]) -> AppResult<Vec<Classified>> {
    let mut out = Vec::new();
    for file in files {
        out.push(load_one(token, file).await?);
    }
    Ok(out)
}

async fn load_one(token: &str, file: &SharedFile) -> AppResult<Classified> {
    let info = api::call(token, "files.info", serde_json::json!({ "file": &file.id })).await?;
    let meta = &info["file"];
    let url = meta["url_private_download"]
        .as_str()
        .or(meta["url_private"].as_str())
        .unwrap_or("");
    let body = if url.is_empty() {
        Body::Skip
    } else {
        download(token, &file.id, url).await?
    };
    Ok(classified(file, meta, body))
}

enum Body {
    Bytes(Vec<u8>),
    Skip,
}

fn classified(file: &SharedFile, meta: &Value, body: Body) -> Classified {
    let name = meta["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(&file.name);
    let permalink = https_permalink(meta["permalink"].as_str().unwrap_or(""));
    match body {
        Body::Bytes(bytes) => classify(&file.id, name, &permalink, bytes),
        Body::Skip => Classified::Link {
            label: link_label(name),
            url: permalink,
        },
    }
}

fn classify(file_id: &str, name: &str, permalink: &str, bytes: Vec<u8>) -> Classified {
    let video_or_image = media::sniff(&bytes).ok().filter(|kind| {
        let size = bytes.len() as u64;
        size > 0 && size <= kind.max_bytes()
    });
    if let Some(kind) = video_or_image {
        let video = matches!(kind.kind(), media::Kind::Video);
        return Classified::Show(StoredFile {
            file_id: file_id.to_owned(),
            media_type: kind.as_str().to_owned(),
            sha256: crate::knowledge_files::digest(&bytes),
            caption: caption_for(name, video),
            bytes,
            permalink: permalink.to_owned(),
        });
    }
    Classified::Link {
        label: link_label(name),
        url: permalink.to_owned(),
    }
}

fn caption_for(name: &str, video: bool) -> String {
    let line = name.lines().next().unwrap_or("").trim();
    let line: String = line.chars().filter(|c| !c.is_control()).take(200).collect();
    let line = line.trim();
    if line.is_empty() {
        return if video { "Video" } else { "Image" }.to_owned();
    }
    line.to_owned()
}

fn link_label(name: &str) -> String {
    let label: String = name
        .lines()
        .next()
        .unwrap_or("File")
        .chars()
        .filter(|c| !c.is_control() && *c != '[' && *c != ']')
        .take(200)
        .collect();
    let label = label.trim();
    if label.is_empty() {
        "File".to_owned()
    } else {
        label.to_owned()
    }
}

fn link_line(label: &str, url: &str) -> Option<String> {
    let url = https_permalink(url);
    if url.is_empty() {
        return None;
    }
    let label = link_label(label);
    Some(format!("[{label}]({url})"))
}

/// A Slack permalink safe to put in comment text. Only `https`, with no user info.
fn https_permalink(raw: &str) -> String {
    if raw.contains([' ', ')', '<', '>']) {
        return String::new();
    }
    let Ok(url) = reqwest::Url::parse(raw) else {
        return String::new();
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return String::new();
    }
    raw.to_owned()
}

/// Slack's private file host, or loopback for a test. The bot token is never sent elsewhere.
fn allowed_download(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    matches!(
        (url.scheme(), url.host_str()),
        ("https", Some("files.slack.com")) | ("http", Some("127.0.0.1") | Some("localhost"))
    )
}

/// The largest body this read will hold. A larger file stays a link.
const DOWNLOAD_CAP: usize = (50 << 20) + 1;

async fn download(token: &str, file_id: &str, url: &str) -> AppResult<Body> {
    if !allowed_download(url) {
        return Ok(Body::Skip);
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if allowed_download(attempt.url().as_str()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| {
            AppError::Unavailable("Could not reach Slack. Try again in a moment.".into())
        })?;
    let response = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|_| {
            AppError::Unavailable("Could not reach Slack. Try again in a moment.".into())
        })?;
    let status = response.status();
    if status.is_server_error() || status.as_u16() == 429 {
        tracing::warn!(file_id, %status, "slack file download refused");
        return Err(AppError::Unavailable(
            "Could not reach Slack. Try again in a moment.".into(),
        ));
    }
    if !status.is_success() {
        tracing::warn!(file_id, %status, "slack file download refused");
        return Ok(Body::Skip);
    }
    if response
        .content_length()
        .is_some_and(|size| size > DOWNLOAD_CAP as u64)
    {
        return Ok(Body::Skip);
    }
    let mut bytes = Vec::new();
    let mut response = response;
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        AppError::Unavailable("Could not reach Slack. Try again in a moment.".into())
    })? {
        if bytes.len() + chunk.len() > DOWNLOAD_CAP {
            return Ok(Body::Skip);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Body::Bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png() -> Vec<u8> {
        b"\x89PNG\r\n\x1a\nrest".to_vec()
    }

    fn image(name: &str) -> Classified {
        classify(
            "F1",
            name,
            "https://team.slack.com/files/U/F1/crop.png",
            png(),
        )
    }

    #[test]
    fn an_image_only_reply_plans_a_comment_with_media() {
        let meta = json!({
            "id": "F1",
            "name": "crop.png",
            "permalink": "https://team.slack.com/files/U/F1/crop.png",
            "url_private_download": "https://files.slack.com/files-pri/T-F1/download/crop.png"
        });
        let file = SharedFile {
            id: "F1".into(),
            name: "crop.png".into(),
        };
        let classified = classified(&file, &meta, Body::Bytes(png()));
        let ReplyPlan::Post(planned) = reply_plan("", Fetch::Read(vec![classified])) else {
            panic!("an image is a comment");
        };
        assert!(planned.text.is_empty(), "the image is the comment");
        assert_eq!(planned.media.len(), 1);
        assert_eq!(planned.media[0].file_id, "F1");
        assert_eq!(planned.media[0].media_type, "image/png");
        assert_eq!(planned.media[0].caption, "crop.png");
        assert_eq!(planned.media[0].sha256.len(), 64);
    }

    #[test]
    fn words_and_an_image_stay_together_and_other_files_stay_links() {
        let words = reply_plan("see this", Fetch::Read(vec![image("crop.png")]));
        let ReplyPlan::Post(planned) = words else {
            panic!("words and an image post");
        };
        assert_eq!(planned.text, "see this");
        assert_eq!(planned.media.len(), 1);

        let pdf = classify(
            "F2",
            "notes.pdf",
            "https://team.slack.com/files/U/F2/notes.pdf",
            b"%PDF-1.7\n".to_vec(),
        );
        let ReplyPlan::Post(planned) = reply_plan("", Fetch::Read(vec![pdf])) else {
            panic!("a pdf is still a comment");
        };
        assert!(planned.media.is_empty(), "a pdf is not media");
        assert_eq!(
            planned.text,
            "[notes.pdf](https://team.slack.com/files/U/F2/notes.pdf)"
        );

        let mut many = Vec::new();
        for n in 0..9 {
            many.push(classify(
                &format!("F{n}"),
                "crop.png",
                "https://team.slack.com/files/U/F/crop.png",
                png(),
            ));
        }
        let ReplyPlan::Post(planned) = reply_plan("", Fetch::Read(many)) else {
            panic!("extra images still post");
        };
        assert_eq!(planned.media.len(), MAX_MESSAGE_MEDIA);
        assert!(
            planned.text.contains("crop.png"),
            "the ninth image is a link"
        );
    }

    #[test]
    fn an_older_app_keeps_the_private_note_and_a_missing_scope_names_the_update() {
        assert!(matches!(
            reply_plan("", Fetch::Unreadable),
            ReplyPlan::Note(NOTE_UNREADABLE)
        ));
        let ReplyPlan::Post(planned) = reply_plan("hello", Fetch::Unreadable) else {
            panic!("words still post");
        };
        assert_eq!(planned.text, "hello");
        assert!(planned.media.is_empty());
        assert!(matches!(
            reply_plan("", Fetch::ScopeMissing),
            ReplyPlan::Note(note) if note.contains("Settings")
        ));
        assert!(matches!(
            reply_plan("", Fetch::Read(vec![])),
            ReplyPlan::Note(NOTE_EMPTY)
        ));
        assert!(scope_missing(&AppError::Unavailable(
            "Slack refused files.info (missing_scope).".into()
        )));
        assert!(!scope_missing(&AppError::Unavailable(
            "Slack refused files.info (file_not_found).".into()
        )));
    }

    #[test]
    fn a_download_url_must_be_slack_or_loopback() {
        assert!(allowed_download(
            "https://files.slack.com/files-pri/T/F/download/a.png"
        ));
        assert!(allowed_download("http://127.0.0.1:9/file"));
        assert!(!allowed_download("http://files.slack.com/a.png"));
        assert!(!allowed_download("https://files.slack.com.evil/a.png"));
        assert!(!allowed_download("https://evil.example/a.png"));
        assert!(!allowed_download("https://user:pw@files.slack.com/a.png"));
        assert!(https_permalink("javascript:alert(1)").is_empty());
    }

    #[tokio::test]
    async fn a_loopback_file_downloads_with_the_bot_token() {
        use axum::http::StatusCode;
        use axum::{Router, routing::get};
        let app = Router::new().route(
            "/file",
            get(|headers: axum::http::HeaderMap| async move {
                let allowed = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    == Some("Bearer xoxb-test");
                if !allowed {
                    return Err(StatusCode::FORBIDDEN);
                }
                Ok(png())
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let body = download("xoxb-test", "F1", &format!("http://{address}/file"))
            .await
            .unwrap();
        let Body::Bytes(bytes) = body else {
            panic!("the file bytes");
        };
        assert_eq!(bytes, png());
        let skipped = download("xoxb-test", "F1", "https://evil.example/secret")
            .await
            .unwrap();
        assert!(matches!(skipped, Body::Skip));
    }
}
