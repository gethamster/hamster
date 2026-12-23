//! A native token-budget decision does not approve any artifact version or grant.
use super::*;
use sqlx::PgConnection;

/// Whether `request` is exactly the harness-minted token-limit request of `session`.
pub(crate) fn canonical(request: &Value, session: &str) -> bool {
    let input = &request["action"]["input"];
    let Some(kind @ ("input" | "output")) = input["kind"].as_str() else {
        return false;
    };
    let (Some(limit), Some(used)) = (input["limit"].as_u64(), input["usedTokens"].as_u64()) else {
        return false;
    };
    let id = format!("{session}:limit:{kind}:{used}");
    !session.is_empty()
        && limit > 0
        && used >= limit
        && input.as_object().is_some_and(|input| input.len() == 3)
        && request["requestId"] == id
        && request["action"]["callId"] == id
        && request["kind"] == "session-limit"
        && request["action"]["kind"] == "tool-call"
        && request["action"]["toolName"] == "session_limit_continuation"
        && request["allowFreeform"] == false
        && request["display"] == "confirmation"
        && request["options"]
            == json!([
                {"description":"Grant a fresh token budget","id":"continue","label":"Approve","style":"primary"},
                {"description":"Stop now","id":"stop","label":"Stop","style":"danger"}
            ])
}

async fn eligible(
    conn: &mut PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
) -> AppResult<bool> {
    if conversation.application_id != "system-agent"
        || conversation.native_external_grant.is_some()
        || context.external_grant_id.is_some()
        || context.organization_id != conversation.org
        || context.conversation_id != Some(conversation.id)
        || !conversation
            .session
            .as_deref()
            .is_some_and(|session| canonical(request, session))
    {
        return Ok(false);
    }
    // An MCP connection may review its owner's ordinary Discovery budget. Its
    // project-scoped authorization still applies to every retained source;
    // externally hosted native sessions above retain their separate boundary.
    let ordinary: bool = sqlx::query_scalar("SELECT c.application_id='system-agent' AND c.harness_session_id=$3 AND c.application_revision IS NOT DISTINCT FROM $4 AND c.thread_id IS NOT DISTINCT FROM $5 AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions e WHERE e.conversation_id=c.id) FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 FOR SHARE OF c")
        .bind(conversation.id).bind(conversation.org).bind(&conversation.session).bind(&conversation.application_revision).bind(conversation.thread)
        .fetch_optional(&mut *conn).await?.unwrap_or(false);
    Ok(ordinary)
}

/// An existing ordinary budget request may be reviewed under current authority.
/// Its immutable witness remains unchanged; source, audience, respondent and
/// target checks still run when the input is read and submitted.
pub(super) async fn current_policy_review(
    conn: &mut PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
) -> AppResult<bool> {
    if !eligible(conn, context, conversation, request).await? {
        return Ok(false);
    }
    let current: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
            .bind(context.organization_id)
            .fetch_one(&mut *conn)
            .await?;
    Ok(current == context.policy_revision)
}

/// Initial capture may use current policy with an old immutable emitting witness.
/// Existing input rows retain their captured revision and never call this seam.
pub(super) async fn rebind_initial_review(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
    proof: &Value,
) -> AppResult<bool> {
    let target = conversation.thread.unwrap_or(conversation.id);
    if !proof["policyRevision"]
        .as_i64()
        .is_some_and(|revision| revision > 0 && revision < context.policy_revision)
        || proof["authority"] != "emitting-step"
        || proof["scope"]["organizationId"] != conversation.org.to_string()
        || proof["scope"]["conversationId"] != conversation.id.to_string()
        || proof["scope"]["sessionId"] != conversation.session.clone().unwrap_or_default()
        || proof["respondentId"] != context.actor_id.to_string()
        || proof["targetId"] != target.to_string()
        || proof["audience"] != json!(context.audience)
        || !proof["inputRequestIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &request["requestId"]))
    {
        return Ok(false);
    }
    crate::intelligence::coordination::authorize(state, conn, context, target, "read").await?;
    if !eligible(conn, context, conversation, request).await? {
        return Ok(false);
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE")
            .bind(context.organization_id)
            .bind(target)
            .fetch_one(&mut *conn)
            .await?;
    if proof["targetVersion"] != version {
        return Ok(false);
    }
    // The stored versions remain actual observed versions; only fresh access decides this
    // budget review. Capture will freeze the current policy in its new owning input row.
    capture(state, conn, context, conversation, request).await?;
    Ok(true)
}

/// Retain the version actually observed by this conversation; fresh access still applies.
pub(in crate::intelligence) async fn capture(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
) -> AppResult<snapshots::CapturedSnapshot> {
    if !eligible(conn, context, conversation, request).await? {
        if request["kind"] == "session-limit" {
            return Err(AppError::Forbidden);
        }
        return snapshots::capture_source_snapshot_checked(state, conn, context, request).await;
    }
    let rows=sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE org_id=$1 AND conversation_id=$2")
        .bind(context.organization_id).bind(conversation.id).fetch_all(&mut *conn).await?;
    if rows.len() > 250 {
        return Err(AppError::Invalid(
            "Narrow the continuation source context.".into(),
        ));
    }
    let mut scope = snapshots::SourceScope::new();
    let mut snapshot = vec![];
    for row in rows {
        let source: Uuid = row.get("source_id");
        let version: i64 = row.get("source_version");
        if version <= 0 || !scope.valid_source(state, conn, context, source).await? {
            return Err(AppError::Forbidden);
        }
        snapshot.push(json!({"sourceId":source,"sourceVersion":version}));
    }
    Ok(snapshots::CapturedSnapshot::Current(json!(snapshot)))
}

/// A question Chief asked with `ask_question` in its own session, not routed to a teammate. It
/// returns the person's answer and approves no artifact or grant, so a source it read that
/// changed since does not end it; losing access to one still does.
pub(in crate::intelligence) fn ordinary_question(
    conversation: &conversations::Conversation,
    request: &Value,
) -> bool {
    request["kind"] == "question"
        && request["action"]["kind"] == "tool-call"
        && request["action"]["toolName"] == "ask_question"
        && !crate::intelligence::outreach::names_route(request)
        && conversation.application_id == "system-agent"
        && conversation.native_external_grant.is_none()
}

/// Only a canonical ordinary Chief token-limit request and an ordinary question
/// ([`ordinary_question`]) use permission-only source closure.
pub(in crate::intelligence) async fn valid(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
    snapshot: &Value,
) -> AppResult<bool> {
    if !ordinary_question(conversation, request)
        && !eligible(conn, context, conversation, request).await?
    {
        if request["kind"] == "session-limit" {
            return Ok(false);
        }
        return snapshot_valid(state, conn, context, snapshot).await;
    }
    let Some(entries) = snapshot.as_array().filter(|entries| entries.len() <= 250) else {
        return Ok(false);
    };
    let mut ids = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(id) = entry["sourceId"].as_str().and_then(|id| id.parse().ok()) else {
            return Ok(false);
        };
        if !entry["sourceVersion"]
            .as_i64()
            .is_some_and(|version| version > 0)
        {
            return Ok(false);
        }
        ids.push(id);
    }
    snapshots::SourceScope::new()
        .valid_sources(state, conn, context, &ids)
        .await
}
