use super::*;
use sqlx::{Postgres, Transaction};

#[async_trait::async_trait]
pub(crate) trait AcceptanceCompletionGuard: Send + Sync {
    async fn validate(&self, state: &AppState, tx: &mut Transaction<'_, Postgres>)
    -> AppResult<()>;
}

/// Capture the same canonical checkpoint and preview that the owning acceptance
/// implementation validates. Caller retains its organization/run/source locks.
pub(crate) async fn capture_decision_evidence(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    thread: Uuid,
    action: &str,
    payload: &Value,
) -> AppResult<Value> {
    if !["accept", "release"].contains(&action) {
        return Err(AppError::Forbidden);
    }
    let scope = scope(
        state,
        actor,
        thread,
        if action == "accept" {
            "approve"
        } else {
            "release"
        },
    )
    .await?;
    let clients = Clients::configured(scope.org)?;
    let inputs: Value =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 FOR SHARE")
            .bind(thread)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::NotFound)?;
    if inputs.get("pendingInputs").is_some() {
        return Err(AppError::Conflict(
            "Validate pending Run inputs before requesting a decision.".into(),
        ));
    }
    let current = checkpoint(&summary(state, &scope, &clients).await?)?;
    let release_policy: String =
        sqlx::query_scalar("SELECT release_policy FROM workspace_threads WHERE id=$1 FOR SHARE")
            .bind(thread)
            .fetch_one(&mut *conn)
            .await?;
    if action == "release" {
        let operation = payload["acceptanceOperationId"]
            .as_str()
            .ok_or(AppError::Forbidden)?;
        let row=sqlx::query("SELECT actor_id,checkpoint,preview,artifact_versions,policy_revision,proof FROM backend_acceptances WHERE thread_id=$1 AND operation_id=$2 FOR SHARE").bind(thread).bind(operation).fetch_optional(&mut *conn).await?.ok_or_else(||AppError::Conflict("Accept this exact preview before requesting release.".into()))?;
        let checkpoint: Value = row.get("checkpoint");
        if checkpoint != current {
            return Err(AppError::Conflict(
                "The accepted checkpoint changed.".into(),
            ));
        }
        return Ok(
            json!({"checkpoint":checkpoint,"preview":row.get::<Value,_>("preview"),"acceptanceOperationId":operation,"acceptanceActorId":row.get::<Uuid,_>("actor_id"),"artifactVersions":row.get::<Value,_>("artifact_versions"),"policyRevision":row.get::<i64,_>("policy_revision"),"proof":row.get::<Value,_>("proof"),"runInputs":inputs,"releasePolicy":release_policy,"revision":decision_revision(&checkpoint,&row.get::<Value,_>("preview"))?}),
        );
    }
    let selected = payload["previewId"].as_str().ok_or(AppError::Forbidden)?;
    let preview = clients
        .releases(
            &scope.backend_project,
            &scope.tenant,
            reqwest::Method::GET,
            &["v1", "previews", selected],
            None,
        )
        .await?;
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
        if preview[key] != current["payload"][key] {
            return Err(AppError::Unavailable(
                "Preview evidence does not match this checkpoint.".into(),
            ));
        }
    }
    acceptance::validate_accept_view(payload, &current["payload"], &preview)?;
    if preview["state"] != "ready" {
        return Err(AppError::Conflict(
            "Only a ready preview can be proposed for acceptance.".into(),
        ));
    }
    let preview = canonical_decision_preview(&preview)?;
    Ok(
        json!({"checkpoint":current,"preview":preview,"runInputs":inputs,"releasePolicy":release_policy,"revision":decision_revision(&current,&preview)?}),
    )
}
fn canonical_decision_preview(preview: &Value) -> AppResult<Value> {
    let mut fields = serde_json::Map::new();
    for key in [
        "preview_id",
        "artifact_digest",
        "state",
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "commit_sha",
        "validation_id",
    ] {
        let value = preview
            .get(key)
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                AppError::Unavailable("Canonical preview evidence is incomplete.".into())
            })?;
        fields.insert(key.into(), value.clone());
    }
    Ok(Value::Object(fields))
}
/// Proof has committed before this call. Reuse canonical automatic/manual/hold
/// behavior and its stable child operation rather than implementing another policy.
pub(crate) async fn complete_decision_acceptance(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    receipt: Value,
    guard: &dyn AcceptanceCompletionGuard,
) -> AppResult<Value> {
    let scope = scope(state, actor, thread, "read").await?;
    let clients = Clients::configured(scope.org)?;
    acceptance::accepted_result_guarded(
        state,
        actor,
        &scope,
        &clients,
        operation,
        receipt["backend"]["acceptance"].clone(),
        receipt["backend"]["preview"].clone(),
        Some(guard),
    )
    .await
}

fn decision_revision(checkpoint: &Value, preview: &Value) -> AppResult<Value> {
    let mut revision = json!({"commit":checkpoint["payload"]["commit_sha"],"validationId":checkpoint["payload"]["validation_id"],"previewId":preview["preview_id"],"artifactDigest":preview["artifact_digest"]});
    for (key, source) in [
        ("expectedMainHead", "expected_main_head"),
        ("validatedTreeSha", "validated_tree_sha"),
    ] {
        if let Some(value) = checkpoint["payload"].get(source) {
            revision[key] = value.clone();
        }
    }
    if ["commit", "validationId", "previewId", "artifactDigest"]
        .iter()
        .any(|key| revision[key].as_str().is_none_or(str::is_empty))
    {
        return Err(AppError::Conflict(
            "The accepted revision evidence is incomplete.".into(),
        ));
    }
    Ok(revision)
}

/// Recover the committed signed acceptance before refreshing decision authority.
pub(crate) async fn committed_decision_acceptance(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
    actor: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<Option<Value>> {
    let row=sqlx::query("SELECT proof,preview FROM backend_acceptances WHERE thread_id=$1 AND actor_id=$2 AND operation_id=$3").bind(thread).bind(actor).bind(operation).fetch_optional(conn).await?;
    let Some(row) = row else { return Ok(None) };
    let mut evidence: Value = row.get("proof");
    let preview: Value = row.get("preview");
    acceptance::validate_accept_view(payload, &evidence["payload"], &preview)?;
    evidence["operationId"] = json!(operation);
    Ok(Some(
        json!({"phase":"review","acceptanceOperationId":operation,"backend":{"acceptance":evidence,"preview":preview}}),
    ))
}

/// Observe an already committed release without authorizing or submitting a new one.
pub(crate) async fn recover_decision_release(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    evidence: &Value,
) -> AppResult<Option<Value>> {
    let scope = scope(state, actor, thread, "read").await?;
    let clients = Clients::configured(scope.org)?;
    acceptance::existing_release_receipt(
        &clients,
        &scope,
        actor,
        operation,
        &evidence["checkpoint"]["payload"],
        &evidence["preview"],
    )
    .await
}

#[cfg(test)]
#[path = "decision_owner_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "decision_contract_tests.rs"]
mod contract_tests;
