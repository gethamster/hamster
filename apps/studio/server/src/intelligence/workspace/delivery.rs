//! Compact metadata from the owning workspace projection, never a new delivery engine.
use super::{ExecutionContext, audience_read, projected_thread};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeSet;
use uuid::Uuid;
#[cfg(test)]
#[path = "delivery_smoke.rs"]
mod smoke;

pub(super) async fn inspect(
    state: &AppState,
    context: &ExecutionContext,
    thread: Uuid,
) -> AppResult<Value> {
    live_context(state, context).await?;
    let owning = projected_thread(state, context, thread).await?;
    let compact = compact(&owning);
    // The owning refresh may have performed I/O. Recheck current policy and every
    // source we return, using read-only checks under the caller's organization guard.
    audience_read(state, context, thread).await?;
    for document in documents(&compact)? {
        audience_read(state, context, document).await?;
    }
    let mut result = compact;
    if let Some(project) = owning["projectId"].as_str() {
        let project: Uuid = project.parse().map_err(|_| AppError::Forbidden)?;
        audience_read(state, context, project).await?;
        let binding = sqlx::query(
            "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
        )
        .bind(project)
        .bind(context.organization_id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Forbidden)?;
        result["projectBinding"] = json!({"projectId":project,
            "backendProjectId":binding.get::<Option<String>,_>("backend_project_id"),
            "tenantId":binding.get::<Option<String>,_>("backend_tenant_id")});
    }
    live_context(state, context).await?;
    Ok(result)
}

async fn live_context(state: &AppState, context: &ExecutionContext) -> AppResult<()> {
    let policy: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(context.organization_id)
        .fetch_one(&state.pool)
        .await?;
    if policy != context.policy_revision || context.audience.is_empty() {
        return Err(AppError::Forbidden);
    }
    if let Some(grant) = context.automation_grant_id {
        let row = sqlx::query("SELECT target_id,action,issuer_id FROM intelligence_automation_grants WHERE id=$1 AND org_id=$2 AND executor_id=$3 AND audience=$4 AND revoked_at IS NULL AND expires_at>now()")
            .bind(grant).bind(context.organization_id).bind(context.actor_id).bind(&context.audience)
            .fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
        let target: Uuid = row.get("target_id");
        if context.resource_id != Some(target) {
            return Err(AppError::Forbidden);
        }
        let permission =
            crate::intelligence::coordination::permission(&row.get::<String, _>("action"))?;
        state
            .authz
            .check(
                context.actor_id,
                context.organization_id,
                target,
                permission,
            )
            .await?;
        let issued: bool =
            sqlx::query_scalar("SELECT authz_permission_valid($1,$2,$3,$4,true,ARRAY[]::uuid[])")
                .bind(context.organization_id)
                .bind(row.get::<Uuid, _>("issuer_id"))
                .bind(target)
                .bind(permission)
                .fetch_one(&state.pool)
                .await?;
        if !issued {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

fn pick(value: &Value, keys: &[&str]) -> Value {
    let mut result = serde_json::Map::new();
    for key in keys {
        if let Some(value) = value.get(*key) {
            result.insert((*key).into(), value.clone());
        }
    }
    Value::Object(result)
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn artifact_versions(value: &Value) -> Value {
    json!(
        items(value)
            .map(|v| pick(v, &["documentId", "version", "checkpointId", "sequence"]))
            .collect::<Vec<_>>()
    )
}

fn artifact(value: &Value) -> Value {
    let mut result = pick(
        value,
        &["id", "documentId", "kind", "title", "version", "status"],
    );
    result["reviews"] = json!(
        items(&value["reviews"])
            .map(|review| pick(
                review,
                &[
                    "id",
                    "reviewerId",
                    "requestedBy",
                    "checkpointId",
                    "version",
                    "status",
                    "at",
                    "decidedAt"
                ]
            ))
            .collect::<Vec<_>>()
    );
    let checkpoints = items(&value["reviews"])
        .filter_map(|review| review["checkpointId"].as_str())
        .collect::<BTreeSet<_>>();
    result["snapshots"] = json!(
        items(&value["versions"])
            .filter(|version| version["checkpointId"]
                .as_str()
                .is_some_and(|id| checkpoints.contains(id)))
            .map(|version| pick(version, &["id", "checkpointId", "version", "at"]))
            .collect::<Vec<_>>()
    );
    result
}

fn question(value: &Value) -> Value {
    let mut result = pick(
        value,
        &["id", "versionId", "text", "assigneeId", "status", "at"],
    );
    let receipt = &value["receipt"];
    result["receipt"] = pick(receipt, &["rootRun", "questionTask"]);
    result["receipt"]["question"] = pick(&receipt["question"], &["id", "task"]);
    result["receipt"]["route"] = pick(
        &receipt["route"],
        &["question", "origin", "target", "human_only"],
    );
    // Native classification is evidence only; the owning answer route still validates authority.
    let envelope = match receipt["route"]["envelope"].as_str() {
        Some(raw) => serde_json::from_str(raw).unwrap_or(Value::Null),
        None => receipt["route"]["envelope"].clone(),
    };
    result["receipt"]["route"]["envelope"] = pick(&envelope, &["human_only"]);
    result
}

fn compact(owning: &Value) -> Value {
    let mut result = pick(
        owning,
        &[
            "id",
            "orgId",
            "projectId",
            "title",
            "threadKind",
            "version",
            "phase",
            "state",
            "runId",
            "revision",
            "permissions",
        ],
    );
    result["artifacts"] = json!(
        items(&owning["records"]["artifacts"])
            .map(artifact)
            .collect::<Vec<_>>()
    );
    result["executionArtifactVersions"] = artifact_versions(&owning["executionArtifactVersions"]);
    let current = items(&owning["lifecycle"]["versions"])
        .find(|version| version["id"] == owning["lifecycle"]["currentVersionId"]);
    result["currentVersion"] = current
        .map(|version| {
            let mut value = pick(
                version,
                &[
                    "id",
                    "number",
                    "commit",
                    "previewId",
                    "artifactDigest",
                    "at",
                ],
            );
            value["artifactVersions"] = artifact_versions(&version["artifactVersions"]);
            value
        })
        .unwrap_or(Value::Null);
    result["backend"] = pick(
        &owning["backend"],
        &["status", "error", "inputsPending", "sourceStatus"],
    );
    result["backend"]["summary"] = pick(&owning["backend"]["summary"], &["status"]);
    result["backend"]["summary"]["run"] = pick(
        &owning["backend"]["summary"]["run"],
        &["run_id", "project_id", "tenant_id", "thread_id", "brief_id"],
    );
    result["backend"]["preview"] = pick(
        &owning["backend"]["preview"],
        &[
            "preview_id",
            "validation_id",
            "commit_sha",
            "artifact_digest",
            "state",
            "url",
        ],
    );
    result["backend"]["checkpoint"] = pick(
        &owning["backend"]["checkpoint"]["payload"],
        &[
            "validation_id",
            "commit_sha",
            "tree_sha",
            "branch_ref",
            "run_id",
            "project_id",
            "tenant_id",
            "thread_id",
            "brief_id",
        ],
    );
    result["release"] = pick(
        &owning["lifecycle"]["release"],
        &["versionId", "policy", "status"],
    );
    result["questions"] = json!(
        items(&owning["lifecycle"]["questions"])
            .filter(|q| q["status"] == "open")
            .map(question)
            .collect::<Vec<_>>()
    );
    result
}

fn documents(compact: &Value) -> AppResult<BTreeSet<Uuid>> {
    let mut documents = BTreeSet::new();
    for value in items(&compact["artifacts"])
        .chain(items(&compact["executionArtifactVersions"]))
        .chain(items(&compact["currentVersion"]["artifactVersions"]))
    {
        let id = value["documentId"].as_str().ok_or(AppError::Forbidden)?;
        documents.insert(id.parse().map_err(|_| AppError::Forbidden)?);
    }
    Ok(documents)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_preserves_immutable_review_and_owning_route_receipts_without_bodies() {
        let document = Uuid::new_v4();
        let owning = json!({"id":"thread","version":17,"runId":"owning-run","brief":"PRIVATE LARGE BODY",
            "messages":[{"text":"history"}],"records":{"artifacts":[{"id":document,"documentId":document,"version":4,"status":"approved","body":"large body",
                "reviews":[{"id":"review-receipt","reviewerId":"reviewer","checkpointId":"snapshot","version":4,"status":"approved","comment":"not required"}],
                "versions":[{"id":"snapshot","checkpointId":"snapshot","version":4,"body":"immutable body"},{"id":"old","checkpointId":"old","version":1,"body":"history"}]}]},
            "lifecycle":{"currentVersionId":"validation","versions":[{"id":"validation","commit":"exact-head","previewId":"exact-preview","artifactDigest":"exact-digest","brief":"body","artifactVersions":[{"documentId":document,"version":4,"checkpointId":"snapshot","sequence":8}]}],
                "questions":[{"id":"question","status":"open","text":"Exact worker question","assigneeId":"actual-responder","receipt":{"rootRun":"owning-run","questionTask":"child","question":{"id":"backend-question","task":"child","answer":"large answer"},"route":{"question":"backend-question","origin":"child","target":"owning-run","human_only":0,"envelope":"{\"human_only\":false,\"body\":\"large envelope\"}"}}},{"id":"old-question","status":"answered","text":"history"}]}});
        let result = compact(&owning);
        assert_eq!(result["version"], 17);
        assert_eq!(result["artifacts"][0]["reviews"][0]["id"], "review-receipt");
        assert_eq!(
            result["artifacts"][0]["reviews"][0]["checkpointId"],
            "snapshot"
        );
        assert_eq!(result["artifacts"][0]["reviews"][0]["status"], "approved");
        assert_eq!(
            result["artifacts"][0]["snapshots"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            result["currentVersion"]["artifactVersions"][0]["sequence"],
            8
        );
        assert_eq!(result["questions"][0]["receipt"]["questionTask"], "child");
        assert_eq!(
            result["questions"][0]["receipt"]["route"]["envelope"]["human_only"],
            false
        );
        assert_eq!(result["questions"].as_array().unwrap().len(), 1);
        assert!(!result.to_string().contains("body"));
        assert!(!result.to_string().contains("history"));
        assert_eq!(documents(&result).unwrap(), BTreeSet::from([document]));
        let mut forged = result;
        forged["artifacts"][0]["documentId"] = json!("not-an-owning-resource");
        assert!(documents(&forged).is_err());
    }
}
