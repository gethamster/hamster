//! Private Signals ingress: durable event identity first, existing routine admission second.
use super::*;
use crate::integrations::delivery;
use serde::Serialize;
use std::time::Duration;
#[cfg(test)]
#[path = "signals_smoke.rs"]
mod smoke;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    limit: i64,
}
#[derive(Default, Serialize)]
struct Counts {
    scanned: u32,
    queued: u32,
    suppressed: u32,
    deferred: u32,
}

async fn pause_invalid(state: &AppState, original: &sqlx::postgres::PgRow) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(original.get::<Uuid, _>("org_id"))
        .fetch_one(&mut *tx)
        .await?;
    let changed = sqlx::query("UPDATE intelligence_routines SET paused=true WHERE id=$1 AND org_id=$2 AND trigger=$3 AND NOT paused AND NOT EXISTS(SELECT 1 FROM intelligence_routine_occurrences active_o JOIN intelligence_invocations active_i ON active_i.id=active_o.invocation_id WHERE active_o.routine_id=intelligence_routines.id AND active_i.state IN('queued','waiting','running','unknown')) RETURNING id")
        .bind(original.get::<Uuid,_>("id")).bind(original.get::<Uuid,_>("org_id"))
        .bind(original.get::<Value,_>("trigger")).fetch_optional(&mut *tx).await?;
    if changed.is_some() {
        events::emit_in_tx(&mut tx,original.get("org_id"),original.get("target_id"),
            "routine.authority_changed",&original.get::<Uuid,_>("id").to_string(),
            json!({"routineId":original.get::<Uuid,_>("id"),"state":"paused","reason":"authority_approved_sources_or_budget_changed"})).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn ingest(state: &AppState, mut args: Value) -> AppResult<Value> {
    channels::require_signer()?;
    let transport = args.clone();
    args.as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("_runtimeOwner");
    let input: Input = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Provide only a bounded Signals trigger limit.".into()))?;
    if !(1..=20).contains(&input.limit) {
        return Err(AppError::Invalid(
            "Signals trigger limit must be between one and twenty.".into(),
        ));
    }
    tokio::time::timeout(
        Duration::from_secs(8),
        ingest_bounded(state, input.limit, &transport),
    )
    .await
    .map_err(|_| AppError::Unavailable("Signals ingestion reached its bounded deadline.".into()))?
}

async fn context(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
) -> AppResult<(AppState, ExecutionContext)> {
    let arguments: Value = row.get("arguments");
    let external = match &arguments["_foundryExternalGrantId"] {
        Value::Null => None,
        Value::String(id) => Some(id.parse::<Uuid>().map_err(|_| AppError::Forbidden)?),
        _ => return Err(AppError::Forbidden),
    };
    let mut scoped = state.clone();
    if let Some(id) = external {
        let grant = crate::agent_access::active_grant(state, id).await?;
        if grant.org_id != row.get::<Uuid, _>("org_id")
            || grant.actor_id != row.get::<Uuid, _>("actor_id")
        {
            return Err(AppError::Forbidden);
        }
        scoped.authz = std::sync::Arc::new(state.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        ));
    }
    let mut ctx = crate::intelligence::browser_context(
        &scoped,
        row.get("actor_id"),
        row.get("org_id"),
        Some(row.get("target_id")),
    )
    .await?;
    ctx.external_grant_id = external;
    ctx.audience = row.get("audience");
    ctx.initiating_actor_id = row.get("issuer_id");
    ctx.automation_grant_id = Some(row.get("grant_id"));
    if ctx.policy_revision != row.get::<i64, _>("policy_revision")
        || row.get::<String, _>("action") != "agent.invoke"
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = scoped.pool.begin().await?;
    let grant = c::grant_authorized(
        &scoped,
        &mut tx,
        &ctx,
        row.get("grant_id"),
        row.get("target_id"),
        "agent.invoke",
    )
    .await?;
    if grant.get::<i32, _>("invocations_reserved") >= grant.get::<i32, _>("max_invocations")
        || grant.get::<i64, _>("tokens_reserved")
            + row.get::<i64, _>("max_tokens") * i64::from(row.get::<i32, _>("max_attempts"))
            > grant.get::<i64, _>("token_budget")
    {
        return Err(AppError::Conflict(
            "Signals routine has exhausted its approved budget.".into(),
        ));
    }
    let scoped = crate::intelligence::guidance::with_automation_read_sources_in_tx(
        &scoped,
        &mut tx,
        &ctx,
        row.get("grant_id"),
    )
    .await?;
    fresh_in_tx(&scoped, &mut tx, &ctx, row).await?;
    tx.commit().await?;
    Ok((scoped, ctx))
}

async fn fresh_in_tx(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    original: &sqlx::postgres::PgRow,
) -> AppResult<sqlx::postgres::PgRow> {
    c::grant_authorized(
        state,
        conn,
        ctx,
        original.get("grant_id"),
        original.get("target_id"),
        "agent.invoke",
    )
    .await?;
    let row =
        sqlx::query("SELECT * FROM intelligence_routines WHERE id=$1 AND org_id=$2 FOR UPDATE")
            .bind(original.get::<Uuid, _>("id"))
            .bind(ctx.organization_id)
            .fetch_one(&mut *conn)
            .await?;
    let trigger: Value = row.get("trigger");
    if row.get::<bool, _>("paused")
        || row.get::<Value, _>("trigger") != original.get::<Value, _>("trigger")
        || row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<Uuid, _>("grant_id") != original.get::<Uuid, _>("grant_id")
        || row.get::<Uuid, _>("target_id") != original.get::<Uuid, _>("target_id")
        || row.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || row.get::<i64, _>("policy_revision") != ctx.policy_revision
        || trigger["binding"]["audience"] != json!(ctx.audience)
        || trigger["binding"]["policyRevision"] != ctx.policy_revision
    {
        return Err(AppError::Forbidden);
    }
    let binding = &trigger["binding"];
    let resource=sqlx::query("SELECT r.version,r.project_id,p.backend_tenant_id,p.backend_project_id FROM resources r JOIN projects p ON p.id=r.project_id AND p.org_id=r.org_id WHERE r.id=$1 AND r.org_id=$2 FOR SHARE OF r,p")
        .bind(row.get::<Uuid,_>("target_id")).bind(ctx.organization_id).fetch_one(&mut *conn).await?;
    if binding["orgId"] != ctx.organization_id.to_string()
        || binding["targetId"] != row.get::<Uuid, _>("target_id").to_string()
        || binding["targetVersion"] != resource.get::<i64, _>("version")
        || binding["projectId"] != resource.get::<Uuid, _>("project_id").to_string()
        || binding["tenantId"].as_str()
            != resource
                .get::<Option<String>, _>("backend_tenant_id")
                .as_deref()
        || binding["backendProjectId"].as_str()
            != resource
                .get::<Option<String>, _>("backend_project_id")
                .as_deref()
    {
        return Err(AppError::Forbidden);
    }
    let run = sqlx::query(
        "SELECT run_id,evidence FROM backend_runs WHERE thread_id=$1 AND org_id=$2 FOR SHARE",
    )
    .bind(row.get::<Uuid, _>("target_id"))
    .bind(ctx.organization_id)
    .fetch_one(&mut *conn)
    .await?;
    if binding["runId"] != run.get::<String, _>("run_id") {
        return Err(AppError::Forbidden);
    }
    let evidence: Value = run.get("evidence");
    for member in &ctx.audience {
        state
            .authz
            .check_in_tx(
                conn,
                *member,
                ctx.organization_id,
                row.get("target_id"),
                "read",
            )
            .await?;
        for source in crate::integrations::source_resource_ids(&evidence)? {
            state
                .authz
                .check_in_tx(conn, *member, ctx.organization_id, source, "read")
                .await?;
        }
    }
    Ok(row)
}

async fn ingest_bounded(state: &AppState, limit: i64, args: &Value) -> AppResult<Value> {
    let (owner, legacy) = crate::intelligence::runtime_affinity::selection(args)?;
    let filter = crate::intelligence::runtime_affinity::selector("r", true, 2, 3);
    let candidates=sqlx::query(&format!("SELECT r.*,g.issuer_id FROM intelligence_routines r JOIN intelligence_automation_grants g ON g.id=r.grant_id WHERE {filter} AND r.trigger->>'kind'='signals.finding.created.v1' AND NOT r.paused AND NOT EXISTS(SELECT 1 FROM intelligence_routine_occurrences active_o JOIN intelligence_invocations active_i ON active_i.id=active_o.invocation_id WHERE active_o.routine_id=r.id AND active_i.state IN('queued','waiting','running','unknown')) ORDER BY r.source_polled_at NULLS FIRST,r.id LIMIT $1"))
        .bind(limit).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    let mut counts = Counts::default();
    for original in candidates {
        let id: Uuid = original.get("id");
        if !crate::intelligence::runtime_affinity::matches_routine(state, args, id).await? {
            continue;
        }
        // Private scheduling metadata prevents one unavailable source starving other approved triggers.
        sqlx::query("UPDATE intelligence_routines SET source_polled_at=now() WHERE id=$1")
            .bind(id)
            .execute(&state.pool)
            .await?;
        let (scoped, ctx) = match context(state, &original).await {
            Ok(value) => value,
            Err(
                AppError::Forbidden
                | AppError::NotFound
                | AppError::Unauthorized
                | AppError::Conflict(_),
            ) => {
                pause_invalid(state, &original).await?;
                counts.deferred += 1;
                continue;
            }
            Err(error) => return Err(error),
        };
        let trigger: Value = original.get("trigger");
        let binding = &trigger["binding"];
        let cursor: Option<String> = original.get("source_cursor");
        let after = cursor
            .as_deref()
            .map(Uuid::parse_str)
            .transpose()
            .map_err(|_| AppError::Forbidden)?;
        let page = delivery::signal_event_page(&scoped, &ctx, binding, after).await;
        match page {
            Ok(page) => {
                let guard = match ctx.external_grant_id {
                    Some(id) => Some(crate::agent_access::operation_guard(&scoped, id).await?),
                    None => None,
                };
                let mut tx = scoped.pool.begin().await?;
                let fresh = match fresh_in_tx(&scoped, &mut tx, &ctx, &original).await {
                    Ok(row) => row,
                    Err(AppError::Forbidden | AppError::NotFound) => {
                        counts.deferred += 1;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if fresh.get::<Option<String>, _>("source_cursor") != cursor {
                    counts.deferred += 1;
                    continue;
                }
                for event in page.events {
                    let event_id = c::id(&event, "event_id")?;
                    let event_hash = c::digest(&event)?;
                    let eligible = delivery::signal_event_matches(&event, binding)?;
                    let kind = event["event_type"]
                        .as_str()
                        .ok_or(AppError::Forbidden)?
                        .to_owned();
                    let payload = if eligible {
                        json!({"event":event,"triggerHash":c::digest(&trigger)?})
                    } else {
                        json!({"providerEventId":event_id,"eventHash":event_hash,"reason":"outside_approved_trigger"})
                    };
                    let stored = events::enqueue_in_tx(
                        &mut tx,
                        ctx.organization_id,
                        &events::Envelope {
                            resource_id: original.get("target_id"),
                            producer: "foundry:signals".into(),
                            operation_id: format!(
                                "signals:{}",
                                c::digest(&json!([id, binding["tenantId"], event_id]))?
                            ),
                            direction: "inbox".into(),
                            kind,
                            payload,
                            connection_id: Some(id),
                            provider_message_id: Some(event_id.to_string()),
                            thread_key: Some(original.get::<Uuid, _>("target_id").to_string()),
                            body_digest: Some(event_hash),
                        },
                    )
                    .await?;
                    counts.scanned += 1;
                    if eligible {
                        counts.queued += u32::from(stored["state"] == "queued");
                    } else {
                        sqlx::query("UPDATE intelligence_events SET state='suppressed',receipt=jsonb_build_object('state','suppressed','reason','outside_approved_trigger'),updated_at=now() WHERE id=$1 AND state='queued'")
                            .bind(c::id(&stored,"id")?).execute(&mut *tx).await?;
                        counts.suppressed += 1;
                    }
                }
                sqlx::query("UPDATE intelligence_routines SET source_cursor=$2 WHERE id=$1")
                    .bind(id)
                    .bind(page.next_cursor.map(|v| v.to_string()))
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                if let Some(guard) = guard {
                    guard.commit().await?;
                }
            }
            Err(_) => counts.deferred += 1,
        }
        if let Err(error) = admit_pending(&scoped, &ctx, &original, &mut counts).await {
            match error {
                AppError::Database(_) | AppError::Internal(_) => return Err(error),
                _ => counts.deferred += 1,
            }
        }
    }
    Ok(serde_json::to_value(counts).map_err(anyhow::Error::from)?)
}

async fn admit_pending(
    state: &AppState,
    ctx: &ExecutionContext,
    original: &sqlx::postgres::PgRow,
    counts: &mut Counts,
) -> AppResult<()> {
    let routine: Uuid = original.get("id");
    let Some(event)=sqlx::query("SELECT * FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND connection_id=$3 AND producer='foundry:signals' AND direction='inbox' AND state='queued' ORDER BY cursor LIMIT 1")
        .bind(ctx.organization_id).bind(original.get::<Uuid,_>("target_id")).bind(routine)
        .fetch_optional(&state.pool).await? else {return Ok(());};
    let payload: Value = event.get("payload");
    let trigger: Value = original.get("trigger");
    let owner_event = c::id(&payload["event"], "event_id")?.to_string();
    let hash = c::digest(&payload["event"])?;
    if payload["triggerHash"] != c::digest(&trigger)?
        || event.get::<Option<String>, _>("body_digest").as_deref() != Some(hash.as_str())
        || event
            .get::<Option<String>, _>("provider_message_id")
            .as_deref()
            != Some(owner_event.as_str())
    {
        return Err(AppError::Forbidden);
    }
    let reference =
        delivery::signal_event_ref(state, ctx, &trigger["binding"], &payload["event"]).await?;
    let guard = match ctx.external_grant_id {
        Some(id) => Some(crate::agent_access::operation_guard(state, id).await?),
        None => None,
    };
    let mut tx = state.pool.begin().await?;
    fresh_in_tx(state, &mut tx, ctx, original).await?;
    let still_queued: bool =
        sqlx::query_scalar("SELECT state='queued' FROM intelligence_events WHERE id=$1 FOR UPDATE")
            .bind(event.get::<Uuid, _>("id"))
            .fetch_one(&mut *tx)
            .await?;
    if !still_queued {
        return Ok(());
    }
    let receipt = if let Some(reference) = reference {
        let receipt = routines::admit_signal_event_in_tx(
            state,
            &mut tx,
            ctx,
            routine,
            event.get("id"),
            &owner_event,
            &hash,
            &reference,
        )
        .await?;
        match receipt["state"].as_str() {
            Some("admitted" | "replay") => {}
            Some("deferred") => counts.deferred += 1,
            Some("suppressed") => counts.suppressed += 1,
            _ => {
                return Err(AppError::Unavailable(
                    "Signals admission returned an invalid receipt.".into(),
                ));
            }
        }
        receipt
    } else {
        counts.suppressed += 1;
        json!({"state":"suppressed","reason":"finding_ineligible_or_resolved"})
    };
    let status = if receipt["state"] == "deferred" {
        "queued"
    } else if receipt["state"] == "suppressed" {
        "suppressed"
    } else {
        "complete"
    };
    sqlx::query("UPDATE intelligence_events SET state=$2,receipt=$3,updated_at=now() WHERE id=$1")
        .bind(event.get::<Uuid, _>("id"))
        .bind(status)
        .bind(receipt)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if let Some(guard) = guard {
        guard.commit().await?;
    }
    Ok(())
}
