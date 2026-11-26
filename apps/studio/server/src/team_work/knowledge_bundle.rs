//! The published knowledge tree, delivered read-only to a thread minion (ADR 0008).
//!
//! Chief delegates with an accepted scope; System binds the applicable decisions, the method
//! and any files Chief references at one exact revision. When the minion owner boots a
//! generation it places the whole published tree at that revision read-only at
//! `/sandbox/knowledge`, and the delegated work names the relevant files by path.
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{self, storage::Storage},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// Files Chief may reference in one delegation, beyond the scope, decisions and method.
pub(crate) const MAX_REFERENCES: usize = 20;
/// Upper bound on the delivered tree.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Where the minion finds the bundle.
pub(crate) const MINION_PATH: &str = "/sandbox/knowledge";

/// Parses Chief's optional `references`: published file IDs.
pub(crate) fn requested(args: &Value) -> AppResult<Vec<Uuid>> {
    let Some(values) = args.get("references").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let ids: Vec<Uuid> = serde_json::from_value(values.clone()).map_err(|_| {
        AppError::Invalid("references must be a list of published knowledge file IDs.".into())
    })?;
    if ids.len() > MAX_REFERENCES {
        return Err(AppError::Invalid(format!(
            "Reference at most {MAX_REFERENCES} files."
        )));
    }
    Ok(ids)
}

/// Pins Chief's references at the binding revision; each must be published there.
pub(crate) async fn pin(
    state: &AppState,
    project: Uuid,
    revision: Uuid,
    ids: &[Uuid],
) -> AppResult<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let snapshot =
        knowledge_files::load_unchecked(state, project, Some(revision), &Storage::configured()?)
            .await?;
    ids.iter()
        .map(|id| {
            snapshot
                .files
                .iter()
                .find(|file| file.0 == *id)
                .map(|file| json!({"fileId": id, "path": file.1}))
                .ok_or_else(|| {
                    AppError::Invalid(format!(
                        "Referenced file {id} is not published at the bound revision."
                    ))
                })
        })
        .collect()
}

/// A relative knowledge path that stays inside the delivered directory.
fn safe(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && !path.starts_with('/')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The published tree for a thread, at its bound revision.
pub(crate) async fn bundle(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let row = sqlx::query("SELECT project_id,scope_binding FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    let Some(binding) = row.get::<Option<Value>, _>("scope_binding") else {
        return Ok(json!({"files": []}));
    };
    tree(state, row.get("project_id"), &binding).await
}

/// The published tree a binding names, at its revision.
pub(crate) async fn tree(state: &AppState, project: Uuid, binding: &Value) -> AppResult<Value> {
    let revision: Uuid = serde_json::from_value(binding["revision"].clone())
        .map_err(|_| AppError::Conflict("The thread's binding has no revision.".into()))?;
    let snapshot =
        knowledge_files::load_unchecked(state, project, Some(revision), &Storage::configured()?)
            .await?;
    let mut size = 0;
    let mut files = Vec::new();
    for (id, path, content, _) in &snapshot.files {
        if !safe(path) {
            return Err(AppError::Conflict(format!(
                "Published file {id} has an unsafe path."
            )));
        }
        size += content.len();
        if size > MAX_BYTES {
            return Err(AppError::Conflict(
                "The published knowledge exceeds the delivery sandbox limit.".into(),
            ));
        }
        files.push(json!({"fileId": id, "path": path, "content": content}));
    }
    Ok(json!({"revision": revision, "files": files}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_paths_stay_inside_the_knowledge_directory() {
        assert!(safe("decisions/0001-files.md"));
        for unsafe_path in ["", "/etc/passwd", "../secret", "a/../../b", "a//b", "./a"] {
            assert!(!safe(unsafe_path), "{unsafe_path}");
        }
    }

    #[test]
    fn references_are_optional_bounded_file_ids() {
        assert!(requested(&json!({})).unwrap().is_empty());
        assert_eq!(
            requested(&json!({"references": [Uuid::nil()]}))
                .unwrap()
                .len(),
            1
        );
        assert!(requested(&json!({"references": ["decisions/a.md"]})).is_err());
        let many: Vec<Uuid> = (0..=MAX_REFERENCES).map(|_| Uuid::new_v4()).collect();
        assert!(requested(&json!({ "references": many })).is_err());
    }
}
