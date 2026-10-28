//! Filesystem OKF publication, separate from the Yjs document system.
//! PostgreSQL stores only heads/receipts and exact S3 references, never file bytes.
pub(crate) mod acceptance;
mod drafts;
mod storage;
#[cfg(test)]
mod tests;
use crate::{
    AppState,
    agent_access::{self, Grant},
    error::{AppError, AppResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeSet;
use storage::ObjectRef;
pub use storage::Storage;
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct File {
    id: Uuid,
    path: String,
    content: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    operation_id: String,
    expected_revision: Option<Uuid>,
    files: Vec<File>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    revision: Option<Uuid>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    project_id: Uuid,
    revision: Uuid,
    parent_revision: Option<Uuid>,
    files: Vec<ManifestFile>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestFile {
    id: Uuid,
    path: String,
    object: ObjectRef,
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn invalid(message: &str) -> AppError {
    AppError::Invalid(message.into())
}

fn validate(files: &[File]) -> AppResult<()> {
    if files.is_empty() || files.len() > 128 {
        return Err(invalid(
            "Publish between 1 and 128 files as a complete snapshot.",
        ));
    }
    let mut paths = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut total = 0;
    for file in files {
        if file.path.len() > 512
            || !file.path.ends_with(".md")
            || file.path.starts_with('/')
            || file.path.contains(['\\', '\0'])
            || file
                .path
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            || !paths.insert(&file.path)
            || !ids.insert(file.id)
        {
            return Err(invalid(
                "Knowledge IDs and relative Markdown paths must be unique and scoped.",
            ));
        }
        if matches!(file.path.rsplit('/').next(), Some("index.md" | "log.md")) {
            return Err(invalid(
                "Reserved OKF index.md and log.md paths are not concept documents; this endpoint publishes concepts only.",
            ));
        }
        total += file.content.len();
        if total > 1024 * 1024 {
            return Err(invalid("Knowledge snapshot exceeds 1 MiB."));
        }
        // Preserve the original UTF-8 bytes, including unknown provenance/extension fields.
        let normalized = file.content.replace("\r\n", "\n");
        let rest = normalized
            .strip_prefix("---\n")
            .ok_or_else(|| invalid("OKF requires YAML frontmatter."))?;
        let (yaml, _) = rest
            .split_once("\n---\n")
            .ok_or_else(|| invalid("OKF frontmatter is not closed."))?;
        let metadata: serde_yaml::Value =
            serde_yaml::from_str(yaml).map_err(|_| invalid("Invalid OKF YAML frontmatter."))?;
        if !metadata.is_mapping()
            || metadata["type"]
                .as_str()
                .is_none_or(|t| t.trim().is_empty())
        {
            return Err(invalid("OKF concept frontmatter requires a nonempty type."));
        }
        // These are content claims only. They never assign acceptance or access rights.
    }
    Ok(())
}

/// Called only after the owning external-agent boundary admits and guards the grant.
pub async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let storage = Storage::configured()?;
    execute_with_storage(state, grant, operation, args, &storage).await
}

/// Trusted identity supplied by either the existing grant boundary or native context.
struct Authority<'a> {
    actor_id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    grant: Option<&'a Grant>,
    native: Option<&'a crate::intelligence::ExecutionContext>,
}
impl<'a> From<&'a Grant> for Authority<'a> {
    fn from(grant: &'a Grant) -> Self {
        Self {
            actor_id: grant.actor_id,
            org_id: grant.org_id,
            project_id: grant.project_id,
            grant: Some(grant),
            native: None,
        }
    }
}
async fn authorize(state: &AppState, authority: &Authority<'_>, action: &str) -> AppResult<()> {
    if let Some(grant) = authority.grant {
        let current = agent_access::active_grant(state, grant.id).await?;
        if current.actor_id != authority.actor_id
            || current.project_id != authority.project_id
            || current.org_id != authority.org_id
        {
            return Err(AppError::Forbidden);
        }
    }
    if let Some(context) = authority.native {
        if let Some(id) = context.external_grant_id {
            let grant = agent_access::active_grant(state, id).await?;
            if grant.actor_id != authority.actor_id
                || grant.project_id != authority.project_id
                || grant.org_id != authority.org_id
            {
                return Err(AppError::Forbidden);
            }
        }
        crate::intelligence::coordination::validate_automation_context(state, context).await?;
        for member in &context.audience {
            state
                .authz
                .check(*member, authority.org_id, authority.project_id, "read")
                .await?;
        }
    }
    state
        .authz
        .check(
            authority.actor_id,
            authority.org_id,
            authority.project_id,
            action,
        )
        .await
}

/// Native Chief operations retain their verified conversation and audience authority.
pub async fn execute_native(
    state: &AppState,
    context: &crate::intelligence::ExecutionContext,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let project = context
        .project_id
        .ok_or_else(|| invalid("Select a project for filesystem knowledge."))?;
    let authority = Authority {
        actor_id: context.actor_id,
        org_id: context.organization_id,
        project_id: project,
        grant: None,
        native: Some(context),
    };
    let storage = Storage::configured()?;
    if operation == "knowledge.draft" {
        return drafts::execute(state, context, args, &storage).await;
    }
    match execute_authorized(state, &authority, operation, args, &storage).await {
        Err(AppError::NotFound) if operation == "knowledge.read" && args["revision"].is_null() => {
            authorize(state, &authority, "read").await?;
            let head: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
            )
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
            if head.is_some() {
                return Err(AppError::NotFound);
            }
            Ok(json!({"revision":null,"files":[]}))
        }
        result => result,
    }
}

/// Explicit storage injection lets live tests use the same publication boundary.
pub async fn execute_with_storage(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    execute_authorized(state, &Authority::from(grant), operation, args, storage).await
}
async fn execute_authorized(
    state: &AppState,
    grant: &Authority<'_>,
    operation: &str,
    args: &Value,
    storage: &Storage,
) -> AppResult<Value> {
    match operation {
        "knowledge.publish" => {
            // Require an explicit null for the initial revision; omission is not an accidental create.
            if args.get("expectedRevision").is_none() {
                return Err(invalid(
                    "Provide expectedRevision, null only for the initial publication.",
                ));
            }
            let input: Publish = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Invalid knowledge publication."))?;
            publish(state, grant, input, storage).await
        }
        "knowledge.accepted" => {
            authorize(state, grant, "read").await?;
            let accepted =
                acceptance::current(state, grant.project_id, args["applicability"].as_str())
                    .await?;
            let mut decisions = Vec::new();
            for reference in accepted.as_array().into_iter().flatten() {
                let revision = serde_json::from_value(reference["revision"].clone())
                    .map_err(anyhow::Error::from)?;
                let snapshot = read(state, grant, Some(revision), storage).await?;
                let file = snapshot["files"]
                    .as_array()
                    .and_then(|files| files.iter().find(|f| f["id"] == reference["fileId"]))
                    .ok_or(AppError::NotFound)?;
                decisions.push(json!({"acceptance":reference,"file":file}));
            }
            authorize(state, grant, "read").await?;
            Ok(json!({"decisions":decisions}))
        }
        "knowledge.read" => {
            let input: Read = serde_json::from_value(args.clone())
                .map_err(|_| invalid("Invalid knowledge read."))?;
            read(state, grant, input.revision, storage).await
        }
        _ => Err(invalid("Unknown knowledge operation.")),
    }
}

async fn publish(
    state: &AppState,
    grant: &Authority<'_>,
    input: Publish,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "edit").await?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    validate(&input.files)?;
    let fingerprint = digest(&serde_json::to_vec(&input).map_err(anyhow::Error::from)?);
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO knowledge_file_heads(project_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(grant.project_id)
        .execute(&mut *tx)
        .await?;
    let head: Option<Uuid> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_file_heads WHERE project_id=$1 FOR UPDATE",
    )
    .bind(grant.project_id)
    .fetch_one(&mut *tx)
    .await?;
    let prior = sqlx::query("SELECT revision,request_sha256,manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND actor_id=$2 AND operation_id=$3")
        .bind(grant.project_id).bind(grant.actor_id).bind(&input.operation_id).fetch_optional(&mut *tx).await?;
    if let Some(prior) = prior {
        if prior.get::<String, _>("request_sha256") != fingerprint {
            return Err(AppError::Conflict(
                "Operation ID was used with different content.".into(),
            ));
        }
        let receipt = json!({"revision":prior.get::<Uuid,_>("revision"),"manifest":prior.get::<Value,_>("manifest_ref")});
        tx.commit().await?;
        return Ok(receipt);
    }
    if head != input.expected_revision {
        return Err(AppError::Conflict(
            "Published knowledge changed; read the current revision before editing.".into(),
        ));
    }
    let revision = Uuid::new_v4();
    let mut files = Vec::with_capacity(input.files.len());
    for file in input.files {
        let key = format!("projects/{}/files/{}", grant.project_id, file.id);
        let object = storage.put(&key, file.content.into_bytes()).await?;
        files.push(ManifestFile {
            id: file.id,
            path: file.path,
            object,
        });
    }
    let manifest = Manifest {
        schema_version: 1,
        project_id: grant.project_id,
        revision,
        parent_revision: head,
        files,
    };
    let reference = storage
        .put(
            &format!("projects/{}/manifests/{revision}.json", grant.project_id),
            serde_json::to_vec(&manifest).map_err(anyhow::Error::from)?,
        )
        .await?;
    // Upload success does not publish. Recheck live authority before changing the shared head.
    authorize(state, grant, "edit").await?;
    let reference = serde_json::to_value(reference).map_err(anyhow::Error::from)?;
    sqlx::query("INSERT INTO knowledge_file_publications(project_id,revision,parent_revision,actor_id,operation_id,request_sha256,manifest_ref) VALUES($1,$2,$3,$4,$5,$6,$7)")
        .bind(grant.project_id).bind(revision).bind(head).bind(grant.actor_id).bind(input.operation_id)
        .bind(fingerprint).bind(&reference).execute(&mut *tx).await?;
    sqlx::query("UPDATE knowledge_file_heads SET revision=$2 WHERE project_id=$1")
        .bind(grant.project_id)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"revision":revision,"manifest":reference}))
}

async fn read(
    state: &AppState,
    grant: &Authority<'_>,
    revision: Option<Uuid>,
    storage: &Storage,
) -> AppResult<Value> {
    authorize(state, grant, "read").await?;
    let revision = match revision {
        Some(revision) => revision,
        None => sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT revision FROM knowledge_file_heads WHERE project_id=$1",
        )
        .bind(grant.project_id)
        .fetch_optional(&state.pool)
        .await?
        .flatten()
        .ok_or(AppError::NotFound)?,
    };
    let reference: Value = sqlx::query_scalar(
        "SELECT manifest_ref FROM knowledge_file_publications WHERE project_id=$1 AND revision=$2",
    )
    .bind(grant.project_id)
    .bind(revision)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let reference: ObjectRef = serde_json::from_value(reference).map_err(anyhow::Error::from)?;
    let manifest: Manifest =
        serde_json::from_slice(&storage.read(&reference).await?).map_err(anyhow::Error::from)?;
    if manifest.project_id != grant.project_id
        || manifest.revision != revision
        || manifest.schema_version != 1
    {
        return Err(AppError::Unavailable(
            "Published manifest identity mismatch.".into(),
        ));
    }
    let mut files = Vec::with_capacity(manifest.files.len());
    for file in manifest.files {
        let bytes = storage.read(&file.object).await?;
        let content = String::from_utf8(bytes).map_err(anyhow::Error::from)?;
        files.push(json!({"id":file.id,"path":file.path,"content":content,"object":file.object}));
    }
    authorize(state, grant, "read").await?;
    Ok(json!({"revision":revision,"parentRevision":manifest.parent_revision,"files":files}))
}

/// Public filesystem API uses the same opaque grant and live authority as System MCP.
pub fn router() -> axum::Router<AppState> {
    axum::Router::new().route(
        "/api/v1/knowledge/{operation}",
        axum::routing::post(http_operation),
    )
}
async fn http_operation(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::extract::Path(operation): axum::extract::Path<String>,
    headers: axum::http::HeaderMap,
    axum::Json(args): axum::Json<Value>,
) -> AppResult<axum::Json<Value>> {
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let (grant, guard) = agent_access::authenticate_token(&state, token).await?;
    let state = AppState {
        authz: std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..state
    };
    let result = execute(&state, &grant, &format!("knowledge.{operation}"), &args).await;
    agent_access::audit_operation(
        &state,
        &grant,
        &format!("knowledge.{operation}"),
        &args,
        result.is_ok(),
    )
    .await?;
    guard.commit().await?;
    Ok(axum::Json(result?))
}
