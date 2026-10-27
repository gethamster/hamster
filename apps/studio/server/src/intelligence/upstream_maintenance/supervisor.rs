//! A compact view of already-issued maintenance authority, never a new grant.
use super::*;
use crate::{
    AppState,
    intelligence::{ExecutionContext, coordination as c, runtime_affinity, workspace},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;

const VISIBLE: &[&str] = &[
    "context",
    "workspace.context",
    "workspace.create_thread",
    "workspace.command",
    "workspace.read_document",
    "workspace.edit_document",
    "workspace.action.build",
    "workspace.action.answer_question",
    "invocation.get",
    "invocation.finish",
    "guidance.package",
    "guidance.list",
    "guidance.get",
];

struct Approved {
    invocation: Uuid,
    routine: Uuid,
    grant: Uuid,
    target: Uuid,
    occurrence: String,
    expiry: DateTime<Utc>,
    marker: Value,
    owner: runtime_affinity::Profile,
    identity: Value,
}

async fn approved(state: &AppState, ctx: &ExecutionContext) -> AppResult<Option<Approved>> {
    let Some(grant) = ctx.automation_grant_id else {
        return Ok(None);
    };
    let proposals: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('proposal',proposal,'workRef',work_ref,'externalGrantId',external_grant_id,'requestHash',request_hash) FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'")
        .bind(ctx.organization_id).bind(grant).fetch_all(&state.pool).await?;
    let rows = sqlx::query("SELECT i.*,r.id AS routine_id,r.paused,r.arguments AS routine_arguments,r.runtime_owner AS routine_owner,r.actor_id AS routine_actor,r.target_id AS routine_target,r.action AS routine_action,o.occurrence_key,g.expires_at AS grant_expiry FROM intelligence_invocations i LEFT JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id LEFT JOIN intelligence_routines r ON r.id=o.routine_id AND r.grant_id=i.grant_id AND r.org_id=i.org_id JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.org_id=$1 AND i.grant_id=$2 AND i.actor_id=$3 AND i.work_ref->>'conversationId'=$4")
        .bind(ctx.organization_id).bind(grant).bind(ctx.actor_id).bind(ctx.conversation_id.map(|v|v.to_string()).unwrap_or_default()).fetch_all(&state.pool).await?;
    let marked = proposals.iter().any(|p| {
        p["proposal"]["arguments"]
            .get("upstreamMaintenance")
            .is_some()
    }) || rows.iter().any(|r| {
        r.get::<Value, _>("arguments")
            .get("upstreamMaintenance")
            .is_some()
            || r.get::<Option<Value>, _>("routine_arguments")
                .is_some_and(|a| a.get("upstreamMaintenance").is_some())
    });
    if !marked {
        return Ok(None);
    }
    if rows.len() != 1 || proposals.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let row = &rows[0];
    let approval = &proposals[0];
    let proposal = &approval["proposal"];
    let arguments: Value = row.get("arguments");
    let action: String = row.get("action");
    validate_arguments(&action, &arguments).map_err(|_| AppError::Forbidden)?;
    let marker = arguments["upstreamMaintenance"].clone();
    let policy: ApprovedMaintenance =
        serde_json::from_value(marker.clone()).map_err(|_| AppError::Forbidden)?;
    policy.validate().map_err(|_| AppError::Forbidden)?;
    let target: Uuid = row.get("target_id");
    let routine: Uuid = row
        .get::<Option<Uuid>, _>("routine_id")
        .ok_or(AppError::Forbidden)?;
    let routine_args: Value = row
        .get::<Option<Value>, _>("routine_arguments")
        .ok_or(AppError::Forbidden)?;
    let expiry: DateTime<Utc> = row.get("grant_expiry");
    let mut expected_arguments = proposal["arguments"]
        .as_object()
        .ok_or(AppError::Forbidden)?
        .clone();
    expected_arguments.insert(
        "_foundryExternalGrantId".into(),
        json!(ctx.external_grant_id),
    );

    if ctx.resource_id != Some(target)
        || row.get::<Option<bool>, _>("paused") != Some(false)
        || row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || expiry <= Utc::now()
        || row.get::<Value, _>("work_ref")["cancelConfirmed"] == true
        || !row.get::<Value, _>("work_ref")["nativeRuntimeTerminal"].is_null()
        || row.get::<Option<Uuid>, _>("routine_actor") != Some(ctx.actor_id)
        || row.get::<Option<Uuid>, _>("routine_target") != Some(target)
        || row.get::<Option<String>, _>("routine_action").as_deref() != Some(action.as_str())
        || routine_args != arguments
        || arguments != Value::Object(expected_arguments)
        || approval["externalGrantId"] != json!(ctx.external_grant_id)
        || approval["workRef"]["kind"] != "routine"
        || approval["workRef"]["id"] != json!(routine)
        || proposal["arguments"]["upstreamMaintenance"] != marker
        || proposal["action"] != action
        || proposal["targetId"] != json!(target)
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    c::grant_authorized(state, &mut tx, ctx, grant, target, &action).await?;
    let owner = runtime_affinity::routine_in_tx(&mut tx, routine).await?;
    let invocation_owner: runtime_affinity::Profile = serde_json::from_value(
        row.get::<Option<Value>, _>("runtime_owner")
            .ok_or(AppError::Forbidden)?,
    )
    .map_err(|_| AppError::Forbidden)?;
    let conversation = runtime_affinity::conversation_in_tx(
        &mut tx,
        ctx.organization_id,
        ctx.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await?;
    if owner != invocation_owner || owner != conversation {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    let invocation: Uuid = row.get("id");
    Ok(Some(Approved {
        invocation,
        routine,
        grant,
        target,
        occurrence: row
            .get::<Option<String>, _>("occurrence_key")
            .ok_or(AppError::Forbidden)?,
        expiry,
        marker: marker.clone(),
        owner,
        identity: json!({"id":invocation,"routine":routine,"grant":grant,"target":target,"arguments":arguments,"marker":marker,"requestHash":row.get::<String,_>("request_hash"),"approvalRequestHash":approval["requestHash"],"expiry":expiry}),
    }))
}

/// Only the context response changes visibility; broker/internal lifecycle operations keep their owners.
pub(crate) async fn context(
    state: &AppState,
    ctx: &ExecutionContext,
) -> AppResult<ExecutionContext> {
    if approved(state, ctx).await?.is_none() {
        return Ok(ctx.clone());
    }
    Ok(ExecutionContext {
        capabilities: ctx
            .capabilities
            .iter()
            .filter(|cap| VISIBLE.contains(&cap.as_str()))
            .cloned()
            .collect(),
        ..ctx.clone()
    })
}

pub(crate) async fn bootstrap(
    state: &AppState,
    ctx: &ExecutionContext,
) -> AppResult<Option<Value>> {
    let Some(bound) = approved(state, ctx).await? else {
        return Ok(None);
    };
    workspace::audience_read(state, ctx, bound.target).await?;
    let target:Value=sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'kind',r.kind,'version',r.version,'name',p.name) FROM resources r JOIN projects p ON p.id=r.id AND p.org_id=r.org_id WHERE r.id=$1 AND r.org_id=$2 AND r.kind='project'")
        .bind(bound.target).bind(ctx.organization_id).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let binding:Value=sqlx::query_scalar("SELECT jsonb_build_object('projectId',id,'backendProjectId',backend_project_id,'tenantId',backend_tenant_id) FROM projects WHERE id=$1 AND org_id=$2")
        .bind(bound.target).bind(ctx.organization_id).fetch_one(&state.pool).await?;
    // Reuse the owning workspace's 100-record projection ceiling. Overflow is a hold,
    // never evidence that unfinished work is absent or a limit on workers/tasks.
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.org_id=$1 AND r.project_id=$2 AND authz_permission_valid($1,$3,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id LIMIT 101")
        .bind(ctx.organization_id).bind(bound.target).bind(ctx.actor_id).fetch_all(&state.pool).await?;
    if ids.len() > 100 {
        return Err(AppError::Unavailable("Maintenance work inventory exceeds the compact projection; reconcile the owning project before dispatch.".into()));
    }
    let pending = pending_operations(state, ctx, bound.target, &ids).await?;
    let mut work = Vec::new();
    for id in ids {
        let projected = workspace::execute(
            state,
            ctx,
            "workspace.context",
            json!({"kind":"thread_delivery","id":id}),
        )
        .await?;
        let mut fields = projected.as_object().ok_or(AppError::Forbidden)?.clone();
        fields.insert(
            "maintenanceDelivery".into(),
            pending.get(&id).cloned().unwrap_or_else(
                || json!({"blockedByUnresolvedOperation":false,"ownPendingOperations":[]}),
            ),
        );
        work.push(Value::Object(fields));
    }
    let current = approved(state, ctx).await?.ok_or(AppError::Forbidden)?;
    if current.identity != bound.identity || current.owner != bound.owner {
        return Err(AppError::Forbidden);
    }
    Ok(Some(
        json!({"schemaVersion":1,"skill":"upstream-maintenance","policy":bound.marker,
        "invocationId":bound.invocation,"routineId":bound.routine,"automationGrantId":bound.grant,
        "occurrenceId":bound.occurrence,"expiresAt":bound.expiry,"runtimeOwner":bound.owner,
        "target":target,"projectBinding":binding,"work":work,"instructions":INSTRUCTIONS}),
    ))
}

async fn pending_operations(
    state: &AppState,
    ctx: &ExecutionContext,
    project: Uuid,
    children: &[Uuid],
) -> AppResult<BTreeMap<Uuid, Value>> {
    let rows = sqlx::query("SELECT o.resource_id,o.actor_id,o.operation_id,o.action,o.state FROM backend_operations o JOIN resources r ON r.id=o.resource_id AND r.org_id=o.org_id WHERE o.org_id=$1 AND r.project_id=$2 AND r.id=ANY($3) AND authz_permission_valid($1,$4,r.id,'read',false,ARRAY[]::uuid[]) AND o.state IN ('dispatching','unknown') ORDER BY o.resource_id,o.updated_at,o.operation_id LIMIT 101")
        .bind(ctx.organization_id).bind(project).bind(children).bind(ctx.actor_id)
        .fetch_all(&state.pool).await?;
    if rows.len() > 100 {
        return Err(AppError::Unavailable("Maintenance pending operation inventory exceeds the compact projection; preserve the blocked work and report this hold.".into()));
    }
    let mut grouped: BTreeMap<Uuid, Vec<Value>> = BTreeMap::new();
    for row in rows {
        let entries = grouped.entry(row.get("resource_id")).or_default();
        if row.get::<Uuid, _>("actor_id") == ctx.actor_id {
            entries.push(json!({"operationId":row.get::<String,_>("operation_id"),
                "action":row.get::<String,_>("action"),"state":row.get::<String,_>("state")}));
        }
    }
    Ok(grouped
        .into_iter()
        .map(|(id, own)| {
            (
                id,
                json!({
                    "blockedByUnresolvedOperation":true,"ownPendingOperations":own
                }),
            )
        })
        .collect())
}

const INSTRUCTIONS: &str = "Use this server-derived current project and work inventory instead of broad discovery or historical version/count facts in the stored prompt. Load upstream-maintenance through load_skill; independent skill loading and child creation may share one tool-call round. First reconcile all supplied work, existing Run/operation identities and uncertain outcomes; never infer that an unavailable/uncertain Run is absent. Continue a real existing Run through its owning workspace operations. If maintenanceDelivery.blockedByUnresolvedOperation is true, preserve that child and all pending operation identities as blocked; never Build or retry a no-Run child behind this fence. The ownPendingOperations list intentionally omits other actors identities and request contents; an empty list does not clear the blocked flag. This inventory cannot settle an UNKNOWN operation. Reconcile the ledger, active tasks, PRs, merges and releases before selecting independent work. Create a new child only for a genuinely independent eligible batch whose scope does not duplicate blocked or active work; if eligibility or overlap is uncertain, submit nothing. For each such new cohesive batch create one child work thread in this exact project, using a stable operationId, then Build using its returned current owning projection/version/review receipts once. Inspect only when that evidence is missing, stale or uncertain. Preserve operationId/payload/version on uncertain replies; inspect/reconcile rather than duplicate. Give the worker the approved objective and upstream-maintenance skill: it must reconcile active tasks, PRs, merges and releases before effects, then run cargo xtask upstream collect, check and report using task_summary.upstream_maintenance.binding.upstreams and collected_until. Write the exact heads file and use --heads-file and --until; an interrupted collection uses --resume with the same heads/cutoff. No replacement upstream heads, task/worker caps, new authority or budget. Preserve PR-only shipping and all human acceptance/repository protections. A submitted Build is admitted/running, never finished publication. Save the supervision report with invocation.finish even when every batch is blocked or no new work is eligible, using this exact invocation and actual current source versions. Include only confirmed owning receipt references; a blocked-only report may have an empty receiptRefs list. Never manufacture a Build receipt or claim the blocked operation was settled. State coverage, links and blockers honestly; an admitted or continuing Run is running and publication unverified. This pending supervision report does not claim asynchronous worker completion. Stop further effects on pause, revocation, expiry or exhausted budgets; independently admitted durable workers may continue only under their own still-valid authority. Keep unchanged observations quiet.";
