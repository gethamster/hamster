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

/// When and by whom document `file` was first published in `project`: the earliest publication
/// whose manifest holds it, or None when the project's newest publication no longer holds it.
/// A file stays in each publication after its first until it is removed, so a binary search over
/// the publications reads about log2(n) manifests, however long the history is. The attach
/// event keeps the answer (`ATTACHED`), so the thread page never reads it.
pub(crate) async fn first_publication(
    state: &AppState,
    project: Uuid,
    file: Uuid,
) -> AppResult<Option<(chrono::DateTime<chrono::Utc>, String)>> {
    let storage = Storage::configured()?;
    let rows = sqlx::query("SELECT p.created_at,p.manifest_ref,u.name FROM knowledge_file_publications p JOIN users u ON u.id=p.actor_id WHERE p.project_id=$1 ORDER BY p.created_at,p.revision")
        .bind(project)
        .fetch_all(&state.pool)
        .await?;
    let holds = |i: usize| {
        let (row, storage) = (&rows[i], &storage);
        async move {
            let reference: ObjectRef =
                serde_json::from_value(row.get("manifest_ref")).map_err(anyhow::Error::from)?;
            let manifest: Manifest = serde_json::from_slice(&storage.read(&reference).await?)
                .map_err(anyhow::Error::from)?;
            Ok::<_, AppError>(manifest.files.iter().any(|f| f.id == file))
        }
    };
    let Some(last) = rows.len().checked_sub(1) else {
        return Ok(None);
    };
    if !holds(last).await? {
        return Ok(None);
    }
    // The earliest publication that holds the file is in lo..=hi, and hi holds it.
    let (mut lo, mut hi) = (0, last);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if holds(mid).await? {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Ok(Some((rows[hi].get("created_at"), rows[hi].get("name"))))
}

/// How many attach events one pass of `keep_first_publications` fills.
const KEEP_BATCH: i64 = 200;
/// How long `keep_first_publications` waits before it retries events it could not fill.
const KEEP_RETRY: std::time::Duration = std::time::Duration::from_secs(600);

/// Fills the first publication on attach events recorded before they kept it, once, so the
/// thread page reads it from the event and never from storage. An event whose history can't
/// tell keeps `publishedAt: null`, as `attach` records it. Stops when every event has it, or
/// when a pass fills none (storage is unavailable): the next start tries again.
pub(crate) async fn keep_first_publications(state: AppState) {
    loop {
        match keep_first_publications_pass(&state).await {
            Ok((filled, left)) => {
                if filled > 0 {
                    tracing::info!(
                        filled,
                        left,
                        "Kept the first publication of documents put on threads"
                    );
                }
                if left == 0 || filled == 0 {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Keeping the first publication of documents put on threads is pending");
            }
        }
        tokio::time::sleep(KEEP_RETRY).await;
    }
}

/// One pass: the events it filled, and how many are left without a first publication.
async fn keep_first_publications_pass(state: &AppState) -> AppResult<(usize, usize)> {
    let rows = sqlx::query("SELECT e.id,e.resource_id,r.project_id FROM audit_events e JOIN resources r ON r.id=e.resource_id WHERE e.action=$1 AND NOT e.data ? 'publishedAt' AND r.project_id IS NOT NULL ORDER BY e.id LIMIT $2")
        .bind(ATTACHED)
        .bind(KEEP_BATCH)
        .fetch_all(&state.pool)
        .await?;
    let (mut filled, mut left) = (0, 0);
    for row in &rows {
        let (event, file, project): (i64, Uuid, Uuid) =
            (row.get("id"), row.get("resource_id"), row.get("project_id"));
        let first = match first_publication(state, project, file).await {
            Ok(first) => first,
            Err(error) => {
                tracing::warn!(%file, %error, "A thread document's first publication could not be read");
                left += 1;
                continue;
            }
        };
        sqlx::query("UPDATE audit_events SET data=data||jsonb_build_object('publishedAt',$2::timestamptz,'publishedBy',$3::text) WHERE id=$1 AND NOT data ? 'publishedAt'")
            .bind(event)
            .bind(first.as_ref().map(|(at, _)| *at))
            .bind(first.as_ref().map(|(_, by)| by.as_str()))
            .execute(&state.pool)
            .await?;
        filled += 1;
    }
    if rows.len() as i64 == KEEP_BATCH {
        left += 1;
    }
    Ok((filled, left))
}

/// Reference knowledge (a lesson, a result, a note) an agent brought to a thread before
/// `acceptance::propose` placed it as an artifact waits there as a proposal nobody decides: the
/// thread page offered Accept on it and the thread counted it as waiting. Places each such
/// document on its thread as an artifact, without a new timeline line, and drops the proposal.
/// One pass at start; a document it cannot read stays for the next start.
pub async fn place_reference_proposals(state: AppState) {
    match place_reference_proposals_pass(&state).await {
        Ok(0) => {}
        Ok(placed) => tracing::info!(
            placed,
            "Placed reference documents brought to threads as their artifacts"
        ),
        Err(error) => {
            tracing::warn!(%error, "Placing reference documents brought to threads is pending")
        }
    }
}

/// One pass: how many reference proposals it placed.
async fn place_reference_proposals_pass(state: &AppState) -> AppResult<usize> {
    let rows = sqlx::query("SELECT p.thread_id,p.file_id,p.revision,p.project_id,r.org_id,r.creator_id FROM knowledge_file_proposals p JOIN resources r ON r.id=p.thread_id ORDER BY p.project_id,p.revision")
        .fetch_all(&state.pool)
        .await?;
    let storage = Storage::configured()?;
    let mut snapshots = std::collections::HashMap::new();
    let mut placed = 0;
    for row in &rows {
        let (thread, file, revision, project): (Uuid, Uuid, Uuid, Uuid) = (
            row.get("thread_id"),
            row.get("file_id"),
            row.get("revision"),
            row.get("project_id"),
        );
        if let std::collections::hash_map::Entry::Vacant(entry) =
            snapshots.entry((project, revision))
        {
            entry.insert(load_unchecked(state, project, Some(revision), &storage).await?);
        }
        let Some((_, path, content, object)) = snapshots[&(project, revision)]
            .files
            .iter()
            .find(|f| f.0 == file)
        else {
            continue;
        };
        let Ok(concept) = okf::parse(content) else {
            continue;
        };
        if concept.status.is_some() {
            continue;
        }
        let first = first_publication(state, project, file).await?;
        let authority = Authority {
            actor_id: row.get("creator_id"),
            org_id: row.get("org_id"),
            project_id: project,
            grant: None,
            native: None,
        };
        let mut tx = state.pool.begin().await?;
        let placing = put_on_thread(
            &mut tx,
            &authority,
            thread,
            Placed {
                file,
                path,
                head: revision,
                concept: &concept,
                sha256: object.sha256(),
                first: first.as_ref(),
                announce: false,
            },
        )
        .await;
        match placing {
            // A document already on another thread stays there; this thread drops the proposal.
            Ok(_) | Err(AppError::Conflict(_)) => {}
            Err(error) => return Err(error),
        }
        sqlx::query("DELETE FROM knowledge_file_proposals WHERE thread_id=$1 AND file_id=$2")
            .bind(thread)
            .bind(file)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        placed += 1;
    }
    Ok(placed)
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
    // Read before the transaction: the history and the document come from storage.
    let first = first_publication(state, project, file).await?;
    let storage = Storage::configured()?;
    for _ in 0..STAGE_ATTEMPTS {
        let head = head(state, project).await?.ok_or(AppError::NotFound)?;
        let snapshot = load_unchecked(state, project, Some(head), &storage).await?;
        let (_, path, content, object) = snapshot
            .files
            .iter()
            .find(|f| f.0 == file)
            .ok_or(AppError::NotFound)?;
        let concept = okf::parse(content).map_err(invalid)?;
        let standing = concept.status.map_or("reference", |status| status.as_str());
        let mut tx = state.pool.begin().await?;
        // Held to the commit, so the document is placed as the revision that is still current.
        let now: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        if now != Some(head) {
            continue;
        }
        let added = put_on_thread(
            &mut tx,
            authority,
            thread,
            Placed {
                file,
                path,
                head,
                concept: &concept,
                sha256: object.sha256(),
                first: first.as_ref(),
                announce: true,
            },
        )
        .await?;
        tx.commit().await?;
        return Ok(
            json!({"threadId":thread,"documentId":file,"path":path,"title":concept.title,"type":concept.kind,"standing":standing,"revision":head,"attached":added}),
        );
    }
    Err(head_kept_moving())
}

/// A published document as `put_on_thread` places it: its file, path and the head it was read
/// at, its parsed concept and content hash, and its first publication.
pub(super) struct Placed<'a> {
    pub file: Uuid,
    pub path: &'a str,
    pub head: Uuid,
    pub concept: &'a okf::Concept,
    pub sha256: &'a str,
    pub first: Option<&'a (chrono::DateTime<chrono::Utc>, String)>,
    /// Records the attach event the timeline shows; a repair of an older record leaves it out.
    pub announce: bool,
}

/// Puts the document on `thread` as one of its artifacts inside `tx`: its resource under the
/// project, the thread artifact, a proposal brought for its decision when it is proposed, and the
/// attach event for the timeline. Returns whether it was newly added; a document already on
/// another thread is refused.
pub(super) async fn put_on_thread(
    tx: &mut Transaction<'_, Postgres>,
    authority: &Authority<'_>,
    thread: Uuid,
    placed: Placed<'_>,
) -> AppResult<bool> {
    let Placed {
        file,
        path,
        head,
        concept,
        sha256,
        first,
        announce,
    } = placed;
    let project = authority.project_id;
    reference_in_project(
        tx,
        authority,
        file,
        &json!({"format":"okf","title":concept.title.chars().take(512).collect::<String>(),"path":path,"fileId":file,"projectId":project,"revision":head,"contentSha256":sha256,"deleted":false}),
    )
    .await?;
    let added = sqlx::query("INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,$3) ON CONFLICT (document_id) DO NOTHING")
        .bind(file)
        .bind(thread)
        .bind(artifact_kind(&concept.kind))
        .execute(&mut **tx)
        .await?
        .rows_affected()
        == 1;
    if !added {
        let on: Uuid =
            sqlx::query_scalar("SELECT thread_id FROM workspace_artifacts WHERE document_id=$1")
                .bind(file)
                .fetch_one(&mut **tx)
                .await?;
        if on != thread {
            return Err(AppError::Conflict(format!(
                "This document is already on thread {on}. A document is on one thread; read that thread, or publish a new document for this one."
            )));
        }
    }
    if added {
        // A proposal waits on the thread for its decision, as one an agent brings does.
        if concept.status == Some(okf::Status::Proposed) {
            acceptance::insert_proposal(tx, authority, thread, file, head, concept).await?;
        }
    }
    if added && announce {
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)")
            .bind(authority.org_id)
            .bind(authority.actor_id)
            .bind(file)
            .bind(ATTACHED)
            .bind(json!({"threadId":thread,"revision":head,
                "publishedAt":first.map(|(at, _)| at),"publishedBy":first.map(|(_, by)| by)}))
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE resources SET updated_at=now() WHERE id=$1")
            .bind(thread)
            .execute(&mut **tx)
            .await?;
    }
    Ok(added)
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
#[path = "thread_tests.rs"]
mod database_tests;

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
