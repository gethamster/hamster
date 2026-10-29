//! Signed committed observations retain the emitting step's identity, never infer a turn author.
use super::{AppError, AppResult, AppState, Uuid, Value, c, events, json};
use sqlx::Row;
pub(super) async fn enqueue(
    state: &AppState,
    scope: &Value,
    input: &events::Envelope,
) -> AppResult<Value> {
    let org = c::id(scope, "organizationId")?;
    let conversation = c::id(scope, "conversationId")?;
    let actor = c::id(scope, "actorId")?;
    let session = c::text(scope, "sessionId", 256)?;
    if input.producer != "system-agent:committed-runtime"
        || input.resource_id != conversation
        || input.payload["sessionId"] != session
        || input.payload["eventId"] != input.operation_id
        || input.payload["eventType"] != input.kind
        || input.connection_id.is_some()
        || input.payload.as_object().is_none_or(|p| {
            p.keys().any(|k| {
                !["sessionId", "eventId", "eventType", "inputRequestIds"].contains(&k.as_str())
            })
        })
    {
        return Err(AppError::Forbidden);
    }
    let requests = input.payload["inputRequestIds"].as_array();
    if requests.is_some_and(|ids| {
        ids.len() > 100
            || ids
                .iter()
                .any(|id| id.as_str().is_none_or(|s| s.is_empty() || s.len() > 512))
    }) {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    // Match owning command lock order: organization, conversation, event, target.
    let revision: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
            .bind(org)
            .fetch_one(&mut *tx)
            .await?;
    let row=sqlx::query("SELECT c.thread_id,c.automation_grant_id,c.creator_id FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.application_id='system-agent' AND (c.harness_session_id=$3 OR EXISTS(SELECT 1 FROM intelligence_specialists sp WHERE sp.conversation_id=c.id AND sp.org_id=c.org_id AND sp.session_id=$3 AND sp.root_session_id=c.harness_session_id)) AND (c.creator_id=$4 OR EXISTS(SELECT 1 FROM backend_operations op WHERE op.org_id=c.org_id AND op.resource_id=c.id AND op.actor_id=$4 AND op.action='agent_message' AND op.request->>'sourceKind'='human' AND op.state IN('dispatching','complete','unknown')) OR EXISTS(SELECT 1 FROM intelligence_channel_threads t JOIN intelligence_channel_bindings b ON b.org_id=t.org_id AND b.connection_id=t.connection_id AND b.resource_id=t.resource_id WHERE t.conversation_id=c.id AND b.actor_id=$4) OR EXISTS(SELECT 1 FROM intelligence_invocations i WHERE i.org_id=c.org_id AND i.grant_id=c.automation_grant_id AND i.actor_id=$4 AND i.work_ref->>'conversationId'=c.id::text)) FOR SHARE")
        .bind(conversation).bind(org).bind(session).bind(actor).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    // Serialize the event identity before insert, including first creation of its immutable proof.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("observation:{org}:{}", input.operation_id))
        .execute(&mut *tx)
        .await?;
    let previous:Option<Value>=sqlx::query_scalar("SELECT context FROM intelligence_events WHERE org_id=$1 AND producer=$2 AND operation_id=$3 FOR UPDATE").bind(org).bind(&input.producer).bind(&input.operation_id).fetch_optional(&mut *tx).await?;
    let result = events::enqueue_in_tx(&mut tx, org, input).await?;
    if scope["authority"] == "emitting-step" {
        c::text(scope, "turnId", 256)?;
        scope["turnSequence"].as_u64().ok_or(AppError::Forbidden)?;
        let proof = if input.kind == "input.requested" {
            let target = row
                .get::<Option<Uuid>, _>("thread_id")
                .unwrap_or(conversation);
            let grant: Option<Uuid> = row.get("automation_grant_id");
            let respondent = if let Some(grant) = grant {
                sqlx::query_scalar("SELECT g.issuer_id FROM intelligence_automation_grants g JOIN intelligence_invocations i ON i.grant_id=g.id AND i.org_id=g.org_id WHERE g.id=$1 AND g.org_id=$2 AND i.actor_id=$3 AND i.work_ref->>'conversationId'=$4 LIMIT 1")
                .bind(grant).bind(org).bind(actor).bind(conversation.to_string()).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?
            } else {
                actor
            };
            let version: i64 = sqlx::query_scalar(
                "SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE",
            )
            .bind(org)
            .bind(target)
            .fetch_one(&mut *tx)
            .await?;
            let audience:Vec<Uuid>=sqlx::query_scalar("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501").bind(org).bind(target).fetch_all(&mut *tx).await?;
            if audience.len() > 500 {
                return Err(AppError::Forbidden);
            }
            json!({"authority":"emitting-step","scope":scope,"eventId":input.operation_id,"inputRequestIds":input.payload["inputRequestIds"],"respondentId":respondent,"automationGrantId":grant,"targetId":target,"targetVersion":version,"policyRevision":revision,"audience":audience})
        } else {
            json!({"authority":"emitting-step","scope":scope,"eventId":input.operation_id})
        };
        // Legacy empty contexts remain unknown; never retrofit them from a later callback.
        match previous {
            None => {
                sqlx::query("UPDATE intelligence_events SET context=$4 WHERE org_id=$1 AND producer=$2 AND operation_id=$3").bind(org).bind(&input.producer).bind(&input.operation_id).bind(proof).execute(&mut *tx).await?;
            }
            Some(old) if old == json!({}) => {}
            Some(old)
                if old["scope"] != proof["scope"]
                    || old["respondentId"] != proof["respondentId"]
                    || old["eventId"] != proof["eventId"]
                    || old["inputRequestIds"] != proof["inputRequestIds"] =>
            {
                return Err(AppError::Conflict(
                    "A committed event cannot change its admitted step identity.".into(),
                ));
            }
            Some(_) => {}
        }
    }
    tx.commit().await?;
    Ok(result)
}
