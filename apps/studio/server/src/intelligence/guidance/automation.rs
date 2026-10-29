//! Human approval binds one immutable proposal to the existing grant/work owners.
use super::super::{ExecutionContext, coordination as c, events, knowledge as store, routines};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proposal {
    operation_id: String,
    target_id: Uuid,
    target_version: i64,
    action: String,
    intent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trigger: Option<routines::Trigger>,
    arguments: Value,
    #[serde(deserialize_with = "postgres_instant")]
    expires_at: DateTime<Utc>,
    max_invocations: i32,
    max_attempts: i32,
    #[serde(default = "bounded_calls")]
    budget_kind: String,
    max_model_calls: i32,
    max_input_bytes: i64,
    max_output_bytes: i64,
    timezone: Option<String>,
    local_time: Option<String>,
    weekdays: Option<Vec<i32>>,
}
fn bounded_calls() -> String {
    "bounded_calls".into()
}
/// Postgres keeps microseconds. A finer proposed expiry (Linux clocks give nanoseconds)
/// would sort after its own stored copy and fail later deadline checks against the grant.
fn postgres_instant<'de, D: serde::Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
    use chrono::SubsecRound;
    DateTime::<Utc>::deserialize(d).map(|instant| instant.trunc_subsecs(6))
}

fn validate(input: &Proposal) -> AppResult<()> {
    crate::intelligence::read_only::validate(&input.action, &input.arguments)?;
    crate::intelligence::upstream_maintenance::validate_arguments(&input.action, &input.arguments)?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    c::permission(&input.action)?;
    if input.budget_kind != "bounded_calls" {
        return Err(AppError::Invalid(
            "Strict token limits require a qualified provider policy. Use bounded_calls.".into(),
        ));
    }
    if !["invocation", "routine"].contains(&input.intent.as_str())
        || input.target_version < 1
        || !input.arguments.is_object()
        || serde_json::to_vec(&input.arguments).map_or(true, |v| v.len() > 128000)
        || !(1..=100).contains(&input.max_invocations)
        || !(1..=5).contains(&input.max_attempts)
        || !(1..=100).contains(&input.max_model_calls)
        || !(1024..=1048576).contains(&input.max_input_bytes)
        || !(1024..=1048576).contains(&input.max_output_bytes)
        || input.expires_at <= Utc::now()
        || input.expires_at > Utc::now() + chrono::Duration::days(30)
    {
        return Err(AppError::Invalid(
            "Provide a bounded work proposal, expiry and execution budget.".into(),
        ));
    }
    if input.intent == "invocation" {
        if input.max_invocations != 1
            || input.expires_at > Utc::now() + chrono::Duration::days(7)
            || input.trigger.is_some()
            || input.timezone.is_some()
            || input.local_time.is_some()
            || input.weekdays.is_some()
        {
            return Err(AppError::Invalid(
                "One invocation has one execution and a deadline within seven days.".into(),
            ));
        }
    } else if input.trigger.is_some() {
        if input.action != "agent.invoke"
            || input.timezone.is_some()
            || input.local_time.is_some()
            || input.weekdays.is_some()
        {
            return Err(AppError::Invalid(
                "Finding routines use agent.invoke with no calendar cadence.".into(),
            ));
        }
    } else {
        let due = routines::next_occurrence(
            Utc::now(),
            input
                .timezone
                .as_deref()
                .ok_or_else(|| AppError::Invalid("Provide timezone.".into()))?,
            input
                .local_time
                .as_deref()
                .ok_or_else(|| AppError::Invalid("Provide localTime.".into()))?,
            input
                .weekdays
                .as_deref()
                .ok_or_else(|| AppError::Invalid("Provide weekdays.".into()))?,
        )?;
        if due >= input.expires_at {
            return Err(AppError::Invalid(
                "The first occurrence must precede expiry.".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn source_guard(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    refs: &Value,
) -> AppResult<()> {
    for source in refs.as_array().ok_or(AppError::Forbidden)? {
        let id = c::id(source, "id")?;
        c::authorize(state, conn, ctx, id, "read").await?;
        let version: i64 =
            sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
                .bind(ctx.organization_id)
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?
                .ok_or(AppError::Forbidden)?;
        if source["version"].as_i64() != Some(version)
            || (source["closureOnly"] != true && !store::valid_source(state, conn, ctx, id).await?)
        {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
async fn project(
    state: &AppState,
    conn: &mut PgConnection,
    row: &sqlx::postgres::PgRow,
    ctx: &ExecutionContext,
) -> AppResult<Value> {
    let name:Option<String>=sqlx::query_scalar("SELECT coalesce(t.title,p.name,o.name,n.title) FROM resources r LEFT JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.id LEFT JOIN organizations o ON o.id=r.id LEFT JOIN intelligence_records n ON n.resource_id=r.id WHERE r.id=$1").bind(row.get::<Uuid,_>("target_id")).fetch_optional(&mut *conn).await?.flatten();
    let refs: Value = row.get("source_refs");
    let ids = refs
        .as_array()
        .ok_or(AppError::Forbidden)?
        .iter()
        .map(|source| c::id(source, "id"))
        .collect::<AppResult<Vec<_>>>()?;
    let source_names=sqlx::query("SELECT r.id,coalesce(n.title,t.title,p.name,o.name,s.title,r.data->>'title',r.data->>'name',initcap(replace(r.kind,'_',' '))) AS name FROM resources r LEFT JOIN intelligence_records n ON n.resource_id=r.id LEFT JOIN workspace_threads t ON t.id=r.id LEFT JOIN projects p ON p.id=r.id LEFT JOIN organizations o ON o.id=r.id LEFT JOIN intelligence_skills k ON k.resource_id=r.id LEFT JOIN intelligence_skill_revisions s ON s.skill_id=k.resource_id AND s.revision=k.current_revision WHERE r.id=ANY($1) AND r.org_id=$2").bind(&ids).bind(ctx.organization_id).fetch_all(&mut *conn).await?;
    let sources=source_names.iter().map(|source|{let id:Uuid=source.get("id");let reference=refs.as_array().unwrap().iter().find(|entry|entry["id"].as_str()==Some(&id.to_string())).unwrap();json!({"id":id,"name":source.get::<String,_>("name"),"version":reference["version"],"mode":"read"})}).collect::<Vec<_>>();
    let pending = row.get::<String, _>("state") == "pending";
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
            .bind(row.get::<Uuid, _>("target_id"))
            .bind(ctx.organization_id)
            .fetch_one(&mut *conn)
            .await?;
    let proposal: Proposal =
        serde_json::from_value(row.get("proposal")).map_err(|_| AppError::Forbidden)?;
    let ceiling = match state
        .authz
        .require_delegation_in_tx(
            conn,
            ctx.actor_id,
            ctx.organization_id,
            proposal.target_id,
            &[c::permission(&proposal.action)?.into()],
        )
        .await
    {
        Ok(()) => true,
        Err(AppError::Forbidden | AppError::NotFound | AppError::Unauthorized) => false,
        Err(error) => return Err(error),
    };
    let live = ceiling
        && version == row.get::<i64, _>("target_version")
        && row.get::<DateTime<Utc>, _>("expires_at") > Utc::now()
        && row.get::<i64, _>("policy_revision") == ctx.policy_revision;
    Ok(
        json!({"id":row.get::<Uuid,_>("id"),"state":row.get::<String,_>("state"),"assignedTo":row.get::<Uuid,_>("assigned_to"),"conversationId":row.get::<Option<Uuid>,_>("conversation_id"),"targetId":row.get::<Uuid,_>("target_id"),"targetName":name.unwrap_or_else(||"Work item".into()),"proposal":row.get::<Value,_>("proposal"),"approvedReadSources":sources,"expiresAt":row.get::<DateTime<Utc>,_>("expires_at"),"grantId":row.get::<Option<Uuid>,_>("grant_id"),"workRef":row.get::<Option<Value>,_>("work_ref"),"canAuthorize":ctx.conversation_id.is_none()&&ctx.actor_id==row.get::<Uuid,_>("assigned_to")&&pending&&live,"unavailableReason":if pending&&!live{Some("This proposal expired or permissions changed. Ask for a new proposal.")}else{None}}),
    )
}
pub(super) async fn request(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let mut input: Proposal =
        serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
    validate(&input)?;
    // Initial implementation binds executor and reviewing human to the same current user.
    if ctx.actor_id != ctx.initiating_actor_id {
        return Err(AppError::Forbidden);
    }
    if let Some(trigger) = input.trigger.as_ref() {
        trigger.requested()?;
        let previous:Option<Value>=sqlx::query_scalar("SELECT proposal FROM intelligence_automation_requests WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
            .bind(ctx.organization_id).bind(ctx.actor_id).bind(&input.operation_id).fetch_optional(&state.pool).await?;
        let frozen = if let Some(previous) = previous {
            let mut requested = previous.clone();
            requested["trigger"] = trigger.requested_value();
            if requested != json!(input) {
                return Err(AppError::Conflict(
                    "This operation identifies another routine proposal.".into(),
                ));
            }
            serde_json::from_value(previous["trigger"].clone()).map_err(|_| AppError::Forbidden)?
        } else {
            let binding =
                crate::integrations::delivery::signal_trigger_binding(state, ctx, input.target_id)
                    .await?;
            routines::Trigger::frozen(
                binding,
                crate::intelligence::read_only::validate(&input.action, &input.arguments)?,
            )?
        };
        frozen.validate(ctx, input.target_id, &input.arguments)?;
        if frozen.binding()?.target_version != input.target_version {
            return Err(AppError::Conflict("The finding baseline changed.".into()));
        }
        input.trigger = Some(frozen);
    }
    let proposal = json!(input);
    let hash = c::digest(&proposal)?;
    let mut tx = state.pool.begin().await?;
    c::authorize(
        state,
        &mut tx,
        ctx,
        input.target_id,
        c::permission(&input.action)?,
    )
    .await?;
    state
        .authz
        .require_delegation_in_tx(
            &mut tx,
            ctx.actor_id,
            ctx.organization_id,
            input.target_id,
            &[c::permission(&input.action)?.into()],
        )
        .await?;
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR UPDATE")
            .bind(ctx.organization_id)
            .bind(input.target_id)
            .fetch_one(&mut *tx)
            .await?;
    if version != input.target_version {
        return Err(AppError::Conflict("The proposed target changed.".into()));
    }
    let mut refs = if let Some(conversation) = ctx.conversation_id {
        let sources=sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE org_id=$1 AND conversation_id=$2").bind(ctx.organization_id).bind(conversation).fetch_all(&mut *tx).await?;
        json!(sources.iter().map(|row|json!({"id":row.get::<Uuid,_>("source_id"),"version":row.get::<i64,_>("source_version")})).collect::<Vec<_>>())
    } else {
        json!([])
    };
    if let Some(trigger) = &input.trigger {
        let binding = trigger.binding()?;
        let sources = refs.as_array_mut().ok_or(AppError::Forbidden)?;
        for source in
            std::iter::once(json!({"id":binding.target_id,"version":binding.target_version})).chain(
                binding
                    .artifact_versions
                    .as_array()
                    .ok_or(AppError::Forbidden)?
                    .iter()
                    .map(|v| json!({"id":v["documentId"],"version":v["version"]})),
            )
        {
            let id = c::id(&source, "id")?;
            if let Some(old) = sources.iter().find(|v| v["id"] == id.to_string()) {
                if old["version"] != source["version"] {
                    return Err(AppError::Forbidden);
                }
            } else {
                sources.push(source);
            }
        }
    }
    source_guard(state, &mut tx, ctx, &refs).await?;
    let refs = super::automation_sources::freeze_sources_in_tx(&mut tx, ctx.organization_id, &refs)
        .await?;
    source_guard(state, &mut tx, ctx, &refs).await?;
    sqlx::query("INSERT INTO intelligence_automation_requests(id,org_id,actor_id,assigned_to,conversation_id,target_id,target_version,audience,policy_revision,proposal,source_refs,operation_id,request_hash,expires_at,project_id,external_grant_id) VALUES($1,$2,$3,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) ON CONFLICT(org_id,actor_id,operation_id) DO NOTHING").bind(Uuid::new_v4()).bind(ctx.organization_id).bind(ctx.actor_id).bind(ctx.conversation_id).bind(input.target_id).bind(input.target_version).bind(&ctx.audience).bind(ctx.policy_revision).bind(proposal).bind(refs).bind(&input.operation_id).bind(&hash).bind(input.expires_at.min(Utc::now()+chrono::Duration::days(1))).bind(ctx.project_id).bind(ctx.external_grant_id).execute(&mut *tx).await?;
    let row=sqlx::query("SELECT * FROM intelligence_automation_requests WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 FOR UPDATE").bind(ctx.organization_id).bind(ctx.actor_id).bind(&input.operation_id).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("request_hash") != hash
        || row.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || row.get::<Option<Uuid>, _>("conversation_id") != ctx.conversation_id
    {
        return Err(AppError::Conflict(
            "This operation identifies another approval request.".into(),
        ));
    }
    source_guard(state, &mut tx, ctx, &row.get::<Value, _>("source_refs")).await?;
    events::emit_in_tx(
        &mut tx,
        ctx.organization_id,
        input.target_id,
        "automation.requested",
        &row.get::<Uuid, _>("id").to_string(),
        json!({"requestId":row.get::<Uuid,_>("id"),"conversationId":ctx.conversation_id}),
    )
    .await?;
    let result = project(state, &mut tx, &row, ctx).await?;
    tx.commit().await?;
    Ok(result)
}
pub(super) async fn operation(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let id = c::id(&args, "id")?;
    let mut tx = state.pool.begin().await?;
    // Acquire the organization before request/work locks, matching ACL mutation order.
    state
        .authz
        .check_in_tx(
            &mut tx,
            ctx.actor_id,
            ctx.organization_id,
            ctx.resource_id.unwrap_or(ctx.organization_id),
            "read",
        )
        .await?;
    let row = sqlx::query(
        "SELECT * FROM intelligence_automation_requests WHERE org_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(ctx.organization_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<Uuid, _>("assigned_to") != ctx.actor_id
    {
        return Err(AppError::Forbidden);
    }
    if ctx.conversation_id.is_some()
        && (ctx.conversation_id != row.get::<Option<Uuid>, _>("conversation_id")
            || ctx.audience != row.get::<Vec<Uuid>, _>("audience"))
    {
        return Err(AppError::Forbidden);
    }
    let scoped;
    let state = if let Some(grant) = row.get::<Option<Uuid>, _>("external_grant_id") {
        let project:Uuid=sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1 AND actor_id=$2 AND org_id=$3 AND revoked_at IS NULL AND expires_at>now() AND token_hash IS NOT NULL FOR SHARE").bind(grant).bind(ctx.actor_id).bind(ctx.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
        scoped = AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                ctx.organization_id,
                project,
                grant,
            )),
            ..state.clone()
        };
        &scoped
    } else {
        state
    };
    let original = ExecutionContext {
        audience: row.get("audience"),
        conversation_id: row.get("conversation_id"),
        automation_grant_id: row.get("grant_id"),
        project_id: row.get("project_id"),
        external_grant_id: row.get("external_grant_id"),
        ..ctx.clone()
    };
    let input: Proposal =
        serde_json::from_value(row.get("proposal")).map_err(|_| AppError::Forbidden)?;
    c::authorize(state, &mut tx, &original, input.target_id, "read").await?;
    source_guard(
        state,
        &mut tx,
        &original,
        &row.get::<Value, _>("source_refs"),
    )
    .await?;
    if operation == "automation.get" {
        let result = project(state, &mut tx, &row, ctx).await?;
        tx.commit().await?;
        return Ok(result);
    }
    if ctx.conversation_id.is_some() {
        return Err(AppError::Forbidden);
    }
    let choice = args["decision"]
        .as_str()
        .filter(|v| ["authorize", "deny"].contains(v))
        .ok_or_else(|| AppError::Invalid("Choose authorize or deny.".into()))?;
    let status: String = row.get("state");
    if status != "pending" {
        if status
            != (if choice == "authorize" {
                "authorized"
            } else {
                "denied"
            })
        {
            return Err(AppError::Conflict(
                "This request already has a different decision.".into(),
            ));
        }
        if choice == "authorize" {
            c::grant_authorized(
                state,
                &mut tx,
                &original,
                row.get("grant_id"),
                input.target_id,
                &input.action,
            )
            .await?;
        }
        let result = project(state, &mut tx, &row, ctx).await?;
        tx.commit().await?;
        return Ok(result);
    }
    if row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || row.get::<i64, _>("policy_revision") != ctx.policy_revision
    {
        return Err(AppError::Conflict(
            "This request expired or permissions changed. Request new approval.".into(),
        ));
    }
    if choice == "deny" {
        sqlx::query("UPDATE intelligence_automation_requests SET state='denied',authorized_by=$2,resolved_at=now() WHERE id=$1").bind(id).bind(ctx.actor_id).execute(&mut *tx).await?;
    } else {
        validate(&input)?;
        c::authorize(
            state,
            &mut tx,
            &original,
            input.target_id,
            c::permission(&input.action)?,
        )
        .await?;
        state
            .authz
            .require_delegation_in_tx(
                &mut tx,
                ctx.actor_id,
                ctx.organization_id,
                input.target_id,
                &[c::permission(&input.action)?.into()],
            )
            .await?;
        let version: i64 = sqlx::query_scalar(
            "SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR UPDATE",
        )
        .bind(ctx.organization_id)
        .bind(input.target_id)
        .fetch_one(&mut *tx)
        .await?;
        if version != input.target_version {
            return Err(AppError::Conflict(
                "The proposed target changed. Request new approval.".into(),
            ));
        }
        let grant = Uuid::new_v4();
        // Legacy reservation bookkeeping is not represented as a hard token promise.
        let reservation = 10000_i64;
        let token_budget =
            reservation * i64::from(input.max_attempts) * i64::from(input.max_invocations);
        sqlx::query("INSERT INTO intelligence_automation_grants(id,org_id,issuer_id,executor_id,target_id,action,audience,policy_revision,expires_at,max_invocations,token_budget,max_attempts,operation_id,request_hash,budget_kind,max_model_calls,max_input_bytes,max_output_bytes) VALUES($1,$2,$3,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,'bounded_calls',$14,$15,$16)").bind(grant).bind(ctx.organization_id).bind(ctx.actor_id).bind(input.target_id).bind(&input.action).bind(&original.audience).bind(ctx.policy_revision).bind(input.expires_at).bind(input.max_invocations).bind(token_budget).bind(input.max_attempts).bind(format!("automation-approval:{id}")).bind(row.get::<String,_>("request_hash")).bind(input.max_model_calls).bind(input.max_input_bytes).bind(input.max_output_bytes).execute(&mut *tx).await?;
        let bound = ExecutionContext {
            automation_grant_id: Some(grant),
            ..original
        };
        let work = if input.intent == "routine" {
            let mut args = json!({"grantId":grant,"targetId":input.target_id,"action":input.action,"timezone":input.timezone,"localTime":input.local_time,"weekdays":input.weekdays,"arguments":input.arguments,"maxTokens":reservation,"maxAttempts":input.max_attempts,"operationId":format!("automation-work:{id}")});
            if let Some(trigger) = input.trigger {
                args["trigger"] = json!(trigger);
            }
            routines::create_approved_in_tx(state, &mut tx, &bound, args, id).await?
        } else {
            c::create_in_tx(
                state,
                &mut tx,
                &bound,
                &c::NewInvocation {
                    grant_id: grant,
                    target_id: input.target_id,
                    target_version: input.target_version,
                    action: input.action.clone(),
                    operation_id: format!("automation-work:{id}"),
                    arguments: input.arguments.clone(),
                    work_ref: json!({}),
                    max_tokens: reservation,
                    budget_kind: Some(input.budget_kind.clone()),
                    max_model_calls: Some(input.max_model_calls),
                    max_input_bytes: Some(input.max_input_bytes),
                    max_output_bytes: Some(input.max_output_bytes),
                    max_attempts: input.max_attempts,
                    deadline: input.expires_at,
                },
            )
            .await?
        };
        sqlx::query("UPDATE intelligence_automation_requests SET state='authorized',authorized_by=$2,grant_id=$3,work_ref=$4,resolved_at=now() WHERE id=$1").bind(id).bind(ctx.actor_id).bind(grant).bind(json!({"kind":input.intent,"id":work["id"],"record":work})).execute(&mut *tx).await?;
    }
    events::emit_in_tx(&mut tx,ctx.organization_id,input.target_id,"automation.resolved",&id.to_string(),json!({"requestId":id,"decision":choice,"conversationId":row.get::<Option<Uuid>,_>("conversation_id")})).await?;
    let row = sqlx::query("SELECT * FROM intelligence_automation_requests WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let result = project(state, &mut tx, &row, ctx).await?;
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
mod maintenance_budget_tests {
    use super::*;

    fn proposal() -> Proposal {
        serde_json::from_value(json!({
            "operationId":"maintenance-budget-regression", "targetId":Uuid::nil(),
            "targetVersion":1, "action":"agent.invoke", "intent":"routine",
            "arguments":{"upstreamMaintenance":{
                "policyId":"adam-upstream", "policyRevision":1,
                "upstreamRepositories":["vercel/ai","vercel/chat","vercel/eve"],
                "budget":{"reference":"approved-worker-budget", "max_model_calls":200,
                    "max_input_bytes":8388608, "max_output_bytes":1048576}}},
            "expiresAt":Utc::now()+chrono::Duration::days(2), "maxInvocations":2,
            "maxAttempts":1, "budgetKind":"bounded_calls", "maxModelCalls":20,
            "maxInputBytes":262144, "maxOutputBytes":65536,
            "timezone":"America/Los_Angeles", "localTime":"23:00",
            "weekdays":[1,2,3,4,5,6,7]
        }))
        .unwrap()
    }

    #[test]
    fn distinct_worker_budget_does_not_replace_the_supervisor_budget() {
        validate(&proposal()).unwrap();
        assert!(
            validate(&Proposal {
                max_model_calls: 101,
                ..proposal()
            })
            .is_err()
        );
        assert!(
            validate(&Proposal {
                max_input_bytes: 1_048_577,
                ..proposal()
            })
            .is_err()
        );
        assert!(
            validate(&Proposal {
                max_output_bytes: 1_048_577,
                ..proposal()
            })
            .is_err()
        );
    }

    #[test]
    fn maintenance_marker_never_extends_finite_grant_or_invocation_lifetime() {
        assert!(
            validate(&Proposal {
                expires_at: Utc::now() + chrono::Duration::days(31),
                ..proposal()
            })
            .is_err()
        );
        let invocation = Proposal {
            intent: "invocation".into(),
            max_invocations: 1,
            timezone: None,
            local_time: None,
            weekdays: None,
            ..proposal()
        };
        validate(&invocation).unwrap();
        assert!(
            validate(&Proposal {
                expires_at: Utc::now() + chrono::Duration::days(8),
                ..invocation
            })
            .is_err()
        );
    }
}
