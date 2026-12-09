//! A person's own reference text. Whoever wrote a document's current bytes, while it has no
//! lifecycle status (reference standing), changes it in place under their edit permission, and
//! retires it (`acceptance`) without approve permission. Decisions keep their own paths: Chief
//! to change them, a person with approve to decide them. `revise` also gives a proposal a new
//! version in place: anyone who may edit it revises it, a rejected one reopens as a proposal,
//! and an accepted one gets a pending version (decision 8a7ff55c, rules 3 to 5). A decision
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
    let mut maintained = false;
    let mut offset = 0;
    while offset < WALK {
        let rows = sqlx::query("SELECT p.actor_id,p.manifest_ref,EXISTS(SELECT FROM knowledge_maintenance_reviews m WHERE m.project_id=p.project_id AND $5 IN (m.survivor,m.other_id) AND p.revision IN (m.result_revision,m.undone_revision)) AS maintained FROM knowledge_file_publications p WHERE p.project_id=$1 AND p.created_at<=$2 ORDER BY p.created_at DESC LIMIT $3 OFFSET $4")
            .bind(project).bind(at).bind(PAGE).bind(offset).bind(file)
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
                (Some(_), Some(previous)) if maintained => sha = Some(previous),
                _ => return Ok(writer),
            }
            writer = Some(row.get::<Uuid, _>("actor_id"));
            maintained = row.get("maintained");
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
    /// Why the text changes: the new version's change note (`amend::noted`).
    #[serde(default)]
    reason: Option<String>,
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
    let status = okf::parse(content).ok().and_then(|c| c.status);
    let new_content = normalize::repair(path, &input.content).unwrap_or(input.content);
    let file = match status {
        // Anyone who may edit it revises a proposal; a rejected one reopens as a proposal.
        // The new text stays a proposal whatever status it names: a person with approve decides.
        Some(okf::Status::Proposed | okf::Status::Rejected) => File {
            id: *id,
            path: path.clone(),
            content: keep_revises(
                content,
                &as_proposal(&with_note(content, &new_content, input.reason.as_deref())?)?,
            )?,
        },
        // A title fix by someone who may approve is a wording fix: it applies in place, as an
        // amendment does, and the document stays accepted.
        Some(okf::Status::Accepted)
            if title_only(content, &new_content)
                && super::amend::may_approve(state, grant, *id).await? =>
        {
            let (mut meta, body) = okf::split(content).map_err(invalid)?;
            let title = okf::parse(&new_content).map(|c| c.title).map_err(invalid)?;
            meta.insert("title".into(), title.into());
            let fixed = okf::compose(&meta, &body).map_err(invalid)?;
            let fixed = with_note(content, &fixed, input.reason.as_deref())?;
            let fixed = match okf::change_note(&fixed) {
                Some(_) => fixed,
                None => with_note(content, &fixed, Some("Title fixed."))?,
            };
            return super::amend::in_place(
                state,
                grant,
                &input.operation_id,
                input.revision,
                (id, path),
                fixed,
                storage,
            )
            .await;
        }
        // An accepted document keeps its text until a person accepts the new version.
        Some(okf::Status::Accepted) => {
            let (mut meta, body) = okf::split(&new_content).map_err(invalid)?;
            super::amend::noted(content, &mut meta, input.reason.as_deref());
            super::amend::pending_version(
                grant.project_id,
                &input.operation_id,
                *id,
                path,
                meta,
                &body,
            )?
        }
        None => {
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
            if okf::parse(&new_content)
                .ok()
                .and_then(|c| c.status)
                .is_some()
            {
                return Err(invalid(
                    "Keep the document reference text: leave out status. Publish a decision or proposal as a new document.",
                ));
            }
            File {
                id: *id,
                path: path.clone(),
                content: new_content,
            }
        }
        Some(other) => {
            return Err(AppError::Conflict(format!(
                "This document is {}: it no longer applies, so it can't be revised. Revise the document that replaced it. Nothing changed.",
                other.as_str()
            )));
        }
    };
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
        changed: Some(vec![file.clone()]),
        removed: None,
        topic_optional: false,
    };
    let published = publish(state, grant, publication, storage).await?;
    let mut receipt =
        json!({"documentId":file.id,"path":file.path,"revision":published["revision"]});
    if file.id != *id {
        receipt["revises"] = json!(id);
    }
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

/// `new` with its change note set against `old` (`amend::noted`).
fn with_note(old: &str, new: &str, reason: Option<&str>) -> AppResult<String> {
    let (mut meta, body) = okf::split(new).map_err(invalid)?;
    super::amend::noted(old, &mut meta, reason);
    okf::compose(&meta, &body).map_err(invalid)
}

/// Whether `new` changes only the title of `old`: the same body, and the same frontmatter but
/// for the title, the rationale and what only a decision or a change note writes.
fn title_only(old: &str, new: &str) -> bool {
    let rest = |content: &str| {
        let (mut meta, body) = okf::split(content).ok()?;
        let title = okf::parse(content).ok()?.title;
        meta.remove("title");
        super::acceptance::strip_lifecycle(&mut meta, false);
        if let Some(serde_yaml::Value::Mapping(ext)) = meta.get_mut(okf::EXTENSION) {
            for key in ["rationale", okf::CHANGE_NOTE, okf::REVISES] {
                ext.remove(key);
            }
            if ext.is_empty() {
                meta.remove(okf::EXTENSION);
            }
        }
        Some((title, meta, body.trim().to_owned()))
    };
    match (rest(old), rest(new)) {
        (Some((old_title, old_meta, old_body)), Some((new_title, new_meta, new_body))) => {
            old_title != new_title && old_meta == new_meta && old_body == new_body
        }
        _ => false,
    }
}

/// A pending version stays the pending version of the document it revises when its new text
/// leaves that out: the link is Hamster's, not something a writer copies, and without it the
/// edit would become a separate proposal and stop showing on the document's thread.
fn keep_revises(old: &str, new: &str) -> AppResult<String> {
    let revises = |text: &str| {
        okf::parse(text).ok().and_then(|c| {
            c.links
                .iter()
                .find(|l| l.rel == okf::REVISES)
                .and_then(|l| okf::target_id(&l.target))
        })
    };
    let (Some(target), None) = (revises(old), revises(new)) else {
        return Ok(new.to_owned());
    };
    let (mut meta, body) = okf::split(new).map_err(invalid)?;
    let mut ext = meta
        .get(okf::EXTENSION)
        .and_then(serde_yaml::Value::as_mapping)
        .cloned()
        .unwrap_or_default();
    ext.insert(okf::REVISES.into(), target.to_string().into());
    meta.insert(okf::EXTENSION.into(), serde_yaml::Value::Mapping(ext));
    okf::compose(&meta, &body).map_err(invalid)
}

/// `content` as a proposal: what only a decision writes (status, who decided and when) is
/// dropped and the status is `proposed`, so a revision never carries an earlier decision.
fn as_proposal(content: &str) -> AppResult<String> {
    let (mut meta, body) = okf::split(content).map_err(invalid)?;
    super::acceptance::strip_lifecycle(&mut meta, false);
    let mut ext = meta
        .get(okf::EXTENSION)
        .and_then(serde_yaml::Value::as_mapping)
        .cloned()
        .unwrap_or_default();
    ext.insert("status".into(), "proposed".into());
    meta.insert(okf::EXTENSION.into(), serde_yaml::Value::Mapping(ext));
    okf::compose(&meta, &body).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_revision_is_a_proposal_whatever_status_it_names() {
        let rejected = "---\ntype: decision\ntitle: Retry\nsupabuild:\n  status: rejected\n  decided_by: someone\n  decision_note: Too slow.\n  applies_to: [billing]\n---\n# Retry\n";
        let out = as_proposal(rejected).unwrap();
        let concept = okf::parse(&out).unwrap();
        assert_eq!(concept.status, Some(okf::Status::Proposed));
        assert_eq!(concept.applies_to, ["billing"]);
        assert!(
            !out.contains("decided_by") && !out.contains("Too slow"),
            "{out}"
        );
        assert_eq!(concept.body, "# Retry\n");
    }

    #[test]
    fn only_a_changed_title_is_a_title_fix() {
        let old = "---\ntype: decision\ntitle: Batch every 5 s\nsupabuild:\n  status: accepted\n  decided_by: x\n  rationale: Why.\n  applies_to: [events]\n---\nWait 8 s.\n";
        let retitled = old.replace("title: Batch every 5 s", "title: Batch every 8 s");
        assert!(title_only(old, &retitled));
        // An agent's copy with the lifecycle dropped and a note added is still only a title fix.
        let copy = retitled.replace(
            "  status: accepted\n  decided_by: x\n",
            "  status: proposed\n  change_note: Title.\n",
        );
        assert!(title_only(old, &copy));
        assert!(!title_only(old, old));
        assert!(!title_only(
            old,
            &retitled.replace("Wait 8 s.", "Wait 9 s.")
        ));
        assert!(!title_only(
            old,
            &retitled.replace("[events]", "[events, webhooks]")
        ));
    }

    #[test]
    fn an_edited_pending_version_keeps_the_document_it_revises() {
        let target = Uuid::new_v4();
        let pending = format!(
            "---\ntype: decision\ntitle: Retry\nsupabuild:\n  status: proposed\n  revises: {target}\n---\n# Retry\n\nThree times.\n"
        );
        let edited =
            as_proposal("---\ntype: decision\ntitle: Retry\n---\n# Retry\n\nFour times.\n")
                .unwrap();
        let kept = okf::parse(&keep_revises(&pending, &edited).unwrap()).unwrap();
        assert!(
            kept.links
                .iter()
                .any(|l| l.rel == okf::REVISES && okf::target_id(&l.target) == Some(target))
        );
        assert_eq!(kept.status, Some(okf::Status::Proposed));
        assert!(kept.body.contains("Four times."));
        // A plain proposal stays as written.
        let plain =
            "---\ntype: decision\ntitle: Retry\nsupabuild:\n  status: proposed\n---\n# Retry\n";
        assert_eq!(keep_revises(plain, &edited).unwrap(), edited);
    }
}
