//! Thread artifacts are references to OKF files (ADR 0007). The artifact resource
//! shares the file's stable ID and carries authority and a version counter; its
//! content is always read from the exact published revision it is bound to.
use super::*;
use sqlx::{Postgres, Transaction};
use std::collections::HashMap;

pub const KINDS: [&str; 6] = ["brief", "criteria", "plan", "document", "decision", "scope"];

fn body_of(content: &str) -> String {
    okf::split(content)
        .map(|(_, body)| body)
        .unwrap_or_else(|_| content.to_owned())
}

/// Binds an existing published file to a thread as an artifact.
pub async fn link_in_transaction(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    file: Uuid,
    kind: &str,
) -> AppResult<Uuid> {
    if !KINDS.contains(&kind) {
        return Err(invalid("Unsupported artifact type."));
    }
    let project: Uuid = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT project_id FROM resources WHERE id=$1 AND org_id=$2",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::NotFound)?
    .ok_or_else(|| invalid("Artifacts are project knowledge; select a project thread."))?;
    let head: Uuid = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR SHARE",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?
    .flatten()
    .ok_or(AppError::NotFound)?;
    let snapshot = load_unchecked(state, project, Some(head), &Storage::configured()?).await?;
    let (_, path, content, object) = snapshot
        .files
        .iter()
        .find(|f| f.0 == file)
        .ok_or(AppError::NotFound)?;
    let title = okf::parse(content)
        .map(|c| c.title)
        .unwrap_or_default()
        .chars()
        .take(512)
        .collect::<String>();
    let existing: Option<Value> = sqlx::query_scalar("SELECT data FROM resources WHERE id=$1")
        .bind(file)
        .fetch_optional(&mut **tx)
        .await?;
    match existing {
        Some(data) if data["fileId"] == json!(file) && data["projectId"] == json!(project) => {}
        Some(_) => {
            return Err(AppError::Conflict(
                "This ID belongs to another resource.".into(),
            ));
        }
        None => {
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,$6)")
                .bind(file).bind(org).bind(project).bind(thread).bind(actor)
                .bind(json!({"format":"okf","title":title,"path":path,"fileId":file,"projectId":project,"revision":head,"contentSha256":object.sha256(),"deleted":false}))
                .execute(&mut **tx).await?;
        }
    }
    sqlx::query("INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,$3) ON CONFLICT (document_id) DO NOTHING")
        .bind(file)
        .bind(thread)
        .bind(kind)
        .execute(&mut **tx)
        .await?;
    Ok(file)
}

/// Advances linked artifact versions whose file content changed at a new head.
pub(super) async fn refresh(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    revision: Uuid,
    files: &[ManifestFile],
    titles: &HashMap<Uuid, String>,
) -> AppResult<()> {
    let rows = sqlx::query("SELECT id,data FROM resources WHERE project_id=$1 AND kind='document' AND data->>'format'='okf' FOR UPDATE")
        .bind(project)
        .fetch_all(&mut **tx)
        .await?;
    for row in rows {
        let id: Uuid = row.get("id");
        let data: Value = row.get("data");
        let patch = match files.iter().find(|f| f.id == id) {
            Some(f)
                if data["contentSha256"] != json!(f.object.sha256())
                    || data["path"] != json!(f.path)
                    || data["deleted"] == json!(true) =>
            {
                json!({"revision":revision,"contentSha256":f.object.sha256(),"path":f.path,"title":titles.get(&id).cloned().unwrap_or_default(),"deleted":false})
            }
            None if data["deleted"] != json!(true) => json!({"deleted":true,"deletedAt":revision}),
            _ => continue,
        };
        sqlx::query(
            "UPDATE resources SET data=data||$2,version=version+1,updated_at=now() WHERE id=$1",
        )
        .bind(id)
        .bind(patch)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn reference(state: &AppState, id: Uuid) -> AppResult<(Uuid, Value, i64)> {
    let row = sqlx::query("SELECT org_id,data,version FROM resources WHERE id=$1 AND kind='document' AND data->>'format'='okf'")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((row.get("org_id"), row.get("data"), row.get("version")))
}

/// Full content of the artifact's file at an exact revision.
pub async fn content_at(state: &AppState, id: Uuid, revision: Uuid) -> AppResult<String> {
    let (_, data, _) = reference(state, id).await?;
    let project = serde_json::from_value(data["projectId"].clone()).map_err(anyhow::Error::from)?;
    let snapshot = load_unchecked(state, project, Some(revision), &Storage::configured()?).await?;
    snapshot
        .files
        .into_iter()
        .find(|f| f.0 == id)
        .map(|f| f.2)
        .ok_or(AppError::NotFound)
}

/// Markdown body (without frontmatter) at an exact revision.
pub async fn body_at(state: &AppState, id: Uuid, revision: Uuid) -> AppResult<String> {
    Ok(body_of(&content_at(state, id, revision).await?))
}

pub async fn project(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let (org, data, version) = reference(state, id).await?;
    state.authz.check(actor, org, id, "read").await?;
    let revision: Uuid =
        serde_json::from_value(data["revision"].clone()).map_err(anyhow::Error::from)?;
    let content = content_at(state, id, revision).await?;
    let mut value = data;
    value["id"] = json!(id);
    value["documentId"] = json!(id);
    value["knowledgeRevision"] = json!(revision);
    value["version"] = json!(version);
    value["sequence"] = json!(version);
    value["body"] = json!(body_of(&content));
    value["content"] = json!(content);
    let mut permissions = serde_json::Map::new();
    for action in ["read", "comment", "review", "approve"] {
        let allowed = state.authz.check(actor, org, id, action).await.is_ok();
        permissions.insert(action.to_owned(), json!(allowed));
    }
    // Content changes only through agent-authored files and publication.
    permissions.insert("edit".into(), json!(false));
    value["permissions"] = Value::Object(permissions);
    Ok(value)
}

/// The exact knowledge revision an artifact is currently bound to, under lock.
pub async fn checkpoint_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> AppResult<Uuid> {
    let data: Value = sqlx::query_scalar("SELECT data FROM resources WHERE id=$1 AND kind='document' AND data->>'format'='okf' FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if data["deleted"] == json!(true) {
        return Err(AppError::Conflict(
            "The artifact's file was removed from published knowledge.".into(),
        ));
    }
    serde_json::from_value(data["revision"].clone()).map_err(|e| anyhow::Error::from(e).into())
}

/// Published revisions at which this file's content changed, newest first.
pub async fn list_revisions(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let (org, data, _) = reference(state, id).await?;
    state.authz.check(actor, org, id, "read").await?;
    let project: Uuid =
        serde_json::from_value(data["projectId"].clone()).map_err(anyhow::Error::from)?;
    let storage = Storage::configured()?;
    let rows = sqlx::query("SELECT revision,actor_id,created_at,manifest_ref FROM knowledge_file_publications WHERE project_id=$1 ORDER BY created_at DESC LIMIT 100")
        .bind(project)
        .fetch_all(&state.pool)
        .await?;
    let mut history: Vec<Value> = Vec::new();
    for row in rows {
        let reference: ObjectRef =
            serde_json::from_value(row.get("manifest_ref")).map_err(anyhow::Error::from)?;
        let manifest: Manifest = serde_json::from_slice(&storage.read(&reference).await?)
            .map_err(anyhow::Error::from)?;
        let Some(file) = manifest.files.iter().find(|f| f.id == id) else {
            continue;
        };
        let entry = json!({"id":row.get::<Uuid,_>("revision"),"revision":row.get::<Uuid,_>("revision"),"path":file.path,"contentSha256":file.object.sha256(),"actorId":row.get::<Uuid,_>("actor_id"),"createdAt":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at")});
        // Older publications carrying identical bytes collapse into the earliest one.
        match history.last_mut() {
            Some(last) if last["contentSha256"] == entry["contentSha256"] => *last = entry,
            _ => history.push(entry),
        }
    }
    Ok(json!(history))
}

pub async fn get_revision(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    revision: Uuid,
) -> AppResult<Value> {
    let (org, _, _) = reference(state, id).await?;
    state.authz.check(actor, org, id, "read").await?;
    let content = content_at(state, id, revision).await?;
    Ok(
        json!({"id":revision,"revision":revision,"documentId":id,"body":body_of(&content),"content":content}),
    )
}

/// Body of a thread's brief artifact at the exact revision a build recorded.
/// Legacy Yjs bindings no longer resolve and yield none rather than a substitute.
pub async fn frozen_brief(
    state: &AppState,
    thread: Uuid,
    versions: &Value,
) -> AppResult<Option<String>> {
    let brief: Option<Uuid> = sqlx::query_scalar(
        "SELECT document_id FROM workspace_artifacts WHERE thread_id=$1 AND kind='brief' ORDER BY created_at LIMIT 1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some(brief) = brief else { return Ok(None) };
    for version in versions.as_array().into_iter().flatten() {
        if version["documentId"] != json!(brief) {
            continue;
        }
        let Some(revision) = version["revision"].as_str().and_then(|r| r.parse().ok()) else {
            return Ok(None);
        };
        return match body_at(state, brief, revision).await {
            Ok(body) => Ok(Some(body)),
            Err(AppError::NotFound) => Ok(None),
            Err(error) => Err(error),
        };
    }
    Ok(None)
}

/// Test fixture: publish one OKF file into the thread's project and link it.
#[cfg(test)]
pub async fn fixture(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    kind: &str,
    title: &str,
    body: &str,
) -> AppResult<(Uuid, Uuid)> {
    let project: Uuid =
        sqlx::query_scalar::<_, Option<Uuid>>("SELECT project_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let file = Uuid::new_v4();
    let content = format!("---\ntype: Document\ntitle: {title:?}\n---\n{body}");
    let revision = apply_system(
        state,
        project,
        actor,
        &format!("fixture-{file}"),
        vec![(file, format!("fixtures/{file}.md"), content)],
        &Storage::configured()?,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    link_in_transaction(state, &mut tx, actor, org, thread, file, kind).await?;
    tx.commit().await?;
    Ok((file, revision))
}
