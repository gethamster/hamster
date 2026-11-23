//! A person's own reference text. Whoever wrote a document's current bytes, while it has no
//! lifecycle status (reference standing), changes it in place under their edit permission, and
//! retires it (`acceptance`) without approve permission. Decisions keep their own paths: Chief
//! to change them, a person with approve to decide them (ADR 0007). A proposal's author may
//! also revise it while it waits, so the revision answers the exchange that asked for it
//! (decision "A thread carries its conversation", rule 3); it stays proposed, and a decision
//! taken at the earlier revision is refused as stale.
use super::*;

/// How many publications one read of the history takes.
const PAGE: i64 = 50;
/// How far back `writer` looks before it stops: past this it cannot tell who wrote the bytes.
const WALK: i64 = 1000;
/// How many manifests `writer` reads from storage at once.
const MANIFEST_READS: usize = 16;

/// Who published `file`'s bytes as they stand at `revision`: the actor of the earliest
/// publication in the unbroken run, back from `revision`, that holds the same bytes. `None`
/// when `revision` lacks the file or the run reaches past [`WALK`] publications.
pub(super) async fn writer(
    state: &AppState,
    project: Uuid,
    file: Uuid,
    revision: Uuid,
    storage: &Storage,
) -> AppResult<Option<Uuid>> {
    let at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT created_at FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2",
    )
    .bind(project)
    .bind(revision)
    .fetch_optional(&state.pool)
    .await?;
    let Some(at) = at else { return Ok(None) };
    let mut sha: Option<String> = None;
    let mut writer = None;
    let mut offset = 0;
    while offset < WALK {
        let rows = sqlx::query("SELECT actor_id,manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND created_at<=$2 ORDER BY created_at DESC LIMIT $3 OFFSET $4")
            .bind(project).bind(at).bind(PAGE).bind(offset)
            .fetch_all(&state.pool)
            .await?;
        let references = rows
            .iter()
            .map(|row| serde_json::from_value::<ObjectRef>(row.get("manifest_ref")))
            .collect::<Result<Vec<_>, _>>()
            .map_err(anyhow::Error::from)?;
        let manifests: Vec<Vec<u8>> = futures::stream::iter(references)
            .map(|reference| {
                let storage = storage.clone();
                async move { storage.read(&reference).await }
            })
            .buffered(MANIFEST_READS)
            .try_collect()
            .await?;
        for (row, manifest) in rows.iter().zip(manifests) {
            let manifest: Manifest =
                serde_json::from_slice(&manifest).map_err(anyhow::Error::from)?;
            let held = manifest
                .files
                .iter()
                .find(|f| f.id == file)
                .map(|f| f.object.sha256().to_owned());
            match (&sha, held) {
                (None, Some(held)) => sha = Some(held),
                (None, None) => return Ok(None),
                (Some(sha), Some(held)) if *sha == held => {}
                _ => return Ok(writer),
            }
            writer = Some(row.get::<Uuid, _>("actor_id"));
        }
        if (rows.len() as i64) < PAGE {
            return Ok(writer);
        }
        offset += PAGE;
    }
    Ok(None)
}

/// Refuses unless `file` is reference text at `revision` and `actor` wrote it.
pub(super) async fn require_own_reference(
    state: &AppState,
    project: Uuid,
    actor: Uuid,
    file: Uuid,
    revision: Uuid,
    content: &str,
    storage: &Storage,
) -> AppResult<()> {
    if okf::parse(content).ok().and_then(|c| c.status).is_some() {
        return Err(AppError::Conflict(
            "Only reference text, with no status, can be changed this way. Change a decision or proposal through Chief.".into(),
        ));
    }
    if writer(state, project, file, revision, storage).await? != Some(actor) {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Revise {
    operation_id: String,
    id: Uuid,
    /// The exact published revision the caller read; must still be the head.
    revision: Uuid,
    content: String,
    /// The teammate message or thread conversation entry this revision answers.
    responds_to: Option<Uuid>,
}

/// Replaces the content of the caller's own reference document at the revision they read,
/// keeping its id and path. The new content stays reference text: a `status` is refused.
/// A retry with the same key returns the first publication.
pub(super) async fn revise(
    state: &AppState,
    grant: &Authority<'_>,
    input: Revise,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    authorize_file(state, grant, input.id, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let snapshot = load_unchecked(state, grant.project_id, Some(input.revision), storage).await?;
    let (id, path, content, _) = snapshot
        .files
        .iter()
        .find(|f| f.0 == input.id)
        .ok_or(AppError::NotFound)?;
    let status = |text: &str| okf::parse(text).ok().and_then(|c| c.status);
    let proposal = status(content) == Some(okf::Status::Proposed);
    if proposal {
        // The author of its current text revises a proposal; it stays a proposal.
        if writer(state, grant.project_id, *id, input.revision, storage).await?
            != Some(grant.actor_id)
        {
            return Err(AppError::Forbidden);
        }
        if status(&input.content) != Some(okf::Status::Proposed) {
            return Err(invalid(
                "Keep the proposal proposed: its status stays proposed. A person with approve decides it.",
            ));
        }
    } else {
        require_own_reference(
            state,
            grant.project_id,
            grant.actor_id,
            *id,
            input.revision,
            content,
            storage,
        )
        .await?;
        if status(&input.content).is_some() {
            return Err(invalid(
                "Keep the document reference text: leave out status. Publish a decision or proposal as a new document.",
            ));
        }
    }
    let answers = match input.responds_to {
        Some(reference) => Some(
            crate::thread_conversation::exchange(state, grant.org_id, grant.actor_id, reference)
                .await?,
        ),
        None => None,
    };
    let publication = Publish {
        operation_id: input.operation_id,
        expected_revision: Some(input.revision),
        files: None,
        changed: Some(vec![File {
            id: *id,
            path: path.clone(),
            content: input.content,
        }]),
        removed: None,
    };
    let published = publish(state, grant, publication, storage).await?;
    let mut receipt = json!({"documentId":id,"path":path,"revision":published["revision"]});
    if let (Some(answers), Some(revision)) = (
        answers,
        published["revision"]
            .as_str()
            .and_then(|r| Uuid::parse_str(r).ok()),
    ) {
        let linked = crate::thread_conversation::answering(
            &state.pool,
            grant.org_id,
            crate::thread_conversation::revision_operation(revision, *id),
            &answers,
        )
        .await?;
        receipt["respondsTo"] = answers;
        receipt["onThread"] = json!(linked);
    }
    Ok(receipt)
}
