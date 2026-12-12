//! Chief's native `media.create` capability: create one self-contained interactive HTML
//! prototype attached to the current Chief conversation (and optionally to a thread).
use super::{
    Access, Item, MediaType, NewMedia, Source, State, Target, TargetRef, allows, attach,
    attachments, create_with_id, finish, item, kind,
};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Maximum size of an HTML prototype created by Chief (512 KiB).
pub(crate) const CHIEF_HTML_MAX_BYTES: usize = 512 << 10;
/// Maximum live prototypes attached to one Chief conversation.
pub(crate) const CONVERSATION_ITEMS: i64 = 20;

/// Fixed UUID v5 namespace for deterministic Chief prototype IDs.
const CHIEF_MEDIA_NAMESPACE: Uuid = Uuid::from_bytes([
    0x6d, 0x65, 0x64, 0x69, 0x61, 0x2d, 0x63, 0x68, 0x69, 0x65, 0x66, 0x2d, 0x70, 0x72, 0x6f, 0x74,
]);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreatePrototypeInput {
    caption: String,
    html: String,
    #[serde(default)]
    thread_id: Option<Uuid>,
    #[serde(default)]
    operation_id: Option<String>,
}

fn deterministic_media_id(
    conversation_id: Uuid,
    operation_id: Option<&str>,
    sha256: &str,
    caption: &str,
) -> Uuid {
    let key = match operation_id {
        Some(op) => format!("op:{conversation_id}:{op}"),
        None => format!("content:{conversation_id}:{sha256}:{caption}"),
    };
    Uuid::new_v5(&CHIEF_MEDIA_NAMESPACE, key.as_bytes())
}

fn prototype_response(state: &AppState, item: &Item, targets: Vec<String>) -> Value {
    let origin = state.config.origin().trim_end_matches('/');
    let url = format!("{origin}/api/v1/media/{}", item.id);
    let preview_url = item
        .preview_object
        .is_some()
        .then(|| format!("{origin}/api/v1/media/{}/preview", item.id));
    json!({
        "mediaId": item.id,
        "kind": item.kind.as_str(),
        "mediaType": item.media_type.as_str(),
        "caption": item.caption,
        "size": item.size,
        "url": url,
        "previewUrl": preview_url,
        "targets": targets,
    })
}

/// Native `media.create` capability for Chief (`create_prototype` tool).
///
/// Creates one self-contained HTML prototype attached to `context.conversation_id` (and
/// optionally to `threadId`), renders its JPEG preview automatically via `media::store::finish`,
/// and returns lightweight metadata without echoing the HTML back.
pub(crate) async fn execute_native(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: CreatePrototypeInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide caption (1-200 chars), html (a single UTF-8 HTML document starting with <!doctype html> or <html>, at most 512 KiB), and optional threadId and operationId.".into(),
        )
    })?;
    let conversation_id = context.conversation_id.ok_or(AppError::Forbidden)?;
    let project_id = context.project_id.ok_or_else(|| {
        AppError::Invalid("Choose a project before creating a prototype.".into())
    })?;
    let org_id = context.organization_id;
    let actor_id = context.actor_id;

    if let Some(grant_id) = context.external_grant_id {
        let grant = agent_access::active_grant(state, grant_id, project_id).await?;
        if grant.actor_id != actor_id || grant.org_id != org_id || grant.project_id != project_id {
            return Err(AppError::Forbidden);
        }
    }

    let conv_target = TargetRef::Conversation(conversation_id);
    if !allows(state, actor_id, org_id, project_id, &conv_target, Access::Comment).await? {
        return Err(
            if allows(state, actor_id, org_id, project_id, &conv_target, Access::Read).await? {
                AppError::Forbidden
            } else {
                AppError::NotFound
            },
        );
    }

    let caption = kind::caption(&input.caption)?.to_owned();
    let bytes = input.html.into_bytes();
    if bytes.is_empty() {
        return Err(AppError::Invalid(
            "The prototype HTML is empty. Provide a complete HTML document starting with <!doctype html>.".into(),
        ));
    }
    if bytes.len() > CHIEF_HTML_MAX_BYTES {
        return Err(AppError::Invalid(format!(
            "A prototype can be at most {} KiB ({} bytes). Keep it compact and self-contained.",
            CHIEF_HTML_MAX_BYTES >> 10,
            CHIEF_HTML_MAX_BYTES
        )));
    }
    let sniffed = kind::sniff(&bytes)?;
    if sniffed != MediaType::Html {
        return Err(AppError::Invalid(
            "Provide one UTF-8 HTML document starting with <!doctype html> or <html>.".into(),
        ));
    }

    let operation_id = match input.operation_id {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                if trimmed.len() > 200 || trimmed.chars().any(char::is_control) {
                    return Err(AppError::Invalid(
                        "operationId must be a single line of at most 200 characters.".into(),
                    ));
                }
                Some(trimmed.to_owned())
            }
        }
        None => None,
    };

    let sha256 = crate::knowledge_files::digest(&bytes);
    let media_id =
        deterministic_media_id(conversation_id, operation_id.as_deref(), &sha256, &caption);

    let mut targets = vec![Target::new(conv_target, Source::Chief)];
    if let Some(thread_id) = input.thread_id {
        targets.push(Target::new(TargetRef::Thread(thread_id), Source::Chief));
    }

    let created = create_with_id(
        state,
        media_id,
        NewMedia {
            org: org_id,
            project: project_id,
            uploader: actor_id,
            media_type: MediaType::Html.as_str().to_owned(),
            size: bytes.len() as u64,
            sha256: sha256.clone(),
            caption,
            poster: None,
            targets,
        },
    )
    .await;

    let ready = match created {
        Ok(_) => finish(state, media_id, actor_id, bytes).await?,
        Err(AppError::Conflict(_)) => {
            let existing = item(state, media_id).await?;
            if existing.org != org_id
                || existing.project != project_id
                || existing.uploader != actor_id
            {
                return Err(AppError::Conflict(
                    "This prototype identifier is already used by another item.".into(),
                ));
            }
            if existing.sha256 != sha256 {
                return Err(AppError::Conflict(
                    "This operationId was already used for a different prototype. Use a new operationId.".into(),
                ));
            }
            match existing.state {
                State::Uploading => {
                    let finished = finish(state, media_id, actor_id, bytes).await?;
                    if let Some(thread_id) = input.thread_id {
                        attach(
                            state,
                            actor_id,
                            media_id,
                            Target::new(TargetRef::Thread(thread_id), Source::Chief),
                        )
                        .await?;
                    }
                    finished
                }
                State::Ready => {
                    if let Some(thread_id) = input.thread_id {
                        attach(
                            state,
                            actor_id,
                            media_id,
                            Target::new(TargetRef::Thread(thread_id), Source::Chief),
                        )
                        .await?;
                    }
                    existing
                }
                State::Deleted => {
                    return Err(AppError::Conflict(
                        "This prototype was deleted. Use a new operationId to create another."
                            .into(),
                    ));
                }
            }
        }
        Err(error) => return Err(error),
    };

    let live_targets: Vec<String> = attachments(state, ready.id)
        .await?
        .into_iter()
        .map(|att| att.target)
        .collect();
    Ok(prototype_response(state, &ready, live_targets))
}
