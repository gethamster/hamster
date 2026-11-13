//! Email never supplies a principal: Studio's mapped member confirms immutable proposed input.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use sqlx::{PgConnection, postgres::PgRow};

// Keep unresolved work bounded without counting successfully processed mail against admission.
const ACTIVE: &str = "((b.email_confirmation_epoch=c.binding_epoch AND b.revoked_at IS NULL AND c.state='pending' AND c.expires_at>now()) OR (c.state='confirmed' AND ((b.email_confirmation_epoch=c.binding_epoch AND b.revoked_at IS NULL AND (c.event_id IS NULL OR e.state='queued')) OR COALESCE(e.state IN ('leased','unknown'),false))))";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/email-confirmations", get(list))
        .route("/api/v1/email-confirmations/{id}", post(respond))
}

async fn live(state: &AppState, tx: &mut PgConnection, row: &PgRow) -> AppResult<()> {
    let config = configured(row.get("connection_id"))?;
    let envelope: Value = row.get("envelope");
    let input = &envelope["input"];
    if config.provider != "email"
        || config.organization_id != row.get::<Uuid, _>("org_id")
        || config.resource_id != row.get::<Uuid, _>("resource_id")
        || input["providerWorkspace"] != config.provider_workspace
    {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check_in_tx(
            tx,
            row.get("actor_id"),
            config.organization_id,
            config.resource_id,
            "comment",
        )
        .await?;
    let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_bindings b JOIN memberships m ON m.org_id=b.org_id AND m.user_id=b.actor_id JOIN users u ON u.id=b.actor_id WHERE b.id=$1 AND b.org_id=$2 AND b.connection_id=$3 AND b.actor_id=$4 AND b.resource_id=$5 AND b.provider='email' AND b.provider_workspace=$6 AND b.external_member_id=$7 AND b.revoked_at IS NULL AND b.email_confirmation_epoch=$8 AND m.active AND u.active)")
        .bind(row.get::<Uuid,_>("binding_id")).bind(config.organization_id).bind(config.connection_id)
        .bind(row.get::<Uuid,_>("actor_id")).bind(config.resource_id).bind(&config.provider_workspace)
        .bind(c::text(input,"externalMemberId",300)?).bind(row.get::<i64, _>("binding_epoch")).fetch_one(&mut *tx).await?;
    if !valid {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// Stage and advance the fetch cursor together. This creates no conversation, auth or dispatch lease.
pub(in crate::intelligence) async fn stage(state: &AppState, args: Value) -> AppResult<Value> {
    let mut input: Inbound =
        serde_json::from_value(args["input"].clone()).map_err(|_| AppError::Forbidden)?;
    let config = configured(input.connection_id)?;
    evidence(&input, &config)?;
    if config.provider != "email"
        || input.confirmation_id.is_some()
        || args["connectionId"] != input.connection_id.to_string()
        || args["providerWorkspace"] != input.provider_workspace
        || args["threadKey"] != input.thread_key
    {
        return Err(AppError::Forbidden);
    }
    let validity = input.authentication_evidence["uidValidity"]
        .as_i64()
        .ok_or(AppError::Forbidden)?;
    let uid = input.authentication_evidence["uid"]
        .as_i64()
        .ok_or(AppError::Forbidden)?;
    let after = args["afterUid"]
        .as_i64()
        .filter(|n| *n >= 0 && *n < uid)
        .ok_or(AppError::Forbidden)?;
    let subject = args["subject"]
        .as_str()
        .filter(|s| s.len() <= 1024)
        .ok_or(AppError::Forbidden)?;
    let reply = c::text(&args, "replyTo", 256)?;
    if input.authentication_evidence["messageId"] != reply
        || subject.chars().any(char::is_control)
        || !reply.starts_with('<')
        || !reply.ends_with('>')
        || !reply.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("email-confirmations:{}", config.connection_id))
        .execute(&mut *tx)
        .await?;
    sqlx::query(&format!("DELETE FROM email_confirmations WHERE id IN (SELECT c.id FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND NOT {ACTIVE} AND c.created_at<now()-interval '2 days')"))
        .bind(config.connection_id).execute(&mut *tx).await?;
    sqlx::query(&format!("DELETE FROM email_confirmations WHERE id IN (SELECT c.id FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND NOT {ACTIVE} ORDER BY c.created_at DESC,c.id DESC OFFSET 1000)"))
        .bind(config.connection_id).execute(&mut *tx).await?;
    let binding = sqlx::query("SELECT id,actor_id,email_confirmation_epoch FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider='email' AND provider_workspace=$3 AND external_member_id=$4 AND resource_id=$5 AND revoked_at IS NULL")
        .bind(config.organization_id).bind(config.connection_id).bind(&config.provider_workspace).bind(&input.external_member_id).bind(config.resource_id)
        .fetch_optional(&mut *tx).await?;
    let Some(binding) = binding else {
        return Ok(json!({"accepted":false,"rejection":"sender-authorization"}));
    };
    let actor: Uuid = binding.get("actor_id");
    // Correlate replies only through an actual outbound receipt in a confirmed thread for
    // this exact binding. Raw Message-ID knowledge never grants sender authority.
    let alias: Option<String> = sqlx::query_scalar("SELECT e.thread_key FROM intelligence_events e WHERE e.org_id=$1 AND e.connection_id=$2 AND e.direction='outbox' AND e.kind='channel.message' AND e.state IN ('complete','unknown') AND e.receipt->>'messageId'=$3 AND e.payload->>'recipient'=$4 AND EXISTS(SELECT 1 FROM intelligence_events i WHERE i.connection_id=e.connection_id AND i.thread_key=e.thread_key AND i.direction='inbox' AND i.producer='system-agent:channel:email' AND i.payload->>'confirmedActorId'=$5 AND i.payload->>'confirmedBindingId'=$6 AND i.payload->>'confirmedBindingEpoch'=$7) ORDER BY e.created_at DESC LIMIT 1")
        .bind(config.organization_id).bind(config.connection_id).bind(&input.thread_key).bind(&input.external_member_id).bind(actor.to_string()).bind(binding.get::<Uuid,_>("id").to_string()).bind(binding.get::<i64, _>("email_confirmation_epoch").to_string()).fetch_optional(&mut *tx).await?.flatten();
    // New conversations cannot inherit an unconfirmed legacy email session.
    input.thread_key = match alias {
        Some(key) => key,
        None => format!(
            "confirmed-email:{}",
            c::digest(&json!([
                binding.get::<Uuid, _>("id"),
                binding.get::<i64, _>("email_confirmation_epoch"),
                input.thread_key
            ]))?
        ),
    };
    let envelope = json!({"input":input,"subject":subject,"replyTo":reply});
    let digest = c::digest(&envelope)?;
    sqlx::query("INSERT INTO intelligence_channel_cursors(org_id,connection_id,uid_validity,after_uid) VALUES($1,$2,$3,0) ON CONFLICT DO NOTHING")
        .bind(config.organization_id).bind(config.connection_id).bind(validity).execute(&mut *tx).await?;
    let cursor = sqlx::query("SELECT uid_validity,after_uid FROM intelligence_channel_cursors WHERE org_id=$1 AND connection_id=$2 FOR UPDATE")
        .bind(config.organization_id).bind(config.connection_id).fetch_one(&mut *tx).await?;
    if cursor.get::<i64, _>("uid_validity") != validity {
        return Err(AppError::Conflict("Mailbox UID validity changed.".into()));
    }
    if let Some(old) = sqlx::query("SELECT id,digest FROM email_confirmations WHERE connection_id=$1 AND uid_validity=$2 AND uid=$3")
        .bind(config.connection_id).bind(validity).bind(uid).fetch_optional(&mut *tx).await? {
        if old.get::<String,_>("digest")!=digest { return Err(AppError::Conflict("Email retry changed its original envelope.".into())); }
        return Ok(json!({"accepted":false,"confirmationId":old.get::<Uuid,_>("id"),"afterUid":cursor.get::<i64,_>("after_uid")}));
    }
    if cursor.get::<i64, _>("after_uid") >= uid {
        // A pruned receipt cannot authorize new work. The durable cursor still fences replay;
        // this acknowledges processing only, never claims that an email was delivered.
        return Ok(
            json!({"accepted":false,"alreadyProcessed":true,"afterUid":cursor.get::<i64,_>("after_uid")}),
        );
    }
    if cursor.get::<i64, _>("after_uid") != after {
        return Err(AppError::Conflict(
            "Email cursor changed; poll again.".into(),
        ));
    }
    // Upgrade-suppressed UIDs are terminal, not new input. Preserve their evidence and
    // advance only this fetched cursor position; a resubmission receives a new IMAP UID.
    let retired: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND direction='inbox' AND producer='system-agent:channel:email' AND (payload->'authenticationEvidence'->>'uidValidity')::bigint=$3 AND (payload->'authenticationEvidence'->>'uid')::bigint=$4 AND state='suppressed')")
        .bind(config.organization_id).bind(config.connection_id).bind(validity).bind(uid).fetch_one(&mut *tx).await?;
    if retired {
        sqlx::query("UPDATE intelligence_channel_cursors SET after_uid=$3 WHERE org_id=$1 AND connection_id=$2")
            .bind(config.organization_id).bind(config.connection_id).bind(uid).execute(&mut *tx).await?;
        tx.commit().await?;
        return Ok(json!({"accepted":false,"alreadyProcessed":true,"afterUid":uid}));
    }
    let pending: i64=sqlx::query_scalar(&format!("SELECT count(*) FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND {ACTIVE}"))
        .bind(config.connection_id).fetch_one(&mut *tx).await?;
    let personal: i64 = sqlx::query_scalar("SELECT count(*) FROM email_confirmations c JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND c.actor_id=$2 AND c.state='pending' AND c.expires_at>now() AND c.binding_epoch=b.email_confirmation_epoch AND b.revoked_at IS NULL")
        .bind(config.connection_id).bind(actor).fetch_one(&mut *tx).await?;
    if pending >= 100 || personal >= 20 {
        return Ok(json!({"accepted":false,"rejection":"confirmation-limit"}));
    }
    let unfinished: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND direction='inbox' AND (payload->'authenticationEvidence'->>'uidValidity')::bigint=$3 AND (payload->'authenticationEvidence'->>'uid')::bigint>$4 AND (payload->'authenticationEvidence'->>'uid')::bigint<=$5 AND state NOT IN ('complete','suppressed'))")
        .bind(config.organization_id).bind(config.connection_id).bind(validity).bind(after).bind(uid).fetch_one(&mut *tx).await?;
    if unfinished {
        return Err(AppError::Conflict(
            "Email dispatch requires reconciliation.".into(),
        ));
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO email_confirmations(id,org_id,connection_id,binding_id,actor_id,resource_id,uid_validity,uid,envelope,digest,binding_epoch) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(id).bind(config.organization_id).bind(config.connection_id).bind(binding.get::<Uuid,_>("id")).bind(actor).bind(config.resource_id).bind(validity).bind(uid).bind(envelope).bind(digest).bind(binding.get::<i64, _>("email_confirmation_epoch")).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE intelligence_channel_cursors SET after_uid=$3 WHERE org_id=$1 AND connection_id=$2",
    )
    .bind(config.organization_id)
    .bind(config.connection_id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"accepted":false,"confirmationId":id,"afterUid":uid}))
}

async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let rows=sqlx::query("SELECT c.* FROM email_confirmations c JOIN intelligence_channel_bindings b ON b.id=c.binding_id AND b.email_confirmation_epoch=c.binding_epoch AND b.revoked_at IS NULL WHERE c.actor_id=$1 AND c.state='pending' AND c.expires_at>now() ORDER BY c.created_at LIMIT 100")
        .bind(user.user_id).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for row in rows {
        match live(&state, &mut tx, &row).await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(e) => return Err(e),
        }
        let envelope: Value = row.get("envelope");
        let title: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(data->>'title',data->>'name') FROM resources WHERE id=$1",
        )
        .bind(row.get::<Uuid, _>("resource_id"))
        .fetch_one(&mut *tx)
        .await?;
        items.push(json!({"id":row.get::<Uuid,_>("id"),"digest":row.get::<String,_>("digest"),"subject":envelope["subject"],"targetTitle":title.unwrap_or_else(||"Connected work".into()),"sender":envelope["input"]["externalMemberId"],"text":envelope["input"]["text"],"expiresAt":row.get::<DateTime<Utc>,_>("expires_at")}));
    }
    Ok(Json(json!({"emails":items})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Decision {
    digest: String,
    decision: String,
}
async fn respond(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Decision>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let row =
        sqlx::query("SELECT * FROM email_confirmations WHERE id=$1 AND actor_id=$2 FOR UPDATE")
            .bind(id)
            .bind(user.user_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    live(&state, &mut tx, &row).await?;
    if input.digest != row.get::<String, _>("digest")
        || !["confirm", "decline"].contains(&input.decision.as_str())
    {
        return Err(AppError::Forbidden);
    }
    let next = if input.decision == "confirm" {
        "confirmed"
    } else {
        "declined"
    };
    let prior: String = row.get("state");
    if prior != "pending" && prior != next {
        return Err(AppError::Conflict(
            "This email already has a different decision.".into(),
        ));
    }
    if prior == "pending" {
        if row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now() {
            return Err(AppError::Conflict("Email confirmation expired.".into()));
        }
        sqlx::query("UPDATE email_confirmations SET state=$2,confirmed_at=CASE WHEN $2='confirmed' THEN now() ELSE NULL END WHERE id=$1").bind(id).bind(next).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"id":id,"state":next})))
}

pub(in crate::intelligence) async fn ready(state: &AppState, args: &Value) -> AppResult<Value> {
    let config = configured(c::id(args, "connectionId")?)?;
    if config.provider != "email" {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let rows=sqlx::query("SELECT c.* FROM email_confirmations c LEFT JOIN intelligence_events e ON e.id=c.event_id LEFT JOIN intelligence_channel_bindings b ON b.id=c.binding_id WHERE c.connection_id=$1 AND c.state='confirmed' AND b.email_confirmation_epoch=c.binding_epoch AND b.revoked_at IS NULL AND (c.event_id IS NULL OR e.state='queued') ORDER BY c.created_at LIMIT 20")
        .bind(config.connection_id).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for row in rows {
        match live(state, &mut tx, &row).await {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(e) => return Err(e),
        }
        let mut envelope: Value = row.get("envelope");
        envelope["input"]["confirmationId"] = json!(row.get::<Uuid, _>("id"));
        items.push(envelope);
    }
    Ok(json!({"emails":items}))
}

pub(super) async fn validate(
    state: &AppState,
    tx: &mut PgConnection,
    input: &Inbound,
) -> AppResult<(Uuid, Uuid, i64)> {
    let id = input.confirmation_id.ok_or(AppError::Forbidden)?;
    let row = sqlx::query(
        "SELECT * FROM email_confirmations WHERE id=$1 AND state='confirmed' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Forbidden)?;
    live(state, tx, &row).await?;
    let mut original = serde_json::to_value(input).map_err(anyhow::Error::from)?;
    original
        .as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("confirmationId");
    if row.get::<Value, _>("envelope")["input"] != original {
        return Err(AppError::Forbidden);
    }
    Ok((
        row.get("actor_id"),
        row.get("binding_id"),
        row.get("binding_epoch"),
    ))
}

pub(super) async fn consume(tx: &mut PgConnection, input: &Inbound, event: Uuid) -> AppResult<()> {
    let changed=sqlx::query("UPDATE email_confirmations SET event_id=$2 WHERE id=$1 AND state='confirmed' AND (event_id IS NULL OR event_id=$2)")
        .bind(input.confirmation_id.ok_or(AppError::Forbidden)?).bind(event).execute(tx).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// An inbox event of the conversation carries the actor's confirmation through a binding
/// whose epoch is still live. Only Studio's confirmed admission path can stamp an inbox
/// event with this proof. Arguments are SQL expressions: `connection` a uuid, `actor` and
/// `conversation` text. Recovery applies this predicate before its batch limit.
pub(in crate::intelligence) fn confirmed(
    connection: &str,
    actor: &str,
    conversation: &str,
) -> String {
    format!(
        "EXISTS(SELECT 1 FROM intelligence_events i JOIN intelligence_channel_bindings b ON b.id::text=i.payload->>'confirmedBindingId' AND b.org_id=i.org_id AND b.connection_id=i.connection_id AND b.resource_id=i.resource_id AND b.actor_id::text=i.payload->>'confirmedActorId' AND b.provider='email' AND b.external_member_id=i.payload->>'externalMemberId' AND b.revoked_at IS NULL AND b.email_confirmation_epoch::text=i.payload->>'confirmedBindingEpoch' WHERE i.connection_id={connection} AND i.direction='inbox' AND i.kind='channel.message' AND i.producer='system-agent:channel:email' AND i.payload->>'confirmedActorId'={actor} AND i.payload->>'conversationId'={conversation})"
    )
}

pub(super) async fn require_context(
    state: &AppState,
    connection: Uuid,
    conversation: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    let valid: bool = sqlx::query_scalar(&format!("SELECT {}", confirmed("$1", "$2", "$3")))
        .bind(connection)
        .bind(actor.to_string())
        .bind(conversation.to_string())
        .fetch_one(&state.pool)
        .await?;
    if !valid {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::intelligence) mod tests;
