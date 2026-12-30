//! A target's media: what the change review screen, a Releases build and (later) a thread's
//! timeline and MCP reads list.
use super::{Access, Attachment, Item, Readers, Source, TargetRef, access};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::Serialize;
use uuid::Uuid;

/// One ready item on a target, with that attachment.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Shown {
    pub(crate) media: Item,
    pub(crate) attachment: Attachment,
}

/// The ready items attached to `target` of `project`, oldest attachment first, for `actor`,
/// who must be able to read the target ([`Access::Read`]). A target they cannot read is
/// `NotFound`, so its media is never told apart from no media. A thread's items sent only
/// where they may not read are left out ([`super::withheld`]).
pub(crate) async fn on_target(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    target: &TargetRef,
) -> AppResult<Vec<Shown>> {
    if !in_org(state, org, project).await?
        || !access::allows(state, actor, org, project, target, Access::Read).await?
    {
        return Err(AppError::NotFound);
    }
    let rows = sqlx::query(&format!(
        "SELECT {} FROM media_attachments a WHERE target_kind=$1 AND target_id=$2 AND removed_at IS NULL AND EXISTS(SELECT 1 FROM media m WHERE m.id=a.media_id AND m.state='ready' AND m.org_id=$3 AND m.project_id=$4) ORDER BY attached_at,id",
        access::ATTACHMENT_COLUMNS
    ))
    .bind(target.kind())
    .bind(target.id())
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let mut attachments: Vec<Attachment> = rows.iter().map(access::attachment).collect();
    if let TargetRef::Thread(thread) = target {
        let sent: Vec<Uuid> = attachments
            .iter()
            .filter(|attachment| attachment.source == Source::Composer.as_str())
            .map(|attachment| attachment.media_id)
            .collect();
        let withheld = super::withheld(state, org, &sent, Readers::Members(&[actor])).await?;
        attachments.retain(|attachment| !withheld.contains(&(attachment.media_id, *thread)));
    }
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = attachments.iter().map(|a| a.media_id).collect();
    let items: std::collections::HashMap<Uuid, Item> = super::items(state, &ids)
        .await?
        .into_iter()
        .map(|item| (item.id, item))
        .collect();
    let mut shown = Vec::with_capacity(attachments.len());
    for attachment in attachments {
        let media = items
            .get(&attachment.media_id)
            .cloned()
            .ok_or(AppError::NotFound)?;
        shown.push(Shown { media, attachment });
    }
    Ok(shown)
}

/// Whether `actor` may add media to `target` of `project` ([`Access::Comment`]).
pub(crate) async fn can_add(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    target: &TargetRef,
) -> AppResult<bool> {
    Ok(in_org(state, org, project).await?
        && access::allows(state, actor, org, project, target, Access::Comment).await?)
}

/// Whether `project` belongs to `org`. A release build's rule (`manage_org`) does not check
/// the project itself.
async fn in_org(state: &AppState, org: Uuid, project: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(&state.pool)
    .await?)
}
