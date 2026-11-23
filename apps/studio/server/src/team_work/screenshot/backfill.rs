//! Moving walkthrough items recorded before media into media.
//!
//! Before media, each item was a `thread.screenshot` audit event that pinned its stored PNG.
//! Each pass finds the threads with such events added since the last pass (every event on the
//! first pass of a process) and keeps each thread's current item at every place as a media
//! item attached to the thread: the same id, time, caption, side and stored version. An event
//! a retake replaced stays as it is. A moved item is never moved again, so every Studio may
//! run this, and a Studio of an earlier release that records an item while releases are mixed
//! is moved on the next pass.
use super::{ACTION, items, pair, placed};
use crate::{AppState, error::AppResult, knowledge_files::storage::ObjectRef, media};
use serde::Serialize;
use std::collections::HashMap;
use uuid::Uuid;

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Backfilled {
    /// Items now in media.
    pub(crate) moved: u64,
    /// Items that could not move. A later process start tries them again.
    pub(crate) failed: u64,
    /// The newest audit event this pass looked at: the next pass starts after it.
    #[serde(skip)]
    pub(crate) through: i64,
}

/// Moves the walkthrough items of threads with a `thread.screenshot` event after event
/// `after`. A thread whose items all moved already costs three reads.
pub(crate) async fn backfill(state: &AppState, after: i64) -> AppResult<Backfilled> {
    let through: i64 = sqlx::query_scalar(
        "SELECT COALESCE(max(id),$2) FROM audit_events WHERE action=$1 AND id>$2",
    )
    .bind(ACTION)
    .bind(after)
    .fetch_one(&state.pool)
    .await?;
    let mut done = Backfilled {
        through,
        ..Backfilled::default()
    };
    if through == after {
        return Ok(done);
    }
    let threads: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT e.org_id,e.resource_id FROM audit_events e WHERE e.action=$1 AND e.id>$2 AND e.id<=$3 AND e.resource_id IS NOT NULL AND e.data ? 'object'",
    )
    .bind(ACTION)
    .bind(after)
    .bind(through)
    .fetch_all(&state.pool)
    .await?;
    for (org, thread) in threads {
        let (moved, failed) = thread_items(state, org, thread).await?;
        done.moved += moved;
        done.failed += failed;
    }
    Ok(done)
}

/// Moves one thread's current items; returns how many moved and how many failed.
async fn thread_items(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<(u64, u64)> {
    // The member whose delivery took the walkthrough, else whoever started the thread.
    let owner: Option<(Option<Uuid>, Uuid)> = sqlx::query_as(
        "SELECT r.project_id,u.id FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id JOIN users u ON u.id=COALESCE(w.actor_id,r.creator_id) WHERE r.id=$1 AND r.org_id=$2 AND r.kind='thread'",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let Some((Some(project), uploader)) = owner else {
        tracing::warn!(%thread, "A thread's walkthrough has no project or member to move into media");
        return Ok((0, 0));
    };
    let current = items::newest_per_place(items::events(state, org, thread).await?);
    let ids: Vec<Uuid> = current.iter().map(|event| event.id).collect();
    let moved = items::moved(state, &ids).await?;
    let (mut done, mut failed) = (0, 0);
    // Each place's side, so an After pairs only with a Before just before it.
    let sides: HashMap<(i64, i64), String> = current
        .iter()
        .filter_map(|event| {
            let data = &event.data;
            Some((
                (data["generation"].as_i64()?, data["index"].as_i64()?),
                data["side"].as_str()?.to_owned(),
            ))
        })
        .collect();
    for event in current
        .into_iter()
        .filter(|event| !moved.contains(&event.id))
    {
        let previous = event.data["generation"]
            .as_i64()
            .zip(event.data["index"].as_i64())
            .and_then(|(generation, index)| sides.get(&(generation, index - 1)))
            .map(String::as_str);
        match one(state, org, project, uploader, thread, &event, previous).await {
            Ok(true) => done += 1,
            Ok(false) => {}
            Err(error) => {
                failed += 1;
                tracing::warn!(%thread, item = %event.id, %error, "A walkthrough item could not move into media");
            }
        }
    }
    Ok((done, failed))
}

async fn one(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    uploader: Uuid,
    thread: Uuid,
    event: &items::Event,
    previous: Option<&str>,
) -> AppResult<bool> {
    let data = &event.data;
    let object: ObjectRef =
        serde_json::from_value(data["object"].clone()).map_err(anyhow::Error::from)?;
    let (Some(generation), Some(index)) = (data["generation"].as_i64(), data["index"].as_u64())
    else {
        return Err(anyhow::anyhow!("the item has no generation or index").into());
    };
    let side = data["side"].as_str().map(media::Side::parse).transpose()?;
    media::import(
        state,
        media::Imported {
            id: event.id,
            org,
            project,
            uploader,
            caption: data["caption"].as_str().unwrap_or_default().to_owned(),
            object,
            target: placed(
                media::TargetRef::Thread(thread),
                (generation, index),
                side,
                pair(generation, index, side, previous),
            ),
            at: event.at,
        },
    )
    .await
}
