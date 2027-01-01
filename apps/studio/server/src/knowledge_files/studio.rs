//! Studio's human knowledge surface: Markdown viewer, search, revision history and
//! decision controls. Reads use the same retrieval as MCP; decisions need a browser
//! session and project approval, never an agent grant.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    routing::{get, post},
};
use futures::{StreamExt, TryStreamExt};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

pub(super) mod browse;
mod maintenance;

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
            "/api/v1/projects/{project}/knowledge/maintenance",
            get(maintenance::settings).put(maintenance::update),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/maintenance/run",
            post(maintenance::run_now),
        )
        .route(
            "/api/v1/projects/{project}/knowledge/maintenance/{review}/undo",
            post(maintenance::undo),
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
    headers: HeaderMap,
    Path((project, id)): Path<(Uuid, Uuid)>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Response> {
    let org = authority(&state, &user, project).await?;
    let viewer = Authority {
        actor_id: user.user_id,
        org_id: org,
        project_id: project,
        grant: None,
        native: None,
    };
    let storage = Storage::configured()?;
    let revision = query.get("revision").and_then(|r| r.parse::<Uuid>().ok());
    let found = match retrieval::execute(
        &state,
        &viewer,
        "knowledge.get",
        &json!({"id":id,"revision":revision}),
        &storage,
    )
    .await
    {
        // An empty project has no head yet; show an empty corpus, not an error.
        Err(AppError::NotFound) if head(&state, project).await?.is_none() => {
            json!({"revision":null,"results":[],"documents":[]})
        }
        other => other?,
    };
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
    let mut history_ids = vec![id];
    let mut pending_uuid = None;
    if let Some(pending_id) = pending.as_deref() {
        // One the viewer may not read is left out, not an error for the whole page.
        if let Ok(read) = retrieval::execute(
            &state,
            &viewer,
            "knowledge.get",
            &json!({"id":pending_id}),
            &storage,
        )
        .await
        {
            let current = found["document"]["content"].as_str().unwrap_or_default();
            let content = read["document"]["content"].as_str().unwrap_or_default();
            found["pending"] = json!({
                "id":pending_id,"revision":read["revision"],"content":content,
                "rationale":read["document"]["rationale"],
                "linkWarning":read["document"]["linkWarning"],
                "changes":crate::thread_conversation::what_changed(current, content),
                "reason":pending_reason(current, content),
            });
            if let Ok(parsed) = pending_id.parse::<Uuid>() {
                pending_uuid = Some(parsed);
                if parsed != id {
                    history_ids.push(parsed);
                }
            }
        }
    }
    let HistoryWindow {
        files: mut history_map,
        complete: history_complete,
        publications,
    } = histories_with_completeness(&state, project, &history_ids, &storage).await?;
    if let Some(parsed) = pending_uuid {
        let written = if parsed == id {
            history_map.get(&id)
        } else {
            history_map.get(&parsed)
        };
        if let Some(first) = written.and_then(|h| h.first()) {
            found["pending"]["proposedBy"] =
                json!({"actor":first["actor"],"actorId":first["actorId"],"at":first["at"]});
        }
    }
    let raw_history = history_map.remove(&id).unwrap_or_default();
    let receipts = acceptance::receipts(&state, project, id).await?;
    // Who proposed it, from the history already read above (zero extra manifest reads).
    found["proposedBy"] = if found["document"]["standing"] == "proposed" {
        let sha = digest(
            found["document"]["content"]
                .as_str()
                .unwrap_or_default()
                .as_bytes(),
        );
        raw_history
            .iter()
            .find(|entry| entry["contentSha256"] == sha.as_str())
            .map_or(
                Value::Null,
                |entry| json!({"actor":entry["actor"],"actorId":entry["actorId"],"at":entry["at"]}),
            )
    } else {
        Value::Null
    };
    let found_with = origin_threads::with_threads(&state, &viewer, found).await?;
    let mut found = with_discussion(&state, org, found_with).await?;
    found["sharedWith"] = json!(
        crate::thread_conversation::operations::shared_with(
            &mut *state.pool.acquire().await?,
            org,
            id
        )
        .await?
    );
    found["history"] = versions_lazy(raw_history, &found, &receipts);
    // The history holds every version only while the project has no more publications than
    // its window; the page numbers versions only then, so a number never changes meaning.
    found["historyComplete"] = json!(history_complete);
    found["receipts"] = receipts;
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
    found["canEdit"] = json!(
        current
            && editable_standing
            && authorize(&state, &viewer, "edit").await.is_ok()
            && authorize_file(&state, &viewer, id, "edit").await.is_ok()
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
    if current
        && found["canDecide"] == true
        && (pending_uuid.is_some() || found["document"]["standing"] == "proposed")
        && let Some((thread, _)) = crate::thread_conversation::document_thread_summary(
            &state,
            user.user_id,
            org,
            pending_uuid.unwrap_or(id),
        )
        .await?
    {
        found["build"] = build::choices(&state, user.user_id, org, project, thread).await?;
    }
    // Version previews read the document text only. An unavailable Source
    // record must not prevent the reader from opening their document.
    if revision.is_none()
        && (found["document"]["standing"] == "accepted"
            || found["document"]["type"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("decision")))
    {
        match crate::source::changes::verdict_usage::for_document(
            &state,
            user.user_id,
            org,
            project,
            id,
        )
        .await
        {
            Ok(mut uses) if !uses.is_empty() => {
                resolve_contract_edits(&mut uses, &found["history"], &publications);
                found["contractUses"] = Value::Array(uses);
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, %id, "Could not read the document's contract citations")
            }
        }
    }
    let (bytes, etag) = crate::http_etag::serialize_and_etag(user.user_id, &found)?;
    Ok(crate::http_etag::conditional_bytes_response(
        &headers, bytes, etag,
    ))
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

/// Lightweight version metadata for the document page's version history. Never reads
/// historical version bodies from storage: populates `status` and `reason` for the already-
/// loaded revision from `found`, and infers historical `status` from `receipts` when present.
/// Full historical bodies are fetched on demand via `GET /knowledge/documents/{id}?revision=...`.
fn versions_lazy(mut history: Vec<Value>, found: &Value, receipts: &Value) -> Value {
    let loaded_revision = found["revision"].as_str();
    let loaded_status = found["document"]["status"].clone();
    let loaded_note = found["document"]["content"]
        .as_str()
        .and_then(okf::change_note);
    let receipt_status: HashMap<&str, &str> = receipts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|receipt| {
            let rev = receipt["revision"].as_str()?;
            let status = match receipt["action"].as_str()? {
                "accept" => "accepted",
                "reject" => "rejected",
                "retire" => "retired",
                _ => return None,
            };
            Some((rev, status))
        })
        .collect();
    for entry in &mut history {
        let Some(object) = entry.as_object_mut() else {
            continue;
        };
        object.remove("object");
        let entry_rev = object.get("revision").and_then(Value::as_str);
        if entry_rev.is_some() && entry_rev == loaded_revision {
            object.insert("status".into(), loaded_status.clone());
            if let Some(note) = loaded_note.as_deref() {
                object.insert("reason".into(), json!(note));
            }
        } else {
            let status = entry_rev.and_then(|rev| receipt_status.get(rev).copied());
            object.insert("status".into(), json!(status));
        }
    }
    json!(history)
}

type ManifestCacheKey = (String, String, String, String);
type ManifestCache = Mutex<(
    HashMap<ManifestCacheKey, Arc<Manifest>>,
    VecDeque<ManifestCacheKey>,
)>;
static PARSED_MANIFESTS: OnceLock<ManifestCache> = OnceLock::new();
const MAX_PARSED_MANIFESTS: usize = 512;

fn cached_manifest(key: &ManifestCacheKey) -> Option<Arc<Manifest>> {
    let cache = PARSED_MANIFESTS.get_or_init(Default::default);
    cache.lock().ok()?.0.get(key).cloned()
}

fn retain_manifest(key: ManifestCacheKey, manifest: Arc<Manifest>) {
    let cache = PARSED_MANIFESTS.get_or_init(Default::default);
    let Ok(mut guard) = cache.lock() else {
        return;
    };
    if guard.0.contains_key(&key) {
        return;
    }
    while guard.0.len() >= MAX_PARSED_MANIFESTS {
        let Some(oldest) = guard.1.pop_front() else {
            break;
        };
        guard.0.remove(&oldest);
    }
    guard.1.push_back(key.clone());
    guard.0.insert(key, manifest);
}

/// `history` for several files from one read of the publications' manifests.
pub(super) async fn histories(
    state: &AppState,
    project: Uuid,
    ids: &[Uuid],
    storage: &Storage,
) -> AppResult<HashMap<Uuid, Vec<Value>>> {
    Ok(histories_with_completeness(state, project, ids, storage)
        .await?
        .files)
}

struct HistoryWindow {
    files: HashMap<Uuid, Vec<Value>>,
    complete: bool,
    publications: Vec<Uuid>,
}

/// Contract pins name project snapshots. The visible history contains only
/// edits to this file. Keep the pin and identify the last edit at that point,
/// leaving older snapshots unresolved when the history window omits the edit.
fn resolve_contract_edits(uses: &mut [Value], history: &Value, publications: &[Uuid]) {
    let mut edits = history.as_array().into_iter().flatten().rev().peekable();
    let mut current = None;
    let mut by_snapshot = HashMap::new();
    for snapshot in publications.iter().rev() {
        let snapshot = snapshot.to_string();
        if let Some(edit) = edits.next_if(|entry| entry["revision"] == snapshot) {
            current = Some(&edit["revision"]);
        }
        if let Some(revision) = current {
            by_snapshot.insert(snapshot, revision);
        }
    }
    for citation in uses {
        if let Some(pin) = citation["revision"].as_str()
            && let Some(&edit) = by_snapshot.get(pin)
        {
            citation["documentRevision"] = edit.clone();
        }
    }
}

async fn histories_with_completeness(
    state: &AppState,
    project: Uuid,
    ids: &[Uuid],
    storage: &Storage,
) -> AppResult<HistoryWindow> {
    let mut window = entries(state, project, ids, storage).await?;
    for entry in window.files.values_mut().flatten() {
        entry
            .as_object_mut()
            .expect("history entries are objects")
            .remove("object");
    }
    Ok(window)
}

/// `histories`, each entry also naming its content's stored `object`, plus whether the
/// history window covers every publication of the project.
async fn entries(
    state: &AppState,
    project: Uuid,
    ids: &[Uuid],
    storage: &Storage,
) -> AppResult<HistoryWindow> {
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
    // Manifests are immutable, so parsed manifests are reused from memory and uncached ones
    // are read in bounded parallel batches.
    let manifests: Vec<Arc<Manifest>> = futures::stream::iter(references)
        .map(|reference| {
            let storage = storage.clone();
            async move {
                let key = reference.cache_key();
                if let Some(parsed) = cached_manifest(&key) {
                    return Ok::<_, AppError>(parsed);
                }
                let bytes = storage.read(&reference).await?;
                let parsed = Arc::new(
                    serde_json::from_slice::<Manifest>(&bytes).map_err(anyhow::Error::from)?,
                );
                retain_manifest(key, parsed.clone());
                Ok(parsed)
            }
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
        let actor: Uuid = row.get("actor_id");
        for file_publications in &mut publications {
            file_publications.push(None);
        }
        for file in &manifest.files {
            if let Some(&i) = wanted.get(&file.id) {
                let mut version = json!({
                    "revision": row.get::<Uuid, _>("revision"), "path": file.path,
                    "contentSha256": file.object.sha256(), "object": file.object,
                    "actorId": actor, "actor": row.get::<String, _>("name"),
                    "at": row.get::<chrono::DateTime<chrono::Utc>, _>("created_at")
                });
                if actor == super::maintenance::ACTOR {
                    version["maintenance"] = json!(true);
                    version["actor"] = json!(super::maintenance::DISPLAY_NAME);
                }
                *publications[i].last_mut().expect("pushed above") = Some(version);
            }
        }
    }
    Ok(HistoryWindow {
        files: ids
            .iter()
            .copied()
            .zip(publications)
            .map(|(id, file_publications)| (id, changes(file_publications, full)))
            .collect(),
        complete: !full,
        publications: rows.iter().map(|row| row.get("revision")).collect(),
    })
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
    build: Option<build::Request>,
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
    if let Some(request) = input.build {
        let org = authority(&state, &user, project).await?;
        let grant_id = crate::team_work::web_grant_id(&state, user.user_id, org, project).await?;
        let grant = agent_access::active_grant(&state, grant_id, project).await?;
        if grant.actor_id != user.user_id || grant.org_id != org {
            return Err(AppError::Forbidden);
        }
        return build::accept(
            &state,
            &grant,
            &input.operation_id,
            acceptance::Decide {
                file_id: input.file_id,
                revision: input.revision,
                action: input.action,
                rationale: input.rationale,
            },
            acceptance::Channel::Studio,
            request,
        )
        .await
        .map(Json);
    }
    let org = authority(&state, &user, project).await?;
    let file_id = input.file_id;
    let action = input.action.clone();
    let rationale = input.rationale.clone();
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
    crate::chat::unfurl::mark_dirty(&state.pool, "knowledge", file_id).await;
    crate::chat::alignment::on_proposal_decided(
        &state.pool,
        org,
        project,
        file_id,
        Some(user.user_id),
        &action,
        &rationale,
    )
    .await;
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

    #[test]
    fn contract_snapshots_resolve_to_the_edit_visible_at_that_time() {
        let [latest, pin, original, truncated, outside] = std::array::from_fn(|_| Uuid::new_v4());
        let history = json!([{"revision":latest},{"revision":original}]);
        let mut uses =
            [pin, latest, truncated, outside].map(|revision| json!({"revision":revision}));
        resolve_contract_edits(&mut uses, &history, &[latest, pin, original, truncated]);
        assert_eq!(uses[0], json!({"revision":pin,"documentRevision":original}));
        assert_eq!(uses[1]["documentRevision"], latest.to_string());
        assert!(uses[2].get("documentRevision").is_none());
        assert!(uses[3].get("documentRevision").is_none());
    }

    #[test]
    fn versions_lazy_populates_loaded_and_receipt_status_without_storage_reads() {
        let rev_current = Uuid::new_v4().to_string();
        let rev_accepted = Uuid::new_v4().to_string();
        let rev_older = Uuid::new_v4().to_string();
        let raw_history = vec![
            json!({"revision": rev_current, "path": "doc.md", "actor": "Alice", "at": "2026-12-05T03:00:00Z"}),
            json!({"revision": rev_accepted, "path": "doc.md", "actor": "Bob", "at": "2026-12-05T02:00:00Z"}),
            json!({"revision": rev_older, "path": "doc.md", "actor": "Carol", "at": "2026-12-05T01:00:00Z"}),
        ];
        let found = json!({
            "revision": rev_current,
            "document": {
                "status": "proposed",
                "content": "---\ntype: decision\ntitle: T\nsupabuild:\n  status: proposed\n  change_note: Clarify cache TTL.\n---\nBody\n"
            }
        });
        let receipts = json!([
            {"revision": rev_accepted, "action": "accept"}
        ]);
        let lazy = versions_lazy(raw_history, &found, &receipts);
        let list = lazy.as_array().expect("history array");
        assert_eq!(list.len(), 3);
        assert_eq!(list[0]["status"], "proposed");
        assert_eq!(list[0]["reason"], "Clarify cache TTL.");
        assert_eq!(list[1]["status"], "accepted");
        assert!(list[1].get("reason").is_none());
        assert!(list[2]["status"].is_null());
        assert!(list[2].get("reason").is_none());
    }
}
