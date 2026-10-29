//! Request one assigned approval from its verified origin; never lend execution authority.
use super::*;

pub(super) async fn authorize(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    work: &sqlx::postgres::PgRow,
    kind: &str,
) -> AppResult<()> {
    let grant: Uuid = work.get("grant_id");
    let target: Uuid = work.get("target_id");
    let action: String = work.get("action");
    if ctx.automation_grant_id.is_some() || ctx.conversation_id.is_none() {
        c::grant_authorized(state, conn, ctx, grant, target, &action).await?;
        return Ok(());
    }
    let origin = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    if kind != "approval"
        || !c::decision_required(&action)
        || ctx.external_grant_id.is_some()
        || state.authz.external_grant_id().is_some()
        || ctx.actor_id != ctx.initiating_actor_id
        // Only the ordinary root receives this server-filtered capability.
        || !ctx.capabilities.iter().any(|cap| cap == "automation.request")
    {
        return Err(AppError::Forbidden);
    }
    // Organization Chief also uses isolated deduplication; isolation is not a grant.
    let root: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.application_id='system-agent' AND c.harness_session_id IS NOT NULL AND c.automation_grant_id IS NULL AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions e WHERE e.conversation_id=c.id))")
        .bind(origin).bind(ctx.organization_id).bind(ctx.actor_id).fetch_one(&mut *conn).await?;
    if !root {
        return Err(AppError::Forbidden);
    }
    c::authorize(state, conn, ctx, origin, "comment").await?;
    let request = sqlx::query("SELECT * FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized' FOR SHARE")
        .bind(ctx.organization_id).bind(grant).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    let proposal: Value = request.get("proposal");
    let reference: Option<Value> = request.get("work_ref");
    let invocation: Uuid = work.get("id");
    let work_ref: Value = work.get("work_ref");
    let expiry: DateTime<Utc> =
        serde_json::from_value(proposal["expiresAt"].clone()).map_err(|_| AppError::Forbidden)?;
    if request.get::<Uuid, _>("actor_id") != ctx.actor_id
        || request.get::<Uuid, _>("assigned_to") != ctx.actor_id
        || request.get::<Option<Uuid>, _>("authorized_by") != Some(ctx.actor_id)
        || request.get::<Option<Uuid>, _>("conversation_id") != Some(origin)
        || request
            .get::<Option<Uuid>, _>("external_grant_id")
            .is_some()
        || request.get::<Option<Uuid>, _>("project_id") != ctx.project_id
        || request.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || work.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || request.get::<i64, _>("policy_revision") != ctx.policy_revision
        || work.get::<i64, _>("policy_revision") != ctx.policy_revision
        || request.get::<Uuid, _>("target_id") != target
        || request.get::<i64, _>("target_version") != work.get::<i64, _>("target_version")
        || request.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || expiry <= Utc::now()
        || work.get::<DateTime<Utc>, _>("deadline") != expiry
        || !["waiting", "queued"].contains(&work.get::<String, _>("state").as_str())
        || work.get::<i32, _>("attempts") != 0
        || work_ref["originConversationId"] != json!(origin)
        || work_ref["sessionId"].is_string()
        || work_ref["cancelConfirmed"] == true
        || reference.as_ref().and_then(|r| r["kind"].as_str()) != Some("invocation")
        || reference.as_ref().map(|r| r["id"].clone()) != Some(json!(invocation))
        || proposal["intent"] != "invocation"
        || proposal["targetId"] != json!(target)
        || proposal["targetVersion"] != json!(work.get::<i64, _>("target_version"))
        || proposal["action"] != action
        || proposal["arguments"] != work.get::<Value, _>("arguments")
        || proposal["maxInvocations"] != 1
        || proposal["maxAttempts"] != json!(work.get::<i32, _>("max_attempts"))
        || proposal["maxModelCalls"] != json!(work.get::<i32, _>("max_model_calls"))
        || proposal["maxInputBytes"] != json!(work.get::<i64, _>("max_input_bytes"))
        || proposal["maxOutputBytes"] != json!(work.get::<i64, _>("max_output_bytes"))
        || proposal["budgetKind"] != work.get::<String, _>("budget_kind")
        || !work_ref["externalGrantId"].is_null()
        || request.get::<String, _>("request_hash") != c::digest(&proposal)?
        || work.get::<String, _>("operation_id")
            != format!("automation-work:{}", request.get::<Uuid, _>("id"))
    {
        return Err(AppError::Forbidden);
    }
    let current: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(target)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?;
    if current != work.get::<i64, _>("target_version") {
        return Err(AppError::Forbidden);
    }
    // The temporary grant binding is local to requesting this decision. The caller is unchanged.
    let bound = ExecutionContext {
        automation_grant_id: Some(grant),
        ..ctx.clone()
    };
    let approved = c::grant_authorized(state, conn, &bound, grant, target, &action).await?;
    if approved.get::<String, _>("request_hash") != request.get::<String, _>("request_hash")
        || approved.get::<i64, _>("policy_revision") != ctx.policy_revision
        || approved.get::<Uuid, _>("issuer_id") != ctx.actor_id
        || approved.get::<DateTime<Utc>, _>("expires_at") != expiry
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
