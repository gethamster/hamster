//! Chief follows the current object references, ordered by the publication that last
//! changed each one. The head lock serializes writers, including a first seed for a
//! project that was last published by an older Studio.
use super::{
    AppResult, Authority, ManifestFile, Storage, authorize, invalid, manifest_at, readable_files,
};
use crate::{AppState, error::AppError};
use base64::Engine;
use futures::{StreamExt, TryStreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn index(
    conn: &mut sqlx::PgConnection,
    project: Uuid,
    revision: Uuid,
    files: &[ManifestFile],
) -> AppResult<()> {
    let version: i64 = sqlx::query_scalar(
        "UPDATE knowledge_file_heads SET indexed_revision=$2,change_version=change_version+1 WHERE project_id=$1 RETURNING change_version"
    ).bind(project).bind(revision).fetch_one(&mut *conn).await?;
    sqlx::query(
        "WITH published AS MATERIALIZED (
           SELECT * FROM jsonb_to_recordset($3) AS entry(id uuid,path text,object jsonb)
         ), removed AS (
           UPDATE knowledge_project_files f SET version=$2,path=NULL,object_ref=NULL
           WHERE project_id=$1 AND path IS NOT NULL AND NOT EXISTS (SELECT FROM published p WHERE p.id=f.id)
         )
         INSERT INTO knowledge_project_files AS f (project_id,id,version,path,object_ref)
         SELECT $1,id,$2,path,object FROM published
         ON CONFLICT (project_id,id) DO UPDATE SET version=$2,path=excluded.path,object_ref=excluded.object_ref
         WHERE f.path IS DISTINCT FROM excluded.path OR f.object_ref->>'sha256' IS DISTINCT FROM excluded.object_ref->>'sha256'"
    ).bind(project).bind(version).bind(serde_json::to_value(files).map_err(anyhow::Error::from)?).execute(conn).await?;
    Ok(())
}

async fn head(
    state: &AppState,
    project: Uuid,
    storage: &Storage,
) -> AppResult<(Option<Uuid>, i64)> {
    loop {
        let row:Option<(Option<Uuid>,Option<Uuid>,i64)>=sqlx::query_as(
            "SELECT revision,indexed_revision,change_version FROM knowledge_file_heads WHERE project_id=$1"
        ).bind(project).fetch_optional(&state.pool).await?;
        let Some((Some(revision), indexed, version)) = row else {
            return Ok((None, 0));
        };
        if indexed == Some(revision) {
            return Ok((Some(revision), version));
        }
        let (_, manifest) = manifest_at(state, project, Some(revision), storage).await?;
        let mut tx = state.pool.begin().await?;
        let seed=sqlx::query_scalar::<_,Uuid>("SELECT revision FROM knowledge_file_heads WHERE project_id=$1 AND revision=$2 AND indexed_revision IS DISTINCT FROM revision FOR UPDATE")
            .bind(project).bind(revision).fetch_optional(&mut *tx).await?;
        if seed.is_some() {
            index(&mut tx, project, revision, &manifest.files).await?;
        }
        tx.commit().await?;
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Cursor {
    version: i64,
    id: Option<String>,
    offset: usize,
}

/// Use base64 so even a document made entirely of escapable characters fits the relay.
/// A large document resumes inside the same row. A page never commits a partial cursor
/// to the agent's index.
pub(super) async fn read(
    state: &AppState,
    grant: &Authority<'_>,
    storage: &Storage,
    cursor: Cursor,
    pinned: Option<Uuid>,
) -> AppResult<Value> {
    authorize(state, grant, "read").await?;
    let (revision, version) = head(state, grant.project_id, storage).await?;
    if pinned.is_some() && pinned != revision {
        return Err(AppError::Conflict(
            "Knowledge changed during the read. Try again.".into(),
        ));
    }
    let mut result =
        json!({"revision":revision,"version":version,"files":[],"gone":[],"next":null});
    let boundary = match cursor.id.as_deref() {
        Some(id) => {
            crate::project_file_cursor::open(state, grant.project_id, "knowledge", id).await?
        }
        None => Uuid::nil(),
    };
    if cursor.version == version && boundary == Uuid::max() {
        result["policyRevision"] =
            json!(crate::project_file_cursor::policy(state, grant.org_id).await?);
        return Ok(result);
    }
    let rows:Vec<(i64,Uuid,Option<String>,Option<Value>)>=sqlx::query_as(
        "SELECT version,id,path,object_ref FROM knowledge_project_files WHERE project_id=$1 AND (version,id)>=($2,$3) AND version<=$4 ORDER BY version,id LIMIT 129"
    ).bind(grant.project_id).bind(cursor.version).bind(boundary).bind(version).fetch_all(&state.pool).await?;
    let allowed = readable_files(state, grant, rows.iter().map(|r| r.1).collect()).await?;
    let mut items = futures::stream::iter(rows)
        .map(|(version, id, path, object)| {
            let visible = allowed.contains(&id);
            async move {
                let bytes = match object {
                    Some(object) if visible => Some(
                        storage
                            .read(&serde_json::from_value(object).map_err(anyhow::Error::from)?)
                            .await?,
                    ),
                    _ => None,
                };
                Ok::<_, AppError>((version, id, path, bytes))
            }
        })
        .buffered(12);
    let mut remaining = 384 * 1024;
    let mut files = Vec::new();
    let mut gone = Vec::new();
    while let Some((v, id, path, bytes)) = items.try_next().await? {
        let offset = if id == boundary { cursor.offset } else { 0 };
        if remaining == 0 || files.len() + gone.len() >= 128 {
            result["next"] = json!({"version":v,"id":crate::project_file_cursor::seal(state,grant.project_id,"knowledge",id).await?,"offset":offset});
            break;
        }
        let Some(bytes) = bytes else {
            // An older Chief only understands literal IDs. Preserve ordinary
            // deletions for it, but never disclose the ID of a denied resource.
            gone.push(if allowed.contains(&id) {
                id
            } else {
                crate::project_file_cursor::removal(id)
            });
            continue;
        };
        if offset > bytes.len() {
            return Err(invalid("Start the knowledge read again."));
        }
        let end = bytes.len().min(offset + remaining);
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes[offset..end]);
        files.push(
            json!({"id":id,"path":path,"data":data,"offset":offset,"complete":end==bytes.len()}),
        );
        remaining -= end - offset;
        if end < bytes.len() {
            result["next"] = json!({"version":v,"id":crate::project_file_cursor::seal(state,grant.project_id,"knowledge",id).await?,"offset":end});
            break;
        }
    }
    authorize(state, grant, "read").await?;
    result["policyRevision"] =
        json!(crate::project_file_cursor::policy(state, grant.org_id).await?);
    result["files"] = json!(files);
    result["gone"] = json!(gone);
    Ok(result)
}
