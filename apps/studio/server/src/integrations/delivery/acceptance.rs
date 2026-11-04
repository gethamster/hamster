use super::*;
use hmac::{Hmac, Mac};

pub(super) fn validate_accept_view(
    payload: &Value,
    checkpoint: &Value,
    preview: &Value,
) -> AppResult<()> {
    for (input, evidence) in [
        ("commit", &checkpoint["commit_sha"]),
        ("validationId", &checkpoint["validation_id"]),
        ("previewId", &preview["preview_id"]),
        ("artifactDigest", &preview["artifact_digest"]),
    ] {
        let selected = payload[input]
            .as_str()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                AppError::Invalid("Select the exact current preview before accepting it.".into())
            })?;
        if evidence.as_str() != Some(selected) {
            return Err(AppError::Conflict(
                "The preview changed. Review the exact current version before accepting it.".into(),
            ));
        }
    }
    Ok(())
}
pub(super) async fn accept(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
) -> AppResult<Value> {
    let (evidence, preview) =
        accept_in_connection(state, actor, scope, clients, payload, operation, None).await?;
    accepted_result(state, actor, scope, clients, operation, evidence, preview).await
}

pub(super) async fn accept_in_connection(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
    connection: Option<&mut sqlx::PgConnection>,
) -> AppResult<(Value, Value)> {
    let current = summary(state, scope, clients).await?;
    if !revisions::prepare_inputs(state, scope, clients, &current).await? {
        return Err(AppError::Conflict("Wait for acknowledged feedback and a new validated checkpoint before accepting revised inputs.".into()));
    }
    if let Some(row)=sqlx::query("SELECT proof,preview FROM backend_acceptances WHERE thread_id=$1 AND operation_id=$2 AND actor_id=$3").bind(scope.id).bind(operation).bind(actor).fetch_optional(&state.pool).await?{let mut evidence:Value=row.get("proof");let stored_preview:Value=row.get("preview");validate_accept_view(payload,&evidence["payload"],&stored_preview)?;evidence["operationId"]=json!(operation);return Ok((evidence,row.get("preview")));}
    let checkpoint = checkpoint(&current)?;
    let preview = preview(clients, scope, &checkpoint).await?;
    validate_accept_view(payload, &checkpoint["payload"], &preview)?;
    if preview["state"] != "ready" || preview["artifact_digest"].as_str().is_none() {
        return Err(AppError::Conflict(
            "Only a ready preview can be accepted.".into(),
        ));
    }
    let mut owned = if connection.is_none() {
        Some(state.pool.begin().await?)
    } else {
        None
    };
    let tx = match connection {
        Some(conn) => conn,
        None => &mut **owned.as_mut().unwrap(),
    };
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(scope.org)
        .fetch_one(&mut *tx)
        .await?;
    state
        .authz
        .check(actor, scope.org, scope.id, "approve")
        .await?;
    let versions: Value = sqlx::query_scalar(
        "SELECT evidence->'artifactVersions' FROM backend_runs WHERE thread_id=$1",
    )
    .bind(scope.id)
    .fetch_one(&mut *tx)
    .await?;
    let mut approvals = Vec::new();
    for version in versions
        .as_array()
        .ok_or_else(|| AppError::Conflict("Build artifact versions are unavailable.".into()))?
    {
        let document = version["documentId"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .ok_or(AppError::NotFound)?;
        let current: i64 = sqlx::query_scalar(
            "SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR UPDATE",
        )
        .bind(document)
        .bind(scope.org)
        .fetch_one(&mut *tx)
        .await?;
        if Some(current) != version["version"].as_i64() {
            return Err(AppError::Conflict("Artifacts changed after this Run began. Build or revise against their new versions.".into()));
        }
        let rows=sqlx::query("SELECT reviewer_id,status FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND status<>'cancelled' ORDER BY id FOR UPDATE").bind(document).bind(current).fetch_all(&mut *tx).await?;
        let primary:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2 AND kind IN ('brief','criteria','plan'))").bind(scope.id).bind(document).fetch_one(&mut *tx).await?;
        if (primary && rows.is_empty())
            || rows
                .iter()
                .any(|r| r.get::<String, _>("status") != "approved")
        {
            return Err(AppError::Conflict(
                "Required artifact reviews are incomplete.".into(),
            ));
        }
        for row in rows {
            let reviewer = row.get::<Uuid, _>("reviewer_id");
            state
                .authz
                .check(reviewer, scope.org, document, "approve")
                .await
                .map_err(|_| {
                    AppError::Conflict("A reviewer no longer has approval authority.".into())
                })?;
            approvals.push(json!({"document_id":document,"version":current,"reviewer_id":reviewer,"decision":"approve"}))
        }
    }
    let revision: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
            .bind(scope.org)
            .fetch_one(&mut *tx)
            .await?;
    let mut proof = checkpoint["payload"].clone();
    for (key, value) in [
        ("schema_version", json!(2)),
        ("issuer", json!("studio")),
        ("organization_id", json!(scope.org)),
        ("preview_id", preview["preview_id"].clone()),
        ("artifact_digest", preview["artifact_digest"].clone()),
        ("decision", json!("accept")),
        ("actor_id", json!(actor)),
        ("accepted_at", json!(chrono::Utc::now().to_rfc3339())),
        ("artifact_versions", versions.clone()),
        ("policy_revision", json!(revision)),
        ("approval_decisions", json!(approvals)),
    ] {
        proof[key] = value
    }
    let key = studio_core::env::var("STUDIO_ACCEPTANCE_KEY").map_err(|_| {
        AppError::Unavailable("Studio acceptance signing is not configured.".into())
    })?;
    let key = STANDARD.decode(key).map_err(|_| {
        AppError::Unavailable("Studio acceptance signing is not configured.".into())
    })?;
    if key.len() != 32 {
        return Err(AppError::Unavailable(
            "Studio acceptance signing is not configured.".into(),
        ));
    }
    let payload = serde_json::to_vec(&proof).map_err(|e| AppError::Internal(e.into()))?;
    let mut signer = Hmac::<Sha256>::new_from_slice(&key)
        .map_err(|_| AppError::Unavailable("Acceptance signing is unavailable.".into()))?;
    signer.update(b"studio-run-acceptance-v2\0");
    signer.update(&payload);
    let signed = json!({"payload_b64":STANDARD.encode(payload),"signature_hex":hex::encode(signer.finalize().into_bytes()),"payload":proof});
    sqlx::query("INSERT INTO backend_acceptances(thread_id,operation_id,actor_id,checkpoint,preview,artifact_versions,policy_revision,proof) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT DO NOTHING").bind(scope.id).bind(operation).bind(actor).bind(&checkpoint).bind(&preview).bind(&versions).bind(revision).bind(&signed).execute(&mut *tx).await?;
    if let Some(tx) = owned {
        tx.commit().await?;
    }
    let mut evidence = signed;
    evidence["operationId"] = json!(operation);
    Ok((evidence, preview))
}
pub(super) async fn accepted_result(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    operation: &str,
    evidence: Value,
    preview: Value,
) -> AppResult<Value> {
    accepted_result_guarded(
        state, actor, scope, clients, operation, evidence, preview, None,
    )
    .await
}
pub(super) async fn accepted_result_guarded(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    operation: &str,
    evidence: Value,
    preview: Value,
    guard: Option<&dyn AcceptanceCompletionGuard>,
) -> AppResult<Value> {
    let mut result = json!({"phase":"review","acceptanceOperationId":operation,"backend":{"acceptance":evidence,"preview":preview}});
    let child = format!(
        "auto-release-{}",
        hex::encode(Sha256::digest(format!("{actor}:{operation}")))
    );
    let payload = json!({"acceptanceOperationId":operation});
    if guard.is_some() {
        let child_row=sqlx::query("SELECT resource_id,action,request,state,result FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3").bind(scope.org).bind(actor).bind(&child).fetch_optional(&state.pool).await?;
        if let Some(row) = child_row {
            if row.get::<Uuid, _>("resource_id") != scope.id
                || row.get::<String, _>("action") != "release"
                || row.get::<Value, _>("request") != payload
            {
                return Err(AppError::Conflict(
                    "The automatic release operation identity changed.".into(),
                ));
            }
            if row.get::<String, _>("state") == "complete" {
                let released: Value = row.get("result");
                return Ok(with_auto_release(result, released, &child));
            }
            if let Some(released) = existing_release_receipt(
                clients,
                scope,
                actor,
                &child,
                &result["backend"]["acceptance"]["payload"],
                &result["backend"]["preview"],
            )
            .await?
            {
                operations::finish_observed(state, scope.org, actor, &child, &Ok(released.clone()))
                    .await?;
                return Ok(with_auto_release(result, released, &child));
            }
        }
    }
    let mut policy = state.pool.begin().await?;
    let automatic: bool = if guard.is_some() {
        sqlx::query_scalar("SELECT release_policy='auto' FROM workspace_threads WHERE id=$1")
            .bind(scope.id)
            .fetch_one(&mut *policy)
            .await?
    } else {
        sqlx::query_scalar(
            "SELECT release_policy='auto' FROM workspace_threads WHERE id=$1 FOR SHARE",
        )
        .bind(scope.id)
        .fetch_one(&mut *policy)
        .await?
    };
    if automatic {
        let permitted = state
            .authz
            .check(actor, scope.org, scope.id, "release")
            .await
            .is_ok();
        if !permitted && guard.is_some() {
            result["backend"]["autoRelease"] =
                json!({"state":"blocked","reason":"authority_changed"});
            return Ok(result);
        }
        if permitted {
            let released = match operations::begin(
                state, scope.org, scope.id, actor, &child, "release", &payload,
            )
            .await?
            {
                operations::Reservation::Complete(receipt) => receipt,
                operations::Reservation::Held(lease) => {
                    let outcome = if let Some(guard) = guard {
                        if let Err(error) = guard.validate(state, &mut policy).await {
                            policy.rollback().await?;
                            if matches!(
                                error,
                                AppError::Forbidden
                                    | AppError::Unauthorized
                                    | AppError::Invalid(_)
                                    | AppError::Conflict(_)
                                    | AppError::NotFound
                            ) {
                                operations::finish(
                                    state,
                                    scope.org,
                                    actor,
                                    &child,
                                    &lease,
                                    &Err(error),
                                )
                                .await?;
                                result["backend"]["autoRelease"] =
                                    json!({"state":"blocked","reason":"authority_changed"});
                                return Ok(result);
                            }
                            operations::finish(
                                state,
                                scope.org,
                                actor,
                                &child,
                                &lease,
                                &Err(AppError::Unavailable(error.to_string())),
                            )
                            .await?;
                            return Err(error);
                        }
                        release_in_connection(
                            state,
                            actor,
                            scope,
                            clients,
                            &payload,
                            &child,
                            Some(&mut *policy),
                        )
                        .await
                    } else {
                        release(state, actor, scope, clients, &payload, &child).await
                    };
                    if guard.is_some() {
                        policy.commit().await?;
                        policy = state.pool.begin().await?;
                    }
                    let outcome = if guard.is_some()
                        && outcome
                            .as_ref()
                            .is_ok_and(|value| value["backend"]["release"]["state"] != "succeeded")
                    {
                        Err(AppError::Unavailable(
                            "The release is still being reconciled.".into(),
                        ))
                    } else {
                        outcome
                    };
                    operations::finish(state, scope.org, actor, &child, &lease, &outcome).await?;
                    outcome?
                }
            };
            result = with_auto_release(result, released, &child);
        }
    }
    policy.commit().await?;
    Ok(result)
}
fn with_auto_release(mut result: Value, released: Value, child: &str) -> Value {
    result["phase"] = released["phase"].clone();
    result["backend"]["release"] = released["backend"]["release"].clone();
    result["backend"]["autoReleaseOperationId"] = json!(child);
    result
}
/// Read-only recovery of a committed release before checking authority for a new promotion.
pub(super) async fn existing_release_receipt(
    clients: &Clients,
    scope: &Scope,
    actor: Uuid,
    operation: &str,
    checkpoint_payload: &Value,
    preview: &Value,
) -> AppResult<Option<Value>> {
    let Some(receipt) = release_status_record(
        clients,
        scope,
        actor,
        operation,
        checkpoint_payload,
        preview,
    )
    .await?
    else {
        return Ok(None);
    };
    if receipt["state"] != "succeeded" {
        return Err(AppError::Unavailable(
            "The existing release is still being reconciled.".into(),
        ));
    }
    Ok(Some(
        json!({"phase":"released","backend":{"release":receipt}}),
    ))
}
async fn release_status_record(
    clients: &Clients,
    scope: &Scope,
    actor: Uuid,
    operation: &str,
    checkpoint_payload: &Value,
    preview: &Value,
) -> AppResult<Option<Value>> {
    let key = upstream_key(actor, operation).replace(':', "-");
    let receipt = match clients
        .release_status(&scope.backend_project, &scope.tenant, &key)
        .await
    {
        Ok(value) => value,
        Err(AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if receipt["idempotency_key"].as_str() != Some(key.as_str()) {
        return Err(AppError::Unavailable(
            "Existing release operation identity changed.".into(),
        ));
    }
    validate_release_receipt(&receipt, checkpoint_payload, preview)?;
    Ok(Some(receipt))
}
fn validate_release_receipt(
    receipt: &Value,
    checkpoint_payload: &Value,
    preview: &Value,
) -> AppResult<()> {
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
    ] {
        if receipt[key] != checkpoint_payload[key] {
            return Err(AppError::Unavailable(
                "Existing release scope differs from this acceptance.".into(),
            ));
        }
    }
    for key in ["preview_id", "artifact_digest"] {
        if receipt[key] != preview[key] {
            return Err(AppError::Unavailable(
                "Existing release preview differs from this acceptance.".into(),
            ));
        }
    }
    Ok(())
}
pub(super) async fn release(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
) -> AppResult<Value> {
    release_in_connection(state, actor, scope, clients, payload, operation, None).await
}

pub(super) async fn release_in_connection(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
    mut connection: Option<&mut sqlx::PgConnection>,
) -> AppResult<Value> {
    if sqlx::query_scalar::<_, bool>(
        "SELECT evidence ? 'pendingInputs' FROM backend_runs WHERE thread_id=$1",
    )
    .bind(scope.id)
    .fetch_one(&state.pool)
    .await?
    {
        return Err(AppError::Conflict(
            "Validate the revised input checkpoint before releasing.".into(),
        ));
    }
    let acceptance = payload["acceptanceOperationId"]
        .as_str()
        .ok_or_else(|| AppError::Invalid("Select the accepted version before releasing.".into()))?;
    let query=sqlx::query("SELECT checkpoint,preview,proof,artifact_versions,policy_revision FROM backend_acceptances WHERE thread_id=$1 AND operation_id=$2").bind(scope.id).bind(acceptance);
    let row = match connection.as_deref_mut() {
        Some(conn) => query.fetch_optional(conn).await?,
        None => query.fetch_optional(&state.pool).await?,
    }
    .ok_or_else(|| AppError::Conflict("Accept this exact preview before releasing.".into()))?;
    let cp: Value = row.get("checkpoint");
    let preview: Value = row.get("preview");
    let proof: Value = row.get("proof");
    let release_key = upstream_key(actor, operation).replace(':', "-");
    if let Some(receipt) =
        release_status_record(clients, scope, actor, operation, &cp["payload"], &preview).await?
        && receipt["state"] == "succeeded"
    {
        return Ok(json!({"phase":"released","backend":{"release":receipt}}));
    }
    let current = checkpoint(&summary(state, scope, clients).await?)?;
    if cp != current {
        return Err(AppError::Conflict(
            "The checkpoint changed after acceptance.".into(),
        ));
    }
    let run = run(state, scope).await?;
    let main = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "run_main_head",
            &json!({"task":run}),
        )
        .await?;
    let expected = cp["payload"]["expected_main_head"]
        .as_str()
        .ok_or_else(|| {
            AppError::Conflict("The checkpoint does not bind the expected main head.".into())
        })?;
    if main["run_id"] != run
        || main["project_id"] != scope.backend_project
        || main["commit_sha"] != expected
    {
        return Err(AppError::Conflict(
            "Main changed after validation. Integrate and validate the Run again.".into(),
        ));
    }
    let mut owned = if connection.is_none() {
        Some(state.pool.begin().await?)
    } else {
        None
    };
    let decision = match connection {
        Some(conn) => conn,
        None => &mut **owned.as_mut().unwrap(),
    };
    let revision: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
            .bind(scope.org)
            .fetch_one(&mut *decision)
            .await?;
    if revision != row.get::<i64, _>("policy_revision") {
        return Err(AppError::Conflict(
            "Authorization changed after acceptance. Review and accept again.".into(),
        ));
    }
    let versions: Value = row.get("artifact_versions");
    for version in versions
        .as_array()
        .ok_or_else(|| AppError::Conflict("Acceptance version bindings are missing.".into()))?
    {
        let document = version["documentId"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or(AppError::NotFound)?;
        let current: i64 = sqlx::query_scalar(
            "SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR UPDATE",
        )
        .bind(document)
        .bind(scope.org)
        .fetch_one(&mut *decision)
        .await?;
        if version["version"].as_i64() != Some(current) {
            return Err(AppError::Conflict(
                "An accepted artifact changed before release.".into(),
            ));
        }
        let reviews=sqlx::query("SELECT reviewer_id,status FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND status<>'cancelled' ORDER BY id FOR UPDATE").bind(document).bind(current).fetch_all(&mut *decision).await?;
        let primary:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2 AND kind IN ('brief','criteria','plan'))").bind(scope.id).bind(document).fetch_one(&mut *decision).await?;
        if (primary && reviews.is_empty())
            || reviews
                .iter()
                .any(|r| r.get::<String, _>("status") != "approved")
        {
            return Err(AppError::Conflict(
                "A required review was withdrawn or changed.".into(),
            ));
        }
        for review in reviews {
            state
                .authz
                .check(
                    review.get::<Uuid, _>("reviewer_id"),
                    scope.org,
                    document,
                    "approve",
                )
                .await
                .map_err(|_| {
                    AppError::Conflict("A reviewer no longer has approval authority.".into())
                })?;
        }
    }
    for approval in proof
        .pointer("/payload/approval_decisions")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::Conflict("Acceptance approval bindings are missing.".into()))?
    {
        let document = approval["document_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or(AppError::NotFound)?;
        let reviewer = approval["reviewer_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or(AppError::NotFound)?;
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_reviews WHERE document_id=$1 AND reviewer_id=$2 AND document_version=$3 AND status='approved')").bind(document).bind(reviewer).bind(approval["version"].as_i64()).fetch_one(&mut *decision).await?;
        if !valid {
            return Err(AppError::Conflict(
                "An accepted approval was withdrawn.".into(),
            ));
        }
        state
            .authz
            .check(reviewer, scope.org, document, "approve")
            .await
            .map_err(|_| {
                AppError::Conflict("An accepted reviewer no longer has approval authority.".into())
            })?;
    }
    state
        .authz
        .check(actor, scope.org, scope.id, "release")
        .await?;
    let receipt=clients.releases(&scope.backend_project,&scope.tenant,reqwest::Method::POST,&["v1","releases"],Some(&json!({"idempotency_key":release_key,"expected_main_head":expected,"checkpoint_payload_b64":cp["payload_b64"],"checkpoint_signature_hex":cp["signature_hex"],"preview_id":preview["preview_id"],"artifact_digest":preview["artifact_digest"],"acceptance_payload_b64":proof["payload_b64"],"acceptance_signature_hex":proof["signature_hex"]}))).await?;
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
    ] {
        if receipt[key] != cp["payload"][key] {
            return Err(AppError::Unavailable(
                "Release evidence does not match the accepted checkpoint.".into(),
            ));
        }
    }
    if let Some(tx) = owned {
        tx.commit().await?;
    }
    Ok(
        json!({"phase":if receipt["state"]=="succeeded"{"released"}else{"review"},"backend":{"release":receipt}}),
    )
}
pub(super) async fn acceptance_eligible(
    state: &AppState,
    scope: &Scope,
    versions: &Value,
    proof: &Value,
    revision: i64,
) -> AppResult<bool> {
    let current: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(scope.org)
        .fetch_one(&state.pool)
        .await?;
    if current != revision {
        return Ok(false);
    }
    let Some(versions) = versions.as_array() else {
        return Ok(false);
    };
    for version in versions {
        let Some(document) = version["documentId"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
        else {
            return Ok(false);
        };
        let current: Option<i64> =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(document)
                .bind(scope.org)
                .fetch_optional(&state.pool)
                .await?;
        if current != version["version"].as_i64() {
            return Ok(false);
        }
        let rows=sqlx::query("SELECT reviewer_id,status FROM workspace_reviews WHERE document_id=$1 AND document_version=$2 AND status<>'cancelled'").bind(document).bind(current).fetch_all(&state.pool).await?;
        let primary:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_artifacts WHERE thread_id=$1 AND document_id=$2 AND kind IN ('brief','criteria','plan'))").bind(scope.id).bind(document).fetch_one(&state.pool).await?;
        if (primary && rows.is_empty())
            || rows
                .iter()
                .any(|row| row.get::<String, _>("status") != "approved")
        {
            return Ok(false);
        }
        for row in rows {
            if state
                .authz
                .check(row.get("reviewer_id"), scope.org, document, "approve")
                .await
                .is_err()
            {
                return Ok(false);
            }
        }
    }
    let Some(approvals) = proof
        .pointer("/payload/approval_decisions")
        .and_then(Value::as_array)
    else {
        return Ok(false);
    };
    for approval in approvals {
        let Some(document) = approval["document_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
        else {
            return Ok(false);
        };
        let Some(reviewer) = approval["reviewer_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
        else {
            return Ok(false);
        };
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM workspace_reviews WHERE document_id=$1 AND reviewer_id=$2 AND document_version=$3 AND status='approved')").bind(document).bind(reviewer).bind(approval["version"].as_i64()).fetch_one(&state.pool).await?;
        if !valid
            || state
                .authz
                .check(reviewer, scope.org, document, "approve")
                .await
                .is_err()
        {
            return Ok(false);
        }
    }
    let current: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(scope.org)
        .fetch_one(&state.pool)
        .await?;
    Ok(current == revision)
}
