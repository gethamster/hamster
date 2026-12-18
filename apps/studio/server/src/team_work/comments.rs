//! A thread comment and its steering message commit together. Only dispatch can
//! confirm receipt. One immutable comment identifies the send across button clicks.
use super::*;
use crate::thread_conversation::{self as conversation, Entry};
use sqlx::{Acquire, Postgres, Transaction};

// "/" is outside the alphabet of user-supplied operation IDs.
const PREFIX: &str = "comment/";

pub(super) fn entry(operation: Option<&str>) -> Option<Uuid> {
    operation?.strip_prefix(PREFIX)?.parse().ok()
}

/// Recheck before taking the organization's authorization lock. A record thread
/// and a finished build need no role sync.
pub(crate) async fn prepare(state: &AppState, thread: Uuid) -> AppResult<Option<OwnerRecheck>> {
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE thread_id=$1 AND state IN ('running','queued'))")
        .bind(thread).fetch_one(&state.pool).await?;
    Ok(if active {
        Some(recheck_owner(state, thread).await)
    } else {
        None
    })
}

pub(crate) enum Source {
    Written,
    ApprovedAgent,
}

pub(crate) async fn steer(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    owner: Option<OwnerRecheck>,
    thread: Uuid,
    actor: Uuid,
    id: Uuid,
    source: Source,
) -> AppResult<()> {
    let row = sqlx::query(
        "SELECT e.org_id,e.body,e.data,u.name FROM thread_activity e
        JOIN users u ON u.id=e.actor_id
        WHERE e.id=$1 AND e.thread_id=$2 AND e.actor_id=$3 AND e.kind='comment'
          AND e.subject_kind IS NULL AND e.body IS NOT NULL",
    )
    .bind(id)
    .bind(thread)
    .bind(actor)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::NotFound)?;
    let data: Value = row.get("data");
    let org = row.get("org_id");
    let name: String = row.get("name");
    let author = match source {
        Source::Written if crate::workspace::by_person(&data) => {
            let via = if data["via"] == "slack" {
                "Slack"
            } else {
                "Studio"
            };
            format!("{name} in {via}")
        }
        Source::ApprovedAgent if data["agentComment"] == true => {
            format!("{name}’s agent, approved by {name}")
        }
        _ => return Err(AppError::Forbidden),
    };
    if data["steering"] == true {
        return Ok(());
    }
    let Some(owner) = owner else {
        return match source {
            Source::Written => Ok(()),
            Source::ApprovedAgent => Err(no_delivery_to_steer()),
        };
    };
    if let Err(error) = state
        .authz
        .check_in_tx(tx, actor, org, thread, "execute")
        .await
    {
        return match (source, error) {
            (Source::Written, AppError::Forbidden) => Ok(()),
            (_, error) => Err(error),
        };
    }
    bound_waits(tx).await?;
    let mut send = tx.begin().await?;
    let result = async {
        // Keep subsequent comments in order while an earlier one is queued.
        let running: Option<Uuid> = sqlx::query_scalar("SELECT thread_id FROM team_work WHERE thread_id=$1 AND state IN ('running','queued') FOR UPDATE")
            .bind(thread).fetch_optional(&mut *send).await?;
        if running.is_none() {
            return Err(no_delivery_to_steer());
        }
        let body: &str = row.get("body");
        let message = format!(
            "Steering from {author} on this thread (entry {id}). Apply this correction on your next turn within the agreed scope.\n\n{body}"
        );
        queue_follow_up(state, &mut send, actor, org, None, thread, &format!("{PREFIX}{id}"), &message, owner).await
    }.await;
    match result {
        Ok(()) => {
            sqlx::query(
                "UPDATE thread_activity SET data=data || '{\"steering\":true}'::jsonb WHERE id=$1",
            )
            .bind(id)
            .execute(&mut *send)
            .await?;
            send.commit().await?;
        }
        Err(error) => {
            send.rollback().await?;
            if matches!(source, Source::ApprovedAgent) {
                return Err(busy(error));
            }
            tracing::warn!(%error, %thread, %id, "comment could not reach delivery");
            receipt(tx, thread, id, false).await?;
        }
    }
    Ok(())
}

/// Settles a comment's delivery. An accepted comment is marked Picked up by the delivery
/// sandbox, with no words of its own; a Slack reply also gets an :eyes: reaction once the
/// transaction commits (`chat::comment_receipt`). One that did not land gets a server-authored
/// reply, never an instruction, that keeps the comment's words out (the originating
/// conversation already has them).
pub(super) async fn receipt(
    tx: &mut Transaction<'_, Postgres>,
    thread: Uuid,
    id: Uuid,
    accepted: bool,
) -> AppResult<()> {
    if accepted {
        return picked_up(tx, thread, id).await;
    }
    let row = sqlx::query("SELECT w.org_id,w.project_id,w.actor_id,e.actor_id AS author,e.data,u.name FROM team_work w
        JOIN thread_activity e ON e.thread_id=w.thread_id
        JOIN users u ON u.id=e.actor_id WHERE w.thread_id=$1 AND e.id=$2")
        .bind(thread).bind(id).fetch_one(&mut **tx).await?;
    let name: String = row.get("name");
    let data: Value = row.get("data");
    let author = if data["agentComment"] == true {
        format!("{name}’s agent")
    } else {
        name
    };
    let body = format!(
        "The build did not confirm receipt of the comment from {author}. Check the delivery before sending it again."
    );
    conversation::record(tx, Entry {
        org: row.get("org_id"), project: Some(row.get("project_id")), thread: Some(thread),
        actor: Some(row.get("actor_id")), kind: "comment", subject: None,
        addressed: vec![row.get("author")], body: Some(&body),
        data: json!({"agent": SANDBOX_AGENT, "deliveryReceipt": true, "replyTo": {"entryId": id, "via": data["via"]}}),
        operation: format!("comment-receipt:{id}:false"),
    }).await?;
    Ok(())
}

/// "Picked up by the delivery sandbox, for <owner>" under the comment: the build runs as the
/// thread's owner, and a second mark is the first one.
async fn picked_up(tx: &mut Transaction<'_, Postgres>, thread: Uuid, id: Uuid) -> AppResult<()> {
    use crate::thread_conversation::pickups;
    let (org, project, owner): (Uuid, Uuid, Uuid) =
        sqlx::query_as("SELECT org_id,project_id,actor_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
    let (entry, _, _) = conversation::entry(&mut **tx, org, id)
        .await?
        .ok_or(AppError::NotFound)?;
    pickups::pick_up(
        &mut **tx,
        pickups::Pickup {
            org,
            actor: owner,
            entry: &entry,
            thread,
            project: Some(project),
            agent: pickups::Agent::DeliverySandbox,
            operation: &format!("comment-receipt:{id}"),
            answer: None,
        },
    )
    .await?;
    Ok(())
}

/// A temporarily unavailable sandbox may still take the queued message.
/// A concurrent stop can withdraw it even while admission is on hold.
/// Returns the comment the sandbox accepted, for its Slack reaction after commit.
pub(super) async fn settle(
    tx: &mut Transaction<'_, Postgres>,
    delivery: Uuid,
    thread: Uuid,
    comment: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(entry) = comment else {
        return Ok(None);
    };
    let status: String = sqlx::query_scalar("SELECT state FROM team_deliveries WHERE id=$1")
        .bind(delivery)
        .fetch_one(&mut **tx)
        .await?;
    if status == "queued" {
        return Ok(None);
    }
    let accepted = status == "delivered";
    receipt(tx, thread, entry, accepted).await?;
    Ok(accepted.then_some(entry))
}

/// A stop or completion skips a dispatch holding the row. That dispatch
/// settles its own receipt when it learns whether the send was accepted.
pub(super) async fn end(tx: &mut Transaction<'_, Postgres>, thread: Uuid) -> AppResult<()> {
    let ops = sqlx::query_scalar::<_, String>(
        "UPDATE team_deliveries SET state='withdrawn',failure_code='superseded' WHERE id IN (
            SELECT id FROM team_deliveries WHERE thread_id=$1 AND operation_id LIKE 'comment/%'
              AND state='queued' FOR UPDATE SKIP LOCKED
        ) RETURNING operation_id",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?;
    for op in ops {
        if let Some(id) = entry(Some(&op)) {
            receipt(tx, thread, id, false).await?;
        }
    }
    Ok(())
}
