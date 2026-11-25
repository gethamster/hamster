//! A proposal's revision line on a thread (`crate::thread_conversation`, kind `revision`) is a
//! real edit to that proposal: the publication changed its own text. Each line carries the
//! version it shows (`documentId` at `revision`) and the one before it (`previousDocumentId` at
//! `previousRevision`), so a reader can open both and compare them.
//!
//! Before this, every publication compared each pending version with the accepted document it
//! revises, which always differs, and so wrote a line for every pending version on a thread,
//! under whoever published anything. `repair` removes those lines once and gives the real ones
//! their two versions.
use super::*;
use std::collections::HashMap;

/// What a published file's new text replaced, as (document, text): its own earlier text when it
/// had one, else the document it revises (`subject`). `None` when its own text did not change:
/// a publication carries every file, and only a file whose text changed is a revision.
pub(crate) fn replaced<'a>(
    before: &[(Uuid, &'a str)],
    file: Uuid,
    content: &str,
    subject: Uuid,
) -> Option<(Uuid, &'a str)> {
    match before.iter().find(|(id, _)| *id == file) {
        Some((_, text)) if *text == content => None,
        Some(&(id, text)) => Some((id, text)),
        None => before
            .iter()
            .find(|(id, _)| *id == subject)
            .map(|&(id, text)| (id, text)),
    }
}

/// How many lines one pass of `repair` checks.
const BATCH: i64 = 200;
/// How long `repair` waits before it retries lines it could not check.
const RETRY: std::time::Duration = std::time::Duration::from_secs(600);

/// Checks each revision line recorded before lines carried their two versions, once: a line
/// whose publication did not change that proposal is removed; a real one gets its versions and
/// what changed against its previous version. Stops when none is left, or when a pass checks
/// none (storage is unavailable): the next start tries again.
pub async fn repair(state: AppState) {
    loop {
        match repair_pass(&state).await {
            Ok(Pass {
                kept,
                removed,
                left,
            }) => {
                if kept + removed > 0 {
                    tracing::info!(
                        kept,
                        removed,
                        left,
                        "Checked proposal revision lines on threads"
                    );
                }
                if left == 0 || kept + removed == 0 {
                    return;
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Checking proposal revision lines on threads is pending");
            }
        }
        tokio::time::sleep(RETRY).await;
    }
}

#[derive(Default)]
struct Pass {
    kept: usize,
    removed: usize,
    left: usize,
}

/// A published revision's files by id, with their objects.
type Files = HashMap<Uuid, ObjectRef>;

async fn repair_pass(state: &AppState) -> AppResult<Pass> {
    let rows = sqlx::query("SELECT id,project_id,subject_id,data FROM thread_activity WHERE kind='revision' AND subject_kind='document' AND NOT data ? 'previousRevision' ORDER BY created_at,id LIMIT $1")
        .bind(BATCH)
        .fetch_all(&state.pool)
        .await?;
    let storage = Storage::configured()?;
    let mut manifests: HashMap<(Uuid, Uuid), (Option<Uuid>, Files)> = HashMap::new();
    let mut pass = Pass::default();
    for row in &rows {
        let id: Uuid = row.get("id");
        let data: Value = row.get("data");
        let project: Option<Uuid> = row.get("project_id");
        let subject = row
            .get::<Option<String>, _>("subject_id")
            .and_then(|s| Uuid::parse_str(&s).ok());
        let revision = data["revision"]
            .as_str()
            .and_then(|r| Uuid::parse_str(r).ok());
        let (Some(project), Some(subject), Some(revision)) = (project, subject, revision) else {
            // Nothing to compare: keep the line as it is, and never check it again.
            keep(state, id, json!({"previousRevision": null})).await?;
            pass.kept += 1;
            continue;
        };
        let pending = data["pending"] == true;
        match check(
            state,
            &storage,
            &mut manifests,
            (project, subject, revision),
            pending,
        )
        .await
        {
            Ok(Some(versions)) => {
                keep(state, id, versions).await?;
                pass.kept += 1;
            }
            Ok(None) => {
                sqlx::query("DELETE FROM thread_activity WHERE id=$1")
                    .bind(id)
                    .execute(&state.pool)
                    .await?;
                pass.removed += 1;
            }
            Err(error) => {
                tracing::warn!(entry = %id, %error, "A proposal revision line could not be checked");
                pass.left += 1;
            }
        }
    }
    if rows.len() as i64 == BATCH {
        pass.left += 1;
    }
    Ok(pass)
}

async fn keep(state: &AppState, id: Uuid, patch: Value) -> AppResult<()> {
    sqlx::query("UPDATE thread_activity SET data=data||$2 WHERE id=$1")
        .bind(id)
        .bind(patch)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// The files of a published revision and its parent revision, read once per pass.
async fn files_at<'a>(
    state: &AppState,
    storage: &Storage,
    manifests: &'a mut HashMap<(Uuid, Uuid), (Option<Uuid>, Files)>,
    project: Uuid,
    revision: Uuid,
) -> AppResult<&'a (Option<Uuid>, Files)> {
    match manifests.entry((project, revision)) {
        std::collections::hash_map::Entry::Occupied(found) => Ok(found.into_mut()),
        std::collections::hash_map::Entry::Vacant(slot) => {
            let (_, manifest) = manifest_at(state, project, Some(revision), storage).await?;
            let files = manifest
                .files
                .into_iter()
                .map(|f| (f.id, f.object))
                .collect();
            Ok(slot.insert((manifest.parent_revision, files)))
        }
    }
}

/// The line's two versions and what changed between them, or `None` when the publication at
/// `revision` changed neither `subject` nor a pending version of it (`pending`: the line is about one).
async fn check(
    state: &AppState,
    storage: &Storage,
    manifests: &mut HashMap<(Uuid, Uuid), (Option<Uuid>, Files)>,
    (project, subject, revision): (Uuid, Uuid, Uuid),
    pending: bool,
) -> AppResult<Option<Value>> {
    let (parent, after) = files_at(state, storage, manifests, project, revision)
        .await?
        .clone();
    let before = match parent {
        Some(parent) => files_at(state, storage, manifests, project, parent)
            .await?
            .1
            .clone(),
        None => Files::new(),
    };
    // Only files whose object changed can be the revision; read just those.
    let mut changed: Vec<(Uuid, &ObjectRef)> = after
        .iter()
        .filter(|(id, object)| {
            before
                .get(id)
                .is_none_or(|was| was.sha256() != object.sha256())
        })
        .map(|(id, object)| (*id, object))
        .collect();
    // A pending line shows the pending version, so a file that revises `subject` comes first.
    changed.sort_by_key(|(id, _)| ((*id == subject) == pending, *id));
    for (file, object) in changed {
        let content =
            String::from_utf8(storage.read(object).await?).map_err(anyhow::Error::from)?;
        let revises = okf::parse(&content).ok().and_then(|c| {
            c.links
                .iter()
                .find(|l| l.rel == okf::REVISES)
                .and_then(|l| okf::target_id(&l.target))
        });
        if file != subject && revises != Some(subject) {
            continue;
        }
        let previous_id = if before.contains_key(&file) {
            file
        } else {
            subject
        };
        let previous = match before.get(&previous_id) {
            Some(object) => {
                String::from_utf8(storage.read(object).await?).map_err(anyhow::Error::from)?
            }
            None => String::new(),
        };
        let mut versions = crate::thread_conversation::what_changed(&previous, &content);
        versions["documentId"] = json!(file);
        versions["previousRevision"] = json!(parent);
        versions["previousDocumentId"] = json!(previous_id);
        return Ok(Some(versions));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::replaced;
    use uuid::Uuid;

    #[test]
    fn only_a_file_whose_own_text_changed_is_a_revision() {
        let (accepted, pending) = (Uuid::new_v4(), Uuid::new_v4());
        let before = [(accepted, "accepted text"), (pending, "pending v1")];
        // Someone published something else: the pending version is in the snapshot, unchanged.
        assert_eq!(replaced(&before, pending, "pending v1", accepted), None);
        // Its own text changed: compared with its own previous version, not the accepted one.
        assert_eq!(
            replaced(&before, pending, "pending v2", accepted),
            Some((pending, "pending v1"))
        );
        // A first pending version is compared with the document it revises.
        let fresh = Uuid::new_v4();
        assert_eq!(
            replaced(&before[..1], fresh, "pending v1", accepted),
            Some((accepted, "accepted text"))
        );
        // A proposal revised in place.
        assert_eq!(replaced(&before, accepted, "accepted text", accepted), None);
    }
}
