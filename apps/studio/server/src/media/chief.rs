//! Chief's native `media.create` capability: create one self-contained interactive HTML
//! prototype attached to the current Chief conversation (and optionally to a thread).
use super::{
    Access, Item, Kind, MediaType, NewMedia, Source, State, Target, TargetRef, allows, attach,
    attachments, create_with_id, finish, item, kind,
};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Maximum size of an HTML prototype created by Chief (512 KiB).
pub(crate) const CHIEF_HTML_MAX_BYTES: usize = 512 << 10;
/// Maximum size of an optional visual poster image sent with a Chief prototype (512 KiB).
pub(crate) const CHIEF_POSTER_MAX_BYTES: usize = 512 << 10;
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
    #[serde(default)]
    poster_base64: Option<String>,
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

fn deterministic_poster_id(media_id: Uuid) -> Uuid {
    Uuid::new_v5(
        &CHIEF_MEDIA_NAMESPACE,
        format!("poster:{media_id}").as_bytes(),
    )
}

/// Validates and stores an optional base64-encoded PNG/JPEG poster as an unattached
/// `Kind::Image` item tied deterministically to `media_id`. Any decode, size, sniff, or
/// storage error logs a warning and returns `None` so prototype creation falls back to
/// Studio's server-side text preview instead of failing.
async fn ensure_poster(
    state: &AppState,
    org_id: Uuid,
    project_id: Uuid,
    actor_id: Uuid,
    media_id: Uuid,
    caption: &str,
    poster_base64: Option<&str>,
) -> Option<Uuid> {
    let raw = poster_base64.map(str::trim).filter(|s| !s.is_empty())?;
    let max_b64_len = (CHIEF_POSTER_MAX_BYTES * 4) / 3 + 64;
    if raw.len() > max_b64_len {
        tracing::warn!(
            media_id = %media_id,
            b64_len = raw.len(),
            "chief prototype posterBase64 exceeded maximum size; falling back to text preview"
        );
        return None;
    }
    let poster_bytes = match STANDARD.decode(raw) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(
                media_id = %media_id,
                %error,
                "chief prototype posterBase64 failed base64 decode; falling back to text preview"
            );
            return None;
        }
    };
    if poster_bytes.is_empty() || poster_bytes.len() > CHIEF_POSTER_MAX_BYTES {
        tracing::warn!(
            media_id = %media_id,
            bytes = poster_bytes.len(),
            max_bytes = CHIEF_POSTER_MAX_BYTES,
            "chief prototype poster exceeded size bounds; falling back to text preview"
        );
        return None;
    }
    let poster_media_type = match kind::sniff(&poster_bytes) {
        Ok(mt @ (MediaType::Png | MediaType::Jpeg)) => mt,
        Ok(other) => {
            tracing::warn!(
                media_id = %media_id,
                media_type = other.as_str(),
                "chief prototype poster must be PNG or JPEG; falling back to text preview"
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                media_id = %media_id,
                error = ?error,
                "chief prototype poster failed media sniff; falling back to text preview"
            );
            return None;
        }
    };

    let poster_id = deterministic_poster_id(media_id);
    let poster_sha256 = crate::knowledge_files::digest(&poster_bytes);

    let created = create_with_id(
        state,
        poster_id,
        NewMedia {
            org: org_id,
            project: project_id,
            uploader: actor_id,
            media_type: poster_media_type.as_str().to_owned(),
            size: poster_bytes.len() as u64,
            sha256: poster_sha256.clone(),
            caption: caption.to_owned(),
            poster: None,
            targets: vec![],
        },
    )
    .await;

    let result = match created {
        Ok(_) => finish(state, poster_id, actor_id, poster_bytes)
            .await
            .map(|_| poster_id),
        Err(AppError::Conflict(_)) => match item(state, poster_id).await {
            Ok(existing)
                if existing.org == org_id
                    && existing.project == project_id
                    && existing.uploader == actor_id
                    && existing.kind == Kind::Image =>
            {
                match existing.state {
                    State::Ready => Ok(poster_id),
                    State::Uploading if existing.sha256 == poster_sha256 => {
                        finish(state, poster_id, actor_id, poster_bytes)
                            .await
                            .map(|_| poster_id)
                    }
                    _ => Err(AppError::Conflict(
                        "existing poster item is not reusable".into(),
                    )),
                }
            }
            Ok(_) => Err(AppError::Conflict(
                "existing poster item belongs to another scope".into(),
            )),
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };

    match result {
        Ok(id) => Some(id),
        Err(error) => {
            tracing::warn!(
                media_id = %media_id,
                poster_id = %poster_id,
                error = ?error,
                "chief prototype poster upload failed; falling back to text preview"
            );
            None
        }
    }
}

fn prototype_response(state: &AppState, item: &Item, targets: Vec<String>) -> Value {
    let origin = state.config.origin().trim_end_matches('/');
    let url = format!("{origin}/api/v1/media/{}", item.id);
    let preview_url = (item.preview_object.is_some() || item.poster.is_some())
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
    let project_id = context
        .project_id
        .ok_or_else(|| AppError::Invalid("Choose a project before creating a prototype.".into()))?;
    let org_id = context.organization_id;
    let actor_id = context.actor_id;

    if let Some(grant_id) = context.external_grant_id {
        let grant = agent_access::active_grant(state, grant_id, project_id).await?;
        if grant.actor_id != actor_id || grant.org_id != org_id || grant.project_id != project_id {
            return Err(AppError::Forbidden);
        }
    }

    let conv_target = TargetRef::Conversation(conversation_id);
    if !allows(
        state,
        actor_id,
        org_id,
        project_id,
        &conv_target,
        Access::Comment,
    )
    .await?
    {
        return Err(
            if allows(
                state,
                actor_id,
                org_id,
                project_id,
                &conv_target,
                Access::Read,
            )
            .await?
            {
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

    let poster_id = ensure_poster(
        state,
        org_id,
        project_id,
        actor_id,
        media_id,
        &caption,
        input.poster_base64.as_deref(),
    )
    .await;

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
            poster: poster_id,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharePrototypeInput {
    media_id: Uuid,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    ttl_days: Option<i64>,
    #[serde(default)]
    link_id: Option<Uuid>,
}

/// Native `media.share` capability for Chief (`share_prototype` tool).
///
/// Explicitly opt-in only (decision ba50ac49): mints, lists, or revokes a 1–30 day
/// unauthenticated external share link for a Chief HTML prototype when requested by the
/// prototype's creator (or revoked by an org admin).
pub(crate) async fn execute_share_native(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: SharePrototypeInput = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Provide mediaId and optional action (create, list, revoke), ttlDays (1-30, default 7), and linkId (for revoke).".into(),
        )
    })?;
    let action = input.action.as_deref().unwrap_or("create");
    match action {
        "create" => {
            let link = super::share_link::mint(
                state,
                context.actor_id,
                input.media_id,
                input.ttl_days,
                context.external_grant_id,
            )
            .await?;
            Ok(serde_json::to_value(link).map_err(anyhow::Error::from)?)
        }
        "revoke" => {
            let link_id = input.link_id.ok_or_else(|| {
                AppError::Invalid("Provide linkId to revoke an external share link.".into())
            })?;
            let link =
                super::share_link::revoke(state, context.actor_id, input.media_id, link_id).await?;
            Ok(serde_json::to_value(link).map_err(anyhow::Error::from)?)
        }
        "list" => {
            let (org_enabled, can_create, can_revoke, links) =
                super::share_link::list_for_media(state, context.actor_id, input.media_id).await?;
            Ok(json!({
                "mediaId": input.media_id,
                "orgEnabled": org_enabled,
                "canCreate": can_create,
                "canRevoke": can_revoke,
                "links": links,
            }))
        }
        _ => Err(AppError::Invalid(
            "Set action to create, list, or revoke.".into(),
        )),
    }
}
