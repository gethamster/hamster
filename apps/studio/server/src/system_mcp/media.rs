//! `media`: images, short videos and HTML pages on threads, changes and releases (accepted
//! decisions 622a0587, section 4.1, and 8ca7f39e), under the member's own access in the
//! grant's project.
//!
//! - `create media?key=` records an item and returns a one-time upload link on the Studio
//!   origin, or takes one small image or HTML page inline as a `data:` URL and returns it
//!   ready. The
//!   item's id derives from the key, so a retry finds the same item: still uploading, it gets a
//!   fresh link; uploaded, it is returned as it is.
//! - `read media/<mediaId>` returns the item and where it shows.
//! - `create media/<mediaId>/attachments?key=&target=` attaches it to another target, and
//!   `update media/<mediaId>/attachments/<attachmentId>/removal` detaches it.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    media::{self, Item, State, Target, TargetRef},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const CREATE: &str = "media.create";
pub const GET: &str = "media.get";
pub const ATTACH: &str = "media.attach";
pub const DETACH: &str = "media.detach";
pub const OPERATIONS: [&str; 4] = [CREATE, GET, ATTACH, DETACH];

pub async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let member = crate::member_state(state).await?;
    let text = |name: &str| args[name].as_str().map(str::trim).filter(|v| !v.is_empty());
    let id = |name: &str| {
        text(name)
            .and_then(|value| value.parse::<Uuid>().ok())
            .ok_or(AppError::NotFound)
    };
    match operation {
        CREATE => create(&member, grant, args).await,
        GET => {
            let item = visible(&member, grant, id("mediaId")?).await?;
            let attachments = media::attachments(&member, item.id).await?;
            let mut result = json!({ "media": item, "attachments": attachments });
            if item.kind == media::Kind::Html && item.state == State::Ready {
                result["page"] = page_text(&member, grant, item.id).await;
            }
            Ok(result)
        }
        ATTACH => {
            let item = visible(&member, grant, id("mediaId")?).await?;
            let target = target(text("target").unwrap_or_default(), args)?;
            let made = media::attach(&member, grant.actor_id, item.id, target).await?;
            Ok(json!({ "mediaId": item.id, "attachments": made }))
        }
        DETACH => {
            let item = visible_or_deleted(&member, grant, id("mediaId")?).await?;
            let attachment = id("attachmentId")?;
            if media::attachment_media(&member, attachment).await? != item.id {
                return Err(AppError::NotFound);
            }
            let detached = media::detach(&member, grant.actor_id, attachment).await?;
            Ok(serde_json::to_value(detached).map_err(anyhow::Error::from)?)
        }
        _ => Err(AppError::NotFound),
    }
}

/// The most characters of an HTML page a read returns as text, so the result stays within a
/// chat client's tool result.
const PAGE_CHARACTERS: usize = 100_000;

/// An HTML item's page as text for agents (decision 8ca7f39e): its source, or a note to open
/// its `url` when it is longer than [`PAGE_CHARACTERS`]. Null when it cannot be read now.
async fn page_text(state: &AppState, grant: &Grant, media: Uuid) -> Value {
    let read = media::read(state, grant.actor_id, media, media::Rendition::Original).await;
    let bytes = match read {
        Ok(served) => served.bytes,
        Err(error) => {
            tracing::debug!(%media, ?error, "A kind html item can't be read as text");
            return Value::Null;
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    if text.chars().count() > PAGE_CHARACTERS {
        return json!({"omitted": "This is too long to show here. Open it from its url in a thread or change read."});
    }
    json!({"html": text})
}

/// The item, in the grant's project, when the member may see it: its uploader while it is
/// not deleted, or a reader of one of its targets once it is ready.
async fn visible(state: &AppState, grant: &Grant, media: Uuid) -> AppResult<Item> {
    let item = media::item(state, media).await?;
    if item.project != grant.project_id || item.state == State::Deleted {
        return Err(AppError::NotFound);
    }
    if item.uploader == grant.actor_id {
        return Ok(item);
    }
    media::readable(state, grant.actor_id, media).await
}

/// [`visible`], or a deleted item of the grant's project: removing an attachment again
/// after the item lost its last one answers the same.
async fn visible_or_deleted(state: &AppState, grant: &Grant, media: Uuid) -> AppResult<Item> {
    let item = media::item(state, media).await?;
    if item.project != grant.project_id {
        return Err(AppError::NotFound);
    }
    if item.state == State::Deleted {
        return Ok(item);
    }
    visible(state, grant, media).await
}

/// One attachment to make from `target` and the call's `side` and `pair`.
fn target(target: &str, args: &Value) -> AppResult<Target> {
    let mut made = Target::new(TargetRef::parse(target.trim())?, media::Source::Upload);
    if let Some(side) = args["side"].as_str() {
        made.side = Some(media::Side::parse(side)?);
    }
    made.pair = args["pair"].as_str().map(str::to_owned);
    Ok(made)
}

/// The body of `create media`: the caption on its first line and, for the inline fallback,
/// one `data:` URL on a line of its own.
struct Body {
    caption: String,
    inline: Option<String>,
}

fn body(text: &str) -> Body {
    let mut caption = None;
    let mut inline = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with("data:") && inline.is_none() {
            inline = Some(line.to_owned());
        } else if caption.is_none() {
            caption = Some(line.to_owned());
        }
    }
    Body {
        caption: caption.unwrap_or_default(),
        inline,
    }
}

fn declare_upload_file(args: &Value) -> AppResult<(String, u64, String)> {
    let declared = |name: &str| {
        args[name]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    match (declared("type"), args["size"].as_u64(), declared("sha256")) {
        (Some(media_type), Some(size), Some(sha256)) => Ok((media_type, size, sha256)),
        (media_type, size, sha256) => {
            let mut missing = Vec::with_capacity(3);
            if media_type.is_none() {
                missing.push("type");
            }
            if size.is_none() {
                missing.push("size");
            }
            if sha256.is_none() {
                missing.push("sha256");
            }
            let noun = if missing.len() == 1 {
                "parameter"
            } else {
                "parameters"
            };
            Err(AppError::Invalid(format!(
                "Missing required query {noun} for uploadUrl: {}. Pass type=<mime>&size=<bytes>&sha256=<64-hex> in the path, or send one image, or one chart, table or prototype as .html, of at most 1 MiB as a data URL in the body.",
                missing.join(", "),
            )))
        }
    }
}

async fn create(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Value> {
    let key = args["operationId"].as_str().unwrap_or_default();
    let id = super::tools::change_operation(CREATE, grant, key);
    let body = body(args["body"].as_str().unwrap_or_default());
    let inline = body
        .inline
        .as_deref()
        .map(media::inline_image)
        .transpose()?;
    let declared = |name: &str| args[name].as_str().map(str::trim).map(str::to_owned);
    let (media_type, size, sha256) = match &inline {
        Some((media_type, bytes)) => (
            declared("type").unwrap_or_else(|| media_type.clone()),
            args["size"].as_u64().unwrap_or(bytes.len() as u64),
            declared("sha256").unwrap_or_else(|| crate::knowledge_files::digest(bytes)),
        ),
        None => declare_upload_file(args)?,
    };
    let mut targets = Vec::new();
    for named in args["targets"].as_array().into_iter().flatten() {
        targets.push(target(named.as_str().unwrap_or_default(), args)?);
    }
    if targets.is_empty() && (args["side"].is_string() || args["pair"].is_string()) {
        return Err(AppError::Invalid(
            "A side or pair applies to a target. Add target=thread:<threadId>, or leave side and pair out.".into(),
        ));
    }
    let poster = match declared("poster") {
        Some(poster) => Some(
            poster
                .parse::<Uuid>()
                .map_err(|_| AppError::Invalid("Name the poster by its media id.".into()))?,
        ),
        None => None,
    };
    let new = media::NewMedia {
        org: grant.org_id,
        project: grant.project_id,
        uploader: grant.actor_id,
        media_type,
        size,
        sha256,
        caption: body.caption,
        poster,
        targets,
    };
    let item = match media::create_with_id(state, id, new.clone()).await {
        Ok(item) => item,
        // A retry with the same key: the item this key made.
        Err(AppError::Conflict(_)) => replayed(state, grant, id, &new).await?,
        Err(error) => return Err(error),
    };
    let item = match (inline, item.state) {
        (Some((_, bytes)), State::Uploading) => {
            media::finish(state, item.id, grant.actor_id, bytes).await?
        }
        _ => item,
    };
    created(state, item).await
}

/// The item an earlier call with the same key made, when this call declares the same file.
async fn replayed(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    new: &media::NewMedia,
) -> AppResult<Item> {
    let item = media::item(state, id).await?;
    let same = item.uploader == grant.actor_id
        && item.project == grant.project_id
        && item.media_type.as_str() == new.media_type
        && u64::try_from(item.size).ok() == Some(new.size)
        && item.sha256.eq_ignore_ascii_case(new.sha256.trim())
        && item.caption == new.caption.trim();
    if !same {
        return Err(AppError::Conflict(
            "This key was already used for another media item. Use a new key.".into(),
        ));
    }
    match item.state {
        State::Deleted => Err(AppError::Conflict(
            "The item this key made was removed. Use a new key to add it again.".into(),
        )),
        State::Uploading if item.created_at + chrono::Duration::hours(1) <= chrono::Utc::now() => {
            Err(AppError::Conflict(
                "The item this key made was not uploaded within an hour. Use a new key to add it again.".into(),
            ))
        }
        _ => Ok(item),
    }
}

/// Actionable hint returned when an HTML item is created without a poster image.
const HTML_POSTER_HINT: &str = "HTML attachments show only as a link in Slack without a poster image. Upload a screenshot first and pass poster=<imageMediaId> at creation time.";

/// The item, where it shows and, while it waits for its file, a fresh upload link.
async fn created(state: &AppState, item: Item) -> AppResult<Value> {
    let attachments = media::attachments(state, item.id).await?;
    let link = if item.state == State::Uploading {
        Some(media::link(&item)?)
    } else {
        None
    };
    Ok(created_response(
        state.config.origin(),
        item,
        attachments,
        link,
    ))
}

fn created_response(
    origin: &str,
    item: Item,
    attachments: Vec<media::Attachment>,
    link: Option<media::Link>,
) -> Value {
    let needs_poster_hint = item.kind == media::Kind::Html && item.poster.is_none();
    let mut result = json!({ "media": item, "attachments": attachments });
    if let Some(link) = link {
        let url = format!("{}{}", origin.trim_end_matches('/'), link.path);
        result["uploadUrl"] = json!(url);
        result["expiresAt"] = json!(link.expires_at);
        result["uploadWith"] = json!(format!("curl --fail --upload-file <file> '{url}'"));
    }
    if needs_poster_hint {
        result["hint"] = json!(HTML_POSTER_HINT);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_item(kind: media::Kind, media_type: media::MediaType, poster: Option<Uuid>) -> Item {
        Item {
            id: Uuid::nil(),
            org: Uuid::nil(),
            project: Uuid::nil(),
            uploader: Uuid::nil(),
            kind,
            media_type,
            size: 128,
            sha256: "0".repeat(64),
            width: None,
            height: None,
            caption: "Chart".into(),
            poster,
            state: State::Uploading,
            created_at: chrono::Utc::now(),
            ready_at: None,
            object: None,
            preview_object: None,
        }
    }

    #[test]
    fn the_body_holds_the_caption_and_an_optional_data_url() {
        let plain = body("  Login page after the fix \n");
        assert_eq!(plain.caption, "Login page after the fix");
        assert!(plain.inline.is_none());
        let inline = body("Login page\n\ndata:image/png;base64,AAAA\nignored");
        assert_eq!(inline.caption, "Login page");
        assert_eq!(inline.inline.as_deref(), Some("data:image/png;base64,AAAA"));
        assert_eq!(body("data:image/png;base64,AAAA").caption, "");
    }

    #[test]
    fn html_create_without_poster_includes_hint() {
        let item = test_item(media::Kind::Html, media::MediaType::Html, None);
        let result = created_response("https://foundry.tryhamster.dev", item, Vec::new(), None);
        let hint = result["hint"]
            .as_str()
            .expect("HTML without poster should emit hint");
        assert!(hint.contains("Slack"), "hint should mention Slack: {hint}");
        assert!(
            hint.contains("poster=<imageMediaId>"),
            "hint should name poster=<imageMediaId>: {hint}"
        );
    }

    #[test]
    fn html_create_with_poster_omits_hint() {
        let item = test_item(
            media::Kind::Html,
            media::MediaType::Html,
            Some(Uuid::new_v4()),
        );
        let result = created_response("https://foundry.tryhamster.dev", item, Vec::new(), None);
        assert!(
            result.get("hint").is_none(),
            "HTML with poster should omit hint: {result}"
        );
    }

    #[test]
    fn png_create_without_poster_omits_hint() {
        let item = test_item(media::Kind::Image, media::MediaType::Png, None);
        let result = created_response("https://foundry.tryhamster.dev", item, Vec::new(), None);
        assert!(
            result.get("hint").is_none(),
            "PNG image should omit hint: {result}"
        );
    }

    #[test]
    fn declare_upload_file_names_all_missing_params() {
        let err = declare_upload_file(&json!({})).expect_err("all 3 params missing");
        let AppError::Invalid(message) = err else {
            panic!("expected AppError::Invalid, got {err:?}");
        };
        assert!(
            message.starts_with(
                "Missing required query parameters for uploadUrl: type, size, sha256."
            ),
            "unexpected message: {message}"
        );
        assert!(
            message.contains("type=<mime>&size=<bytes>&sha256=<64-hex>"),
            "missing query format: {message}"
        );
        assert!(
            message.contains("data URL in the body"),
            "missing inline data URL note: {message}"
        );
    }

    #[test]
    fn declare_upload_file_names_single_missing_param_singular() {
        let err = declare_upload_file(&json!({"type": "image/png", "size": 128}))
            .expect_err("sha256 missing");
        let AppError::Invalid(message) = err else {
            panic!("expected AppError::Invalid, got {err:?}");
        };
        assert!(
            message.starts_with("Missing required query parameter for uploadUrl: sha256."),
            "unexpected message: {message}"
        );
        assert!(
            !message.contains("Missing required query parameters"),
            "expected singular parameter: {message}"
        );
    }

    #[test]
    fn ontology_media_marks_type_size_sha256_required_without_brackets() {
        let super::super::tools::Resolved::Section(media_section) = super::super::tools::route(
            super::super::tools::Verb::Read,
            &json!({"path": "ontology/media"}),
        )
        .expect("read ontology/media should resolve") else {
            panic!("expected Resolved::Section for ontology/media");
        };
        assert!(
            media_section.contains("`media?key=<key>&type=<media type>&size=<bytes>&sha256=<hex>["),
            "create media path should not wrap type/size/sha256 in optional brackets: {media_section}"
        );
        assert!(
            !media_section.contains("[&type=<media type>&size=<bytes>&sha256=<hex>]"),
            "create media path must not wrap type/size/sha256 in optional brackets: {media_section}"
        );
        assert!(
            !media_section.contains("The type is read from the"),
            "misleading type sentence should be removed: {media_section}"
        );
        assert!(
            media_section.contains("verifies them against the uploaded bytes"),
            "ontology should explain byte verification: {media_section}"
        );
    }
}
