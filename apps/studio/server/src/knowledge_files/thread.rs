//! Knowledge a member puts on a thread: a document published with the thread
//! (`create knowledge/<path>?thread=<threadId>`) or one already published
//! (`create threads/<threadId>/knowledge?document=<documentId>`). A thread is the record of one
//! idea and its artifacts are what it produced (decision 6cbd22ee), so a lesson, result or
//! decision proposal a joined local session writes shows on that thread.
//!
//! It uses the record the thread page already reads, a thread artifact (`workspace_artifacts`,
//! `artifacts.rs`), and a proposed record is also brought to the thread for its decision
//! (`acceptance::propose`). Unlike an agent's artifact, the document's resource keeps the project
//! as its parent: putting it on a thread never narrows who can read the knowledge.
use super::*;
use sqlx::{Postgres, Transaction};

/// Audit action naming who put a document on a thread, for the thread page's timeline. Its data
/// also keeps when and by whom the document was first published (`first_publication`), so the
/// timeline dates the document by its own history, not by when it was put on the thread.
pub(crate) const ATTACHED: &str = "thread.knowledge";

/// When and by whom document `file` was first published in `project`, from its revision history
/// (`studio::history`, newest first), or None when the history can't tell. Kept per file once
/// read: a document's first publication never changes, and the thread page reads it on every poll
/// for documents put on a thread before the audit event kept it.
pub(crate) async fn first_publication(
    state: &AppState,
    project: Uuid,
    file: Uuid,
) -> AppResult<Option<(chrono::DateTime<chrono::Utc>, String)>> {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
    };
    type First = Option<(chrono::DateTime<chrono::Utc>, String)>;
    static KNOWN: LazyLock<Mutex<HashMap<(Uuid, Uuid), First>>> = LazyLock::new(Default::default);
    if let Some(found) = KNOWN
        .lock()
        .ok()
        .and_then(|known| known.get(&(project, file)).cloned())
    {
        return Ok(found);
    }
    let history = super::studio::history(state, project, file, &Storage::configured()?).await?;
    let first = history
        .as_array()
        .and_then(|entries| entries.last())
        .and_then(|entry| {
            let at = serde_json::from_value(entry["at"].clone()).ok()?;
            Some((at, entry["actor"].as_str().unwrap_or_default().to_owned()))
        });
    if let Ok(mut known) = KNOWN.lock() {
        // ponytail: cleared whole when full, as the live branch cache is.
        if known.len() >= 4096 {
            known.clear();
        }
        known.insert((project, file), first.clone());
    }
    Ok(first)
}

/// The thread artifact type a document reads as, from its OKF `type`.
fn artifact_kind(kind: &str) -> &'static str {
    if kind.eq_ignore_ascii_case("decision") {
        "decision"
    } else if okf::is_scope(kind) {
        "scope"
    } else {
        "document"
    }
}

/// Checks that `actor` may read `thread`, a thread of the authority's project, before anything
/// is published onto it.
pub(super) async fn readable_thread(
    state: &AppState,
    authority: &Authority<'_>,
    thread: Uuid,
) -> AppResult<()> {
    let project: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT r.project_id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.id=$1 AND r.org_id=$2",
    )
    .bind(thread)
    .bind(authority.org_id)
    .fetch_optional(&state.pool)
    .await?;
    if project.flatten() != Some(authority.project_id) {
        return Err(AppError::NotFound);
    }
    state
        .authz
        .check(authority.actor_id, authority.org_id, thread, "read")
        .await
}

/// Puts published document `file` on `thread` as one of its artifacts, under the member's read
/// of both. A document is on at most one thread; putting it on the same thread again changes
/// nothing. Returns where it stands.
pub(super) async fn attach(
    state: &AppState,
    authority: &Authority<'_>,
    thread: Uuid,
    file: Uuid,
) -> AppResult<Value> {
    authorize(state, authority, "read").await?;
    readable_thread(state, authority, thread).await?;
    authorize_file(state, authority, file, "read").await?;
    let project = authority.project_id;
    // Read before the transaction: the history reads the publications' manifests from storage.
    let first = first_publication(state, project, file).await?;
    let mut tx = state.pool.begin().await?;
    let head: Uuid = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR SHARE",
    )
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .flatten()
    .ok_or(AppError::NotFound)?;
    let snapshot = load_unchecked(state, project, Some(head), &Storage::configured()?).await?;
    let (_, path, content, object) = snapshot
        .files
        .iter()
        .find(|f| f.0 == file)
        .ok_or(AppError::NotFound)?;
    let concept = okf::parse(content).map_err(invalid)?;
    reference_in_project(
        &mut tx,
        authority,
        file,
        &json!({"format":"okf","title":concept.title.chars().take(512).collect::<String>(),"path":path,"fileId":file,"projectId":project,"revision":head,"contentSha256":object.sha256(),"deleted":false}),
    )
    .await?;
    let added = sqlx::query("INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,$3) ON CONFLICT (document_id) DO NOTHING")
        .bind(file)
        .bind(thread)
        .bind(artifact_kind(&concept.kind))
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;
    if !added {
        let on: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM workspace_artifacts WHERE document_id=$1")
                .bind(file)
                .fetch_one(&mut *tx)
                .await?;
        if on != thread {
            return Err(AppError::Conflict(format!(
                "This document is already on thread {on}. A document is on one thread; read that thread, or publish a new document for this one."
            )));
        }
    }
    let standing = concept.status.map_or("reference", |status| status.as_str());
    if added {
        // A proposal waits on the thread for its decision, as one an agent brings does.
        if concept.status == Some(okf::Status::Proposed) {
            acceptance::propose(
                state,
                &mut tx,
                authority.actor_id,
                authority.org_id,
                thread,
                &json!({"fileId":file,"revision":head}),
            )
            .await?;
        }
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)")
            .bind(authority.org_id)
            .bind(authority.actor_id)
            .bind(file)
            .bind(ATTACHED)
            .bind(json!({"threadId":thread,"revision":head,
                "publishedAt":first.as_ref().map(|(at, _)| at),"publishedBy":first.as_ref().map(|(_, by)| by)}))
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE resources SET updated_at=now() WHERE id=$1")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(
        json!({"threadId":thread,"documentId":file,"path":path,"title":concept.title,"type":concept.kind,"standing":standing,"revision":head,"attached":added}),
    )
}

/// The document's resource, kept under the project (never the thread) so the knowledge's
/// readers stay the project's. An existing resource for this file is kept as it is.
async fn reference_in_project(
    tx: &mut Transaction<'_, Postgres>,
    authority: &Authority<'_>,
    file: Uuid,
    data: &Value,
) -> AppResult<()> {
    let existing: Option<Value> = sqlx::query_scalar("SELECT data FROM resources WHERE id=$1")
        .bind(file)
        .fetch_optional(&mut **tx)
        .await?;
    match existing {
        Some(found)
            if found["fileId"] == json!(file)
                && found["projectId"] == json!(authority.project_id) =>
        {
            Ok(())
        }
        Some(_) => Err(AppError::Conflict(
            "This ID belongs to another resource.".into(),
        )),
        None => {
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'document',$4,$5)")
                .bind(file)
                .bind(authority.org_id)
                .bind(authority.project_id)
                .bind(authority.actor_id)
                .bind(data)
                .execute(&mut **tx)
                .await?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_document_reads_as_the_artifact_type_of_its_okf_type() {
        assert_eq!(artifact_kind("decision"), "decision");
        assert_eq!(artifact_kind("Decision"), "decision");
        assert_eq!(artifact_kind("Scope"), "scope");
        assert_eq!(artifact_kind("note"), "document");
        assert_eq!(artifact_kind("Result"), "document");
    }
}
