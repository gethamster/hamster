//! Settle an expired original only after its exact native owner confirmed cancellation.
use super::*;
use sqlx::{Postgres, Transaction};

async fn original(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
) -> AppResult<(PgRow, Option<PgRow>)> {
    let routines: Vec<Uuid> = sqlx::query_scalar(
        "SELECT routine_id FROM intelligence_routine_occurrences WHERE invocation_id=$1",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    if routines.len() > 1 {
        return Err(AppError::Forbidden);
    }
    // Match existing routine dispatch ordering: routine, occurrence, invocation.
    let routine = match routines.first() {
        Some(routine) => Some(
            sqlx::query("SELECT * FROM intelligence_routines WHERE id=$1 FOR UPDATE")
                .bind(routine)
                .fetch_one(&mut **tx)
                .await?,
        ),
        None => None,
    };
    let occurrence = match routines.first() {
        Some(routine) => Some(sqlx::query("SELECT * FROM intelligence_routine_occurrences WHERE routine_id=$1 AND invocation_id=$2 FOR UPDATE").bind(routine).bind(id).fetch_one(&mut **tx).await?),
        None => None,
    };
    let work = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
    if let (Some(routine), Some(occurrence)) = (&routine, &occurrence) {
        let reference: Value = work.get("work_ref");
        let rid: Uuid = routine.get("id");
        if ["org_id", "actor_id", "grant_id", "target_id"]
            .iter()
            .any(|key| work.get::<Uuid, _>(*key) != routine.get::<Uuid, _>(*key))
            || reference["routineId"] != rid.to_string()
            || reference["occurrenceKey"] != occurrence.get::<String, _>("occurrence_key")
            || reference["conversationId"]
                != json!(occurrence.get::<Option<Uuid>, _>("conversation_id"))
            || reference["sessionId"] != json!(occurrence.get::<Option<String>, _>("session_id"))
            || crate::intelligence::runtime_affinity::routine_in_tx(tx, rid).await?
                != crate::intelligence::runtime_affinity::invocation_in_tx(tx, id).await?
        {
            return Err(AppError::Forbidden);
        }
    }
    Ok((work, occurrence))
}

async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    work: &PgRow,
    occurrence: Option<&PgRow>,
) -> AppResult<()> {
    if work.get::<DateTime<Utc>, _>("deadline") > Utc::now()
        || work.get::<Value, _>("work_ref")["cancelConfirmed"] != true
    {
        return Ok(());
    }
    let id: Uuid = work.get("id");
    let previous: String = work.get("state");
    let terminal = ["complete", "failed", "cancelled"].contains(&previous.as_str());
    let outcome = if terminal {
        previous.as_str()
    } else {
        "failed"
    };
    let result = if terminal {
        work.get::<Option<Value>, _>("result")
    } else {
        Some(
            json!({"reason":"supervision_deadline_expired","scope":"supervision","deadlineAt":work.get::<DateTime<Utc>, _>("deadline"),"nativeCancellationConfirmed":true,"previousResult":work.get::<Option<Value>, _>("result")}),
        )
    };
    sqlx::query("UPDATE intelligence_invocations SET state=$2,result=$3,lease_id=NULL,lease_until=NULL,updated_at=now() WHERE id=$1 AND (state<>$2 OR lease_id IS NOT NULL OR lease_until IS NOT NULL)")
        .bind(id).bind(outcome).bind(&result).execute(&mut **tx).await?;
    if let Some(occurrence) = occurrence {
        sqlx::query("UPDATE intelligence_routine_occurrences SET state=$3,result=$4,lease_until=NULL WHERE routine_id=$1 AND invocation_id=$2 AND state='claimed'")
            .bind(occurrence.get::<Uuid, _>("routine_id")).bind(id).bind(outcome).bind(&result).execute(&mut **tx).await?;
    }
    if previous != outcome {
        crate::intelligence::events::emit_in_tx(
            tx,
            work.get("org_id"),
            work.get("target_id"),
            "invocation.result",
            &format!("deadline:{id}"),
            json!({"invocationId":id,"state":"failed","reason":"supervision_deadline_expired"}),
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn acknowledge(state: &AppState, args: &Value) -> AppResult<Value> {
    let id = c::id(args, "invocationId")?;
    let session = c::text(args, "sessionId", 256)?;
    let current = status(state, id).await?;
    if current["active"] != false
        || current["sessionId"] != session
        || current["conversationId"] != args["conversationId"]
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let (work, occurrence) = original(&mut tx, id).await?;
    let reference: Value = work.get("work_ref");
    if reference["sessionId"] != session || reference["conversationId"] != args["conversationId"] {
        return Err(AppError::Forbidden);
    }
    let confirmed = sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref||jsonb_build_object('cancelConfirmed',true),updated_at=now() WHERE id=$1 AND work_ref->'cancelConfirmed' IS DISTINCT FROM 'true'::jsonb RETURNING *")
        .bind(id).fetch_optional(&mut *tx).await?;
    settle(
        &mut tx,
        confirmed.as_ref().unwrap_or(&work),
        occurrence.as_ref(),
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"invocationId":id,"cancelConfirmed":true}))
}

/// The native dispatcher can recover a saved acknowledgement without another runtime command.
pub(in crate::intelligence::broker) async fn reconcile_expired_routines(
    state: &AppState,
    args: &Value,
) -> AppResult<()> {
    let (owner, legacy) = crate::intelligence::runtime_affinity::selection(args)?;
    let filter = crate::intelligence::runtime_affinity::selector("i", false, 1, 2);
    let ids: Vec<Uuid> = sqlx::query_scalar(&format!("SELECT i.id FROM intelligence_invocations i JOIN intelligence_routine_occurrences o ON o.invocation_id=i.id WHERE {filter} AND i.action IN('agent.invoke','agent.continue') AND i.deadline<=now() AND i.work_ref->'cancelConfirmed'='true'::jsonb AND o.state='claimed' ORDER BY i.id LIMIT 20"))
        .bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    for id in ids {
        if !crate::intelligence::runtime_affinity::matches_invocation(state, args, id).await? {
            continue;
        }
        let mut tx = state.pool.begin().await?;
        let (work, occurrence) = original(&mut tx, id).await?;
        settle(&mut tx, &work, occurrence.as_ref()).await?;
        tx.commit().await?;
    }
    Ok(())
}
