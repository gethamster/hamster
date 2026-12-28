use super::acceptance::acceptance_eligible;
use super::*;

#[path = "release_readback.rs"]
mod release_readback;

/// Thread facts already loaded by `workspace::projection::project_thread_inner` so
/// delivery projection skips duplicate lookups while preserving every uncached authz check.
pub struct PreloadedThread {
    pub conversation_id: Option<Uuid>,
    pub backend_run_evidence: Option<Value>,
    pub backend_provisioned: bool,
}

pub async fn project_thread(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    project_thread_with_preloaded(state, actor, id, None).await
}

pub async fn project_thread_with_preloaded(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    preloaded: Option<PreloadedThread>,
) -> AppResult<Value> {
    let mut result = json!({});
    let (conversation_id, backend_run_evidence, provisioned) = match preloaded {
        Some(loaded) => (
            loaded.conversation_id,
            loaded.backend_run_evidence,
            loaded.backend_provisioned,
        ),
        None => {
            let conversation_id = sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM agent_conversations WHERE thread_id=$1",
            )
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
            let backend_run_evidence = sqlx::query_scalar::<_, Value>(
                "SELECT evidence FROM backend_runs WHERE thread_id=$1",
            )
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
            let provisioned = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM resources r JOIN projects p ON p.id=r.project_id AND p.org_id=r.org_id WHERE r.id=$1 AND p.backend_tenant_id IS NOT NULL AND p.backend_project_id IS NOT NULL)",
            )
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
            (conversation_id, backend_run_evidence, provisioned)
        }
    };
    if let Some(conversation) = conversation_id {
        // Access decides this, not the agent: the page reads the conversation from Studio's
        // stored records. `load` would also look for a running workspace, so one that sleeps,
        // starts or cannot start would take a stored answer off the thread, and each page read
        // would wake the workspace or keep it awake.
        let conversation = conversations::authorized(state, actor, conversation, "read").await?;
        result["conversationId"] = json!(conversation.id)
    }
    if let Some(inputs) = backend_run_evidence {
        let scope = scope(state, actor, id, "read").await?;
        let clients = Clients::configured(scope.org)?;
        for source in revisions::source_ids(&inputs)? {
            state.authz.check(actor, scope.org, source, "read").await?;
        }
        let summary = summary(state, &scope, &clients).await?;
        let mut inputs_ready = revisions::prepare_inputs(state, &scope, &clients, &summary).await?;
        let active: Value =
            sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1")
                .bind(id)
                .fetch_one(&state.pool)
                .await?;
        for source in revisions::source_ids(&active)? {
            state.authz.check(actor, scope.org, source, "read").await?;
        }
        let released_checkpoint = if inputs_ready {
            match checkpoint(&summary) {
                Ok(cp) => {
                    released_merge_checkpoint(state, &scope, &clients, &cp, &active, &summary)
                        .await?
                }
                Err(_) => None,
            }
        } else {
            None
        };
        // The owning release read may outlive an ACL change; never publish old source access.
        for source in revisions::source_ids(&active)? {
            state.authz.check(actor, scope.org, source, "read").await?;
        }
        if !active["inputCheckpointValidationId"].is_null()
            && active["inputCheckpointValidationId"]
                != summary["run"]["checkpoint"]["validation_id"]
            && !released_checkpoint
                .as_ref()
                .is_some_and(|(accepted, _, _)| {
                    accepted["payload"]["validation_id"] == active["inputCheckpointValidationId"]
                })
        {
            inputs_ready = false;
        }
        result["executionArtifactVersions"] = active["artifactVersions"].clone();
        result["runId"] = json!(run(state, &scope).await?);
        result["backend"] = json!({"summary":public_summary::project(&summary),"inputsPending":!inputs_ready,"mergeCheckpoint":null});
        // A connected Run needs fresh projected evidence before a saved released
        // phase can be reused. Preview/acceptance/release reads refine it below. The thread's
        // projection derives stage and state from this phase and the summary's status.
        result["phase"] = json!("building");
        questions::project(
            state,
            &scope,
            &clients,
            result["runId"].as_str().ok_or(AppError::Forbidden)?,
        )
        .await?;
        if inputs_ready {
            if let Ok(cp) = checkpoint(&summary) {
                let (cp, preview) = if let Some((accepted, preview, release)) = released_checkpoint
                {
                    result["backend"]["mergeCheckpoint"] = cp;
                    result["backend"]["release"] = release;
                    (accepted, preview)
                } else {
                    (cp.clone(), preview(&clients, &scope, &cp).await?)
                };
                result["backend"]["checkpoint"] = cp.clone();
                result["backend"]["preview"] = preview.clone();
                if let (Some(base), Some(head)) = (
                    cp["payload"]["expected_main_head"].as_str(),
                    cp["payload"]["commit_sha"].as_str(),
                ) {
                    match clients
                    .horde(
                        &scope.backend_project,
                        &scope.tenant,
                        "run_changes",
                        &json!({"task":result["runId"],"expected_base":base,"expected_head":head}),
                    )
                    .await
                {
                    Ok(changes) => {
                        if changes["run_id"] != result["runId"]
                            || changes["project_id"] != scope.backend_project
                            || changes["tenant_id"] != scope.tenant
                            || changes["base_sha"] != base
                            || changes["head_sha"] != head
                        {
                            return Err(AppError::Unavailable(
                                "Source evidence does not match the reviewed checkpoint.".into(),
                            ));
                        }
                        result["backend"]["changes"] = changes;
                    }
                    Err(_) => result["backend"]["sourceStatus"] = json!("unavailable"),
                }
                }
                if preview["state"] == "ready" {
                    result["phase"] = json!("prototype");
                    result["prototype"] = json!({"url":preview["url"],"commit":preview["commit_sha"],"previewId":preview["preview_id"],"artifactDigest":preview["artifact_digest"],"state":preview["state"]})
                }
                if let Some(acceptance)=sqlx::query("SELECT operation_id,proof,artifact_versions,policy_revision FROM backend_acceptances WHERE thread_id=$1 AND preview->>'preview_id'=$2 AND checkpoint->'payload'->>'commit_sha'=$3 ORDER BY created_at DESC LIMIT 1").bind(id).bind(preview["preview_id"].as_str()).bind(cp["payload"]["commit_sha"].as_str()).fetch_optional(&state.pool).await?{
    result["backend"]["acceptanceEligible"]=json!(acceptance_eligible(state,&scope,&acceptance.get::<Value,_>("artifact_versions"),&acceptance.get::<Value,_>("proof"),acceptance.get::<i64,_>("policy_revision")).await?);
    result["acceptanceOperationId"]=json!(acceptance.get::<String,_>("operation_id"));result["backend"]["acceptance"]=acceptance.get::<Value,_>("proof");result["backend"]["acceptance"]["operationId"]=result["acceptanceOperationId"].clone();result["phase"]=json!("review");
   }
            }
        } else {
            result["phase"] = json!("building");
            result["prototype"] = Value::Null;
            result["acceptanceOperationId"] = Value::Null;
            for key in ["checkpoint", "preview", "acceptance", "changes", "release"] {
                result["backend"][key] = Value::Null;
            }
            result["backend"]["acceptanceEligible"] = json!(false);
        }
        if let Some(readback) =
            release_readback::project(state, actor, &scope, &clients, &active, &summary).await?
        {
            if let Some(acceptance) = readback["acceptance"]["operationId"].as_str() {
                result["acceptanceOperationId"] = json!(acceptance);
            }
            if readback["release"]["state"] == "succeeded"
                && readback["acceptance"].is_object()
                && summary["status"] == "succeeded"
                && inputs_ready
            {
                result["phase"] = json!("released");
            }
            for (key, value) in readback.as_object().ok_or(AppError::Forbidden)? {
                result["backend"][key] = value.clone();
            }
        }
    }
    if provisioned {
        let scope = scope(state, actor, id, "read").await?;
        let clients = Clients::configured(scope.org)?.within_signals_project(scope.project);
        if clients.signals_read_enabled(&scope.backend_project, &scope.tenant)? {
            if result["backend"].is_null() {
                result["backend"] = json!({});
            }
            match signals::discover(state, &scope, &clients, &[actor]).await {
                Ok(findings) => result["backend"]["findings"] = json!(findings),
                Err(AppError::Unavailable(_)) => {
                    result["backend"]["signalsStatus"] = json!("unavailable")
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(result)
}

/// A release may integrate the accepted branch into a merge commit and validate
/// that merge afterward. Preserve the exact accepted deployment identity only
/// when canonical release evidence binds that merge and its identical tree.
pub(super) async fn released_merge_checkpoint(
    state: &AppState,
    scope: &Scope,
    clients: &Clients,
    checkpoint: &Value,
    inputs: &Value,
    summary: &Value,
) -> AppResult<Option<(Value, Value, Value)>> {
    if !inputs["pendingInputs"].is_null()
        || summary["status"] != "succeeded"
        || super::checkpoint(summary).as_ref().ok() != Some(checkpoint)
    {
        return Ok(None);
    }
    let Some(prior) = sqlx::query(
        "SELECT actor_id,operation_id,result FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND action='release' AND state='complete' AND result IS NOT NULL ORDER BY updated_at DESC LIMIT 1",
    ).bind(scope.org).bind(scope.id).fetch_optional(&state.pool).await? else { return Ok(None); };
    // The ledger is immutable historical evidence, including a pre-recovery Held receipt.
    // Only the fresh owning service can confirm that the original release succeeded.
    let historical: Value = prior.get("result");
    let Some(key) = historical["backend"]["release"]["idempotency_key"].as_str() else {
        return Ok(None);
    };
    let expected_key = upstream_key(
        prior.get("actor_id"),
        &prior.get::<String, _>("operation_id"),
    )
    .replace(':', "-");
    if key != expected_key {
        return Err(AppError::Unavailable(
            "Released operation identity differs from its original request.".into(),
        ));
    }
    let release = clients
        .release_status(&scope.backend_project, &scope.tenant, key)
        .await?;
    if release["idempotency_key"] != key {
        return Err(AppError::Unavailable(
            "Owning release identity changed.".into(),
        ));
    }
    let payload = &checkpoint["payload"];
    if release["state"] != "succeeded"
        || release["merge_commit_sha"].as_str().is_none()
        || release["validated_tree_sha"].as_str().is_none()
        || release["merge_commit_sha"] != payload["commit_sha"]
        || release["validated_tree_sha"] != payload["tree_sha"]
    {
        return Ok(None);
    }
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
    ] {
        if release[key] != payload[key] {
            return Err(AppError::Unavailable(
                "Released merge evidence differs from this Run.".into(),
            ));
        }
    }
    let Some(row) = sqlx::query(
        "SELECT actor_id,checkpoint,preview,artifact_versions FROM backend_acceptances WHERE thread_id=$1 AND checkpoint->'payload'->>'validation_id'=$2 AND checkpoint->'payload'->>'commit_sha'=$3 AND preview->>'preview_id'=$4 AND preview->>'artifact_digest'=$5 ORDER BY created_at DESC LIMIT 1",
    ).bind(scope.id).bind(release["validation_id"].as_str()).bind(release["commit_sha"].as_str()).bind(release["preview_id"].as_str()).bind(release["artifact_digest"].as_str()).fetch_optional(&state.pool).await? else { return Ok(None); };
    let accepted: Value = row.get("checkpoint");
    let preview: Value = row.get("preview");
    if row.get::<Value, _>("artifact_versions") != inputs["artifactVersions"]
        || accepted["payload"]["tree_sha"] != release["validated_tree_sha"]
        || release["expected_main_head"] != accepted["payload"]["expected_main_head"]
        || release["actor_id"] != row.get::<Uuid, _>("actor_id").to_string()
        || preview["state"] != "ready"
        || preview["commit_sha"] != release["commit_sha"]
        || (!inputs["inputCheckpointValidationId"].is_null()
            && inputs["inputCheckpointValidationId"] != accepted["payload"]["validation_id"])
    {
        return Ok(None);
    }
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
        "validation_id",
    ] {
        if preview[key] != accepted["payload"][key] || preview[key] != release[key] {
            return Err(AppError::Unavailable(
                "Accepted preview lineage differs from its owning release.".into(),
            ));
        }
    }
    let Some(raw) = accepted["payload_b64"].as_str() else {
        return Ok(None);
    };
    let Some(bytes) = STANDARD.decode(raw).ok() else {
        return Ok(None);
    };
    if serde_json::from_slice::<Value>(&bytes).ok().as_ref() != Some(&accepted["payload"])
        || accepted["signature_hex"].as_str().is_none_or(str::is_empty)
    {
        return Ok(None);
    }
    for key in [
        "tenant_id",
        "project_id",
        "thread_id",
        "brief_id",
        "run_id",
        "branch_ref",
    ] {
        if accepted["payload"][key] != payload[key] {
            return Err(AppError::Unavailable(
                "Acceptance lineage differs from this Run.".into(),
            ));
        }
    }
    let latest: Value=sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 AND project_id=$3 AND run_id=$4")
        .bind(scope.id).bind(scope.org).bind(scope.project).bind(payload["run_id"].as_str()).fetch_one(&state.pool).await?;
    if !latest["pendingInputs"].is_null()
        || latest["artifactVersions"] != inputs["artifactVersions"]
        || latest["inputCheckpointValidationId"] != inputs["inputCheckpointValidationId"]
    {
        return Ok(None);
    }
    Ok(Some((accepted, preview, release)))
}

#[cfg(test)]
#[path = "post_release_smoke.rs"]
mod post_release_smoke;

#[cfg(test)]
#[path = "release_readback_smoke.rs"]
mod release_readback_smoke;
