//! Thread screenshots: the before and after PNGs a Delivery thread takes of its app.
//!
//! The thread's agent sends one PNG with `team.screenshot` (`thread_screenshot`).
//! Studio stores the bytes in knowledge object storage and keeps one
//! `thread.screenshot` audit event per sandbox generation and label, like
//! `thread.start_image`, and lists them on the thread. A member
//! who can read the thread fetches `/api/v1/threads/{id}/screenshots/{screenshot}`, and
//! an assistant reading a delivered thread gets the newest pair as one image (`collage`).
use super::*;
use crate::{
    auth::CurrentUser,
    knowledge_files::{Storage, storage::ObjectRef},
};
use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::Engine;

const ACTION: &str = "thread.screenshot";
/// One PNG; its base64 request stays inside the 2 MiB body and relay limits.
pub(crate) const MAX_BYTES: usize = 1024 * 1024;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const LABELS: [&str; 2] = ["before", "after"];

mod collage;
mod pull_request;
pub(super) use pull_request::publish;

/// The Studio path that serves one screenshot.
pub(crate) fn path(thread: Uuid, id: Uuid) -> String {
    format!("/api/v1/threads/{thread}/screenshots/{id}")
}

/// Validated `team.screenshot` arguments.
struct Shot<'a> {
    label: &'a str,
    operation: &'a str,
    png: Vec<u8>,
}

fn arguments(args: &Value) -> AppResult<Shot<'_>> {
    let label = args["label"]
        .as_str()
        .filter(|label| LABELS.contains(label))
        .ok_or_else(|| AppError::Invalid("Label the screenshot before or after.".into()))?;
    let operation = text(args, "operationId", 128)?;
    let png = args["data"]
        .as_str()
        .filter(|data| data.len() <= MAX_BYTES.div_ceil(3) * 4)
        .and_then(|data| base64::engine::general_purpose::STANDARD.decode(data).ok())
        .filter(|png| png.len() <= MAX_BYTES)
        .ok_or_else(|| AppError::Invalid("Send a PNG of at most 1 MiB.".into()))?;
    if !png.starts_with(PNG) {
        return Err(AppError::Invalid("Send a PNG image.".into()));
    }
    Ok(Shot {
        label,
        operation,
        png,
    })
}

/// The generation's recorded screenshot for `label`, if any.
async fn recorded<'e>(
    db: impl sqlx::PgExecutor<'e>,
    binding: &minion::Binding,
    label: &str,
) -> AppResult<Option<(Value, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND data->>'label'=$5 ORDER BY id LIMIT 1",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(binding.generation)
    .bind(label)
    .fetch_optional(db)
    .await?)
}

/// A retry gets the stored screenshot; another operation for the same label is refused.
fn replay(
    found: (Value, chrono::DateTime<chrono::Utc>),
    operation: &str,
    label: &str,
) -> AppResult<(Value, chrono::DateTime<chrono::Utc>)> {
    if found.0["operationId"] != operation {
        return Err(AppError::Conflict(format!(
            "This sandbox already sent its {label} screenshot."
        )));
    }
    Ok(found)
}

/// `team.screenshot`: stores the current generation's before or after PNG.
pub(super) async fn save(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let Shot {
        label,
        operation,
        png,
    } = arguments(args)?;
    if let Some(found) = recorded(&state.pool, binding, label).await? {
        let (data, at) = replay(found, operation, label)?;
        return Ok(json!({"screenshot": item(binding.thread, data, at)}));
    }
    // The upload runs outside the thread lock. Its key names the generation and
    // label, so a racing retry leaves only a non-current version of the same key,
    // never a new key; the record pins the exact version it stored.
    let size = png.len();
    let object = Storage::configured()?
        .put(
            &format!(
                "threads/{}/screenshots/{}-{label}",
                binding.thread, binding.generation
            ),
            png,
        )
        .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            binding.thread,
            "execute",
        )
        .await?;
    sqlx::query("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(binding.thread)
        .fetch_one(&mut *tx)
        .await?;
    let (data, at) = match recorded(&mut *tx, binding, label).await? {
        Some(found) => replay(found, operation, label)?,
        None => {
            let data = json!({"id":Uuid::new_v4(),"label":label,"operationId":operation,
                "size":size,"sha256":object.sha256(),
                "sandboxId":binding.sandbox_name,"generation":binding.generation,
                "object":object});
            let at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4) RETURNING created_at",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(&data)
            .fetch_one(&mut *tx)
            .await?;
            (data, at)
        }
    };
    tx.commit().await?;
    Ok(json!({"screenshot": item(binding.thread, data, at)}))
}

/// What the thread shows: never the storage reference.
fn item(thread: Uuid, mut data: Value, at: chrono::DateTime<chrono::Utc>) -> Value {
    if let Some(fields) = data.as_object_mut() {
        fields.remove("object");
    }
    let id = data["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    data["at"] = json!(at);
    data["path"] = json!(id.map(|id| path(thread, id)));
    data
}

/// The thread's screenshots, oldest first.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(data, at)| item(thread, data, at))
        .collect())
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/threads/{id}/screenshots/{screenshot}",
        get(download),
    )
}

/// The stored PNG, for a member who can read the thread. Anyone else gets 404.
pub(super) async fn download(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((thread, screenshot)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let org = crate::workspace::resource_org(&state, thread).await?;
    state
        .authz
        .check(user.user_id, org, thread, "read")
        .await
        .map_err(|_| AppError::NotFound)?;
    let data: Value = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data->>'id'=$4",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .bind(screenshot.to_string())
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let object: ObjectRef =
        serde_json::from_value(data["object"].clone()).map_err(anyhow::Error::from)?;
    let bytes = Storage::configured()?.read(&object).await?;
    // Studio's API boundary adds `nosniff` and `no-store` to every /api/ response.
    let mut response = bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    Ok(response)
}

/// The newest sandbox generation's screenshots that can be read, before first, as
/// (label, PNG). A screenshot that can't be read is left out.
async fn newest(
    state: &AppState,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<(&'static str, Vec<u8>)>> {
    let shots: Vec<Value> = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data->>'generation'=(SELECT data->>'generation' FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY (data->>'generation')::bigint DESC LIMIT 1)",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    if shots.is_empty() {
        return Ok(Vec::new());
    }
    let storage = Storage::configured()?;
    let mut images = Vec::new();
    for label in LABELS {
        if let Some(shot) = shots.iter().find(|shot| shot["label"] == label) {
            let object: ObjectRef =
                serde_json::from_value(shot["object"].clone()).map_err(anyhow::Error::from)?;
            match storage.read(&object).await {
                Ok(png) => images.push((label, png)),
                Err(error) => {
                    tracing::warn!(%thread, label, ?error, "A thread screenshot can't be read")
                }
            }
        }
    }
    Ok(images)
}

/// The newest sandbox generation's screenshots as one Before | After JPEG, for a member who
/// can read the thread; None when it took none, none of them can be read and decoded, or they
/// are too busy to fit a tool result. Anyone else gets 404.
pub(crate) async fn collage(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Option<Vec<u8>>> {
    state
        .authz
        .check(actor, org, thread, "read")
        .await
        .map_err(|_| AppError::NotFound)?;
    let images: Vec<(&str, Vec<u8>)> = newest(state, org, thread)
        .await?
        .into_iter()
        .map(|(label, png)| (if label == "before" { "Before" } else { "After" }, png))
        .collect();
    if images.is_empty() {
        return Ok(None);
    }
    Ok(
        tokio::task::spawn_blocking(move || collage::stitch(&images))
            .await
            .map_err(anyhow::Error::from)?
            .map_err(anyhow::Error::from)?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(label: &str, png: &[u8]) -> Value {
        json!({"operationId":"shot-1","label":label,
            "data":base64::engine::general_purpose::STANDARD.encode(png)})
    }

    #[test]
    fn only_a_labelled_png_up_to_one_mebibyte_is_accepted() {
        let mut png = PNG.to_vec();
        png.resize(MAX_BYTES, 0);
        let args = shot("after", &png);
        let largest = arguments(&args).unwrap();
        assert_eq!(
            (largest.label, largest.operation, largest.png.len()),
            ("after", "shot-1", MAX_BYTES)
        );
        png.push(0);
        let with = |key: &str, value: &str| {
            let mut args = shot("before", PNG);
            args[key] = json!(value);
            args
        };
        for bad in [
            shot("after", &png),
            shot("during", PNG),
            shot("before", b"GIF89a"),
            shot("before", b""),
            with("data", "not base64"),
            with("operationId", ""),
            json!({"label":"before","data":""}),
        ] {
            assert!(arguments(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_thread_never_sees_the_storage_reference() {
        let thread = Uuid::new_v4();
        let id = Uuid::new_v4();
        let shown = item(
            thread,
            json!({"id":id,"label":"before","object":{"key":"threads/x"}}),
            chrono::Utc::now(),
        );
        assert!(shown.get("object").is_none());
        assert_eq!(shown["path"], path(thread, id));
    }
}
