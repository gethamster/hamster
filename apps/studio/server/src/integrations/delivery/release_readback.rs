use super::*;

/// Refresh immutable accepted release evidence. This does not make a stale Run
/// checkpoint current, authorize feedback, or prove current delivery readiness.
pub(super) async fn project(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    inputs: &Value,
    summary: &Value,
) -> AppResult<Option<Value>> {
    let Some(prior) = sqlx::query("SELECT actor_id,operation_id,request,result FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='release' AND state='complete' AND result IS NOT NULL ORDER BY updated_at DESC LIMIT 1")
        .bind(scope.org).bind(scope.id).fetch_optional(&state.pool).await? else { return Ok(None); };
    let historical: Value = prior.get("result");
    let Some(key) = historical["backend"]["release"]["idempotency_key"].as_str() else {
        return Ok(None);
    };
    let expected = upstream_key(
        prior.get("actor_id"),
        &prior.get::<String, _>("operation_id"),
    )
    .replace(':', "-");
    if key != expected {
        return Err(mismatch());
    }
    let release = clients
        .release_status(&scope.backend_project, &scope.tenant, key)
        .await?;
    let run = run(state, scope).await?;
    let branch = format!("refs/heads/horde/{run}");
    if release["idempotency_key"] != key
        || release["tenant_id"] != scope.tenant
        || release["project_id"] != scope.backend_project
        || release["thread_id"] != scope.id.to_string()
        || release["brief_id"] != scope.id.to_string()
        || release["run_id"] != run
        || release["branch_ref"] != branch
    {
        return Err(mismatch());
    }
    let observed: Value = sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 AND project_id=$3 AND run_id=$4")
        .bind(scope.id).bind(scope.org).bind(scope.project).bind(&run).fetch_one(&state.pool).await?;
    if [
        "pendingInputs",
        "artifactVersions",
        "inputCheckpointValidationId",
        "inputSourceResourceIds",
    ]
    .iter()
    .any(|field| observed[*field] != inputs[*field])
    {
        return Err(mismatch());
    }
    state
        .authz
        .check(actor, scope.org, scope.id, "read")
        .await?;
    for source in revisions::source_ids(&observed)? {
        state.authz.check(actor, scope.org, source, "read").await?;
    }
    let mut result = json!({"release":release});
    if release["state"] != "succeeded" || !inputs["pendingInputs"].is_null() {
        return Ok(Some(result));
    }
    // A later Run head has its own projection. Do not attach an older release's
    // accepted inputs to a subsequent revision merely because the Run ID matches.
    if summary["run"]["commit_sha"] != release["commit_sha"]
        && summary["run"]["commit_sha"] != release["merge_commit_sha"]
    {
        return Ok(Some(result));
    }
    let request: Value = prior.get("request");
    let operation = request["acceptanceOperationId"]
        .as_str()
        .ok_or_else(mismatch)?;
    let row = sqlx::query("SELECT actor_id,checkpoint,preview,artifact_versions,proof FROM backend_acceptances WHERE thread_id=$1 AND operation_id=$2")
        .bind(scope.id).bind(operation).fetch_optional(&state.pool).await?.ok_or_else(mismatch)?;
    let checkpoint: Value = row.get("checkpoint");
    let stored_preview: Value = row.get("preview");
    let mut proof: Value = row.get("proof");
    let versions: Value = row.get("artifact_versions");
    let payload = signed_payload(&checkpoint)?;
    let acceptance = signed_payload(&proof)?;
    for field in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
    ] {
        if payload[field].as_str().is_none_or(str::is_empty)
            || payload[field] != release[field]
            || stored_preview[field] != payload[field]
            || acceptance[field] != payload[field]
        {
            return Err(mismatch());
        }
    }
    // This authenticated successful release already verified its acceptance at
    // promotion. The stored issuer is historical metadata here, not authority
    // to issue another acceptance or promote with an obsolete signing contract.
    if acceptance["issuer"].as_str().is_none_or(|issuer| {
        issuer.trim().is_empty() || issuer.len() > 256 || issuer.chars().any(char::is_control)
    }) {
        return Err(mismatch());
    }
    if release["merge_commit_sha"]
        .as_str()
        .is_none_or(str::is_empty)
        || release["validated_tree_sha"]
            .as_str()
            .is_none_or(str::is_empty)
        || payload["tree_sha"] != release["validated_tree_sha"]
        || payload["expected_main_head"]
            .as_str()
            .is_none_or(str::is_empty)
        || payload["expected_main_head"] != release["expected_main_head"]
        || payload["passed_checks"]
            .as_array()
            .is_none_or(Vec::is_empty)
        || acceptance["tree_sha"] != payload["tree_sha"]
        || acceptance["expected_main_head"] != payload["expected_main_head"]
        || acceptance["passed_checks"] != payload["passed_checks"]
        || acceptance["schema_version"] != 2
        || acceptance["decision"] != "accept"
        || acceptance["organization_id"] != scope.org.to_string()
        || acceptance["actor_id"] != row.get::<Uuid, _>("actor_id").to_string()
        || acceptance["actor_id"] != release["actor_id"]
        || acceptance["artifact_versions"] != versions
        || versions != inputs["artifactVersions"]
        || (!inputs["inputCheckpointValidationId"].is_null()
            && inputs["inputCheckpointValidationId"] != payload["validation_id"])
    {
        return Err(mismatch());
    }
    for field in ["preview_id", "artifact_digest"] {
        if release[field].as_str().is_none_or(str::is_empty)
            || stored_preview[field] != release[field]
            || acceptance[field] != release[field]
        {
            return Err(mismatch());
        }
    }
    // Releases already verified the original signatures at promotion. Retain
    // those exact stored bytes; a read neither signs nor fabricates a checkpoint.
    let raw = &summary["run"]["checkpoint"];
    if raw["commit_sha"] == payload["commit_sha"]
        && (raw["validation_id"] != payload["validation_id"]
            || raw["attestation"]["algorithm"] != "hmac-sha256"
            || raw["attestation"]["payload_b64"] != checkpoint["payload_b64"]
            || raw["attestation"]["signature_hex"] != checkpoint["signature_hex"])
    {
        return Err(mismatch());
    }
    let id = release["preview_id"].as_str().ok_or_else(mismatch)?;
    let preview = clients
        .releases(
            &scope.backend_project,
            &scope.tenant,
            reqwest::Method::GET,
            &["v1", "previews", id],
            None,
        )
        .await?;
    for field in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
        "preview_id",
        "artifact_digest",
    ] {
        if preview[field] != stored_preview[field] || preview[field] != release[field] {
            return Err(mismatch());
        }
    }
    if preview["state"] != "ready" || stored_preview["state"] != "ready" {
        return Err(mismatch());
    }
    let latest: Value = sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 AND project_id=$3 AND run_id=$4")
        .bind(scope.id).bind(scope.org).bind(scope.project).bind(&run).fetch_one(&state.pool).await?;
    if !latest["pendingInputs"].is_null()
        || [
            "artifactVersions",
            "inputCheckpointValidationId",
            "inputSourceResourceIds",
        ]
        .iter()
        .any(|field| latest[*field] != inputs[*field])
    {
        return Err(mismatch());
    }
    state
        .authz
        .check(actor, scope.org, scope.id, "read")
        .await?;
    for source in revisions::source_ids(&latest)? {
        state.authz.check(actor, scope.org, source, "read").await?;
    }
    proof["operationId"] = json!(operation);
    result["checkpoint"] = checkpoint;
    result["preview"] = preview;
    result["acceptance"] = proof;
    result["acceptanceEligible"] = json!(false);
    Ok(Some(result))
}

fn signed_payload(value: &Value) -> AppResult<&Value> {
    let bytes = STANDARD
        .decode(value["payload_b64"].as_str().ok_or_else(mismatch)?)
        .map_err(|_| mismatch())?;
    if serde_json::from_slice::<Value>(&bytes).ok().as_ref() != Some(&value["payload"])
        || value["signature_hex"].as_str().is_none_or(str::is_empty)
        || !value["payload"].is_object()
    {
        return Err(mismatch());
    }
    Ok(&value["payload"])
}

fn mismatch() -> AppError {
    AppError::Unavailable(
        "Released evidence does not match its original acceptance and Run inputs.".into(),
    )
}
