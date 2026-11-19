//! Files members attach to thread messages, and to a new thread's opening message.
//!
//! A file is uploaded when it is attached: to a thread, or, on the new-thread page, to an
//! organization before the thread exists. It stays readable only by its uploader until the
//! `message` command or thread creation links it to a message. The agent receives a
//! message's files on that turn (images and PDFs as Eve file parts, text inlined), and a
//! thread's opening files with the first message its conversation delivers.
//!
//! Every Studio-to-agent request lands on an adam host that caps bodies at 2 MiB, so a
//! message's files total at most [`MAX_MESSAGE_BYTES`]; the browser downsizes images first.
use super::*;
use crate::knowledge_files::{Storage, storage::ObjectRef};
use axum::{
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sqlx::PgConnection;

/// All files of one message, combined (and so the largest single file).
pub(crate) const MAX_MESSAGE_BYTES: usize = 1 << 20;
pub(crate) const MAX_FILES: usize = 8;
/// Inlined text the agent sees per file and per agent message, as v1 does; the stored
/// file keeps every byte.
const MAX_TEXT_CHARS_PER_FILE: usize = 10_000;
pub(crate) const MAX_TEXT_CHARS_PER_MESSAGE: usize = 40_000;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/attachments",
            post(upload).layer(DefaultBodyLimit::max(MAX_MESSAGE_BYTES)),
        )
        .route("/api/v1/attachments/{id}", get(download))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    name: String,
    thread_id: Option<Uuid>,
    org_id: Option<Uuid>,
    project_id: Option<Uuid>,
}

/// Stores one file's bytes (the raw request body) for its uploader.
async fn upload(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(target): Query<Target>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let name = valid_name(&target.name)?;
    let declared = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let media_type = classify(&body, declared, name)?;
    let (org, thread) = match (target.thread_id, target.org_id, target.project_id) {
        (Some(thread), None, None) => {
            let org: Uuid =
                sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='thread'")
                    .bind(thread)
                    .fetch_optional(&state.pool)
                    .await?
                    .ok_or(AppError::NotFound)?;
            state
                .authz
                .check(user.user_id, org, thread, "comment")
                .await?;
            (org, Some(thread))
        }
        // The new-thread page: the same permission that will create the thread.
        (None, Some(org), project) => {
            state
                .authz
                .check(user.user_id, org, project.unwrap_or(org), "create")
                .await?;
            (org, None)
        }
        _ => {
            return Err(AppError::Invalid(
                "Choose the thread or organization for this file.".into(),
            ));
        }
    };
    let id = Uuid::new_v4();
    let object = Storage::configured()?
        .put(&format!("attachments/{org}/{id}"), body.to_vec())
        .await
        .map_err(|error| match error {
            AppError::Unavailable(_) => {
                AppError::Unavailable("The upload failed. Try again.".into())
            }
            other => other,
        })?;
    sqlx::query("INSERT INTO workspace_attachments(id,org_id,thread_id,uploader_id,name,media_type,size,object) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(id).bind(org).bind(thread).bind(user.user_id).bind(name).bind(media_type)
        .bind(body.len() as i64).bind(serde_json::to_value(&object).map_err(anyhow::Error::from)?)
        .execute(&state.pool).await?;
    Ok(Json(
        json!({"id":id,"name":name,"mediaType":media_type,"size":body.len()}),
    ))
}

/// Serves a file to its uploader, or, once sent, to anyone who can read its thread.
async fn download(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let row = sqlx::query("SELECT a.org_id,a.thread_id,a.uploader_id,a.message_id,a.name,a.media_type,a.object,m.context_id FROM workspace_attachments a LEFT JOIN workspace_messages m ON m.id=a.message_id WHERE a.id=$1")
        .bind(id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    match row.get::<Option<Uuid>, _>("message_id") {
        Some(_) => {
            let org: Uuid = row.get("org_id");
            let thread: Uuid = row
                .get::<Option<Uuid>, _>("thread_id")
                .ok_or(AppError::NotFound)?;
            state.authz.check(user.user_id, org, thread, "read").await?;
            // A message in an artifact or discussion is only for people who can read it.
            if let Some(context) = row.get::<Option<Uuid>, _>("context_id") {
                state
                    .authz
                    .check(user.user_id, org, context, "read")
                    .await?;
            }
        }
        None if row.get::<Uuid, _>("uploader_id") == user.user_id => {}
        None => return Err(AppError::NotFound),
    }
    let object: ObjectRef =
        serde_json::from_value(row.get("object")).map_err(anyhow::Error::from)?;
    let bytes = Storage::configured()?.read(&object).await?;
    let media_type: String = row.get("media_type");
    let name: String = row.get("name");
    // Only raster images render from this origin; everything else downloads.
    let disposition = if media_type.starts_with("image/") {
        "inline".to_owned()
    } else {
        format!("attachment; filename*=UTF-8''{}", encode_filename(&name))
    };
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&media_type).map_err(anyhow::Error::from)?,
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(anyhow::Error::from)?,
    );
    Ok(response)
}

/// RFC 5987 `attr-char` percent-encoding for `filename*`.
fn encode_filename(name: &str) -> String {
    name.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

pub(crate) fn valid_name(name: &str) -> AppResult<&str> {
    let name = name.trim();
    if name.is_empty() || name.len() > 255 {
        return Err(AppError::Invalid(
            "Rename the file to 1–255 characters.".into(),
        ));
    }
    if name
        .chars()
        .any(|c| c.is_control() || r#"/\<>:"|?*"#.contains(c))
    {
        return Err(AppError::Invalid(
            r#"Rename the file without / \ < > : " | ? * or control characters."#.into(),
        ));
    }
    Ok(name)
}

/// The stored media type, decided from the bytes; the declared type or extension only
/// picks a text subtype.
pub(crate) fn classify(bytes: &[u8], declared: &str, name: &str) -> AppResult<&'static str> {
    if bytes.is_empty() {
        return Err(AppError::Invalid(format!("{name} is empty.")));
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Ok("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    if bytes.starts_with(b"%PDF-") {
        return Ok("application/pdf");
    }
    // Text is UTF-8 without binary control bytes (tab, newline, carriage return and form
    // feed are text), which is how archives and other binaries are told apart.
    let binary = |byte: &u8| byte.is_ascii_control() && !b"\t\n\r\x0c".contains(byte);
    if !bytes.iter().any(binary) && std::str::from_utf8(bytes).is_ok() {
        let declared = declared
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let extension = name
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase());
        return Ok(match (declared.as_str(), extension.as_deref()) {
            ("text/markdown" | "text/x-markdown", _) | (_, Some("md" | "markdown")) => {
                "text/markdown"
            }
            ("text/csv" | "application/csv", _) | (_, Some("csv")) => "text/csv",
            ("application/json" | "text/json", _) | (_, Some("json")) => "application/json",
            _ => "text/plain",
        });
    }
    Err(AppError::Invalid(format!(
        "{name} isn't a supported file. Attach an image (PNG, JPEG, GIF or WebP), a PDF, or a text file."
    )))
}

/// Distinct ids, at most [`MAX_FILES`].
pub(crate) fn check_ids(ids: &[Uuid]) -> AppResult<()> {
    let distinct: std::collections::HashSet<_> = ids.iter().collect();
    if ids.len() > MAX_FILES || distinct.len() != ids.len() {
        return Err(AppError::Invalid(format!(
            "Attach up to {MAX_FILES} different files per message."
        )));
    }
    Ok(())
}

/// The optional `attachmentIds` of a command payload.
pub(crate) fn payload_ids(payload: &Value) -> AppResult<Vec<Uuid>> {
    let ids = match payload.get("attachmentIds") {
        None => vec![],
        Some(value) => serde_json::from_value::<Vec<Uuid>>(value.clone()).map_err(|_| {
            AppError::Invalid(
                "Some attachments cannot be sent. Remove them and attach the files again.".into(),
            )
        })?,
    };
    check_ids(&ids)?;
    Ok(ids)
}

/// Links the uploader's unsent files to `message` in the transaction that stores it.
/// Replays relink the same rows, so linking is idempotent. A `root` message also carries
/// the thread's undelivered opening files, which count toward the same budget.
pub(crate) async fn link(
    conn: &mut PgConnection,
    org: Uuid,
    thread: Uuid,
    actor: Uuid,
    message: Uuid,
    ids: &[Uuid],
    root: bool,
) -> AppResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let linked = sqlx::query("UPDATE workspace_attachments SET thread_id=$2,message_id=$4 WHERE id=ANY($5) AND org_id=$1 AND uploader_id=$3 AND (thread_id IS NULL OR thread_id=$2) AND (message_id IS NULL OR message_id=$4)")
        .bind(org).bind(thread).bind(actor).bind(message).bind(ids)
        .execute(&mut *conn).await?.rows_affected();
    if linked != ids.len() as u64 {
        return Err(AppError::Invalid(
            "An attached file is missing or was already sent. Remove it and attach it again."
                .into(),
        ));
    }
    let sent: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(size),0)::bigint FROM workspace_attachments WHERE thread_id=$1 AND message_id=$2",
    )
    .bind(thread)
    .bind(message)
    .fetch_one(&mut *conn)
    .await?;
    let opening = if root {
        opening_ids(&mut *conn, org, thread).await?
    } else {
        vec![]
    };
    let opening_bytes: i64 = if opening.is_empty() {
        0
    } else {
        sqlx::query_scalar("SELECT COALESCE(SUM(size),0)::bigint FROM workspace_attachments WHERE id=ANY($1) AND message_id<>$2")
            .bind(&opening).bind(message).fetch_one(&mut *conn).await?
    };
    if sent as usize > MAX_MESSAGE_BYTES {
        return Err(AppError::Invalid(
            "Files can total 1 MB per message. Remove a file and try again.".into(),
        ));
    }
    if (sent + opening_bytes) as usize > MAX_MESSAGE_BYTES {
        return Err(AppError::Invalid("This thread's opening files go to the agent with this message, and files can total 1 MB per message. Send this message without files, then attach them to the next one.".into()));
    }
    Ok(())
}

/// The thread's opening-message files while its conversation has delivered no message yet.
/// Thread creation starts no agent turn, so they ride with the first one.
pub(crate) async fn opening_ids(
    conn: &mut PgConnection,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Uuid>> {
    let Some((opening, _)) = super::opening_message(&mut *conn, org, thread).await? else {
        return Ok(vec![]);
    };
    Ok(sqlx::query_scalar("SELECT a.id FROM workspace_attachments a WHERE a.thread_id=$1 AND a.message_id=$2 AND NOT EXISTS(SELECT 1 FROM agent_conversations ac JOIN backend_operations b ON b.resource_id=ac.id AND b.action='agent_message' AND b.state='complete' WHERE ac.thread_id=$1 AND NOT ac.isolated) ORDER BY a.created_at,a.id")
        .bind(thread).bind(opening).fetch_all(&mut *conn).await?)
}

/// Sent files of `thread`, as projected onto their messages.
pub(crate) async fn by_message(
    state: &AppState,
    thread: Uuid,
) -> AppResult<std::collections::HashMap<Uuid, Vec<Value>>> {
    let rows = sqlx::query("SELECT id,message_id,name,media_type,size FROM workspace_attachments WHERE thread_id=$1 AND message_id IS NOT NULL ORDER BY created_at,id")
        .bind(thread).fetch_all(&state.pool).await?;
    let mut files = std::collections::HashMap::<Uuid, Vec<Value>>::new();
    for row in rows {
        files.entry(row.get("message_id")).or_default().push(json!({"id":row.get::<Uuid,_>("id"),"name":row.get::<String,_>("name"),"mediaType":row.get::<String,_>("media_type"),"size":row.get::<i64,_>("size")}));
    }
    Ok(files)
}

/// Eve message parts for sent files of `thread`, in upload order. `text_budget` is the
/// inlined text still allowed in this agent message, shared by every group of its files.
pub(crate) async fn agent_parts(
    state: &AppState,
    thread: Uuid,
    ids: &[Uuid],
    text_budget: &mut usize,
) -> AppResult<Vec<Value>> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let rows = sqlx::query("SELECT name,media_type,object FROM workspace_attachments WHERE thread_id=$1 AND id=ANY($2) AND message_id IS NOT NULL ORDER BY created_at,id")
        .bind(thread).bind(ids).fetch_all(&state.pool).await?;
    let storage = Storage::configured()?;
    let mut parts = Vec::with_capacity(rows.len());
    for row in rows {
        let object: ObjectRef =
            serde_json::from_value(row.get("object")).map_err(anyhow::Error::from)?;
        let bytes = storage.read(&object).await?;
        parts.push(agent_part(
            row.get("name"),
            row.get("media_type"),
            &bytes,
            text_budget,
        ));
    }
    Ok(parts)
}

/// Images and PDFs go as Eve `file` parts (adam inlines them for the model; `image` parts are
/// refused). Text is inlined, because text staged in the sandbox reaches the model only as a
/// path, and the Delivery agent has no file tools.
pub(crate) fn agent_part(name: &str, media_type: &str, bytes: &[u8], budget: &mut usize) -> Value {
    if media_type.starts_with("image/") || media_type == "application/pdf" {
        return json!({"type":"file","mediaType":media_type,"filename":name,"data":STANDARD.encode(bytes)});
    }
    let text = String::from_utf8_lossy(bytes);
    let limit = MAX_TEXT_CHARS_PER_FILE.min(*budget);
    let total = text.chars().count();
    let shown: String = text.chars().take(limit).collect();
    *budget -= total.min(limit);
    let mut block = format!("[file: {name}]\n{shown}");
    if total > limit {
        block.push_str(&format!(
            "\n[truncated: showing the first {limit} of {total} characters]"
        ));
    }
    block.push_str("\n[/file]");
    json!({"type":"text","text":block})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_trusts_bytes_not_the_declared_type() {
        assert_eq!(
            classify(b"\x89PNG\r\n\x1a\nrest", "text/plain", "a.txt").unwrap(),
            "image/png"
        );
        assert_eq!(
            classify(&[0xFF, 0xD8, 0xFF, 0xE0], "", "a").unwrap(),
            "image/jpeg"
        );
        assert_eq!(classify(b"GIF89a....", "", "a").unwrap(), "image/gif");
        assert_eq!(
            classify(b"RIFF\0\0\0\0WEBPVP8 ", "", "a").unwrap(),
            "image/webp"
        );
        assert_eq!(classify(b"%PDF-1.7\n", "", "a").unwrap(), "application/pdf");
        assert_eq!(
            classify(b"hello", "image/png", "a.png").unwrap(),
            "text/plain"
        );
        assert_eq!(classify(b"# Hi", "", "notes.md").unwrap(), "text/markdown");
        assert_eq!(classify(b"a,b", "text/csv", "x").unwrap(), "text/csv");
        assert_eq!(classify(b"{}", "", "x.JSON").unwrap(), "application/json");
        // SVG is text here: it never renders from Studio's origin.
        assert_eq!(
            classify(
                b"<svg xmlns='http://www.w3.org/2000/svg'/>",
                "image/svg+xml",
                "a.svg"
            )
            .unwrap(),
            "text/plain"
        );
        assert!(classify(b"", "", "a").is_err());
        assert!(classify(b"a\0b", "text/plain", "a").is_err());
        assert!(classify(&[0xC3, 0x28], "", "a").is_err());
        assert!(classify(b"PK\x03\x04", "application/zip", "a.zip").is_err());
    }

    #[test]
    fn names_are_plain_and_bounded() {
        assert_eq!(valid_name("  Report 1.pdf ").unwrap(), "Report 1.pdf");
        for name in [
            "",
            "   ",
            "a/b",
            "a\\b",
            "a:b",
            "a\nb",
            "a?b",
            &"x".repeat(256),
        ] {
            assert!(valid_name(name).is_err(), "{name:?}");
        }
        assert_eq!(encode_filename("a b é.pdf"), "a%20b%20%C3%A9.pdf");
    }

    #[test]
    fn ids_are_distinct_and_bounded() {
        let id = Uuid::new_v4();
        assert!(payload_ids(&json!({"text":"hi"})).unwrap().is_empty());
        assert_eq!(
            payload_ids(&json!({"attachmentIds":[id]})).unwrap(),
            vec![id]
        );
        assert!(payload_ids(&json!({"attachmentIds":[id,id]})).is_err());
        assert!(payload_ids(&json!({"attachmentIds":["nope"]})).is_err());
        let nine: Vec<_> = (0..9).map(|_| Uuid::new_v4()).collect();
        assert!(check_ids(&nine).is_err());
    }

    #[test]
    fn binary_files_are_file_parts_and_text_is_inlined_within_budget() {
        let mut budget = MAX_TEXT_CHARS_PER_MESSAGE;
        let image = agent_part("a.png", "image/png", b"\x89PNG", &mut budget);
        assert_eq!(image["type"], "file");
        assert_eq!(
            STANDARD.decode(image["data"].as_str().unwrap()).unwrap(),
            b"\x89PNG"
        );
        let pdf = agent_part("a.pdf", "application/pdf", b"%PDF-", &mut budget);
        assert_eq!(pdf["mediaType"], "application/pdf");
        let short = agent_part("n.md", "text/markdown", b"kestrel", &mut budget);
        assert_eq!(short["text"], "[file: n.md]\nkestrel\n[/file]");
        let long = "x".repeat(MAX_TEXT_CHARS_PER_FILE + 5);
        let cut = agent_part("l.txt", "text/plain", long.as_bytes(), &mut budget);
        assert!(
            cut["text"]
                .as_str()
                .unwrap()
                .contains("[truncated: showing the first 10000 of 10005 characters]")
        );
        assert_eq!(
            budget,
            MAX_TEXT_CHARS_PER_MESSAGE - 7 - MAX_TEXT_CHARS_PER_FILE
        );
    }

    /// The largest message Studio can build fits the agent host's 2 MiB body cap.
    #[test]
    fn the_largest_agent_request_fits_the_runtime_body_cap() {
        let mut budget = MAX_TEXT_CHARS_PER_MESSAGE;
        let control = "\u{1}".repeat(MAX_TEXT_CHARS_PER_FILE);
        let mut files: Vec<Value> = (0..4)
            .map(|n| {
                agent_part(
                    &format!("t{n}.txt"),
                    "text/plain",
                    control.as_bytes(),
                    &mut budget,
                )
            })
            .collect();
        let binary = vec![0xFFu8; MAX_MESSAGE_BYTES / 4];
        files.extend(
            (0..4).map(|n| agent_part(&format!("i{n}.png"), "image/png", &binary, &mut budget)),
        );
        let text = "\u{1}".repeat(32_000);
        let body = crate::integrations::conversations::message_body(&text, &files);
        let context = json!([
            "c".repeat(2_000),
            "\u{1}".repeat(4_000),
            "\u{1}".repeat(12_000)
        ]);
        let request = json!({"message":body,"clientContext":context,"deliveryId":"x"});
        assert!(serde_json::to_vec(&request).unwrap().len() < 2 * 1024 * 1024);
    }
}
