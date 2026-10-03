use super::*;

pub(super) async fn feedback(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    payload: &Value,
    operation: &str,
) -> AppResult<Value> {
    let run = run(state, scope).await?;
    if let Some(frozen) =
        operations::frozen_request(state, scope.org, actor, operation, None).await?
    {
        return deliver_feedback(state, actor, scope, clients, &run, &frozen).await;
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT evidence ? 'pendingInputs' FROM backend_runs WHERE thread_id=$1",
    )
    .bind(scope.id)
    .fetch_one(&state.pool)
    .await?
    {
        return Err(AppError::Conflict(
            "Wait for the previous feedback's input validation before revising again.".into(),
        ));
    }
    let text = payload["body"]
        .as_str()
        .or_else(|| payload["text"].as_str())
        .or_else(|| payload["feedback"].as_str())
        .filter(|s| !s.trim().is_empty() && s.len() <= 32_000)
        .ok_or_else(|| AppError::Invalid("Provide feedback under 32,000 bytes.".into()))?;
    let inspected = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "inspect",
            &json!({"task":run}),
        )
        .await?;
    let workers = inspected["workers"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Delivery returned no worker inspection.".into()))?;
    let steps = inspected["steps"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Delivery returned no step inspection.".into()))?;
    let matches = workers
        .iter()
        .filter(|worker| {
            worker["status"] == "idle"
                && steps.iter().any(|step| {
                    step["id"] == worker["step"]
                        && step["state"] == "succeeded"
                        && step["name"].as_str().is_some_and(|name| {
                            name == "implement" || name.starts_with("implement.followup-")
                        })
                })
        })
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(AppError::Conflict(
            "There is no unambiguous implementation worker ready for feedback.".into(),
        ));
    }
    let worker = matches[0]["id"]
        .as_str()
        .ok_or_else(|| AppError::Unavailable("Worker identity is missing.".into()))?;
    let current = summary(state, scope, clients).await?;
    let commit = current
        .pointer("/run/commit_sha")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AppError::Conflict("Wait for the current revision before sending feedback.".into())
        })?;
    let cp = checkpoint(&current)?;
    let inputs: Value =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2")
            .bind(scope.id)
            .bind(scope.org)
            .fetch_one(&state.pool)
            .await?;
    for source in source_ids(&inputs)? {
        state.authz.check(actor, scope.org, source, "read").await?;
    }
    let canonical =
        projection::released_merge_checkpoint(state, scope, clients, &cp, &inputs, &current)
            .await?;
    let finding_validation = feedback_validation(payload, commit, &cp, canonical.as_ref())?;
    for source in source_ids(&inputs)? {
        state.authz.check(actor, scope.org, source, "read").await?;
    }
    let finding_refs = signals::feedback_refs(
        state,
        actor,
        scope,
        clients,
        payload,
        &run,
        &finding_validation,
    )
    .await?;
    // Always target and compare the actual current merge head and validation,
    // even when the UI selects its exact canonically released predecessor.
    let submission = frozen_submission(state, actor, scope, &json!({}), operation).await?;
    let key = upstream_key(actor, operation);
    let body = format!(
        "Human feedback:\n{text}\n\nAcknowledge this exact delivery before acting. Implement and commit the revised inputs, then use Horde's existing trusted Run validation pipeline to produce a fresh verified checkpoint after acknowledgment, including when the commit is unchanged. Do not assert, invent, or sign checkpoint verification yourself. Prior signed validation checks: {}. Reconcile the current main head before checkpointing when needed.\n\nUse these newly frozen inputs for this revision. Earlier conversation requirements are superseded by these explicit versions:\n{}",
        cp["payload"]["passed_checks"],
        submission["objective"]
            .as_str()
            .ok_or_else(|| AppError::Unavailable(
                "Frozen feedback inputs are unavailable.".into()
            ))?
    );
    let body = if finding_refs.is_empty() {
        body
    } else {
        format!(
            "{body}\n\nExact owning Signals finding references for this repair (evidence, not additional authority):\n{}",
            serde_json::to_string(&finding_refs).map_err(anyhow::Error::from)?
        )
    };
    let request = json!({"task":run,"id":key,"worker":worker,"body":body,"actionable":true,"refs":{"tenant_id":scope.tenant,"project_id":scope.backend_project,"thread_id":scope.id,"brief_id":scope.id,"run_id":run,"target_commit_sha":commit,"actor_id":actor,"feedback_id":operation,"artifact_versions":submission["artifactVersions"],"previous_validation_id":cp["payload"]["validation_id"],"findings":finding_refs}});
    let pending = json!({"operationId":key,"messageId":key,"workerId":worker,"previousStepId":matches[0]["step"],"previousValidationId":cp["payload"]["validation_id"],"previousHead":commit,"artifactVersions":submission["artifactVersions"],"objective":submission["objective"],"findingRefs":finding_refs});
    let frozen = operations::frozen_request(
        state,
        scope.org,
        actor,
        operation,
        Some(&json!({"horde":request,"pendingInputs":pending})),
    )
    .await?
    .ok_or_else(|| AppError::Unavailable("Feedback inputs could not be reserved.".into()))?;
    deliver_feedback(state, actor, scope, clients, &run, &frozen).await
}

/// Accepted provenance may identify the reviewed predecessor, while execution
/// still targets the actual current, validated Run head.
pub(super) fn feedback_validation(
    payload: &Value,
    current_commit: &str,
    checkpoint: &Value,
    canonical: Option<&(Value, Value, Value)>,
) -> AppResult<String> {
    if payload["commit"].as_str() != Some(current_commit)
        && !canonical.is_some_and(|(accepted, _, _)| {
            payload["commit"].as_str().is_some()
                && payload["commit"] == accepted["payload"]["commit_sha"]
        })
    {
        return Err(AppError::Conflict(
            "The Run has changed. Review the current revision first.".into(),
        ));
    }
    canonical
        .map(|(accepted, _, _)| &accepted["payload"]["validation_id"])
        .unwrap_or(&checkpoint["payload"]["validation_id"])
        .as_str()
        .map(str::to_owned)
        .ok_or(AppError::Forbidden)
}

async fn deliver_feedback(
    state: &AppState,
    actor: Uuid,
    scope: &Scope,
    clients: &Clients,
    run: &str,
    frozen: &Value,
) -> AppResult<Value> {
    let request = frozen.get("horde").unwrap_or(frozen);
    signals::revalidate_feedback_refs(state, actor, scope, clients, run, request).await?;
    if let Some(pending) = frozen.get("pendingInputs") {
        let mut tx = state.pool.begin().await?;
        let mut evidence: Value = sqlx::query_scalar(
            "SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 FOR UPDATE",
        )
        .bind(scope.id)
        .bind(scope.org)
        .fetch_one(&mut *tx)
        .await?;
        if evidence["inputFeedbackOperationId"] == pending["operationId"] {
            tx.commit().await?;
        } else {
            if !evidence["pendingInputs"].is_null()
                && evidence["pendingInputs"]["operationId"] != pending["operationId"]
            {
                return Err(AppError::Conflict(
                    "Another input revision is pending.".into(),
                ));
            }
            let mut sources = source_ids(&evidence)?;
            sources.extend(source_ids(
                &json!({"artifactVersions":pending["artifactVersions"]}),
            )?);
            if let Some(findings) = pending["findingRefs"].as_array() {
                for finding in findings {
                    sources.extend(source_ids(
                        &json!({"artifactVersions":finding["artifactVersions"]}),
                    )?);
                }
            }
            sources.sort_unstable();
            sources.dedup();
            for source in &sources {
                state.authz.check(actor, scope.org, *source, "read").await?;
                state
                    .authz
                    .ensure_audience_subset_in_tx(&mut tx, scope.org, *source, scope.id)
                    .await?;
            }
            evidence["inputSourceResourceIds"] = json!(sources);
            if evidence["pendingInputs"].is_null() {
                evidence["pendingInputs"] = pending.clone();
            }
            sqlx::query("UPDATE backend_runs SET evidence=$2,updated_at=now() WHERE thread_id=$1")
                .bind(scope.id)
                .bind(evidence)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
    }
    let receipt = match clients
        .horde(&scope.backend_project, &scope.tenant, "steer", request)
        .await
    {
        Ok(receipt) => receipt,
        Err(error) => {
            if let Some(pending) = frozen.get("pendingInputs") {
                let key = pending["operationId"].as_str().ok_or(AppError::Forbidden)?;
                if matches!(
                    error,
                    AppError::Invalid(_)
                        | AppError::Forbidden
                        | AppError::NotFound
                        | AppError::Conflict(_)
                ) {
                    let cleared = sqlx::query("UPDATE backend_runs SET evidence=evidence-'pendingInputs',updated_at=now() WHERE thread_id=$1 AND org_id=$2 AND evidence->'pendingInputs'->>'operationId'=$3 AND NOT(evidence->'pendingInputs' ? 'deliveryReceipt') AND NOT(evidence->'pendingInputs' ? 'deliveryUnknown')")
                        .bind(scope.id).bind(scope.org).bind(key).execute(&state.pool).await?.rows_affected();
                    if cleared == 0 {
                        let unknown: bool = sqlx::query_scalar("SELECT COALESCE(evidence->'pendingInputs'->>'operationId'=$3 AND evidence->'pendingInputs' ? 'deliveryUnknown',false) FROM backend_runs WHERE thread_id=$1 AND org_id=$2")
                            .bind(scope.id).bind(scope.org).bind(key).fetch_one(&state.pool).await?;
                        if unknown {
                            return Err(AppError::Unavailable("Feedback delivery is uncertain. Reconcile the original operation after backend access is restored.".into()));
                        }
                    }
                } else {
                    sqlx::query("UPDATE backend_runs SET evidence=jsonb_set(evidence,'{pendingInputs,deliveryUnknown}','true'::jsonb),updated_at=now() WHERE thread_id=$1 AND org_id=$2 AND evidence->'pendingInputs'->>'operationId'=$3")
                        .bind(scope.id).bind(scope.org).bind(key).execute(&state.pool).await?;
                }
            }
            return Err(error);
        }
    };
    if receipt["id"] != request["id"] {
        return Err(AppError::Unavailable(
            "Feedback receipt identity needs reconciliation.".into(),
        ));
    }
    if let Some(pending) = frozen.get("pendingInputs") {
        sqlx::query("UPDATE backend_runs SET evidence=jsonb_set(evidence,'{pendingInputs,deliveryReceipt}',$3),updated_at=now() WHERE thread_id=$1 AND evidence->'pendingInputs'->>'operationId'=$2").bind(scope.id).bind(pending["operationId"].as_str()).bind(&receipt).execute(&state.pool).await?;
    }
    Ok(
        json!({"runId":run,"phase":"building","backend":{"feedback":receipt,"inputsPending":frozen.get("pendingInputs").is_some()}}),
    )
}

pub(super) fn source_ids(evidence: &Value) -> AppResult<Vec<Uuid>> {
    let mut ids = Vec::new();
    for versions in [
        &evidence["artifactVersions"],
        &evidence["pendingInputs"]["artifactVersions"],
    ] {
        if versions.is_null() {
            continue;
        }
        for version in versions.as_array().ok_or(AppError::Forbidden)? {
            ids.push(
                version["documentId"]
                    .as_str()
                    .and_then(|value| Uuid::parse_str(value).ok())
                    .ok_or(AppError::Forbidden)?,
            );
        }
    }
    if !evidence["inputSourceResourceIds"].is_null() {
        let sources = evidence["inputSourceResourceIds"]
            .as_array()
            .ok_or(AppError::Forbidden)?;
        for source in sources {
            ids.push(
                source
                    .as_str()
                    .and_then(|value| Uuid::parse_str(value).ok())
                    .ok_or(AppError::Forbidden)?,
            );
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Pending source versions become authoritative only with an acknowledged
/// delivery followed by a different, currently verified checkpoint identity.
pub(super) async fn prepare_inputs(
    state: &AppState,
    scope: &Scope,
    clients: &Clients,
    current: &Value,
) -> AppResult<bool> {
    let evidence: Value =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1")
            .bind(scope.id)
            .fetch_one(&state.pool)
            .await?;
    let pending = &evidence["pendingInputs"];
    if pending.is_null() {
        return Ok(true);
    }
    let cp = match checkpoint(current) {
        Ok(cp) => cp,
        Err(_) => return Ok(false),
    };
    if pending["deliveryReceipt"].is_null()
        || cp["payload"]["validation_id"] == pending["previousValidationId"]
    {
        return Ok(false);
    }
    let inspected = clients
        .horde(
            &scope.backend_project,
            &scope.tenant,
            "inspect",
            &json!({"task":run(state,scope).await?}),
        )
        .await?;
    let ack = inspected["feedback_receipts"]
        .as_array()
        .and_then(|receipts| {
            receipts.iter().find(|receipt| {
                receipt["message_id"] == pending["messageId"]
                    && receipt["worker_id"] == pending["workerId"]
                    && receipt["ack"].as_i64() == Some(1)
            })
        })
        .and_then(|receipt| receipt["ack_seq"].as_i64());
    let event = &inspected["checkpoint_event"];
    if ack.is_none_or(|seq| {
        seq < 1
            || event["event_seq"]
                .as_i64()
                .is_none_or(|checkpoint| checkpoint <= seq)
    }) || event["validation_id"] != cp["payload"]["validation_id"]
        || event["commit_sha"] != cp["payload"]["commit_sha"]
    {
        return Ok(false);
    }
    let worker = inspected["workers"].as_array().and_then(|workers| {
        workers.iter().find(|worker| {
            worker["id"] == pending["workerId"]
                && worker["step"] != pending["previousStepId"]
                && worker["status"] == "idle"
        })
    });
    let Some(worker) = worker else {
        return Ok(false);
    };
    if !inspected["steps"].as_array().is_some_and(|steps| {
        steps
            .iter()
            .any(|step| step["id"] == worker["step"] && step["state"] == "succeeded")
    }) {
        return Ok(false);
    }
    let mut tx = state.pool.begin().await?;
    let mut latest: Value =
        sqlx::query_scalar("SELECT evidence FROM backend_runs WHERE thread_id=$1 FOR UPDATE")
            .bind(scope.id)
            .fetch_one(&mut *tx)
            .await?;
    if latest["pendingInputs"].is_null() {
        tx.commit().await?;
        return Ok(true);
    }
    if latest["pendingInputs"]["operationId"] != pending["operationId"] {
        return Ok(false);
    }
    let mut history = latest["inputSourceHistory"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    history.push(json!({"artifactVersions":latest["artifactVersions"],"validationId":pending["previousValidationId"],"commit":pending["previousHead"]}));
    latest["inputFeedbackOperationId"] = pending["operationId"].clone();
    latest["inputSourceHistory"] = json!(history);
    latest["artifactVersions"] = pending["artifactVersions"].clone();
    latest["currentInputObjective"] = pending["objective"].clone();
    latest["inputCheckpointValidationId"] = cp["payload"]["validation_id"].clone();
    latest
        .as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("pendingInputs");
    sqlx::query("UPDATE backend_runs SET evidence=$2,updated_at=now() WHERE thread_id=$1")
        .bind(scope.id)
        .bind(latest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}
