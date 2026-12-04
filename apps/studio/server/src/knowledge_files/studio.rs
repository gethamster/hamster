//! Studio's human knowledge surface: Markdown viewer, search, revision history and
//! decision controls. Reads use the same retrieval as MCP; decisions need a browser
//! session and project approval, never an agent grant.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use futures::{StreamExt, TryStreamExt};
use std::collections::HashMap;

pub(super) mod browse;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/projects/{project}/knowledge/search",
            get(browse::search),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/documents",
            get(browse::list).post(create),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/documents/{id}",
            get(document).patch(update),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/documents/{id}/shares",
            post(share),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/decisions",
            post(decide),
        )
}

async fn authority(state: &AppState, user: &CurrentUser, project: Uuid) -> AppResult<Uuid> {
    actor_authority(state, user.user_id, project).await
}

async fn actor_authority(state: &AppState, actor: Uuid, project: Uuid) -> AppResult<Uuid> {
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM resources WHERE id=$1 AND kind='project'")
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state.authz.check(actor, org, project, "read").await?;
    Ok(org)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateDocument {
    operation_id: String,
    id: Uuid,
    title: String,
    content: String,
}

fn document_file(input: &CreateDocument) -> AppResult<File> {
    let title = input.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(invalid("Enter a title of at most 200 characters."));
    }
    if input.content.trim().is_empty() || input.content.len() > 256 * 1024 {
        return Err(invalid("Enter document content of at most 256 KiB."));
    }
    let (mut metadata, body) =
        if input.content.starts_with("---\n") || input.content.starts_with("---\r\n") {
            okf::split(&input.content).map_err(invalid)?
        } else {
            (serde_yaml::Mapping::new(), input.content.clone())
        };
    if body.trim().is_empty() {
        return Err(invalid("Enter document content."));
    }
    metadata.insert("title".into(), title.into());
    if metadata
        .get("type")
        .and_then(serde_yaml::Value::as_str)
        .is_none()
    {
        metadata.insert("type".into(), "Reference".into());
    }
    // Importing text never imports an approval. Decision provenance can only
    // be written by the existing revision-bound human decision operation.
    super::acceptance::strip_lifecycle(&mut metadata, false);
    let yaml = serde_yaml::to_string(&metadata).map_err(anyhow::Error::from)?;
    let file = File {
        id: input.id,
        path: format!("documents/{}.md", input.id),
        content: format!("---\n{yaml}---\n{body}"),
    };
    validate(std::slice::from_ref(&file))?;
    Ok(file)
}

async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Json(input): Json<CreateDocument>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        create_with_storage(
            &state,
            user.user_id,
            project,
            input,
            &Storage::configured()?,
        )
        .await?,
    ))
}

pub(super) async fn create_with_storage(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    input: CreateDocument,
    storage: &Storage,
) -> AppResult<Value> {
    let org = actor_authority(state, actor, project).await?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    authorize(state, &authority, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let file = document_file(&input)?;

    // Match the original document in its exact publication, even if unrelated
    // documents have subsequently changed. Retries never create another item.
    let prior: Option<Uuid> = sqlx::query_scalar("SELECT revision FROM knowledge_file_publications WHERE project_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(project).bind(actor).bind(&input.operation_id).fetch_optional(&state.pool).await?;
    if let Some(revision) = prior {
        let matches = file_unchecked(state, project, revision, file.id, storage)
            .await?
            .is_some_and(|(path, content, _)| path == file.path && content == file.content);
        if !matches {
            return Err(AppError::Conflict(
                "This operation already created different content.".into(),
            ));
        }
        authorize_file(state, &authority, file.id, "read").await?;
        return Ok(json!({"id":file.id,"revision":revision}));
    }

    let revision = head(state, project).await?;
    // Preserve every existing file, including private records the creator is
    // not allowed to read. Only the new document is returned to the caller.
    let publication = match revision {
        Some(revision) => {
            let (_, manifest) = manifest_at(state, project, Some(revision), storage).await?;
            if manifest.files.iter().any(|existing| existing.id == file.id) {
                return Err(AppError::Conflict(
                    "This document already exists. Refresh before trying again.".into(),
                ));
            }
            Publish {
                operation_id: input.operation_id,
                expected_revision: Some(revision),
                files: None,
                changed: Some(vec![file]),
                removed: None,
                topic_optional: false,
            }
        }
        None => Publish {
            operation_id: input.operation_id,
            expected_revision: None,
            files: Some(vec![file]),
            changed: None,
            removed: None,
            topic_optional: false,
        },
    };
    let result = publish(state, &authority, publication, storage).await?;
    Ok(json!({"id":input.id,"revision":result["revision"]}))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct UpdateDocument {
    operation_id: String,
    expected_revision: Uuid,
    title: String,
    content: String,
}

fn updated_file(id: Uuid, path: String, original: &str, input: &UpdateDocument) -> AppResult<File> {
    let title = input.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        return Err(invalid("Enter a title of at most 200 characters."));
    }
    if input.content.trim().is_empty() || input.content.len() > 256 * 1024 {
        return Err(invalid("Enter document content of at most 256 KiB."));
    }
    let concept = okf::parse(original).map_err(invalid)?;
    if !matches!(concept.status, None | Some(okf::Status::Proposed)) {
        return Err(AppError::Conflict(
            "This document records a decision. Create a proposal instead of editing it.".into(),
        ));
    }
    let (mut metadata, _) = okf::split(original).map_err(invalid)?;
    metadata.insert("title".into(), title.into());
    let yaml = serde_yaml::to_string(&metadata).map_err(anyhow::Error::from)?;
    let file = File {
        id,
        path,
        content: format!("---\n{yaml}---\n{}", input.content),
    };
    validate(std::slice::from_ref(&file))?;
    Ok(file)
}

async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(input): Json<UpdateDocument>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        update_with_storage(
            &state,
            user.user_id,
            project,
            id,
            input,
            &Storage::configured()?,
        )
        .await?,
    ))
}

pub(super) async fn update_with_storage(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
    input: UpdateDocument,
    storage: &Storage,
) -> AppResult<Value> {
    let org = actor_authority(state, actor, project).await?;
    let authority = Authority {
        actor_id: actor,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    authorize(state, &authority, "edit").await?;
    authorize_file(state, &authority, id, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let original = load_unchecked(state, project, Some(input.expected_revision), storage).await?;
    let (_, path, content, _) = original
        .files
        .iter()
        .find(|entry| entry.0 == id)
        .ok_or(AppError::NotFound)?;
    let file = updated_file(id, path.clone(), content, &input)?;
    let files = original
        .files
        .into_iter()
        .map(|(old_id, path, content, _)| {
            if old_id == id {
                file.clone()
            } else {
                File {
                    id: old_id,
                    path,
                    content,
                }
            }
        })
        .collect();
    let result = publish(
        state,
        &authority,
        Publish {
            operation_id: input.operation_id,
            expected_revision: Some(input.expected_revision),
            files: Some(files),
            changed: None,
            removed: None,
            topic_optional: false,
        },
        storage,
    )
    .await?;
    Ok(json!({"id":id,"revision":result["revision"]}))
}

async fn run(
    state: &AppState,
    user: &CurrentUser,
    project: Uuid,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let org = authority(state, user, project).await?;
    let authority = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    match retrieval::execute(state, &authority, operation, &args, &Storage::configured()?).await {
        // An empty project has no head yet; show an empty corpus, not an error.
        Err(AppError::NotFound) if head(state, project).await?.is_none() => {
            Ok(json!({"revision":null,"results":[],"documents":[]}))
        }
        other => other,
    }
}

async fn document(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let revision = query.get("revision").and_then(|r| r.parse::<Uuid>().ok());
    let found = run(
        &state,
        &user,
        project,
        "knowledge.get",
        json!({"id":id,"revision":revision}),
    )
    .await?;
    // A lesson shows how it did on the threads it reached (`lesson_uses`).
    let mut found = super::lesson_uses::with_measure(&state, project, found).await;
    // A pending version of this document (`supabuild.revises`): it shows here, with its diff,
    // and is accepted or rejected from here.
    let pending = found["links"]["backlinks"].as_array().and_then(|links| {
        links
            .iter()
            .find(|link| link["rel"] == okf::REVISES && link["document"]["standing"] == "proposed")
    });
    let pending = pending
        .and_then(|link| link["document"]["id"].as_str())
        .map(str::to_owned);
    if let Some(id) = pending.as_deref() {
        // One the viewer may not read is left out, not an error for the whole page.
        if let Ok(read) = run(&state, &user, project, "knowledge.get", json!({"id":id})).await {
            let current = found["document"]["content"].as_str().unwrap_or_default();
            let content = read["document"]["content"].as_str().unwrap_or_default();
            found["pending"] = json!({
                "id":id,"revision":read["revision"],"content":content,
                "rationale":read["document"]["rationale"],
                "changes":crate::thread_conversation::what_changed(current, content),
                "reason":pending_reason(current, content),
            });
            if let Ok(pending) = id.parse::<Uuid>() {
                let written = history(&state, project, pending, &Storage::configured()?).await?;
                // The newest entry: who published the pending version's current text.
                if let Some(first) = written.as_array().and_then(|h| h.first()) {
                    found["pending"]["proposedBy"] =
                        json!({"actor":first["actor"],"actorId":first["actorId"],"at":first["at"]});
                }
            }
        }
    }
    let org = authority(&state, &user, project).await?;
    // Who proposed it, and who it waits on and was shared with, as `read knowledge/<id>` says.
    let found_with =
        retrieval::with_provenance(&state, project, found, &Storage::configured()?).await?;
    let found_with = origin_threads::with_threads(
        &state,
        &Authority {
            actor_id: user.user_id,
            org_id: org,
            project_id: project,
            grant: None,
            native: None,
        },
        found_with,
    )
    .await?;
    let mut found = with_discussion(&state, org, found_with).await?;
    found["sharedWith"] = json!(
        crate::thread_conversation::operations::shared_with(
            &mut *state.pool.acquire().await?,
            org,
            id
        )
        .await?
    );
    found["history"] = versions(&state, project, id, &Storage::configured()?).await?;
    // The history holds every version only while the project has no more publications than
    // its window; the page numbers versions only then, so a number never changes meaning.
    let publications: i64 =
        sqlx::query_scalar("SELECT count(*) FROM knowledge_file_publications WHERE project_id=$1")
            .bind(project)
            .fetch_one(&state.pool)
            .await?;
    found["historyComplete"] = json!(publications <= HISTORY_WINDOW as i64);
    found["receipts"] = acceptance::receipts(&state, project, id).await?;
    found["head"] = json!(head(&state, project).await?);
    found["canDecide"] = json!(
        state
            .authz
            .check(user.user_id, org, project, "approve")
            .await
            .is_ok()
    );
    let current = found["revision"] == found["head"];
    let editable_standing = matches!(
        found["document"]["standing"].as_str(),
        Some("reference" | "proposed")
    );
    let authority = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    found["canEdit"] = json!(
        current
            && editable_standing
            && authorize(&state, &authority, "edit").await.is_ok()
            && authorize_file(&state, &authority, id, "edit").await.is_ok()
    );
    let mut contributors = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in found["history"].as_array().into_iter().flatten() {
        if let Some(actor) = entry["actorId"].as_str()
            && seen.insert(actor.to_owned())
        {
            contributors.push(json!({"id":actor,"name":entry["actor"]}));
        }
    }
    found["contributors"] = json!(contributors);
    if let Some((thread_id, thread_title)) =
        crate::thread_conversation::document_thread_summary(&state, user.user_id, org, id).await?
    {
        found["thread"] = json!({"id": thread_id, "title": thread_title});
    }
    Ok(Json(found))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Share {
    operation_id: String,
    member_id: Uuid,
    note: Option<String>,
}

/// The Share button: shares the document with one teammate, as
/// `create knowledge/<documentId>/shares` does over MCP.
async fn share(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Json(input): Json<Share>,
) -> AppResult<Json<Value>> {
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    let read = run(&state, &user, project, "knowledge.get", json!({"id": id})).await?;
    let org = authority(&state, &user, project).await?;
    use crate::thread_conversation::operations::{ShareDocument, Sharer, share_document};
    let sharer = Sharer {
        actor: user.user_id,
        org,
        project,
    };
    let input = ShareDocument {
        id,
        operation_id: input.operation_id,
        member_id: input.member_id,
        note: input.note,
    };
    Ok(Json(share_document(&state, sharer, &read, input).await?))
}

/// Why a pending version changes the accepted text: its change note, or for one written before
/// versions had notes, what its rationale added to the accepted one's (one "Amended: …" run
/// per reason, as `okf::amendment_runs` splits them).
fn pending_reason(current: &str, pending: &str) -> Option<String> {
    if let Some(note) = okf::change_note(pending) {
        return Some(note);
    }
    let rationale = |text: &str| {
        okf::parse(text)
            .ok()
            .and_then(|c| c.rationale)
            .unwrap_or_default()
    };
    let (was, now) = (rationale(current), rationale(pending));
    let added = now.strip_prefix(was.trim()).unwrap_or(&now).trim();
    (!added.is_empty() && added != was.trim()).then(|| added.to_owned())
}

/// How many of the project's latest publications `history` reads.
pub(super) const HISTORY_WINDOW: usize = 100;
/// How many of those publications' manifests `history` reads from storage at once.
pub(super) const MANIFEST_READS: usize = 16;

/// Revisions at which this file's bytes changed, newest first. Each entry is the
/// earliest publication of those bytes, so the first names who wrote the current content.
/// Takes the caller's storage: configuring one is a large share of the read.
pub(super) async fn history(
    state: &AppState,
    project: Uuid,
    id: Uuid,
    storage: &Storage,
) -> AppResult<Value> {
    let mut found = histories(state, project, &[id], storage).await?;
    Ok(json!(found.remove(&id).unwrap_or_default()))
}

/// `history` with each version's `status` as its own text gave it then (`null` for reference
/// text), for the document page's version history. Reads one object per version.
async fn versions(
    state: &AppState,
    project: Uuid,
    id: Uuid,
    storage: &Storage,
) -> AppResult<Value> {
    let mut found = entries(state, project, &[id], storage).await?;
    let mut history = found.remove(&id).unwrap_or_default();
    let objects = history
        .iter_mut()
        .map(|entry| serde_json::from_value::<ObjectRef>(entry["object"].take()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(anyhow::Error::from)?;
    let texts: Vec<Vec<u8>> = futures::stream::iter(objects)
        .map(|object| {
            let storage = storage.clone();
            async move { storage.read(&object).await }
        })
        .buffered(MANIFEST_READS)
        .try_collect()
        .await?;
    let notes: Vec<Option<String>> = texts
        .iter()
        .map(|text| std::str::from_utf8(text).ok().and_then(okf::change_note))
        .collect();
    for (index, (entry, text)) in history.iter_mut().zip(&texts).enumerate() {
        let status = std::str::from_utf8(text)
            .ok()
            .and_then(|text| okf::parse(text).ok())
            .and_then(|concept| concept.status)
            .map(|status| status.as_str());
        let object = entry.as_object_mut().expect("history entries are objects");
        object.remove("object");
        object.insert("status".into(), json!(status));
        // A version's change note says why it changed; a later decision that only rewrote the
        // frontmatter carries the same note, so only the version that wrote it shows it.
        let note = &notes[index];
        if note.is_some() && notes.get(index + 1) != Some(note) {
            object.insert("reason".into(), json!(note));
        }
    }
    Ok(json!(history))
}

/// `history` for several files from one read of the publications' manifests.
pub(super) async fn histories(
    state: &AppState,
    project: Uuid,
    ids: &[Uuid],
    storage: &Storage,
) -> AppResult<HashMap<Uuid, Vec<Value>>> {
    let mut found = entries(state, project, ids, storage).await?;
    for entry in found.values_mut().flatten() {
        entry
            .as_object_mut()
            .expect("history entries are objects")
            .remove("object");
    }
    Ok(found)
}

/// `histories`, each entry also naming its content's stored `object`.
async fn entries(
    state: &AppState,
    project: Uuid,
    ids: &[Uuid],
    storage: &Storage,
) -> AppResult<HashMap<Uuid, Vec<Value>>> {
    // One row past the window says whether anything older exists, without reading it.
    let mut rows = sqlx::query("SELECT p.revision,p.actor_id,p.created_at,p.manifest_ref,u.name FROM knowledge_file_publications p JOIN users u ON u.id=p.actor_id WHERE p.project_id=$1 ORDER BY p.created_at DESC LIMIT $2")
        .bind(project)
        .bind(HISTORY_WINDOW as i64 + 1)
        .fetch_all(&state.pool)
        .await?;
    let full = rows.len() > HISTORY_WINDOW;
    rows.truncate(HISTORY_WINDOW);
    let references = rows
        .iter()
        .map(|row| serde_json::from_value::<ObjectRef>(row.get("manifest_ref")))
        .collect::<Result<Vec<_>, _>>()
        .map_err(anyhow::Error::from)?;
    // Manifests are immutable, so reading them at once and keeping their order changes
    // nothing but the wait: one storage round trip per batch, not per publication.
    let manifests: Vec<Vec<u8>> = futures::stream::iter(references)
        .map(|reference| {
            let storage = storage.clone();
            async move { storage.read(&reference).await }
        })
        .buffered(MANIFEST_READS)
        .try_collect()
        .await?;
    // Each manifest is walked once: its files land in the publications of the ids asked for,
    // and an id it doesn't hold gets `None` there.
    let wanted: HashMap<Uuid, usize> = ids.iter().enumerate().map(|(i, id)| (*id, i)).collect();
    let mut publications: Vec<Vec<Option<Value>>> =
        ids.iter().map(|_| Vec::with_capacity(rows.len())).collect();
    for (row, manifest) in rows.iter().zip(manifests) {
        let manifest: Manifest = serde_json::from_slice(&manifest).map_err(anyhow::Error::from)?;
        for file_publications in &mut publications {
            file_publications.push(None);
        }
        for file in &manifest.files {
            if let Some(&i) = wanted.get(&file.id) {
                *publications[i].last_mut().expect("pushed above") = Some(
                    json!({"revision":row.get::<Uuid,_>("revision"),"path":file.path,"contentSha256":file.object.sha256(),"object":file.object,"actorId":row.get::<Uuid,_>("actor_id"),"actor":row.get::<String,_>("name"),"at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")}),
                );
            }
        }
    }
    Ok(ids
        .iter()
        .copied()
        .zip(publications)
        .map(|(id, file_publications)| (id, changes(file_publications, full)))
        .collect())
}

/// Folds a file's entries in publications, newest first (`None` where a publication doesn't
/// hold the file), into the publications at which its bytes changed. When older publications
/// exist past the window (`full`) and its oldest publication holds the oldest bytes, an older
/// one may hold them too, so who first wrote them is unknown and that entry is left out.
fn changes(publications: Vec<Option<Value>>, full: bool) -> Vec<Value> {
    let mut history: Vec<Value> = Vec::new();
    let mut open = false;
    for publication in publications {
        open = publication.is_some();
        let Some(entry) = publication else { continue };
        match history.last_mut() {
            Some(last) if last["contentSha256"] == entry["contentSha256"] => *last = entry,
            _ => history.push(entry),
        }
    }
    if full && open {
        history.pop();
    }
    history
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecideRequest {
    operation_id: String,
    file_id: Uuid,
    revision: Uuid,
    action: String,
    #[serde(default)]
    rationale: String,
}

async fn decide(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(project): Path<Uuid>,
    Json(input): Json<DecideRequest>,
) -> AppResult<Json<Value>> {
    let org = authority(&state, &user, project).await?;
    let mut tx = state.pool.begin().await?;
    let result = acceptance::decide_tx(
        &state,
        &mut tx,
        user.user_id,
        org,
        project,
        None,
        &input.operation_id,
        acceptance::Decide {
            file_id: input.file_id,
            revision: input.revision,
            action: input.action,
            rationale: input.rationale,
        },
        acceptance::Channel::Studio,
    )
    .await?;
    tx.commit().await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_pending_reason_is_its_note_or_what_its_rationale_added() {
        let doc = |rationale: &str, extra: &str| {
            format!(
                "---\ntype: decision\ntitle: T\nsupabuild:\n  rationale: \"{rationale}\"\n{extra}---\nBody\n"
            )
        };
        let current = doc("Why.", "");
        assert_eq!(
            pending_reason(&current, &doc("Why.", "  change_note: Title says 8 s.\n")).as_deref(),
            Some("Title says 8 s.")
        );
        assert_eq!(
            pending_reason(&current, &doc("Why.\\n\\nAmended: Longer wait.", "")).as_deref(),
            Some("Amended: Longer wait.")
        );
        assert_eq!(pending_reason(&current, &doc("Why.", "")), None);
    }
    use super::*;

    fn input(content: &str) -> CreateDocument {
        CreateDocument {
            operation_id: "human-create".into(),
            id: Uuid::new_v4(),
            title: "Reference notes".into(),
            content: content.into(),
        }
    }

    #[test]
    fn human_documents_wrap_markdown_as_reference() {
        let input = input("# Café\n\nUnchanged body.\n");
        let file = document_file(&input).unwrap();
        let concept = okf::parse(&file.content).unwrap();
        assert_eq!(concept.title, "Reference notes");
        assert_eq!(concept.kind, "Reference");
        assert_eq!(concept.status, None);
        assert!(file.content.ends_with(&input.content));
        assert_eq!(file.path, format!("documents/{}.md", input.id));
    }

    #[test]
    fn imported_frontmatter_cannot_claim_approval() {
        let file = document_file(&input("---\ntype: Decision\ncustom: keep\nsupabuild:\n  status: accepted\n  decided_by: forged\n  decided_revision: forged\n  decided_via: mcp-app\n---\nA decision.\n")).unwrap();
        let concept = okf::parse(&file.content).unwrap();
        assert_eq!(concept.status, None);
        assert_eq!(concept.kind, "Decision");
        assert!(file.content.contains("custom: keep"));
        assert!(!file.content.contains("forged"));
        assert!(!file.content.contains("decided_via"), "{}", file.content);
        assert!(file.content.ends_with("A decision.\n"));
    }

    #[test]
    fn empty_oversized_and_malformed_documents_are_rejected() {
        for content in [
            "",
            "  \n",
            "---\ntype: Note\n---\n",
            "---\nnot closed",
            &"x".repeat(256 * 1024 + 1),
        ] {
            assert!(document_file(&input(content)).is_err());
        }
        let mut missing_title = input("Content");
        missing_title.title = " ".into();
        assert!(document_file(&missing_title).is_err());
        missing_title.title = "x".repeat(201);
        assert!(document_file(&missing_title).is_err());
    }

    /// Each change names the earliest publication of its bytes. When the window is full and
    /// its oldest publication still holds the oldest bytes, their first author may be older
    /// than the window, so that change is left out rather than credited to someone else.
    #[test]
    fn history_never_credits_bytes_older_than_its_window() {
        let at = |sha: &str, actor: &str| Some(json!({"contentSha256":sha,"actor":actor}));
        let actors = |history: Vec<Value>| -> Vec<String> {
            history
                .iter()
                .map(|e| e["actor"].as_str().unwrap().to_owned())
                .collect()
        };
        let publications = || {
            vec![
                at("b", "Jordan"),
                at("b", "Priya"),
                None,
                at("a", "Sarah"),
                at("a", "Marcus"),
            ]
        };
        assert_eq!(actors(changes(publications(), false)), ["Priya", "Marcus"]);
        assert_eq!(actors(changes(publications(), true)), ["Priya"]);
        let mut ended = publications();
        ended.push(None);
        assert_eq!(actors(changes(ended, true)), ["Priya", "Marcus"]);
        assert!(changes(vec![at("a", "Sarah"), at("a", "Marcus")], true).is_empty());
    }
}
