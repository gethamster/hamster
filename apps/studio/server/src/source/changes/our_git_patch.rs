//! What a change review shows that never changes: the patch and per-file counts of a head
//! against where it last met its base, kept by the two commits, and what merging the head
//! into its base gave, kept by the head. A review that finds both reads no Git objects.
//!
//! Only values that are a function of commit IDs are kept, in the database, so every Studio
//! replica and restart reads them. Branch heads, credentials and authorization are read
//! again on every request.
use super::AppResult;
use crate::{
    AppState,
    source::{
        git::Checkout,
        landing::{self, Landing},
    },
};
use serde_json::Value;
use uuid::Uuid;

/// The shape of a kept patch (`read_patch`). Change it when that changes: rows of another
/// format are then read from Git again, and the cleanup deletes them.
const FORMAT: i16 = 1;
/// How long a patch no submission names, and a landing, is kept after it was written.
const KEPT_DAYS: i32 = 30;
/// The most rows one cleanup statement deletes, so it holds its locks briefly.
const CLEANUP_BATCH: i64 = 500;

/// The kept patch of `head` against `base` in `repository`: its files and diff.
pub(super) async fn read(
    state: &AppState,
    repository: Uuid,
    base: &str,
    head: &str,
) -> AppResult<Option<(Vec<Value>, String)>> {
    let row: Option<(sqlx::types::Json<Vec<Value>>, String)> = sqlx::query_as(
        "SELECT files,diff FROM source_change_patches WHERE repository_id=$1 AND head_sha=$2 AND base_sha=$3 AND format=$4",
    )
    .bind(repository)
    .bind(head)
    .bind(base)
    .bind(FORMAT)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|(files, diff)| (files.0, diff)))
}

/// The `(repository, head, base)` of each kept patch among `heads` that changes no file: a
/// thread at that head adds nothing to that base.
pub(super) async fn empty_heads(
    state: &AppState,
    (repositories, heads): (Vec<Uuid>, Vec<String>),
) -> AppResult<std::collections::HashSet<(String, String, String)>> {
    if heads.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT repository_id,head_sha,base_sha FROM source_change_patches WHERE repository_id=ANY($1) AND head_sha=ANY($2) AND format=$3 AND jsonb_array_length(files)=0",
    )
    .bind(&repositories)
    .bind(&heads)
    .bind(FORMAT)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(repository, head, base)| (repository.to_string(), head, base))
        .collect())
}

/// Keep the patch of `head` against `base`, unless it is kept already: a kept patch is the same
/// one, so it is not sent again. A patch that can't be kept is read from Git again next time,
/// so the failure is only logged.
pub(super) async fn keep(
    state: &AppState,
    repository: Uuid,
    base: &str,
    head: &str,
    (files, diff): (&[Value], &str),
) {
    let kept = async {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM source_change_patches WHERE repository_id=$1 AND head_sha=$2 AND base_sha=$3 AND format=$4)",
        )
        .bind(repository)
        .bind(head)
        .bind(base)
        .bind(FORMAT)
        .fetch_one(&state.pool)
        .await?;
        if !exists {
            sqlx::query("INSERT INTO source_change_patches(repository_id,head_sha,base_sha,format,files,diff) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
                .bind(repository)
                .bind(head)
                .bind(base)
                .bind(FORMAT)
                .bind(sqlx::types::Json(files))
                .bind(diff)
                .execute(&state.pool)
                .await?;
        }
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = kept {
        tracing::warn!(%repository, %error, "A change's patch could not be kept");
    }
}

/// Keep what a change review reads from `checkout`, which holds `base` and `head`: the patch
/// (with `files` when the caller counted them already) and `landed`, when the caller read
/// it. One merge base serves both. Best effort: a review reads them from Git otherwise.
pub(in crate::source) async fn keep_from(
    state: &AppState,
    checkout: &Checkout,
    repository: &str,
    (base, head): (&str, &str),
    files: Option<Vec<Value>>,
    landed: Option<&Landing>,
) {
    let Ok(repository) = repository.parse::<Uuid>() else {
        return;
    };
    let Some(merge_base) = landing::merge_base(checkout, base, head).await else {
        tracing::debug!(%repository, "A change's merge base was not one commit; nothing kept");
        return;
    };
    keep_counted(
        state,
        checkout,
        repository,
        (base, head),
        &merge_base,
        files,
        landed,
    )
    .await;
}

/// `keep_from` when their one merge base is known: `checkout` may then hold only the three
/// commits, without the history Git would need to find it.
pub(super) async fn keep_at(
    state: &AppState,
    checkout: &Checkout,
    repository: Uuid,
    (base, head): (&str, &str),
    merge_base: &str,
    landed: Option<&Landing>,
) {
    keep_counted(
        state,
        checkout,
        repository,
        (base, head),
        merge_base,
        None,
        landed,
    )
    .await;
}

async fn keep_counted(
    state: &AppState,
    checkout: &Checkout,
    repository: Uuid,
    (base, head): (&str, &str),
    merge_base: &str,
    files: Option<Vec<Value>>,
    landed: Option<&Landing>,
) {
    if let Some(landed) = landed {
        keep_landing(state, repository, (base, head), Some(merge_base), landed).await;
    }
    match super::patch_from(checkout, merge_base, head, files).await {
        Ok((files, diff)) => keep(state, repository, base, head, (&files, &diff)).await,
        Err(error) => tracing::debug!(%repository, %error, "A change's patch was not read"),
    }
}

/// What merging a head into its base gave, read at the base commit `base`.
#[derive(Debug, PartialEq)]
pub(super) struct KeptLanding {
    pub base: String,
    pub merge_base: Option<String>,
    pub landing: Landing,
}

/// The landing kept for `head`. A clean one names no tree: a merge reads its own.
pub(super) async fn landing(
    state: &AppState,
    repository: Uuid,
    head: &str,
) -> AppResult<Option<KeptLanding>> {
    type Row = (
        String,
        Option<String>,
        String,
        sqlx::types::Json<Vec<String>>,
    );
    let row: Option<Row> =
        sqlx::query_as(
            "SELECT base_sha,merge_base_sha,landing,conflicts FROM source_change_landings WHERE repository_id=$1 AND head_sha=$2",
        )
        .bind(repository)
        .bind(head)
        .fetch_optional(&state.pool)
        .await?;
    Ok(
        row.map(|(base, merge_base, landing, conflicts)| KeptLanding {
            base,
            merge_base,
            landing: match landing.as_str() {
                "merged" => Landing::Merged,
                "conflict" => Landing::Conflict(conflicts.0),
                _ => Landing::Tree(String::new()),
            },
        }),
    )
}

/// Keep what merging `head` into `base` gave, in place of what it gave at an older base.
pub(in crate::source) async fn keep_landing(
    state: &AppState,
    repository: Uuid,
    (base, head): (&str, &str),
    merge_base: Option<&str>,
    landed: &Landing,
) {
    let (kind, conflicts) = match landed {
        Landing::Tree(_) => ("clean", &[][..]),
        Landing::Merged => ("merged", &[][..]),
        Landing::Conflict(paths) => ("conflict", paths.as_slice()),
    };
    let kept = sqlx::query(
        "INSERT INTO source_change_landings(repository_id,head_sha,base_sha,merge_base_sha,landing,conflicts) VALUES($1,$2,$3,$4,$5,$6) \
         ON CONFLICT (repository_id,head_sha) DO UPDATE SET base_sha=EXCLUDED.base_sha,merge_base_sha=EXCLUDED.merge_base_sha,landing=EXCLUDED.landing,conflicts=EXCLUDED.conflicts,updated_at=now()",
    )
    .bind(repository)
    .bind(head)
    .bind(base)
    .bind(merge_base)
    .bind(kind)
    .bind(sqlx::types::Json(conflicts))
    .execute(&state.pool)
    .await;
    if let Err(error) = kept {
        tracing::warn!(%repository, %error, "A change's merge check could not be kept");
    }
}

/// Every hour, delete kept rows nobody needs: patches of an older format, and patches and
/// landings older than `KEPT_DAYS` that no submission names. A deleted row is read from Git
/// again when a review needs it.
pub(in crate::source) async fn run_cleanup(state: &AppState) {
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(60 * 60));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        match cleanup(state).await {
            Ok(0) => {}
            Ok(deleted) => tracing::info!(deleted, "Deleted kept change reviews nobody needs"),
            Err(error) => tracing::warn!(%error, "Kept change reviews could not be cleaned up"),
        }
    }
}

/// One cleanup pass, in batches of `CLEANUP_BATCH` rows, until nothing is left to delete.
/// Replicas that run it together skip each other's rows. Returns how many rows it deleted.
pub(in crate::source) async fn cleanup(state: &AppState) -> AppResult<u64> {
    cleanup_rows(&state.pool, FORMAT, CLEANUP_BATCH).await
}

/// `cleanup` for patches older than `format`, in batches of `batch`. A newer format is
/// left alone: a newer Studio wrote it during a release.
async fn cleanup_rows(pool: &sqlx::PgPool, format: i16, batch: i64) -> AppResult<u64> {
    // Each statement reads one index: `format`, `created_at` or `updated_at`.
    let older_format = drain(batch, || {
        sqlx::query(
            "DELETE FROM source_change_patches WHERE ctid IN (SELECT ctid FROM source_change_patches \
             WHERE format<$1 LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(format)
        .bind(batch)
        .execute(pool)
    })
    .await?;
    // The NOT EXISTS reads `source_submissions_head_idx`.
    let old_patches = drain(batch, || {
        sqlx::query(
            "DELETE FROM source_change_patches WHERE ctid IN (SELECT p.ctid FROM source_change_patches p \
             WHERE p.created_at<now()-make_interval(days=>$1) AND NOT EXISTS (SELECT 1 FROM source_submissions s WHERE s.repository_id=p.repository_id AND s.head_sha=p.head_sha AND s.base_sha=p.base_sha) \
             LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(KEPT_DAYS)
        .bind(batch)
        .execute(pool)
    })
    .await?;
    let old_landings = drain(batch, || {
        sqlx::query(
            "DELETE FROM source_change_landings WHERE ctid IN (SELECT ctid FROM source_change_landings \
             WHERE updated_at<now()-make_interval(days=>$1) LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(KEPT_DAYS)
        .bind(batch)
        .execute(pool)
    })
    .await?;
    Ok(older_format + old_patches + old_landings)
}

/// Run `delete`, one batch of at most `batch` rows at a time, until a batch comes back short.
async fn drain<F, Run>(batch: i64, mut delete: F) -> AppResult<u64>
where
    F: FnMut() -> Run,
    Run: std::future::Future<Output = Result<sqlx::postgres::PgQueryResult, sqlx::Error>>,
{
    let mut deleted = 0;
    loop {
        let rows = delete().await?.rows_affected();
        deleted += rows;
        if rows < batch as u64 {
            return Ok(deleted);
        }
    }
}

/// Delete what was kept for `old`, the head a submission was frozen at before it was frozen
/// again at another head, unless a submission still names it: nothing reads it any more.
pub(in crate::source) async fn replaced(state: &AppState, repository: Uuid, old: &str) {
    let deleted = async {
        sqlx::query(
            "DELETE FROM source_change_patches p WHERE p.repository_id=$1 AND p.head_sha=$2 \
             AND NOT EXISTS (SELECT 1 FROM source_submissions s WHERE s.repository_id=p.repository_id AND s.head_sha=p.head_sha AND s.base_sha=p.base_sha)",
        )
        .bind(repository)
        .bind(old)
        .execute(&state.pool)
        .await?;
        sqlx::query(
            "DELETE FROM source_change_landings WHERE repository_id=$1 AND head_sha=$2 \
             AND NOT EXISTS (SELECT 1 FROM source_submissions WHERE repository_id=$1 AND head_sha=$2)",
        )
        .bind(repository)
        .bind(old)
        .execute(&state.pool)
        .await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = deleted {
        tracing::warn!(%repository, %error, "A replaced change review could not be deleted");
    }
}

#[cfg(test)]
pub(super) async fn cleanup_for_test(
    pool: &sqlx::PgPool,
    format: i16,
    batch: i64,
) -> AppResult<u64> {
    cleanup_rows(pool, format, batch).await
}
