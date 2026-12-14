//! Close, Reopen and "follows from": the only thread states a person sets by hand (decision
//! 3b0dca1d). Every other status is worked out from the thread's facts (`team_work/status.rs`).
//!
//! Close and Reopen take a reason and are allowed to the thread's owner (its `owner` member) or an
//! admin of its project, checked here so web, MCP and every other caller of the thread's commands
//! get the same answer. Each one is saved as the thread's latest closure (`thread_closures`) and
//! as an `outcome` entry on its timeline, with who and when.
use super::*;

const NOTE_MAX: usize = 500;
const REASONS: [&str; 3] = ["finished", "replaced", "dropped"];
const NOT_ALLOWED: &str =
    "Only the thread's owner or an admin of its project can close or reopen it.";
pub(super) const REOPENED_STOP_SQL: &str = "w.state IS NOT DISTINCT FROM 'stopped' \
    AND k.state IS NOT DISTINCT FROM 'reopened' AND k.set_at>=w.updated_at";

pub(crate) fn closed_as_sql() -> String {
    format!(
        "CASE WHEN k.state='closed' THEN k.reason \
         WHEN w.state='stopped' AND w.ended_by IS DISTINCT FROM 'change_merged' \
           AND NOT ({REOPENED_STOP_SQL}) THEN 'dropped' END"
    )
}

/// Why a thread is closed, or none when it is open. A stopped delivery with no Reopen after it
/// reads Closed (dropped), as `team_work/status.rs` maps it.
pub(crate) async fn closed_as(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT {} FROM resources r \
         LEFT JOIN thread_closures k ON k.thread_id=r.id \
         LEFT JOIN team_work w ON w.thread_id=r.id WHERE r.id=$1",
        closed_as_sql(),
    ))
    .bind(thread)
    .fetch_optional(&mut *conn)
    .await?
    .flatten())
}

/// The thread's owner, or an admin of the project it belongs to.
async fn authorize(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
) -> AppResult<Option<Uuid>> {
    let (owner, project): (bool, Option<Uuid>) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2 AND role='owner'),(SELECT project_id FROM resources WHERE id=$1)",
    )
    .bind(thread)
    .bind(actor)
    .fetch_one(&mut **tx)
    .await?;
    if owner {
        return Ok(project);
    }
    let Some(project) = project else {
        return Err(AppError::ForbiddenBecause(NOT_ALLOWED.into()));
    };
    state
        .authz
        .check_in_tx(tx, actor, org, project, "manage_access")
        .await
        .map_err(|_| AppError::ForbiddenBecause(NOT_ALLOWED.into()))?;
    Ok(Some(project))
}

fn note(payload: &Value, key: &str) -> AppResult<Option<String>> {
    let note = match &payload[key] {
        Value::Null => None,
        Value::String(text) => Some(text.trim().to_owned()).filter(|t| !t.is_empty()),
        _ => return Err(AppError::Invalid(format!("Give {key} as text."))),
    };
    if note.as_ref().is_some_and(|n| n.chars().count() > NOTE_MAX) {
        return Err(AppError::Invalid(format!(
            "Write the {key} in {NOTE_MAX} characters or fewer."
        )));
    }
    Ok(note)
}

/// A thread the actor can read, in the same organization, that is not `thread` itself.
async fn other_thread(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    payload: &Value,
    key: &str,
) -> AppResult<Uuid> {
    let other: Uuid = payload[key]
        .as_str()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| AppError::Invalid(format!("Give {key} as the other thread's id.")))?;
    if other == thread {
        return Err(AppError::Invalid(
            "Name another thread, not this one.".into(),
        ));
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.id=$1 AND r.org_id=$2 AND r.kind='thread')",
    )
    .bind(other)
    .bind(org)
    .fetch_one(&mut **tx)
    .await?;
    let readable = exists
        && state
            .authz
            .check_in_tx(tx, actor, org, other, "read")
            .await
            .is_ok();
    if !readable {
        return Err(AppError::Invalid(
            "No thread you can read has that id.".into(),
        ));
    }
    Ok(other)
}

async fn entry(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Option<Uuid>,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    data: Value,
) -> AppResult<()> {
    crate::thread_conversation::record(
        tx,
        crate::thread_conversation::Entry {
            org,
            project,
            thread: Some(thread),
            actor: Some(actor),
            kind: "outcome",
            subject: None,
            addressed: Vec::new(),
            body: None,
            data,
            operation: format!("lifecycle:{thread}:{actor}:{operation}"),
        },
    )
    .await
    .map(|_| ())
}

/// Closes a thread with a reason: `finished`, `replaced` (with `replacedBy`, the thread that
/// replaces it, which then follows from this one unless it already follows from another) or
/// `dropped`, and an optional `note`. A delivery still running stops as cancellation stops it; an
/// open change is left for its own merge or reject.
pub(crate) async fn close_in_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<()> {
    let project = authorize(state, tx, org, actor, thread).await?;
    let reason = payload["reason"]
        .as_str()
        .filter(|r| REASONS.contains(r))
        .ok_or_else(|| {
            AppError::Invalid("Say why the thread closes: finished, replaced or dropped.".into())
        })?;
    let note = note(payload, "note")?;
    let replaced_by = match reason {
        "replaced" => {
            Some(other_thread(state, tx, org, actor, thread, payload, "replacedBy").await?)
        }
        _ if !payload["replacedBy"].is_null() => {
            return Err(AppError::Invalid(
                "Name a replacing thread only when the reason is replaced.".into(),
            ));
        }
        _ => None,
    };
    let closed: Option<String> = sqlx::query_scalar(
        "SELECT reason FROM thread_closures WHERE thread_id=$1 AND state='closed' FOR UPDATE",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    if closed.is_some() {
        return Err(AppError::Conflict(
            "This thread is already closed. Reopen it first to close it for another reason.".into(),
        ));
    }
    sqlx::query(
        "INSERT INTO thread_closures(thread_id,state,reason,replaced_by,note,set_by) VALUES($1,'closed',$2,$3,$4,$5) \
         ON CONFLICT (thread_id) DO UPDATE SET state='closed',reason=EXCLUDED.reason,replaced_by=EXCLUDED.replaced_by,note=EXCLUDED.note,set_by=EXCLUDED.set_by,set_at=now()",
    )
    .bind(thread)
    .bind(reason)
    .bind(replaced_by)
    .bind(&note)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    super::scope::clear_thread(tx, thread).await?;
    // A delivery still running stops, as cancellation stops it; an open change stays for review.
    crate::team_work::stop_for_close_in_tx(tx, actor, thread).await?;
    // The thread's holds end with it: their cause is resolved.
    crate::managed_releases::thread_holds::end_for_closed_thread(tx, thread).await?;
    if let Some(replacement) = replaced_by {
        sqlx::query(
            "UPDATE workspace_threads SET follows_from=$2 WHERE id=$1 AND follows_from IS NULL",
        )
        .bind(replacement)
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    }
    entry(
        tx,
        org,
        project,
        actor,
        thread,
        operation,
        json!({"state":"closed","closedAs":reason,"replacedBy":replaced_by,"reason":note}),
    )
    .await
}

/// A member's stop of a thread that never had delivery work: there is nothing to end, so the stop
/// is a Close as dropped, with who and why, and the thread reads Closed. Closing a closed thread
/// again records nothing; a Reopen lets a later stop close it once more.
pub(crate) async fn close_workless_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    actor: Uuid,
    thread: Uuid,
    reason: Option<&str>,
) -> AppResult<()> {
    if closed_as(tx, thread).await?.is_some() {
        return Ok(());
    }
    let (org, project): (Uuid, Option<Uuid>) =
        sqlx::query_as("SELECT org_id,project_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
    let note = reason
        .map(|r| r.trim().chars().take(NOTE_MAX).collect::<String>())
        .filter(|r| !r.is_empty());
    sqlx::query(
        "INSERT INTO thread_closures(thread_id,state,reason,replaced_by,note,set_by) VALUES($1,'closed','dropped',NULL,$2,$3) \
         ON CONFLICT (thread_id) DO UPDATE SET state='closed',reason='dropped',replaced_by=NULL,note=EXCLUDED.note,set_by=EXCLUDED.set_by,set_at=now()",
    )
    .bind(thread)
    .bind(&note)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    super::scope::clear_thread(tx, thread).await?;
    entry(
        tx,
        org,
        project,
        actor,
        thread,
        &format!("stop:{}", Uuid::new_v4()),
        json!({"state":"closed","closedAs":"dropped","replacedBy":null,"reason":note}),
    )
    .await
}

/// Reopens a closed thread, with the `reason` it reopens. It then reads from its facts again; a
/// thread whose work had settled reads In progress until that work closes out.
pub(crate) async fn reopen_in_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    operation: &str,
    payload: &Value,
) -> AppResult<()> {
    let project = authorize(state, tx, org, actor, thread).await?;
    let reason = note(payload, "reason")?
        .ok_or_else(|| AppError::Invalid("Say why the thread reopens.".into()))?;
    if closed_as(&mut **tx, thread).await?.is_none() {
        return Err(AppError::Conflict("This thread is not closed.".into()));
    }
    sqlx::query(
        "INSERT INTO thread_closures(thread_id,state,note,set_by) VALUES($1,'reopened',$2,$3) \
         ON CONFLICT (thread_id) DO UPDATE SET state='reopened',reason=NULL,replaced_by=NULL,note=EXCLUDED.note,set_by=EXCLUDED.set_by,set_at=now()",
    )
    .bind(thread)
    .bind(&reason)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    entry(
        tx,
        org,
        project,
        actor,
        thread,
        operation,
        json!({"state":"reopened","reason":reason}),
    )
    .await
}

/// Records the thread this one follows from (`threadId`), which the actor must be able to read.
pub(crate) async fn follow_in_tx(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    actor: Uuid,
    thread: Uuid,
    payload: &Value,
) -> AppResult<()> {
    let from = other_thread(state, tx, org, actor, thread, payload, "threadId").await?;
    sqlx::query("UPDATE workspace_threads SET follows_from=$2 WHERE id=$1")
        .bind(thread)
        .bind(from)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The thread a thread follows from, with its title and link, when the viewer can read it.
pub(crate) async fn follows_from(state: &AppState, actor: Uuid, thread: Uuid) -> AppResult<Value> {
    let from: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT f.id,r.org_id,f.title FROM workspace_threads t JOIN workspace_threads f ON f.id=t.follows_from JOIN resources r ON r.id=f.id WHERE t.id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some((id, org, title)) = from else {
        return Ok(Value::Null);
    };
    if state.authz.check(actor, org, id, "read").await.is_err() {
        return Ok(Value::Null);
    }
    Ok(
        json!({"id": id, "title": title, "studioUrl": crate::team_work::actions::thread_link(state, id)}),
    )
}
