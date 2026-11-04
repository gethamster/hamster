//! Dispatcher-owned effects. A proposed invocation is not an execution receipt.
use super::{ExecutionContext, coordination as c};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::Digest;
use sqlx::Row;
use uuid::Uuid;

fn owning_action(action: &str, args: &Value) -> AppResult<(&'static str, Value)> {
    let mapped = match action {
        "signals.inspect" => "signals.inspect",
        "work.submit" => "build",
        "work.feedback" => "feedback",
        "release.accept" => "accept",
        "release.promote" => "release",
        "signals.remediate" => match args["action"].as_str() {
            Some("retry") => "retry",
            Some("finding") => "finding",
            Some("resolve_finding") => "resolve_finding",
            _ => {
                return Err(AppError::Invalid(
                    "Choose a registered repair action.".into(),
                ));
            }
        },
        _ => {
            return Err(AppError::Invalid(
                "This action has no owning delivery adapter.".into(),
            ));
        }
    };
    let payload = args.get("payload").unwrap_or(args).clone();
    if !payload.is_object() {
        return Err(AppError::Invalid(
            "Provide typed delivery arguments.".into(),
        ));
    }
    // Never derive approval, a human answer or an acceptance identity from prose.
    if mapped == "accept"
        && ["commit", "validationId", "previewId", "artifactDigest"]
            .iter()
            .any(|key| payload[*key].as_str().is_none_or(str::is_empty))
    {
        return Err(AppError::Invalid(
            "Bind acceptance to the exact verified preview.".into(),
        ));
    }
    if mapped == "release"
        && payload["acceptanceOperationId"]
            .as_str()
            .is_none_or(str::is_empty)
    {
        return Err(AppError::Invalid(
            "Promote only an existing owning acceptance.".into(),
        ));
    }
    Ok((mapped, payload))
}

/// Private dispatcher hook, never a model capability. The claim and its budget
/// are persisted before I/O; reconciliation reuses the same owning operation.
pub async fn execute_invocation(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
    lease: Uuid,
) -> AppResult<Value> {
    dispatch_reserved(state, context, id, lease, false).await
}

/// Explicit reconciliation reuses the reserved owning operation. It never
/// creates another Run, increments the attempt budget or changes arguments.
pub async fn reconcile_invocation(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
) -> AppResult<Value> {
    // A finished owning receipt may be read even when the execution deadline
    // passed; reading it does not authorize another effect.
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(context.organization_id)
        .fetch_one(&mut *tx)
        .await?;
    let row=sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 AND org_id=$2 AND actor_id=$3 FOR UPDATE").bind(id).bind(context.organization_id).bind(context.actor_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let target: Uuid = row.get("target_id");
    state
        .authz
        .check(context.actor_id, context.organization_id, target, "read")
        .await?;
    if row.get::<Vec<Uuid>, _>("audience") != context.audience {
        return Err(AppError::Forbidden);
    }
    for member in &context.audience {
        state
            .authz
            .check(*member, context.organization_id, target, "read")
            .await?;
    }
    if let Some(evidence) = sqlx::query_scalar::<_, Value>(
        "SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(target)
    .bind(context.organization_id)
    .fetch_optional(&mut *tx)
    .await?
    {
        for source in crate::integrations::source_resource_ids(&evidence)? {
            for member in &context.audience {
                state
                    .authz
                    .check(*member, context.organization_id, source, "read")
                    .await?;
            }
        }
    }
    if let Some(decision) = row.get::<Option<Uuid>, _>("dependency_id") {
        let snapshot:Value=sqlx::query_scalar("SELECT source_snapshot FROM intelligence_decisions WHERE id=$1 AND org_id=$2 AND invocation_id=$3").bind(decision).bind(context.organization_id).bind(id).fetch_one(&mut *tx).await?;
        for source in snapshot.as_array().ok_or(AppError::Forbidden)? {
            if !super::knowledge::valid_source(state, &mut tx, context, c::id(source, "sourceId")?)
                .await?
            {
                return Err(AppError::Forbidden);
            }
        }
    }
    let action: String = row.get("action");
    let (owning, payload) = owning_action(&action, &row.get::<Value, _>("arguments"))?;
    let mut actor = context.actor_id;
    if c::decision_required(&action) {
        actor=sqlx::query_scalar("SELECT respondent_id FROM intelligence_decisions WHERE id=$1 AND invocation_id=$2 AND org_id=$3 AND state='consumed'").bind(row.get::<Option<Uuid>,_>("dependency_id")).bind(id).bind(context.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    }
    let receipt:Option<Value>=sqlx::query_scalar("SELECT result FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action=$5 AND request=$6 AND state='complete'").bind(context.organization_id).bind(target).bind(actor).bind(row.get::<String,_>("operation_id")).bind(owning).bind(payload).fetch_optional(&mut *tx).await?;
    if let Some(receipt) = receipt {
        sqlx::query("UPDATE intelligence_invocations SET state=CASE WHEN state='cancelled' THEN state ELSE 'complete' END,result=$2,lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id=$1").bind(id).bind(&receipt).execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(
            json!({"id":id,"state":if row.get::<String,_>("state")=="cancelled"{"cancelled"}else{"complete"},"effectState":"accepted","receipt":receipt}),
        );
    }
    tx.commit().await?;
    dispatch_reserved(state, context, id, Uuid::nil(), true).await
}
async fn dispatch_reserved(
    state: &AppState,
    context: &ExecutionContext,
    id: Uuid,
    lease: Uuid,
    reconcile: bool,
) -> AppResult<Value> {
    let mut guard = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 AND auth_revision=$2 FOR SHARE")
        .bind(context.organization_id)
        .bind(context.policy_revision)
        .fetch_optional(&mut *guard)
        .await?
        .ok_or(AppError::Forbidden)?;
    let row=sqlx::query("SELECT i.*,g.issuer_id,g.executor_id,g.revoked_at,g.expires_at AS grant_expires,g.action AS grant_action,g.target_id AS grant_target,g.audience AS grant_audience FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.id=$1 AND i.org_id=$2 FOR UPDATE OF i").bind(id).bind(context.organization_id).fetch_optional(&mut *guard).await?.ok_or(AppError::NotFound)?;
    let target: Uuid = row.get("target_id");
    let action: String = row.get("action");
    if row.get::<Uuid, _>("actor_id") != context.actor_id
        || row.get::<Uuid, _>("executor_id") != context.actor_id
        || row.get::<Vec<Uuid>, _>("audience") != context.audience
        || row.get::<Vec<Uuid>, _>("grant_audience") != context.audience
        || row.get::<Uuid, _>("grant_target") != target
        || row.get::<String, _>("grant_action") != action
        || row.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some()
        || row.get::<DateTime<Utc>, _>("grant_expires") <= Utc::now()
        || row.get::<i64, _>("policy_revision") != context.policy_revision
    {
        return Err(AppError::Forbidden);
    }
    for member in &context.audience {
        state
            .authz
            .check(*member, context.organization_id, target, "read")
            .await?;
    }
    if let Some(evidence) = sqlx::query_scalar::<_, Value>(
        "SELECT evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(target)
    .bind(context.organization_id)
    .fetch_optional(&mut *guard)
    .await?
    {
        for source in crate::integrations::source_resource_ids(&evidence)? {
            for member in &context.audience {
                state
                    .authz
                    .check(*member, context.organization_id, source, "read")
                    .await?;
            }
        }
    }
    if let Some(decision) = row.get::<Option<Uuid>, _>("dependency_id") {
        let snapshot:Value=sqlx::query_scalar("SELECT source_snapshot FROM intelligence_decisions WHERE id=$1 AND org_id=$2 AND invocation_id=$3").bind(decision).bind(context.organization_id).bind(id).fetch_one(&mut *guard).await?;
        for source in snapshot.as_array().ok_or(AppError::Forbidden)? {
            if !super::knowledge::valid_source(
                state,
                &mut guard,
                context,
                c::id(source, "sourceId")?,
            )
            .await?
            {
                return Err(AppError::Forbidden);
            }
        }
    }
    if row.get::<String, _>("state") == "complete" {
        let receipt = if action == "signals.inspect" {
            Some(crate::integrations::inspect_signals(state, context, target).await?)
        } else {
            row.get::<Option<Value>, _>("result")
        };
        return Ok(json!({"id":id,"state":"complete","effectState":"accepted","receipt":receipt}));
    }
    let uncertain = row.get::<String, _>("state") == "unknown"
        || row.get::<String, _>("state") == "running"
            && row
                .get::<Option<DateTime<Utc>>, _>("lease_until")
                .is_some_and(|t| t <= Utc::now());
    let valid_lease = row.get::<String, _>("state") == "running"
        && row.get::<Option<Uuid>, _>("lease_id") == Some(lease)
        && row.get::<Option<Uuid>, _>("lease_owner") == Some(context.actor_id)
        && row
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_some_and(|t| t > Utc::now());
    if !(if reconcile { uncertain } else { valid_lease })
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || row.get::<i32, _>("attempts") < 1
        || row.get::<i32, _>("attempts") > row.get::<i32, _>("max_attempts")
    {
        return Err(AppError::Conflict(
            "The work lease, deadline or budget is no longer valid.".into(),
        ));
    }
    let permission = c::permission(&action)?;
    for actor in &context.audience {
        state
            .authz
            .check(*actor, context.organization_id, target, "read")
            .await?;
    }
    state
        .authz
        .check(
            context.actor_id,
            context.organization_id,
            target,
            permission,
        )
        .await?;
    let issuer: Uuid = row.get("issuer_id");
    let delegation: bool =
        sqlx::query_scalar("SELECT authz_permission_valid($1,$2,$3,$4,true,ARRAY[]::uuid[])")
            .bind(context.organization_id)
            .bind(issuer)
            .bind(target)
            .bind(permission)
            .fetch_one(&mut *guard)
            .await?;
    if !delegation {
        return Err(AppError::Forbidden);
    }
    // Match owning Run serialization before locking decision source rows. Taking
    // source locks first could deadlock another acceptance holding this mutex.
    if ["release.accept", "release.promote"].contains(&action.as_str()) {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("studio-run-command:{target}"))
            .execute(&mut *guard)
            .await?;
    }
    let mut actor = context.actor_id;
    let mut approval_snapshot = None;
    if c::decision_required(&action) {
        let decision = row
            .get::<Option<Uuid>, _>("dependency_id")
            .ok_or(AppError::Forbidden)?;
        let d=sqlx::query("SELECT * FROM intelligence_decisions WHERE id=$1 AND org_id=$2 AND invocation_id=$3 AND state='consumed' AND kind='approval'").bind(decision).bind(context.organization_id).bind(id).fetch_optional(&mut *guard).await?.ok_or(AppError::Forbidden)?;
        if d.get::<Uuid, _>("target_id") != target
            || d.get::<i64, _>("target_version") != row.get::<i64, _>("target_version")
            || d.get::<String, _>("action") != action
            || d.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
            || d.get::<i64, _>("policy_revision") != context.policy_revision
            || d.get::<String, _>("request_hash") != row.get::<String, _>("request_hash")
            || d.get::<String, _>("action_operation_id") != row.get::<String, _>("operation_id")
            || d.get::<Vec<Uuid>, _>("audience") != context.audience
        {
            return Err(AppError::Forbidden);
        }
        // The authenticated assigned human's decision is the acceptance actor.
        actor = d.get("respondent_id");
        state
            .authz
            .check(actor, context.organization_id, target, permission)
            .await?;
        approval_snapshot = Some(d.get::<Value, _>("source_snapshot"));
        let scoped = ExecutionContext {
            actor_id: actor,
            ..context.clone()
        };
        if !super::presentation::snapshot_valid(
            state,
            &mut guard,
            &scoped,
            &d.get::<Value, _>("source_snapshot"),
        )
        .await?
        {
            return Err(AppError::Conflict(
                "Decision evidence changed before dispatch.".into(),
            ));
        }
    }
    let (owning, payload) = owning_action(&action, &row.get::<Value, _>("arguments"))?;
    let operation: String = row.get("operation_id");
    let version: i64 = sqlx::query_scalar(
        "SELECT version FROM resources WHERE id=$1 AND org_id=$2 AND kind='thread'",
    )
    .bind(target)
    .bind(context.organization_id)
    .fetch_optional(&mut *guard)
    .await?
    .ok_or(AppError::NotFound)?;
    let completed:Option<Value>=sqlx::query_scalar("SELECT result FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND state='complete' AND action=$5 AND request=$6").bind(context.organization_id).bind(target).bind(actor).bind(&operation).bind(owning).bind(&payload).fetch_optional(&mut *guard).await?;
    if version != row.get::<i64, _>("target_version") && completed.is_none() {
        return Err(AppError::Conflict(
            "The invocation target changed before dispatch.".into(),
        ));
    }
    let brief: String = sqlx::query_scalar("SELECT brief FROM workspace_threads WHERE id=$1")
        .bind(target)
        .fetch_one(&mut *guard)
        .await?;
    let cached_receipt = completed.is_some();
    let mut auto_completion = None;
    let mut owning_lease = None;
    let mut result = if let Some(receipt) = completed {
        Ok(receipt)
    } else if owning == "signals.inspect" {
        crate::integrations::inspect_signals(state, context, target).await
    } else if ["accept", "release"].contains(&owning) {
        match crate::integrations::dispatch_protected_in_connection(
            state, actor, target, owning, &payload, &operation, &mut guard,
        )
        .await
        {
            Ok((held, outcome)) => {
                owning_lease = held;
                outcome
            }
            Err(error) => Err(error),
        }
    } else {
        crate::integrations::dispatch(
            state,
            actor,
            &json!({"id":target,"brief":brief}),
            owning,
            &payload,
            &operation,
        )
        .await
    };
    if owning == "accept" && result.is_ok() {
        let automatic: bool =
            sqlx::query_scalar("SELECT release_policy='auto' FROM workspace_threads WHERE id=$1")
                .bind(target)
                .fetch_one(&mut *guard)
                .await?;
        if automatic
            && state
                .authz
                .check(actor, context.organization_id, target, "release")
                .await
                .is_ok()
        {
            // An acceptance must survive response loss before an irreversible
            // promotion. Commit the signed proof first, then reacquire its exact
            // source/policy ceiling for the stable child operation.
            guard.commit().await?;
            guard = state.pool.begin().await?;
            sqlx::query("SELECT id FROM organizations WHERE id=$1 AND auth_revision=$2 FOR SHARE")
                .bind(context.organization_id)
                .bind(context.policy_revision)
                .fetch_optional(&mut *guard)
                .await?
                .ok_or(AppError::Forbidden)?;
            let live:Option<Uuid>=sqlx::query_scalar("SELECT i.id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id WHERE i.id=$1 AND i.state IN('running','unknown') AND i.lease_id IS NOT DISTINCT FROM $2 AND i.deadline>now() AND g.revoked_at IS NULL AND g.expires_at>now() FOR UPDATE OF i").bind(id).bind(row.get::<Option<Uuid>,_>("lease_id")).fetch_optional(&mut *guard).await?;
            if live.is_none() {
                return Err(AppError::Conflict(
                    "The continuation was cancelled or expired after acceptance.".into(),
                ));
            }
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(format!("studio-run-command:{target}"))
                .execute(&mut *guard)
                .await?;
            let scoped = ExecutionContext {
                actor_id: actor,
                ..context.clone()
            };
            if !super::presentation::snapshot_valid(
                state,
                &mut guard,
                &scoped,
                approval_snapshot.as_ref().ok_or(AppError::Forbidden)?,
            )
            .await?
            {
                return Err(AppError::Conflict(
                    "Accepted sources changed before automatic promotion.".into(),
                ));
            }
            let child = format!(
                "auto-release-{}",
                hex::encode(sha2::Sha256::digest(format!("{actor}:{operation}")))
            );
            let (child_lease, child_result) =
                match crate::integrations::dispatch_protected_in_connection(
                    state,
                    actor,
                    target,
                    "release",
                    &json!({"acceptanceOperationId":operation}),
                    &child,
                    &mut guard,
                )
                .await
                {
                    Ok(dispatched) => dispatched,
                    Err(error) => (None, Err(error)),
                };
            auto_completion = child_lease.map(|lease| {
                let outcome = match &child_result {
                    Ok(value) => Ok(value.clone()),
                    Err(error) => Err(AppError::Unavailable(error.to_string())),
                };
                (child.clone(), lease, outcome)
            });
            result = match child_result {
                Ok(released) => {
                    let patch = result.as_mut().unwrap();
                    patch["phase"] = released["phase"].clone();
                    patch["backend"]["release"] = released["backend"]["release"].clone();
                    patch["backend"]["autoReleaseOperationId"] = json!(child);
                    result
                }
                Err(error) => Err(error),
            };
        }
    }
    let (status, receipt) = match &result {
        Ok(patch) => ("complete", Some(patch.clone())),
        Err(AppError::Unavailable(_)) => ("unknown", None),
        Err(_) => ("failed", None),
    };
    sqlx::query("UPDATE intelligence_invocations SET state=$2,result=$3,lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id=$1 AND lease_id IS NOT DISTINCT FROM $4 AND state IN('running','unknown')").bind(id).bind(status).bind(&receipt).bind(row.get::<Option<Uuid>,_>("lease_id")).execute(&mut *guard).await?;
    super::events::emit_in_tx(
        &mut guard,
        context.organization_id,
        target,
        "invocation.result",
        &format!("{id}:{lease}"),
        json!({"invocationId":id,"state":status,"operationId":operation}),
    )
    .await?;
    guard.commit().await?;
    if let Some((child, child_lease, outcome)) = auto_completion {
        crate::integrations::operations::finish(
            state,
            context.organization_id,
            actor,
            &child,
            &child_lease,
            &outcome,
        )
        .await?;
    }
    if let Some(owning_lease) = &owning_lease {
        crate::integrations::operations::finish(
            state,
            context.organization_id,
            actor,
            &operation,
            owning_lease,
            &result,
        )
        .await?;
    }
    if !cached_receipt
        && owning != "signals.inspect"
        && let Ok(patch) = &result
    {
        crate::workspace::record_backend_state(&state.pool, target, patch).await?;
    }
    result.map(
        |receipt| json!({"id":id,"state":"complete","effectState":"accepted","receipt":receipt}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_delivery_requires_exact_evidence() {
        assert!(owning_action("release.accept", &json!({"approved":true})).is_err());
        assert!(owning_action("release.promote", &json!({"commit":"invented"})).is_err());
        assert!(owning_action("work.answer", &json!({"classification":"technical"})).is_err());
        assert_eq!(
            owning_action("signals.inspect", &json!({})).unwrap(),
            ("signals.inspect", json!({}))
        );
        assert!(owning_action("signals.remediate", &json!({"action":"feedback"})).is_err());
        let args = json!({"payload":{"commit":"actual","text":"change"}});
        assert_eq!(
            owning_action("work.feedback", &args).unwrap(),
            ("feedback", args["payload"].clone())
        );
    }
}
