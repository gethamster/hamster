//! The sweeper: deletes items nobody attached, then the stored files of deleted items.
use crate::{
    AppState,
    error::AppResult,
    knowledge_files::{Storage, storage::ObjectRef},
};
use serde::Serialize;
use sqlx::Row;
use std::time::Duration;
use uuid::Uuid;

/// How often the sweeper runs. A deleted item's files are gone well within the 24 hours
/// the retention rule allows.
const INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Items handled per pass and step; a backlog drains over the following passes.
const BATCH: i64 = 200;

/// Item `m` is past its time, and no living item still shows it as its poster.
const DUE: &str = "m.expires_at<now() AND m.state<>'deleted' AND NOT EXISTS(SELECT 1 FROM media p WHERE p.poster_id=m.id AND p.state<>'deleted')";

/// What one pass did.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Swept {
    /// Items deleted because their upload never finished or nothing attached them.
    pub(crate) expired: u64,
    /// Deleted items whose stored files were deleted.
    pub(crate) purged: u64,
    /// Member-scoped link records deleted a day after they expired.
    pub(crate) links: u64,
}

/// Runs [`sweep`] every [`INTERVAL`] for as long as Studio serves, after moving the delivery
/// walkthrough items recorded before media into media (`screenshot::backfill`: every one on
/// the first pass, then those added since). Any Studio may run it: each step is safe to run
/// twice.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut backfilled = 0;
    loop {
        interval.tick().await;
        match crate::team_work::screenshot::backfill(&state, backfilled).await {
            Ok(done) => {
                backfilled = done.through;
                if done.moved > 0 || done.failed > 0 {
                    tracing::info!(
                        moved = done.moved,
                        failed = done.failed,
                        "Walkthrough items moved into media"
                    );
                }
            }
            Err(error) => tracing::warn!(%error, "Moving walkthrough items into media pending"),
        }
        match sweep(&state).await {
            Ok(swept) if swept != Swept::default() => {
                tracing::info!(
                    expired = swept.expired,
                    purged = swept.purged,
                    links = swept.links,
                    "Media sweep"
                );
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "Media sweep pending"),
        }
    }
}

/// One pass. First, items past `expires_at` become `deleted` and lose any attachment
/// (an unfinished upload after 1 hour, a finished but unattached item after 24 hours). A
/// video's poster or an HTML page's picture stays while that item lives, attached or not;
/// it goes on the first pass after the item is deleted.
/// Then every stored version of deleted items (and any parts a delivery sandbox sent) is
/// deleted and the item marked swept; the record stays as a tombstone. Last, link records a day past their expiry are deleted.
pub(crate) async fn sweep(state: &AppState) -> AppResult<Swept> {
    let mut tx = state.pool.begin().await?;
    // The organizations before the items, as every other writer: `changed` below needs them
    // too, and would wait for them with the items held. What is due is read again once they
    // are locked, since an item may have been attached meanwhile.
    let due: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT m.id FROM media m WHERE {DUE} ORDER BY m.expires_at LIMIT $1"
    ))
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    super::access::lock_organization(&mut tx, &due).await?;
    let expired: Vec<Uuid> = sqlx::query_scalar(&format!(
        "UPDATE media SET state='deleted',deleted_at=now(),expires_at=NULL WHERE id IN (SELECT m.id FROM media m WHERE m.id=ANY($1) AND {DUE} FOR UPDATE OF m SKIP LOCKED) RETURNING id"
    ))
    .bind(&due)
    .fetch_all(&mut *tx)
    .await?;
    if !expired.is_empty() {
        super::layout::changed(&mut tx, &expired).await?;
        // An unfinished upload's attachments go with it, removed in its uploader's name.
        sqlx::query("UPDATE media_attachments a SET removed_at=now(),removed_by=m.uploader_id FROM media m WHERE m.id=a.media_id AND a.media_id=ANY($1) AND a.removed_at IS NULL")
            .bind(&expired)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    let unswept = sqlx::query(
        "SELECT id,org_id,object,preview_object FROM media WHERE state='deleted' AND swept_at IS NULL ORDER BY deleted_at LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    let mut purged = 0;
    if !unswept.is_empty() {
        let storage = Storage::configured()?;
        for row in unswept {
            let id: Uuid = row.get("id");
            let mut complete = true;
            for column in ["object", "preview_object"] {
                let Some(value) = row.get::<Option<serde_json::Value>, _>(column) else {
                    continue;
                };
                if let Err(error) = purge(state, &storage, row.get("org_id"), id, value).await {
                    tracing::warn!(media = %id, %error, "A deleted media file is not deleted yet");
                    complete = false;
                }
            }
            // Parts a delivery sandbox sent for an upload that never finished.
            let org: Uuid = row.get("org_id");
            if let Err(error) = crate::team_work::delivery_media::purge_parts(state, org, id).await
            {
                tracing::warn!(media = %id, %error, "A deleted media item's parts are not deleted yet");
                complete = false;
            }
            if complete {
                purged +=
                    sqlx::query("UPDATE media SET swept_at=now() WHERE id=$1 AND swept_at IS NULL")
                        .bind(id)
                        .execute(&state.pool)
                        .await?
                        .rows_affected();
            }
        }
    }
    let links = super::member_link::sweep(state, BATCH).await?
        + super::share_link::sweep(state, BATCH).await?;
    Ok(Swept {
        expired: expired.len() as u64,
        purged,
        links,
    })
}

/// Deletes one stored version of deleted item `media`. A version that something else still
/// names stays, and goes with the last item that names it.
async fn purge(
    state: &AppState,
    storage: &Storage,
    org: Uuid,
    media: Uuid,
    value: serde_json::Value,
) -> AppResult<()> {
    let named: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media WHERE org_id=$1 AND id<>$2 AND state<>'deleted' AND (object=$3 OR preview_object=$3))",
    )
    .bind(org)
    .bind(media)
    .bind(&value)
    .fetch_one(&state.pool)
    .await?;
    let object: ObjectRef = serde_json::from_value(value.clone()).map_err(anyhow::Error::from)?;
    // Walkthrough events of a restored workspace can still be the only record of an item.
    if named
        || storage.restored(&object)
            && crate::team_work::screenshot::records(state, org, &value).await?
    {
        return Ok(());
    }
    storage.purge(&object).await
}
