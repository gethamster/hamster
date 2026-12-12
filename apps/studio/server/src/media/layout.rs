//! Media as files on disk (accepted decision 622a0587, section 5.3).
//!
//! One layout, the same in every placement:
//!
//! ```text
//! media/
//!   index.md                     every visible item, newest first: caption, kind, where attached, path
//!   items/<mediaId>.<ext>        the image, or the video when it is at most 10 MiB
//!   items/<mediaId>.preview.jpg  the image preview, or the video's poster
//!   items/<mediaId>.json         metadata: type, size, digest, caption, uploader, every target
//!   threads/<threadId>.md        a thread's media in timeline order, with pairs
//!   changes/<changeId>.md        a change's evidence, with the head it was taken at
//!   releases/<buildId>.md        a build's evidence
//! ```
//!
//! The layout holds only items its viewers can all see now, and lists only the attachments
//! they can all see. Item files fit a byte budget ([`BUDGET`]): the newest items are placed
//! first, and older ones beyond the budget stay listed as "not placed". A preview counts at
//! its 1 MiB limit. Captions and titles are written as quoted strings, never as
//! instructions.
//!
//! - [`layout`] plans a placement from the records alone: the text files and the item
//!   files to fetch. Chief's workspace sync (`media.read`, action `layout`) uses it.
//! - [`part`] reads one item file in parts, checking live access again on every call.
//! - [`place`] reads every placed file at once, for a placement made by Studio itself (the
//!   delivery sandbox's `/sandbox/media`, build step 10).
mod render;

pub(crate) use render::{Entry, ItemFile, Layout, Part, Shown, TextFile, metadata, plan};

use super::{Attachment, Rendition, State, TargetRef, access, read};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// The bytes of item files one placement holds.
pub(crate) const BUDGET: u64 = 256 << 20;
/// At most this many of the newest items are listed; older ones are counted only.
const LISTED: usize = 2_000;
/// Raw bytes in one part: base64 and JSON keep a part under the agent's 2 MiB response limit.
pub(crate) const PART_BYTES: usize = 1_400_000;

/// Which items a placement holds.
#[derive(Clone, Debug)]
pub(crate) enum Scope {
    /// Every item attached anywhere in the project.
    Project,
    /// Items attached to any of these targets (a thread and its change, for a delivery).
    Targets(Vec<TargetRef>),
    /// One specific media item and all of its visible attachments.
    Media(Uuid),
}

/// Resolves which of `targets` every viewer in `viewers` may read in `(org, project)`,
/// batching thread, change and release checks instead of running N+1 per-target queries.
async fn visible_targets(
    state: &AppState,
    viewers: &[Uuid],
    org: Uuid,
    project: Uuid,
    targets: &BTreeMap<String, TargetRef>,
) -> AppResult<BTreeSet<String>> {
    let mut allowed = BTreeSet::new();
    if targets.is_empty() || viewers.is_empty() {
        return Ok(allowed);
    }
    let mut thread_ids = Vec::new();
    let mut change_ids = Vec::new();
    let mut release_keys = Vec::new();
    for (key, target) in targets {
        match target {
            TargetRef::Thread(id) => thread_ids.push(*id),
            TargetRef::Change(id) => change_ids.push(id.clone()),
            TargetRef::Release(_) => release_keys.push(key.clone()),
            TargetRef::Conversation(_) => {}
        }
    }
    if !thread_ids.is_empty() {
        let mut candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM resources WHERE id=ANY($1) AND kind='thread' AND org_id=$2 AND project_id=$3",
        )
        .bind(&thread_ids)
        .bind(org)
        .bind(project)
        .fetch_all(&state.pool)
        .await?;
        for viewer in viewers {
            if candidates.is_empty() {
                break;
            }
            let mut next = Vec::with_capacity(candidates.len());
            for chunk in candidates.chunks(500) {
                let mut visible = state
                    .authz
                    .filter_visible(*viewer, org, chunk.to_vec(), "read")
                    .await?;
                next.append(&mut visible);
            }
            candidates = next;
        }
        for id in candidates {
            allowed.insert(format!("thread:{id}"));
        }
    }
    if !change_ids.is_empty() {
        let mut remaining = change_ids;
        for viewer in viewers {
            if remaining.is_empty() {
                break;
            }
            let visible =
                crate::source::changes::readable_batch(state, *viewer, org, project, &remaining)
                    .await?;
            remaining.retain(|id| visible.contains(id));
        }
        for id in remaining {
            allowed.insert(format!("change:{id}"));
        }
    }
    if !release_keys.is_empty() {
        let mut all_manage = true;
        for viewer in viewers {
            if !state
                .authz
                .permissions(*viewer, org, org, &["manage_org"])
                .await?
                .allows("manage_org")
            {
                all_manage = false;
                break;
            }
        }
        if all_manage {
            allowed.extend(release_keys);
        }
    }
    Ok(allowed)
}

/// The items every one of `viewers` can see in `project`, newest first, each with the
/// attachments they can all see, and how many older items were left out of the listing.
pub(crate) async fn entries(
    state: &AppState,
    viewers: &[Uuid],
    org: Uuid,
    project: Uuid,
    scope: &Scope,
) -> AppResult<(Vec<Entry>, usize)> {
    // A placement for some targets reads only the items attached to one of them, each
    // with all its attachments: checking access on every target in the project took a
    // delivery sandbox's boot several seconds even when its thread had no media.
    let rows = match scope {
        Scope::Media(media_id) => {
            sqlx::query(
                "SELECT a.id,a.media_id,a.target_kind,a.target_id,a.side,a.pair,a.source,a.head_sha,a.attached_by,a.attached_at FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE m.org_id=$1 AND m.project_id=$2 AND m.state='ready' AND a.removed_at IS NULL AND a.target_kind<>'conversation' AND a.media_id=$3 ORDER BY a.attached_at,a.id",
            )
            .bind(org)
            .bind(project)
            .bind(media_id)
            .fetch_all(&state.pool)
            .await?
        }
        Scope::Project | Scope::Targets(_) => {
            let (kinds, ids): (Vec<String>, Vec<String>) = match scope {
                Scope::Targets(targets) => targets
                    .iter()
                    .map(|target| (target.kind().to_owned(), target.id()))
                    .unzip(),
                Scope::Project | Scope::Media(_) => (Vec::new(), Vec::new()),
            };
            sqlx::query(
                "SELECT a.id,a.media_id,a.target_kind,a.target_id,a.side,a.pair,a.source,a.head_sha,a.attached_by,a.attached_at FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE m.org_id=$1 AND m.project_id=$2 AND m.state='ready' AND a.removed_at IS NULL AND a.target_kind<>'conversation' AND (NOT $3 OR a.media_id IN (SELECT t.media_id FROM media_attachments t JOIN unnest($4::text[],$5::text[]) AS s(kind,id) ON t.target_kind=s.kind AND t.target_id=s.id WHERE t.removed_at IS NULL)) ORDER BY a.attached_at,a.id",
            )
            .bind(org)
            .bind(project)
            .bind(matches!(scope, Scope::Targets(_)))
            .bind(&kinds)
            .bind(&ids)
            .fetch_all(&state.pool)
            .await?
        }
    };
    let mut parsed_targets: BTreeMap<String, TargetRef> = BTreeMap::new();
    for row in &rows {
        let kind: String = row.get("target_kind");
        let id: String = row.get("target_id");
        let target = format!("{kind}:{id}");
        if !parsed_targets.contains_key(&target)
            && let Ok(parsed) = TargetRef::parse(&target)
        {
            parsed_targets.insert(target, parsed);
        }
    }
    let allowed = visible_targets(state, viewers, org, project, &parsed_targets).await?;
    let mut by_item: BTreeMap<Uuid, Vec<Attachment>> = BTreeMap::new();
    let mut in_scope: BTreeSet<Uuid> = BTreeSet::new();
    for row in &rows {
        let kind: String = row.get("target_kind");
        let id: String = row.get("target_id");
        let target = format!("{kind}:{id}");
        if !allowed.contains(&target) {
            continue;
        }
        let Some(parsed) = parsed_targets.get(&target) else {
            continue;
        };
        let media: Uuid = row.get("media_id");
        if match scope {
            Scope::Project => true,
            Scope::Targets(targets) => targets.contains(parsed),
            Scope::Media(id) => media == *id,
        } {
            in_scope.insert(media);
        }
        by_item.entry(media).or_default().push(Attachment {
            id: row.get("id"),
            media_id: media,
            target,
            side: row.get("side"),
            pair: row.get("pair"),
            source: row.get("source"),
            head_sha: row.get("head_sha"),
            attached_by: row.get("attached_by"),
            attached_at: row.get("attached_at"),
        });
    }
    let ids: Vec<Uuid> = in_scope.into_iter().collect();
    let mut items = super::items(state, &ids).await?;
    items.retain(|item| item.state == State::Ready);
    items.sort_by(|a, b| {
        (b.ready_at.unwrap_or(b.created_at), b.id).cmp(&(a.ready_at.unwrap_or(a.created_at), a.id))
    });
    let unlisted = items.len().saturating_sub(LISTED);
    items.truncate(LISTED);
    let titles = titles(state, by_item.values().flatten()).await?;
    let names = uploader_names(state, &items).await?;
    let posters = ready_posters(state, &items).await?;
    let entries = items
        .into_iter()
        .map(|item| Entry {
            uploader_name: names.get(&item.uploader).cloned().unwrap_or_default(),
            poster_ready: item.poster.is_some_and(|poster| posters.contains(&poster)),
            shown: by_item
                .remove(&item.id)
                .unwrap_or_default()
                .into_iter()
                .map(|attachment| Shown {
                    title: titles.get(&attachment.target).cloned(),
                    attachment,
                })
                .collect(),
            item,
        })
        .collect();
    Ok((entries, unlisted))
}

/// Thread titles, and an Our Git change's own title (else its thread's title and branch).
async fn titles(
    state: &AppState,
    attachments: impl Iterator<Item = &Attachment>,
) -> AppResult<BTreeMap<String, String>> {
    let mut threads = BTreeSet::new();
    let mut submissions = BTreeSet::new();
    for attachment in attachments {
        if let Some(id) = attachment.target.strip_prefix("thread:") {
            threads.extend(id.parse::<Uuid>().ok());
        } else if let Some(id) = attachment.target.strip_prefix("change:submission:") {
            submissions.extend(id.parse::<Uuid>().ok());
        }
    }
    let mut out = BTreeMap::new();
    let threads: Vec<Uuid> = threads.into_iter().collect();
    if !threads.is_empty() {
        for (id, title) in sqlx::query_as::<_, (Uuid, Option<String>)>(
            "SELECT r.id,COALESCE(w.title,r.data->>'title') FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id WHERE r.id=ANY($1) AND r.kind='thread'",
        )
        .bind(&threads)
        .fetch_all(&state.pool)
        .await?
        {
            if let Some(title) = title {
                out.insert(format!("thread:{id}"), title);
            }
        }
    }
    let submissions: Vec<Uuid> = submissions.into_iter().collect();
    if !submissions.is_empty() {
        type Row = (
            Uuid,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let query = format!(
            "SELECT s.id,COALESCE(w.title,r.data->>'title'),s.source_branch,{} FROM source_submissions s JOIN resources r ON r.id=s.thread_id LEFT JOIN workspace_threads w ON w.id=s.thread_id WHERE s.id=ANY($1)",
            crate::source::change_title::PARTS
        );
        for (id, title, branch, subject, from, delivered) in sqlx::query_as::<_, Row>(&query)
            .bind(&submissions)
            .fetch_all(&state.pool)
            .await?
        {
            let own = crate::source::change_title::own_title(
                subject.as_deref(),
                from.as_deref(),
                delivered.as_deref(),
            );
            if let Some(own) = own {
                out.insert(format!("change:submission:{id}"), own);
                continue;
            }
            let title = match (title, branch) {
                (Some(title), Some(branch)) => format!("{title} ({branch})"),
                (Some(title), None) => title,
                (None, Some(branch)) => branch,
                (None, None) => continue,
            };
            out.insert(format!("change:submission:{id}"), title);
        }
    }
    Ok(out)
}

async fn uploader_names(
    state: &AppState,
    items: &[super::Item],
) -> AppResult<BTreeMap<Uuid, String>> {
    if items.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<Uuid> = items.iter().map(|item| item.uploader).collect();
    Ok(
        sqlx::query_as::<_, (Uuid, String)>("SELECT id,name FROM users WHERE id=ANY($1)")
            .bind(&ids)
            .fetch_all(&state.pool)
            .await?
            .into_iter()
            .collect(),
    )
}

async fn ready_posters(state: &AppState, items: &[super::Item]) -> AppResult<BTreeSet<Uuid>> {
    let ids: Vec<Uuid> = items.iter().filter_map(|item| item.poster).collect();
    if ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok(sqlx::query_scalar(
        "SELECT id FROM media WHERE id=ANY($1) AND state='ready' AND preview_object IS NOT NULL",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect())
}

/// Plans a placement for `viewers` from the records alone.
pub(crate) async fn layout(
    state: &AppState,
    viewers: &[Uuid],
    org: Uuid,
    project: Uuid,
    scope: &Scope,
    budget: u64,
) -> AppResult<Layout> {
    let (entries, unlisted) = entries(state, viewers, org, project, scope).await?;
    Ok(plan(&entries, unlisted, budget))
}

/// Whether every viewer may see `media` now; `NotFound` otherwise.
async fn visible(state: &AppState, viewers: &[Uuid], media: Uuid) -> AppResult<super::Item> {
    let (first, rest) = viewers.split_first().ok_or(AppError::NotFound)?;
    let item = read::readable(state, *first, media).await?;
    for viewer in rest {
        if !access::can_read(state, *viewer, &item).await? {
            return Err(AppError::NotFound);
        }
    }
    Ok(item)
}

/// One part of an item file, from `offset`, after checking that every viewer may still
/// see the item. `next` is the offset of the following part, absent at the end.
pub(crate) async fn part(
    state: &AppState,
    viewers: &[Uuid],
    media: Uuid,
    rendition: Part,
    offset: usize,
) -> AppResult<Value> {
    let item = visible(state, viewers, media).await?;
    let served = read::bytes(
        state,
        &item,
        match rendition {
            Part::Original => Rendition::Original,
            Part::Preview => Rendition::Preview,
        },
    )
    .await?;
    let size = served.bytes.len();
    if offset > size {
        return Err(AppError::Invalid(
            "The offset is past the end of the file. Start again from 0.".into(),
        ));
    }
    let end = size.min(offset + PART_BYTES);
    Ok(json!({
        "mediaId": media,
        "rendition": rendition,
        "mediaType": served.media_type,
        "size": size,
        "offset": offset,
        "data": base64::engine::general_purpose::STANDARD.encode(&served.bytes[offset..end]),
        "next": (end < size).then_some(end),
    }))
}

/// A whole placement with every placed file's bytes, as (path, bytes) under `media/`.
/// Studio places it itself, so live access is checked once here, item by item.
pub(crate) async fn place(
    state: &AppState,
    viewers: &[Uuid],
    org: Uuid,
    project: Uuid,
    scope: &Scope,
    budget: u64,
) -> AppResult<Vec<(String, Vec<u8>)>> {
    let planned = layout(state, viewers, org, project, scope, budget).await?;
    let mut out: Vec<(String, Vec<u8>)> = planned
        .files
        .into_iter()
        .map(|file| (file.path, file.content.into_bytes()))
        .collect();
    for file in planned.items {
        let item = match visible(state, viewers, file.media_id).await {
            Ok(item) => item,
            Err(AppError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let rendition = match file.rendition {
            Part::Original => Rendition::Original,
            Part::Preview => Rendition::Preview,
        };
        match read::bytes(state, &item, rendition).await {
            Ok(served) => out.push((file.path, served.bytes)),
            Err(AppError::NotFound) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(out)
}

/// The viewers of a Chief conversation: its actor and every member of its audience, after
/// checking that the connection is live and each of them can still read the project.
async fn viewers(
    state: &AppState,
    context: &ExecutionContext,
    project: Uuid,
) -> AppResult<Vec<Uuid>> {
    if let Some(id) = context.external_grant_id {
        let grant = agent_access::active_grant(state, id, project).await?;
        if grant.actor_id != context.actor_id
            || grant.project_id != project
            || grant.org_id != context.organization_id
        {
            return Err(AppError::Forbidden);
        }
    }
    let mut viewers = vec![context.actor_id];
    for member in &context.audience {
        if !viewers.contains(member) {
            viewers.push(*member);
        }
    }
    for viewer in &viewers {
        state
            .authz
            .check(*viewer, context.organization_id, project, "read")
            .await?;
    }
    Ok(viewers)
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum Request {
    /// The whole layout for this conversation, from the records.
    Layout {},
    /// One part of one item file.
    #[serde(rename_all = "camelCase")]
    Part {
        media_id: Uuid,
        rendition: Part,
        #[serde(default)]
        offset: usize,
    },
    /// One item's metadata, when it is still visible.
    #[serde(rename_all = "camelCase")]
    Item { media_id: Uuid },
}

/// The `media.read` capability of a Chief conversation: the layout of its project's media,
/// an item file in parts, or one item's metadata, each for media every viewer can see now.
pub(crate) async fn execute_native(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let project = context.project_id.ok_or_else(|| {
        AppError::Invalid("This conversation has no project, so it has no media.".into())
    })?;
    let request: Request = serde_json::from_value(args).map_err(|_| {
        AppError::Invalid(
            "Ask for action layout, part (mediaId, rendition original or preview, offset) or item (mediaId).".into(),
        )
    })?;
    let viewers = viewers(state, context, project).await?;
    let org = context.organization_id;
    match request {
        Request::Layout {} => Ok(serde_json::to_value(
            layout(state, &viewers, org, project, &Scope::Project, BUDGET).await?,
        )
        .map_err(anyhow::Error::from)?),
        Request::Part {
            media_id,
            rendition,
            offset,
        } => part(state, &viewers, media_id, rendition, offset).await,
        Request::Item { media_id } => {
            visible(state, &viewers, media_id).await?;
            let (entries, _) =
                entries(state, &viewers, org, project, &Scope::Media(media_id)).await?;
            let entry = entries
                .iter()
                .find(|entry| entry.item.id == media_id)
                .ok_or(AppError::NotFound)?;
            Ok(metadata(entry, None))
        }
    }
}
