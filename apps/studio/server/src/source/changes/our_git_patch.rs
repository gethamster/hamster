//! What a change review shows that never changes: the patch and per-file counts of a head
//! against where it last met its base, kept by the two commits, and what merging a head into a
//! base as it is now gives. A review that finds both reads no Git objects.
//!
//! Only values that are a function of commit IDs are kept. Branch heads, credentials and
//! authorization are read again on every request.
use super::AppResult;
use crate::{
    AppState,
    source::{git::Checkout, landing::Landing},
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use uuid::Uuid;

/// The shape of a kept patch (`read_patch`). Change it when that changes: rows of another
/// format are then read from Git again.
const FORMAT: i64 = 1;

/// The kept patch of `head` against `base` in `repository`: its files and diff.
pub(super) async fn read(
    state: &AppState,
    repository: Uuid,
    base: &str,
    head: &str,
) -> AppResult<Option<(Vec<Value>, String)>> {
    let row: Option<(sqlx::types::Json<Vec<Value>>, String)> = sqlx::query_as(
        "SELECT files,diff FROM source_change_patches WHERE repository_id=$1 AND base_sha=$2 AND head_sha=$3 AND format=$4",
    )
    .bind(repository)
    .bind(base)
    .bind(head)
    .bind(FORMAT)
    .fetch_optional(&state.pool)
    .await?;
    Ok(row.map(|(files, diff)| (files.0, diff)))
}

/// Keep the patch of `head` against `base`. A patch that can't be kept is read from Git again
/// next time, so the failure is only logged.
pub(super) async fn keep(
    state: &AppState,
    repository: Uuid,
    base: &str,
    head: &str,
    (files, diff): (&[Value], &str),
) {
    let kept = sqlx::query("INSERT INTO source_change_patches(repository_id,base_sha,head_sha,format,files,diff) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
        .bind(repository)
        .bind(base)
        .bind(head)
        .bind(FORMAT)
        .bind(sqlx::types::Json(files))
        .bind(diff)
        .execute(&state.pool)
        .await;
    if let Err(error) = kept {
        tracing::warn!(%repository, %error, "A change's patch could not be kept");
    }
}

/// Read and keep the patch of `head` against `base` from `checkout`, which holds both, so the
/// change's first review downloads nothing. Best effort: a review reads it from Git otherwise.
pub(in crate::source) async fn keep_from(
    state: &AppState,
    checkout: &Checkout,
    repository: &str,
    base: &str,
    head: &str,
) {
    let Ok(repository) = repository.parse::<Uuid>() else {
        return;
    };
    match super::read_patch(checkout, base, head).await {
        Ok((files, diff)) => keep(state, repository, base, head, (&files, &diff)).await,
        Err(error) => tracing::debug!(%repository, %error, "A change's patch was not read"),
    }
}

// ponytail: an in-process map cleared when full; a restart reads each landing from Git once.
const KEPT_LANDINGS: usize = 1024;
type Landings = HashMap<(Uuid, String, String), Landing>;
static LANDINGS: LazyLock<Mutex<Landings>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// What merging `head` into `base` gave, when it was read before.
pub(super) fn landing(repository: Uuid, base: &str, head: &str) -> Option<Landing> {
    LANDINGS
        .lock()
        .ok()?
        .get(&(repository, base.to_owned(), head.to_owned()))
        .cloned()
}

pub(in crate::source) fn keep_landing(repository: Uuid, base: &str, head: &str, landing: &Landing) {
    let Ok(mut landings) = LANDINGS.lock() else {
        return;
    };
    if landings.len() >= KEPT_LANDINGS {
        landings.clear();
    }
    landings.insert(
        (repository, base.to_owned(), head.to_owned()),
        landing.clone(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landing_is_kept_by_repository_base_and_head() {
        let repository = Uuid::new_v4();
        let conflict = Landing::Conflict(vec!["a.rs".into()]);
        keep_landing(repository, "b1", "h1", &conflict);
        assert_eq!(landing(repository, "b1", "h1"), Some(conflict));
        assert_eq!(landing(repository, "b2", "h1"), None);
        assert_eq!(landing(Uuid::new_v4(), "b1", "h1"), None);
    }
}
