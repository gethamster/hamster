//! A private Slack destination must contain exactly the resource's authorized audience.
use super::*;
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) async fn audience_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    config: &Connection,
    key: &str,
    proof: &Value,
) -> AppResult<Vec<Uuid>> {
    let parts: Vec<_> = key.split(':').collect();
    if parts.len() != 3
        || proof["workspaceId"] != config.provider_workspace
        || proof["channelId"] != parts[1]
        || parts[0] != config.provider_workspace
        || proof["private"] != true
    {
        return Err(AppError::Forbidden);
    }
    let members = proof["members"]
        .as_array()
        .filter(|m| !m.is_empty() && m.len() <= 50)
        .ok_or(AppError::Forbidden)?;
    let mut external = BTreeSet::new();
    let mut actors = BTreeSet::new();
    for member in members {
        let member = member
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 100 && !s.chars().any(char::is_control))
            .ok_or(AppError::Forbidden)?;
        if !external.insert(member) {
            return Err(AppError::Forbidden);
        }
        let actor:Uuid=sqlx::query_scalar("SELECT actor_id FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider='slack' AND provider_workspace=$3 AND external_member_id=$4 AND resource_id=$5 AND revoked_at IS NULL").bind(config.organization_id).bind(config.connection_id).bind(&config.provider_workspace).bind(member).bind(config.resource_id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
        state
            .authz
            .check_in_tx(
                conn,
                actor,
                config.organization_id,
                config.resource_id,
                "read",
            )
            .await?;
        if !actors.insert(actor) {
            return Err(AppError::Forbidden);
        }
    }
    let expected:Vec<Uuid>=sqlx::query_scalar("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501").bind(config.organization_id).bind(config.resource_id).fetch_all(&mut *conn).await?;
    let actual: Vec<_> = actors.into_iter().collect();
    if actual != expected {
        return Err(AppError::Forbidden);
    }
    Ok(actual)
}

pub async fn authorize(state: &AppState, args: &Value) -> AppResult<Value> {
    let scope = &args["scope"];
    let org = c::id(scope, "organizationId")?;
    let conversation = c::id(scope, "conversationId")?;
    let actor = c::id(scope, "actorId")?;
    let key = c::text(args, "threadKey", 500)?;
    let rows=sqlx::query("SELECT connection_id FROM intelligence_channel_threads WHERE org_id=$1 AND conversation_id=$2 AND thread_key=$3").bind(org).bind(conversation).bind(key).fetch_all(&state.pool).await?;
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let connection: Uuid = rows[0].get("connection_id");
    if args.get("connectionId").is_some() && c::id(args, "connectionId")? != connection {
        return Err(AppError::Forbidden);
    }
    let config = configured(connection)?;
    if config.provider != "slack" {
        return Err(AppError::Forbidden);
    }
    let context=channel_context(state,&json!({"connectionId":connection,"threadKey":key,"conversationId":conversation,"actorId":actor})).await?;
    let session = c::text(scope, "sessionId", 256)?;
    let binding: Option<String> = sqlx::query_scalar(
        "SELECT harness_session_id FROM agent_conversations WHERE id=$1 AND org_id=$2",
    )
    .bind(conversation)
    .bind(org)
    .fetch_one(&state.pool)
    .await?;
    if binding.as_deref() != Some(session) {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let audience = audience_in_tx(state, &mut tx, &config, key, &args["audienceProof"]).await?;
    if audience != context.audience {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    Ok(json!({"authorized":true,"sessionId":session,"audience":audience}))
}

pub async fn reply(state: &AppState, args: &Value) -> AppResult<Value> {
    let event = c::id(args, "eventId")?;
    let lease = c::id(args, "leaseId")?;
    let connection = c::id(args, "connectionId")?;
    let conversation = c::id(args, "conversationId")?;
    let config = configured(connection)?;
    let key = c::text(args, "threadKey", 500)?;
    if config.provider != "slack" {
        return Err(AppError::Forbidden);
    }
    let row=sqlx::query("SELECT payload,thread_key,lease_id,state,lease_until FROM intelligence_events WHERE id=$1 AND org_id=$2 AND connection_id=$3 AND direction='inbox' AND kind='channel.message'").bind(event).bind(config.organization_id).bind(connection).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let payload: Value = row.get("payload");
    if row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
        || row.get::<Option<String>, _>("thread_key").as_deref() != Some(key)
        || payload["conversationId"] != conversation.to_string()
        || !["leased", "unknown"].contains(&row.get::<String, _>("state").as_str())
        || row
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|t| t <= Utc::now())
    {
        return Err(AppError::Forbidden);
    }
    let actor = c::id(&payload, "actorId")?;
    let context=channel_context(state,&json!({"connectionId":connection,"threadKey":key,"conversationId":conversation,"actorId":actor})).await?;
    let mut tx = state.pool.begin().await?;
    let audience = audience_in_tx(state, &mut tx, &config, key, &args["audienceProof"]).await?;
    if audience != context.audience {
        return Err(AppError::Forbidden);
    }
    let member = c::text(&payload, "externalMemberId", 100)?;
    if !args["audienceProof"]["members"]
        .as_array()
        .is_some_and(|members| members.iter().any(|m| m == member))
    {
        return Err(AppError::Forbidden);
    }
    let mapped:Option<Uuid>=sqlx::query_scalar("SELECT actor_id FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider='slack' AND provider_workspace=$3 AND external_member_id=$4 AND resource_id=$5 AND revoked_at IS NULL").bind(config.organization_id).bind(connection).bind(&config.provider_workspace).bind(member).bind(config.resource_id).fetch_optional(&mut *tx).await?;
    if mapped != Some(actor) {
        return Err(AppError::Forbidden);
    }
    if args["pendingOnly"] == true {
        tx.commit().await?;
        return super::super::presentation::channel_pending(state, actor, conversation).await;
    }
    let request = c::text(args, "inputRequestId", 512)?;
    let answer = c::text(args, "answer", 16000)?;
    if payload["text"] != format!("answer {request}: {answer}") {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    super::super::presentation::channel_reply(
        state,
        actor,
        conversation,
        request,
        &format!("slack-input:{event}"),
        answer,
    )
    .await
}
