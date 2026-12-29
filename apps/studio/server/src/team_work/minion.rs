//! Thread minions: one prepared provider sandbox per managed thread.
//!
//! System derives a thread-scoped key for each provider generation; the sandbox
//! never receives the service secret. Activating a newer generation or
//! acknowledging suspension revokes the previous key. The external lifecycle
//! owner creates, wakes and stops compute. These records stay in System's store,
//! so stored reads and queued messages never require the sandbox to be awake.
use super::*;
use axum::{Json, extract::State, http::HeaderMap, routing::post};
use hmac::{Hmac, Mac};

pub(crate) const BINDING_HEADER: &str = "x-system-minion-binding";
const KEY_CONTEXT: &[u8] = b"system-thread-minion:v1:";
/// A verified per-generation binding; carried server-side, never model input.
#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub id: Uuid,
    pub thread: Uuid,
    pub conversation: Uuid,
    pub org: Uuid,
    pub actor: Uuid,
    pub grant: Uuid,
    pub generation: i64,
    pub sandbox_id: String,
    pub sandbox_name: String,
}

/// Transport for System-to-minion requests on a minion-placed conversation.
#[derive(Clone, Debug)]
pub struct Route {
    pub binding: Uuid,
    pub url: String,
    pub key: String,
    /// The application revision a team workspace generation booted with, when its owner
    /// reported it: the only one its agent accepts, whatever the organization's
    /// current revision is. None signs for the conversation's own revision.
    pub revision: Option<String>,
}

fn service_secret() -> AppResult<String> {
    studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .filter(|s| s.len() >= 32)
        .ok_or(AppError::Unauthorized)
}

/// HMAC-SHA256 derivation; one binding's key reveals neither the secret nor another key.
pub(crate) fn binding_key(secret: &str, binding: Uuid) -> AppResult<String> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).map_err(|_| AppError::Unauthorized)?;
    mac.update(KEY_CONTEXT);
    mac.update(binding.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

pub(crate) fn requested_binding(headers: &axum::http::HeaderMap) -> AppResult<Option<Uuid>> {
    let mut values = headers.get_all(BINDING_HEADER).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(AppError::Unauthorized);
    }
    value
        .to_str()
        .ok()
        .and_then(|v| v.parse().ok())
        .map(Some)
        .ok_or(AppError::Unauthorized)
}

const ACTIVE: &str = "SELECT b.id,b.thread_id,b.generation,b.sandbox_id,b.sandbox_name,w.conversation_id,w.org_id,w.actor_id,w.grant_id FROM team_delivery_bindings b JOIN team_delivery_environments e ON e.thread_id=b.thread_id AND e.generation=b.generation JOIN team_work w ON w.thread_id=b.thread_id WHERE b.id=$1 AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced')";

/// The binding and its derived key, only while it is the thread's current generation.
pub(crate) async fn active(state: &AppState, id: Uuid) -> AppResult<(Binding, String)> {
    let row = sqlx::query(ACTIVE)
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let binding = Binding {
        id,
        thread: row.get("thread_id"),
        conversation: row.get("conversation_id"),
        org: row.get("org_id"),
        actor: row.get("actor_id"),
        grant: row.get("grant_id"),
        generation: row.get("generation"),
        sandbox_id: row.get("sandbox_id"),
        sandbox_name: row.get("sandbox_name"),
    };
    Ok((binding, binding_key(&service_secret()?, id)?))
}

/// Route a conversation to its thread minion. A minion-placed thread never falls
/// back to the top-level runtime; without an active generation it is unavailable.
pub async fn route(state: &AppState, conversation: Uuid) -> AppResult<Option<Route>> {
    let row = sqlx::query("SELECT e.thread_id,b.id AS binding_id,b.route_url FROM team_work w JOIN team_delivery_environments e ON e.thread_id=w.thread_id LEFT JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced') WHERE w.conversation_id=$1")
        .bind(conversation)
        .fetch_optional(&state.pool)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let binding: Uuid = row
        .get::<Option<Uuid>, _>("binding_id")
        .ok_or_else(|| AppError::Unavailable("Thread environment is not active.".into()))?;
    Ok(Some(Route {
        binding,
        url: row.get("route_url"),
        key: binding_key(&service_secret()?, binding)?,
        revision: None,
    }))
}

/// New managed work always gets its own thread environment. How it is placed is the
/// lifecycle owner's concern, not Studio's.
pub(crate) async fn place_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    // Start with the flag `desired` sends, so a new environment needs no provider refresh.
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,hosted_coding) VALUES($1,'openshell',$2) ON CONFLICT DO NOTHING")
        .bind(thread)
        .bind(crate::provider_models::hosted_coding())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The loss reason the owner reports when it stops restarting an environment:
/// `restarts stopped after <n> failed tries; last cause: <cause>` (`Owner::lose` in
/// the agent). An older owner never sends it, so every environment reads as one the
/// system is still recovering. Returns the tries and the cause.
pub(super) fn stopped_restarting(reason: &str) -> Option<(u32, &str)> {
    let rest = reason.strip_prefix("restarts stopped after ")?;
    let (tries, cause) = rest.split_once(" failed tries; last cause: ")?;
    Some((tries.parse().ok()?, cause.trim().trim_end_matches('.')))
}

/// SQL that holds when the owner stopped trying to bring back the lost environment of the
/// thread `thread` (an SQL expression) and no retry or message asked again since: nothing
/// runs on the thread, whatever its work state says, until a person acts.
pub(crate) fn given_up_sql(thread: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM team_delivery_environments ge WHERE ge.thread_id={thread} AND ge.phase='lost' AND ge.wake_requested_at IS NULL AND ge.lost_reason LIKE 'restarts stopped after %')"
    )
}

/// A person's retry or message asks for a lost environment to be tried again. The
/// owner stops restarting one that failed many times (see `Owner::lose`) and starts
/// again when `resumeRequestedAt` in `desired` appears or changes. The next loss clears
/// it, so each ask after a loss is a new signal.
pub(crate) async fn request_resume(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=COALESCE(wake_requested_at,now()) WHERE thread_id=$1 AND phase='lost'")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A person's retry of failed work asks for its thread's sandbox to be restarted in
/// place: the session that failed may have failed for state its agent process holds,
/// such as a model credential it can no longer resolve, and a new session in the same
/// process fails the same way. This is the stop `idle_one` asks for, without its wait:
/// `admission_ready` holds the retried delivery until the sandbox is stopped, then wakes
/// the same sandbox under the next generation with a new agent process and the same
/// disk. Coding that may still be writing keeps the running process, as `acknowledge`
/// would refuse its stop. The caller holds the thread's `team_work` row.
pub(crate) async fn restart_for_retry(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    let candidate = sqlx::query(&format!("SELECT e.generation,b.id AS binding,{RECORDED_CHECKPOINT} AS checkpoint FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.sandbox_id=e.sandbox_id AND b.state='active' WHERE e.thread_id=$1 AND e.phase='active' AND e.sandbox_id IS NOT NULL AND e.retire_reason IS NULL AND NOT {} FOR UPDATE OF e", writing()))
        .bind(thread)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(candidate) = candidate {
        ask_stop(
            tx,
            thread,
            candidate.get("generation"),
            candidate.get("binding"),
            candidate.get("checkpoint"),
        )
        .await?;
    }
    Ok(())
}

/// Studio's own ask that the owner stop thread environment `thread` and keep its disk
/// (`idle_one`, `restart_for_retry`). With a checkpoint it records a `BACKSTOP` receipt
/// unless this generation was already asked; without one, the phase carries the ask
/// and `acknowledge` marks the binding as an idle-disk stop.
async fn ask_stop(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    generation: i64,
    binding: Uuid,
    checkpoint: Option<String>,
) -> AppResult<()> {
    sqlx::query("UPDATE team_delivery_environments SET phase='suspend_requested',stop_requested_at=now(),preview_hold_started_at=NULL,updated_at=now() WHERE thread_id=$1")
        .bind(thread).execute(&mut **tx).await?;
    if let Some(checkpoint) = checkpoint {
        sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
            .bind(thread).bind(generation).bind(binding)
            .bind(format!("{BACKSTOP}{generation}")).bind(checkpoint)
            .execute(&mut **tx).await?;
    }
    Ok(())
}

/// Before admission: a sleeping or unprovisioned environment records one durable
/// wake request and the delivery waits without spending its retry budget.
///
/// The caller keeps the row locked while it sends. `FOR NO KEY UPDATE` holds back every
/// stop, wake and claim as `FOR UPDATE` would, but not the foreign key check of a record
/// that names this thread: the sandbox reports coding, validation and checkpoints while a
/// message is sent, some with the organization row held that the send itself needs.
pub(crate) async fn admission_ready(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<bool> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT e.phase,p.archived_at IS NOT NULL FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE e.thread_id=$1 FOR NO KEY UPDATE OF e",
    )
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await?;
    // An archived project's thread is never woken; its messages are withdrawn.
    if row.as_ref().is_some_and(|(_, archived)| *archived) {
        return Ok(false);
    }
    match row.map(|(phase, _)| phase).as_deref() {
        None | Some("active") => Ok(true),
        Some("suspended") => {
            sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=COALESCE(wake_requested_at,now()),updated_at=now() WHERE thread_id=$1")
                .bind(thread)
                .execute(&mut **tx)
                .await?;
            Ok(false)
        }
        // Only work that started again after it completed has a message waiting on a
        // retired environment (`base_conflict`): its sandbox is deleted, so it asks for a
        // new one. The generation stays, so the owner activates the next one, and its code
        // comes from the thread's last checkpoint and branch.
        Some("retired") => {
            sqlx::query("UPDATE team_delivery_environments SET phase='requested',sandbox_id=NULL,sandbox_name=NULL,route_url=NULL,retire_reason=NULL,lost_reason=NULL,wake_requested_at=NULL,preview_hold_started_at=NULL,updated_at=now() WHERE thread_id=$1 AND phase='retired'")
                .bind(thread)
                .execute(&mut **tx)
                .await?;
            Ok(false)
        }
        // Provisioning, suspension in progress or failed recovery: hold the message.
        Some(_) => Ok(false),
    }
}

/// A delivery reached the thread's active environment (`admission_ready` locked it):
/// the turn it runs withdraws any suspension still deferred (`request_suspension`) and
/// ends any preview hold, so that turn asks again when it ends, the next idle period's
/// deferral starts afresh and an earlier hold cannot cut it short. It is also the
/// thread's latest use, which the idle backstop waits out (`past_hold`).
pub(crate) async fn delivered(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    sqlx::query("DELETE FROM team_delivery_suspensions s USING team_delivery_environments e WHERE e.thread_id=$1 AND e.phase='active' AND s.thread_id=e.thread_id AND s.generation=e.generation")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET preview_hold_started_at=NULL,updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// `team.suspend`: the minion has checkpointed and asks its owner to stop it.
///
/// Studio records the ask with its checkpoint and starts the thread's deferral
/// (`preview_hold_started_at`, kept when a preview hold already started it). The ask
/// becomes `suspend_requested` once no member has used a preview of the thread for
/// `USE_WINDOW` or the deferral reaches `HOLD_CEILING` (`promote`): here when neither
/// holds it, else on a later idle pass. It is never answered as held, and the runtime
/// asks once. A delivery admitted before the promotion withdraws the ask (`delivered`),
/// and after it `admission_ready` holds every message until the thread is suspended.
/// Both take the environment row, so no message admitted after the ask runs a turn
/// before the stop. The ask does not wait for that row: a delivery being sent holds it
/// while it calls into this thread's runtime, so another holder refuses the ask, and
/// the turn that delivery starts asks again. A runtime that saved no draft names no
/// checkpoint, and the ask records the one its thread holds (`RECORDED_CHECKPOINT`);
/// with none, it is refused.
pub(crate) async fn request_suspension(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &Binding,
    args: &Value,
) -> AppResult<()> {
    let op = text(args, "operationId", 128)?;
    crate::integrations::operations::validate_operation(op)?;
    // The prefix marks Studio's own backstop suspension (`idle_one`), which a runtime's
    // request then ends at; a runtime ID with it would pass a real conflict as done.
    if op.starts_with(BACKSTOP) {
        return Err(AppError::Invalid(format!(
            "Operation IDs starting with {BACKSTOP} are Studio's."
        )));
    }
    if args["generation"].as_i64() != Some(binding.generation) {
        return Err(AppError::Conflict(
            "Stale delivery sandbox generation.".into(),
        ));
    }
    let checkpoint = match args.get("draftCheckpoint") {
        Some(_) => text(args, "draftCheckpoint", 64)?.to_owned(),
        None => sqlx::query_scalar::<_, Option<String>>(&format!("SELECT {RECORDED_CHECKPOINT} FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE e.thread_id=$1 AND e.generation=$2"))
            .bind(binding.thread).bind(binding.generation).fetch_optional(&mut **tx).await?.flatten()
            .ok_or_else(|| AppError::Invalid("No draft checkpoint was saved or recorded for this generation.".into()))?,
    };
    if checkpoint.len() != 64 || !checkpoint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::Invalid(
            "Invalid private draft checkpoint hash.".into(),
        ));
    }
    let prior = sqlx::query("SELECT operation_id,draft_checkpoint FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=$2")
        .bind(binding.thread).bind(binding.generation).fetch_optional(&mut **tx).await?;
    if let Some(prior) = prior {
        // Studio already asked for this generation (`idle_one`, or a woken generation's
        // `ready`): the runtime's own request is that suspension, so it ends there. A
        // turn may have run on since, so its checkpoint replaces Studio's until the
        // owner acknowledges.
        if prior.get::<String, _>("operation_id").starts_with(BACKSTOP) {
            sqlx::query("UPDATE team_delivery_suspensions SET draft_checkpoint=$3 WHERE thread_id=$1 AND generation=$2 AND acknowledged_at IS NULL")
                .bind(binding.thread).bind(binding.generation).bind(&checkpoint)
                .execute(&mut **tx).await?;
            return Ok(());
        }
        if prior.get::<String, _>("operation_id") != op
            || prior.get::<String, _>("draft_checkpoint") != checkpoint
        {
            return Err(AppError::Conflict(
                "This generation already requested suspension with another checkpoint.".into(),
            ));
        }
        return Ok(());
    }
    let unlocked = sqlx::query(
        "SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE SKIP LOCKED",
    )
    .bind(binding.thread)
    .fetch_optional(&mut **tx)
    .await?;
    if unlocked.is_none() {
        return Err(AppError::Conflict(
            "The thread environment is busy, usually with a message being delivered, so suspension was not requested. Ask again when you are next idle.".into(),
        ));
    }
    // A no-checkpoint idle ask already owns this generation's phase. A runtime
    // supplying a real checkpoint joins that ask without restarting the handshake.
    let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_delivery_environments WHERE thread_id=$1 AND generation=$2 AND phase IN ('suspend_requested','quiesced'))")
        .bind(binding.thread).bind(binding.generation).fetch_one(&mut **tx).await?;
    if pending {
        sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) VALUES($1,$2,$3,$4,$5)")
            .bind(binding.thread).bind(binding.generation).bind(binding.id)
            .bind(format!("{BACKSTOP}{}", binding.generation)).bind(checkpoint)
            .execute(&mut **tx).await?;
        return Ok(());
    }
    let deferred = sqlx::query("UPDATE team_delivery_environments SET preview_hold_started_at=COALESCE(preview_hold_started_at,now()) WHERE thread_id=$1 AND generation=$2 AND phase='active'")
        .bind(binding.thread).bind(binding.generation).execute(&mut **tx).await?;
    if deferred.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Thread environment is not active.".into(),
        ));
    }
    sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) VALUES($1,$2,$3,$4,$5)")
        .bind(binding.thread).bind(binding.generation).bind(binding.id).bind(op).bind(checkpoint)
        .execute(&mut **tx).await?;
    promote(&mut **tx, &[binding.thread]).await?;
    Ok(())
}

/// Promotes to `suspend_requested` each of `threads`' asks (`request_suspension`) whose
/// deferral ended. The caller holds those environment rows, so no delivery withdraws
/// an ask while this statement still sees it. Returns how many it promoted.
async fn promote<'e>(executor: impl sqlx::PgExecutor<'e>, threads: &[Uuid]) -> AppResult<u64> {
    let promoted = sqlx::query(&format!("UPDATE team_delivery_environments e SET phase='suspend_requested',stop_requested_at=now(),preview_hold_started_at=NULL,updated_at=now() WHERE e.phase='active' AND e.thread_id=ANY($1) AND EXISTS({ASKED}) AND NOT {}", in_use()))
        .bind(threads)
        .execute(executor)
        .await?;
    Ok(promoted.rows_affected())
}

/// `team.coding`: the supervisor's observed attempt state. Identity fields are
/// immutable; an operation ID names exactly one attempt.
pub(crate) async fn record_coding(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &Binding,
    args: &Value,
) -> AppResult<()> {
    let attempt = text(args, "attemptId", 64)?;
    let harness = text(args, "harness", 16)?;
    let state = text(args, "state", 32)?;
    // `native` is the agent's built-in coding session on the hosted model.
    if !matches!(harness, "claude" | "codex" | "cursor" | "native")
        || !matches!(
            state,
            "running"
                | "idle"
                | "failed"
                | "cancelled"
                | "cancel_failed"
                | "interrupted"
                | "uncertain_launch"
                | "exited_unobserved"
        )
    {
        return Err(AppError::Invalid("Unknown coding harness or state.".into()));
    }
    // Acknowledgement locks this binding before reading coding state. Do not lock
    // the environment: delivery may hold it while calling this runtime, and a
    // transient lock conflict must not discard a terminal coding observation.
    let current = sqlx::query("SELECT 1 FROM team_delivery_environments e JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation WHERE e.thread_id=$1 AND e.generation=$2 AND b.id=$3 AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced') FOR SHARE OF b")
        .bind(binding.thread).bind(binding.generation).bind(binding.id)
        .fetch_optional(&mut **tx).await?;
    if current.is_none() {
        return Err(AppError::Conflict(
            "The thread binding is no longer active.".into(),
        ));
    }
    if args["generation"].as_i64() != Some(binding.generation) {
        return Err(AppError::Conflict(
            "Stale delivery sandbox generation.".into(),
        ));
    }
    let turn = args["turn"]
        .as_i64()
        .and_then(|t| i32::try_from(t).ok())
        .filter(|t| *t > 0)
        .ok_or_else(|| AppError::Invalid("Invalid coding turn.".into()))?;
    let session = args["nativeSessionId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 128);
    let exit = args["exitCode"]
        .as_i64()
        .and_then(|c| i32::try_from(c).ok());
    let cancelled = args["cancelled"].as_bool().unwrap_or(false);
    let output = args["outputBytes"].as_i64().filter(|b| *b >= 0);
    let prior = sqlx::query("SELECT harness,native_session_id FROM team_coding_attempts WHERE thread_id=$1 AND attempt_id=$2 FOR UPDATE")
        .bind(binding.thread).bind(attempt).fetch_optional(&mut **tx).await?;
    if let Some(prior) = &prior {
        let known: Option<String> = prior.get("native_session_id");
        if prior.get::<String, _>("harness") != harness
            || known.as_deref().is_some_and(|k| Some(k) != session)
        {
            return Err(AppError::Conflict(
                "Coding attempt identity changed.".into(),
            ));
        }
    }
    // Delayed observations cannot renew an older turn or resurrect a finished one.
    // Still record their operation identity below, even when this update is ignored.
    // `updated_at` moves with every report; `progressed_at` only when the turn, state,
    // generation or output size changed. A report without a size counts as progress;
    // today that is every Cursor report and any report from an older agent.
    let applied = sqlx::query(&format!("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,native_session_id,turn,state,generation,exit_code,cancelled,member_id,output_bytes) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(thread_id,attempt_id) DO UPDATE SET native_session_id=COALESCE(team_coding_attempts.native_session_id,excluded.native_session_id),turn=excluded.turn,state=excluded.state,generation=excluded.generation,exit_code=excluded.exit_code,cancelled=excluded.cancelled,output_bytes=excluded.output_bytes,updated_at=now(),progressed_at=CASE WHEN excluded.output_bytes IS NULL OR (excluded.turn,excluded.state,excluded.generation,excluded.output_bytes) IS DISTINCT FROM (team_coding_attempts.turn,team_coding_attempts.state,team_coding_attempts.generation,team_coding_attempts.output_bytes) THEN now() ELSE team_coding_attempts.progressed_at END WHERE excluded.turn>=team_coding_attempts.turn AND NOT (excluded.turn=team_coding_attempts.turn AND team_coding_attempts.state IN ('idle','failed','cancelled','interrupted') AND excluded.state IN {})", super::recovery::WRITING))
        .bind(binding.thread).bind(attempt).bind(harness).bind(session).bind(turn).bind(state)
        .bind(binding.generation).bind(exit).bind(cancelled).bind(binding.actor).bind(output).execute(&mut **tx).await?;
    // The turn record follows the attempt row: a report it ignored opens no turn.
    if applied.rows_affected() == 1 {
        let report = super::coding_turns::Report {
            thread: binding.thread,
            attempt,
            turn,
            generation: binding.generation,
            harness,
            state,
        };
        super::coding_turns::record(tx, &report).await?;
    }
    if let Some(op) = args["operationId"].as_str() {
        crate::integrations::operations::validate_operation(op)?;
        let named: Option<String> = sqlx::query_scalar("INSERT INTO team_coding_operations(thread_id,operation_id,attempt_id) VALUES($1,$2,$3) ON CONFLICT(thread_id,operation_id) DO UPDATE SET operation_id=excluded.operation_id RETURNING attempt_id")
            .bind(binding.thread).bind(op).bind(attempt).fetch_optional(&mut **tx).await?;
        if named.as_deref() != Some(attempt) {
            return Err(AppError::Conflict(
                "Operation already names another coding attempt.".into(),
            ));
        }
    }
    Ok(())
}

/// Observe quiescence outside the sandbox: after a suspension request, the minion's
/// turn should finish before its owner stops compute, but a stop waits for it at most
/// `stop_grace::GRACE_MINUTES` (`stop_grace::step`): then the turn is cut off.
pub async fn reconcile_one(state: &AppState) -> AppResult<bool> {
    let row = sqlx::query("SELECT e.thread_id,e.generation,EXTRACT(EPOCH FROM now()-COALESCE(e.stop_requested_at,now()))::bigint AS asked_seconds,w.conversation_id,w.actor_id,w.grant_id,w.state FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE e.phase='suspend_requested' AND e.updated_at<now()-interval '2 seconds' ORDER BY e.updated_at LIMIT 1")
        .fetch_optional(&state.pool).await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let thread: Uuid = row.get("thread_id");
    let generation: i64 = row.get("generation");
    let asked: i64 = row.get("asked_seconds");
    let observed = quiescence(state, &row).await;
    // `None` in `Ok`: the owner's access lapsed, which blocks the work.
    let lapsed = matches!(observed, Ok(None));
    let quiet = match &observed {
        Ok(quiet) => Some(quiet.unwrap_or("blocked")),
        Err(_) => None,
    };
    // A stop waits for the turn to finish, but not for a hung one. The signs are read
    // only for a turn that could be hung; a read that fails leaves the turn waited for.
    let work: String = row.get("state");
    let hung = match quiet {
        Some(quiet) if super::stall::hung(quiet, &work, true) => {
            let silent = super::stall::silent(state, thread, row.get("conversation_id"))
                .await
                .unwrap_or(false);
            super::stall::hung(quiet, &work, silent)
        }
        _ => false,
    };
    let step = super::stop_grace::step(quiet, hung, asked);
    if step == super::stop_grace::Step::Wait {
        // Behind the others, so one thread that cannot be observed stalls none. An ask an
        // older Studio recorded starts its grace period now.
        sqlx::query("UPDATE team_delivery_environments SET stop_requested_at=COALESCE(stop_requested_at,now()),updated_at=now() WHERE thread_id=$1 AND generation=$2 AND phase='suspend_requested'")
            .bind(thread).bind(generation).execute(&state.pool).await?;
        return observed.map(|_| true);
    }
    let cut_off = step == super::stop_grace::Step::CutOff;
    if cut_off {
        tracing::warn!(%thread, generation, work, asked_seconds = asked, hung, readable = quiet.is_some(),
            "a stop cut off its thread's unfinished turn");
    }
    let mut tx = state.pool.begin().await?;
    let quiesced = super::stop_grace::quiesce(
        &mut tx,
        thread,
        generation,
        quiet.unwrap_or("running"),
        cut_off.then_some(super::stop_grace::CUT_OFF),
    )
    .await?;
    if quiesced && lapsed && work == "running" {
        super::record_owner_lapse(&mut tx, thread).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The thread's observed lifecycle, or `None` when its owner's access lapsed
/// (`team_work::owner_scope`). The work is blocked, and nothing is left to wait for.
async fn quiescence(
    state: &AppState,
    row: &sqlx::postgres::PgRow,
) -> AppResult<Option<&'static str>> {
    let Some(scoped) = super::owner_scope(state, row.get("grant_id"), row.get("thread_id")).await?
    else {
        return Ok(None);
    };
    let history =
        conversations::history_as(&scoped, row.get("actor_id"), row.get("conversation_id")).await?;
    let delivered: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND state='delivered'",
    )
    .bind(row.get::<Uuid, _>("thread_id"))
    .fetch_one(&state.pool)
    .await?;
    Ok(Some(
        thread_lifecycle(
            state,
            row.get("conversation_id"),
            &history,
            usize::try_from(delivered).unwrap_or(usize::MAX),
        )
        .await?,
    ))
}

/// Operation ID prefix of a suspension Studio asked for: for an idle thread
/// (`idle_one`) or a woken generation that runs no turn (`ready`).
const BACKSTOP: &str = "backstop:";
/// The draft checkpoint thread environment `e` (with its work `w`) holds: the one
/// this generation last observed. A generation that observed none, or observed no
/// draft file, edited no draft (every draft save reports one), so its draft is the
/// one its thread last stopped with, as after a member's wake, which runs no turn.
/// NULL when there is neither.
pub(super) const RECORDED_CHECKPOINT: &str = "COALESCE(CASE WHEN (w.workspace_observation->>'generation')::bigint=e.generation THEN w.workspace_observation->>'draftCheckpoint' END,(SELECT s.draft_checkpoint FROM team_delivery_suspensions s WHERE s.thread_id=e.thread_id AND s.generation<e.generation AND s.stopped_at IS NOT NULL ORDER BY s.generation DESC LIMIT 1))";

/// A preview used within this defers its thread's suspension. An open preview tab
/// renews its lease every 20 seconds, and each renewal is a use, so this holds the
/// sandbox while a tab has the preview open and lets it go soon after the tab closes.
const USE_WINDOW: &str = "2 minutes";
/// The longest preview use defers a thread's suspension, from when the deferral (or a
/// hold the backstop started) began: one preview session's lifetime.
const HOLD_CEILING: &str = "60 minutes";
/// How long the backstop waits for a thread still observed as running: its turn may run
/// a long build or test with no code change, and a hung one is the stall check's.
const RUNNING_BACKSTOP: &str = "70 minutes";
/// How long the backstop waits for a thread that waits for a person's answer.
const WAITING_BACKSTOP: &str = "3 minutes";
/// How long the backstop waits for a thread whose work ended, or whose session sits
/// ready for a message.
const ENDED_BACKSTOP: &str = "2 minutes";
/// A suspension asked for thread environment `e`'s generation. Only an `active`
/// environment's ask is still deferred; promotion changes the phase.
const ASKED: &str = "SELECT 1 FROM team_delivery_suspensions s WHERE s.thread_id=e.thread_id AND s.generation=e.generation";
/// Thread environment `e`'s preview use still defers its suspension: used within
/// `USE_WINDOW`, and the deferral under `HOLD_CEILING`. So does a review's check that waits or
/// runs, for 35 minutes from when it was queued or claimed, or from the sandbox's start if that
/// is later: its wake may have waited longer than that for a place, and without this the
/// sandbox would be stopped again before it took the check.
fn in_use() -> String {
    format!(
        "((COALESCE(e.last_preview_at>now()-interval '{USE_WINDOW}',false) AND (e.preview_hold_started_at IS NULL OR e.preview_hold_started_at>now()-interval '{HOLD_CEILING}')) OR EXISTS(SELECT 1 FROM verdict_refresh_jobs j JOIN source_submissions s ON s.id=j.submission_id WHERE s.thread_id=e.thread_id AND s.state='pending' AND j.failure IS NULL AND GREATEST(j.updated_at,e.updated_at)>now()-interval '35 minutes'))"
    )
}
/// Thread environment `e` holds an asked suspension for a member's preview use.
pub(super) fn preview_held() -> String {
    format!("(e.phase='active' AND EXISTS({ASKED}) AND {})", in_use())
}
/// How long the backstop waits for a running thread, and how long coding counts as
/// still writing (`writing`). A SQL interval.
fn backstop_period() -> String {
    format!("interval '{RUNNING_BACKSTOP}'")
}
/// Environment `e`'s thread is parked: its work `w` waits for a person's answer
/// (`waiting`) or is over (`ready`, `completed`, `failed`, `blocked`), and no delivery is
/// queued. Nothing runs in it until a person acts.
fn parked() -> &'static str {
    "(w.state IN ('waiting','ready','completed','failed','blocked') AND NOT EXISTS(SELECT 1 FROM team_deliveries d WHERE d.thread_id=e.thread_id AND d.state='queued'))"
}
/// How long the backstop waits for environment `e`'s thread: minutes for a `parked` one
/// (longer while it waits for an answer), else `backstop_period`. A SQL interval.
fn parked_period() -> String {
    format!(
        "(CASE WHEN NOT {parked} THEN {long} WHEN w.state='waiting' THEN interval '{WAITING_BACKSTOP}' ELSE interval '{ENDED_BACKSTOP}' END)",
        parked = parked(),
        long = backstop_period()
    )
}
/// When environment `e`'s generation last changed its checkpointed code. This protects
/// recent saved work independently of the supervisor's coding observations. An
/// unchanged re-commit confirms the code; it does not change it (`progressed_at`).
const CODE_CHANGED_AT: &str = "(SELECT max(c.progressed_at) FROM team_code_checkpoints c WHERE c.thread_id=e.thread_id AND c.generation=e.generation)";
/// When a coding turn of environment `e`'s generation last ended. The code it leaves is
/// saved only after that, and the agent still has to read its result. A turn first reported
/// when it was already over did not run in this generation: a woken sandbox reports the
/// attempts it finds on its disk that way, so those hold nothing.
const CODING_ENDED_AT: &str = "(SELECT max(t.ended_at) FROM team_coding_turns t WHERE t.thread_id=e.thread_id AND t.generation=e.generation AND t.ended_at>t.started_at)";
/// Environment `e` (with its work `w`) its backstop may suspend: no code change
/// (`CODE_CHANGED_AT`), end of a coding turn (`CODING_ENDED_AT`), preview use
/// (`last_preview_at`), completion or delivery within its `parked_period`, or a hold that
/// reached `HOLD_CEILING`. A delivery stamps the environment's `updated_at`
/// (`delivered`), as does its activation. A parked thread also waits that long from its
/// work's last change (`w.updated_at`: the question, or the observed end of its turn); a
/// running one does not, as a history read that fails stamps it again on every pass.
fn past_hold() -> String {
    format!(
        "(COALESCE(GREATEST({CODE_CHANGED_AT},{CODING_ENDED_AT})<now()-{period},true) AND (GREATEST({},e.updated_at,CASE WHEN {} THEN w.updated_at END)<now()-{period} OR e.preview_hold_started_at<now()-interval '{HOLD_CEILING}'))",
        super::preview::RETAINED_FROM,
        parked(),
        period = parked_period()
    )
}
/// Current-generation coding that progressed or changed its code within the backstop
/// window. A live process that only keeps reporting with the same output size, or a
/// lost terminal callback, cannot hold a running slot forever. A report without a size
/// (Cursor, or an older agent) counts as progress.
fn writing() -> String {
    format!(
        "EXISTS(SELECT 1 FROM team_coding_attempts c WHERE c.thread_id=e.thread_id AND c.generation=e.generation AND c.state IN {} AND GREATEST(c.progressed_at,{CODE_CHANGED_AT})>now()-{})",
        super::recovery::WRITING,
        backstop_period()
    )
}

/// Eligibility is re-read under the environment lock before recording the idle ask.
fn idle_eligible() -> String {
    format!(
        "e.phase='active' AND e.sandbox_id IS NOT NULL AND e.retire_reason IS NULL AND w.state<>'stopped' AND NOT EXISTS({ASKED}) AND NOT {} AND NOT {} AND {}",
        writing(),
        in_use(),
        past_hold()
    )
}

/// Request a retained stop after the existing quiet/preview interval. A missing
/// draft records no suspension row: the phase carries the pending idle intent,
/// and acknowledgement marks its binding before the owner physically stops it.
/// History quiescence still gates the stop; idle never requests retirement.
pub async fn idle_one(state: &AppState) -> AppResult<bool> {
    // Lock the due rows first, skipping any a delivery holds. The promotion is a
    // statement of its own, so it reads asks as they stand once the rows are held.
    let mut tx = state.pool.begin().await?;
    let due: Vec<Uuid> = sqlx::query_scalar(&format!("SELECT e.thread_id FROM team_delivery_environments e WHERE e.phase='active' AND EXISTS({ASKED}) AND NOT {} FOR UPDATE SKIP LOCKED", in_use()))
        .fetch_all(&mut *tx)
        .await?;
    let promoted = promote(&mut *tx, &due).await? > 0;
    tx.commit().await?;
    sqlx::query(&format!("WITH held AS (SELECT e.thread_id FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE w.state<>'stopped' AND e.phase='active' AND e.retire_reason IS NULL AND e.preview_hold_started_at IS NULL AND e.last_preview_at>now()-interval '{USE_WINDOW}' FOR UPDATE OF e SKIP LOCKED) UPDATE team_delivery_environments e SET preview_hold_started_at=now() FROM held WHERE e.thread_id=held.thread_id"))
        .execute(&state.pool)
        .await?;
    let candidate: Option<(Uuid, i64)> = sqlx::query_as(&format!("SELECT e.thread_id,e.generation FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.sandbox_id=e.sandbox_id AND b.state='active' WHERE {} ORDER BY e.updated_at LIMIT 1", idle_eligible()))
        .fetch_optional(&state.pool).await?;
    let Some((thread, generation)) = candidate else {
        return Ok(promoted);
    };
    let mut tx = state.pool.begin().await?;
    // Skip a concurrent delivery instead of waiting while it calls this runtime.
    // Read the generation, checkpoint and every eligibility predicate anew.
    let candidate = sqlx::query(&format!("SELECT b.id AS binding,{RECORDED_CHECKPOINT} AS checkpoint FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.sandbox_id=e.sandbox_id AND b.state='active' WHERE e.thread_id=$1 AND e.generation=$2 AND {} FOR UPDATE OF e,w SKIP LOCKED", idle_eligible()))
        .bind(thread).bind(generation).fetch_optional(&mut *tx).await?;
    let Some(candidate) = candidate else {
        return Ok(promoted);
    };
    ask_stop(
        &mut tx,
        thread,
        generation,
        candidate.get("binding"),
        candidate.get("checkpoint"),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/internal/team/minions/lifecycle", post(lifecycle))
        .route("/internal/agent-principals/token", post(agent_token))
}

/// The durable principal for the current, non-revoked sandbox generation.
async fn binding_principal(
    state: &AppState,
    binding: Uuid,
) -> AppResult<(system_identity::Principal, i64, Uuid)> {
    let row = sqlx::query("SELECT p.issuer,p.subject,b.generation,p.id AS principal_id FROM team_delivery_bindings b JOIN team_delivery_environments e ON e.thread_id=b.thread_id AND e.generation=b.generation JOIN team_work w ON w.thread_id=b.thread_id JOIN agent_principals p ON p.id=w.agent_principal_id AND p.org_id=w.org_id AND p.project_id=w.project_id WHERE b.id=$1 AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced') AND p.state='active' UNION ALL SELECT p.issuer,p.subject,b.generation,p.id AS principal_id FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id AND w.generation=b.generation JOIN agent_principals p ON p.id=w.agent_principal_id AND p.org_id=w.org_id AND p.project_id=w.project_id WHERE b.id=$1 AND b.state='active' AND w.phase IN ('starting','active') AND p.state='active'")
        .bind(binding).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let principal = system_identity::Principal::new(
        row.get::<String, _>("issuer"),
        row.get::<String, _>("subject"),
    )
    .map_err(|_| AppError::Forbidden)?;
    Ok((principal, row.get("generation"), row.get("principal_id")))
}

/// Bind public session-proof identities to the same principals as callback access tokens.
pub(super) async fn activation_identity(state: &AppState, mut value: Value) -> AppResult<Value> {
    if let Some(binding) = value["bindingId"].as_str() {
        let binding = binding.parse().map_err(|_| AppError::Unauthorized)?;
        ensure_binding_principal(state, binding).await?;
        let (principal, _, _) = binding_principal(state, binding).await?;
        value["agentPrincipal"] = serde_json::to_value(principal).map_err(anyhow::Error::from)?;
        value["systemPrincipal"] =
            serde_json::to_value(agent_access::local_principal()?).map_err(anyhow::Error::from)?;
    }
    Ok(value)
}

/// A caller cannot combine its own token with another sandbox's binding.
pub(crate) async fn authorize_binding(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<(Uuid, system_identity::Principal)> {
    let binding = requested_binding(headers)?.ok_or(AppError::Unauthorized)?;
    let caller = agent_access::principal_auth(state, headers).await?;
    let (principal, generation, principal_id) = binding_principal(state, binding).await?;
    if caller != principal {
        return Err(AppError::Forbidden);
    }
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let issued: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_token_bindings WHERE token_sha256=$1 AND binding_id=$2 AND agent_principal_id=$3 AND generation=$4 AND expires_at>now())")
        .bind(hex::encode(Sha256::digest(token.as_bytes()))).bind(binding).bind(principal_id).bind(generation).fetch_one(&state.pool).await?;
    if !issued {
        return Err(AppError::Forbidden);
    }
    Ok((binding, caller))
}

/// Only the trusted owner can obtain a token for an active sandbox generation.
async fn agent_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> AppResult<(HeaderMap, Json<Value>)> {
    agent_access::owner_auth(&state, &headers).await?;
    let binding = super::id(&input, "bindingId")?;
    ensure_binding_principal(&state, binding).await?;
    let (principal, generation, principal_id) = binding_principal(&state, binding).await?;
    let audience = studio_core::env::var("SYSTEM_SERVICE_AUDIENCE")
        .map_err(|_| AppError::Unavailable("System service audience is not configured.".into()))?;
    let (token, expiry) = crate::auth::identity::ZitadelClient::for_state(&state)?
        .agent_token(&principal, &audience)
        .await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM agent_token_bindings WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let written = sqlx::query("INSERT INTO agent_token_bindings(token_sha256,agent_principal_id,binding_id,generation,expires_at) VALUES($1,$2,$3,$4,to_timestamp($5)) ON CONFLICT(token_sha256,binding_id) DO UPDATE SET expires_at=excluded.expires_at WHERE agent_token_bindings.agent_principal_id=excluded.agent_principal_id AND agent_token_bindings.generation=excluded.generation")
        .bind(hex::encode(Sha256::digest(token.as_bytes()))).bind(principal_id).bind(binding).bind(generation).bind(expiry as f64).execute(&mut *tx).await?.rows_affected();
    if written != 1 {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok((
        headers,
        Json(
            json!({"accessToken":token,"expiresAt":expiry,"principal":principal,
        "bindingId":binding,"generation":generation}),
        ),
    ))
}

/// Reconcile a pre-existing execution into the stable principal registry once.
async fn ensure_binding_principal(state: &AppState, binding: Uuid) -> AppResult<()> {
    let row = sqlx::query("SELECT w.org_id,w.project_id,w.thread_id AS resource,w.agent_principal_id,'delivery' AS kind FROM team_delivery_bindings b JOIN team_delivery_environments e ON e.thread_id=b.thread_id AND e.generation=b.generation JOIN team_work w ON w.thread_id=b.thread_id WHERE b.id=$1 AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced') UNION ALL SELECT w.org_id,w.project_id,w.project_id AS resource,w.agent_principal_id,'discovery' AS kind FROM team_workspace_bindings b JOIN team_workspaces w ON w.project_id=b.project_id AND w.generation=b.generation WHERE b.id=$1 AND b.state='active' AND w.phase IN ('starting','active')")
        .bind(binding).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if row.get::<Option<Uuid>, _>("agent_principal_id").is_some() {
        return Ok(());
    }
    let discovery = row.get::<String, _>("kind") == "discovery";
    let principal = crate::auth::agents::ensure(
        state,
        row.get("org_id"),
        row.get("project_id"),
        row.get("resource"),
        if discovery {
            crate::auth::agents::AgentKind::Discovery
        } else {
            crate::auth::agents::AgentKind::Delivery
        },
    )
    .await?;
    let query = if discovery {
        "UPDATE team_workspaces SET agent_principal_id=$2 WHERE project_id=$1 AND agent_principal_id IS NULL"
    } else {
        "UPDATE team_work SET agent_principal_id=$2 WHERE thread_id=$1 AND agent_principal_id IS NULL"
    };
    sqlx::query(query)
        .bind(row.get::<Uuid, _>("resource"))
        .bind(principal.id)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// An environment route is the lifecycle owner's private ingress for exactly
/// that sandbox: HTTPS, or HTTP to loopback or a cluster-local service.
pub(crate) fn owner_route(route: &str, sandbox_name: &str) -> AppResult<()> {
    let url = url::Url::parse(route).map_err(|_| AppError::Invalid("Invalid route.".into()))?;
    let private = url.host_str().is_some_and(|host| {
        matches!(host, "127.0.0.1" | "localhost") || host.ends_with(".svc.cluster.local")
    });
    if !(url.scheme() == "https" || (url.scheme() == "http" && private))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != format!("/sandboxes/{sandbox_name}/")
    {
        return Err(AppError::Invalid(
            "Environment routes are the lifecycle owner's private ingress.".into(),
        ));
    }
    Ok(())
}

/// Privileged owner operations. Only the host lifecycle owner holds the bearer.
async fn lifecycle(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> AppResult<Json<Value>> {
    agent_access::owner_auth(&state, &headers).await?;
    Ok(Json(lifecycle_action(&state, &input).await?))
}

/// The size and Docker state an activation reports for its sandbox
/// (`"sandbox":{"size":"large","docker":true}`); a size Studio does not know is dropped.
fn placed_shape(input: &Value) -> (Option<&str>, Option<bool>) {
    let sandbox = &input["sandbox"];
    let size = sandbox["size"]
        .as_str()
        .filter(|size| crate::delivery_settings::size_label(size).is_some());
    (size, sandbox["docker"].as_bool())
}

pub(crate) async fn lifecycle_action(state: &AppState, input: &Value) -> AppResult<Value> {
    let action = text(input, "action", 32)?;
    if action == "desired" {
        // The owner says which thread sizes its host may place (Settings > Delivery).
        if let Some(sizes) = input.get("sizes") {
            crate::delivery_settings::record_offer(
                &state.pool,
                sizes,
                input.get("sandboxCapacity"),
            )
            .await?;
        }
        let mut environments = desired(state).await?;
        environments.extend(super::workspace::desired(state).await?);
        return Ok(
            json!({ "environments": environments, "sandboxBudget": super::capacity::budgeted() }),
        );
    }
    if action.starts_with("workspace_") {
        return super::workspace::lifecycle(state, action, input).await;
    }
    if action == "thread_knowledge" {
        // Every owner gets the thread's guidance and an index, whatever `accepts` says: there is
        // no whole-tree copy (decision 23d01bb1, phase 4).
        return super::knowledge_bundle::bundle(state, id(input, "threadId")?).await;
    }
    // The thread's media for /sandbox/media, placed when a generation boots.
    if action == "thread_media" {
        return super::delivery_media::owner_layout(state, id(input, "threadId")?).await;
    }
    if action == "thread_media_part" {
        return super::delivery_media::owner_part(state, id(input, "threadId")?, input).await;
    }
    if action == "machine_wait" {
        return super::machine_wait::record(state, input).await;
    }
    if action == "thread_code_checkpoint" {
        return super::code_checkpoint::owner_part(state, input).await;
    }
    let thread = id(input, "threadId")?;
    let generation = input["generation"]
        .as_i64()
        .or_else(|| (action == "retired").then_some(1))
        .filter(|g| *g > 0)
        .ok_or_else(|| AppError::Invalid("Provide the provider generation.".into()))?;
    let mut tx = state.pool.begin().await?;
    // A lost environment's updated_at is when the loss was accepted (nothing else
    // touches it until the next activation); a suspended one stopped at its suspension.
    let env = sqlx::query("SELECT e.phase,e.generation,e.sandbox_id,e.wake_requested_at IS NOT NULL AS wake_requested,e.lost_reason,CASE WHEN e.phase='lost' THEN e.updated_at ELSE COALESCE((SELECT max(s.stopped_at) FROM team_delivery_suspensions s WHERE s.thread_id=e.thread_id AND s.generation=e.generation),e.updated_at) END AS lost_at,w.conversation_id,w.org_id,w.project_id,w.actor_id,w.grant_id,w.workspace_id,w.progress,w.state AS work_state,p.delivery_variable_environment,p.archived_at IS NOT NULL AS archived FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE e.thread_id=$1 FOR UPDATE OF e")
        .bind(thread).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    // An archived project's thread only stops (`delivery_archive`).
    if env.get::<bool, _>("archived") && matches!(action, "activate" | "rotate_proof" | "ready") {
        return Err(AppError::NotFound);
    }
    let phase: String = env.get("phase");
    let current: i64 = env.get("generation");
    let prior_sandbox: Option<String> = env.get("sandbox_id");
    let result = match action {
        "proof_rotation_status" => {
            super::proof_rotation::Rotation::status(&mut tx, false, thread, current, input).await?
        }
        "providers_refreshed" => {
            let revision = input["providerRevision"]
                .as_i64()
                .ok_or(AppError::Forbidden)?;
            sqlx::query("UPDATE team_delivery_environments SET applied_provider_revision=$3 WHERE thread_id=$1 AND generation=$2 AND provider_revision=$3")
                .bind(thread).bind(generation).bind(revision).execute(&mut *tx).await?;
            json!({"updated":true})
        }
        "activate" | "rotate_proof" => {
            let sandbox = text(input, "sandboxId", 256)?;
            let name = text(input, "sandboxName", 256)?;
            let route = text(input, "routeUrl", 256)?;
            owner_route(route, name)?;
            let rotation = if action == "rotate_proof" {
                Some(
                    super::proof_rotation::Rotation::check(
                        &mut tx, false, thread, current, &phase, input,
                    )
                    .await?,
                )
            } else {
                None
            };
            let replay = sqlx::query_scalar::<_, Uuid>("SELECT id FROM team_delivery_bindings WHERE thread_id=$1 AND generation=$2 AND sandbox_id=$3 AND route_url=$4 AND state='active'")
                .bind(thread).bind(generation).bind(sandbox).bind(route).fetch_optional(&mut *tx).await?;
            let binding = if let Some(binding) = replay.filter(|_| {
                current == generation && matches!(phase.as_str(), "starting" | "active")
            }) {
                binding
            } else {
                // One owner wins each generation: it must advance from the recorded
                // one, from a phase that wants a new generation (ADR 0010).
                if generation <= current
                    || (rotation.is_none()
                        && !matches!(phase.as_str(), "requested" | "suspended" | "lost"))
                {
                    return Err(AppError::Conflict(
                        "Stale or concurrent thread environment owner.".into(),
                    ));
                }
                // A lost environment, or a wake that found its sandbox gone, continues
                // in another generation; the continuation says what survived.
                let replacing = phase == "lost"
                    || (phase == "suspended"
                        && prior_sandbox
                            .as_deref()
                            .is_some_and(|prior| prior != sandbox));
                // The work row before any delivery, as `team.retry` and `team.stop` take
                // it: a retry requeuing continuations or a stop has then committed or
                // waits, so the supersede below skips only a dispatch's lock, and a
                // stopped thread never gets another generation.
                let work_state: String =
                    sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
                        .bind(thread)
                        .fetch_one(&mut *tx)
                        .await?;
                if work_state == "stopped" {
                    return Err(AppError::Conflict(
                        "A stopped thread does not start again.".into(),
                    ));
                }
                // A completed thread wakes only to serve its previews again: never in
                // another sandbox, which would continue its work as a new delivery.
                if replacing && work_state == "completed" {
                    // The offer itself says that its own sandbox is gone, so the wake ends
                    // (`want`) instead of asking for that sandbox forever.
                    if phase == "suspended" {
                        sqlx::query("UPDATE team_delivery_environments SET lost_reason=$2 WHERE thread_id=$1")
                            .bind(thread)
                            .bind(super::preview::SANDBOX_GONE)
                            .execute(&mut *tx)
                            .await?;
                        tx.commit().await?;
                    }
                    return Err(AppError::Conflict(
                        "A completed thread restarts only in its own sandbox.".into(),
                    ));
                }
                let binding = rotation.as_ref().map_or_else(Uuid::new_v4, |r| r.binding);
                let reason = rotation
                    .as_ref()
                    .map_or("superseded", |r| r.reason.as_str());
                sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason=$2 WHERE thread_id=$1 AND state='active'")
                    .bind(thread).bind(reason).execute(&mut *tx).await?;
                let variable_environment: String = env.get("delivery_variable_environment");
                let variables = crate::variables::delivery_snapshot(
                    &mut tx,
                    env.get("project_id"),
                    &variable_environment,
                )
                .await?;
                // The size and Docker state the owner placed this sandbox with; an older
                // owner reports neither (Settings > Delivery).
                let (size, docker) = placed_shape(input);
                sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,variables_snapshot,sandbox_size,sandbox_docker) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)")
                    .bind(binding).bind(thread).bind(generation).bind(sandbox).bind(name).bind(route).bind(variables).bind(size).bind(docker).execute(&mut *tx).await?;
                // A new generation boots with the organization's current execution grant,
                // and its agent accepts only conversations stamped with that grant's
                // revision. Stamp the thread's conversation to match, or an Agent update
                // that restarts the thread leaves every delivery refused.
                let execution =
                    crate::integrations::clients::organization_execution(env.get("org_id"))?;
                sqlx::query("UPDATE agent_conversations SET application_revision=$2,runtime_url=$3 WHERE id=$1")
                    .bind(env.get::<Uuid, _>("conversation_id"))
                    .bind(&execution.revision)
                    .bind(&execution.runtime_url)
                    .execute(&mut *tx)
                    .await?;
                // Deliveries wait until the owner confirms this generation's process is serving.
                // A new generation's sandbox has not had its providers refreshed: the revision the
                // last one applied does not count, or a checkout of a recorded repository would
                // clone before Our Git is admitted (`team.source.checkout` answers `pending`).
                sqlx::query("UPDATE team_delivery_environments SET phase='starting',generation=$2,lost_reason=NULLIF(lost_reason,$6),applied_provider_revision=0,sandbox_id=$3,sandbox_name=$4,route_url=$5,wake_requested_at=NULL,preview_hold_started_at=NULL,stop_requested_at=NULL,machine_wait_at=NULL,machine_wait_kind=NULL,updated_at=now() WHERE thread_id=$1")
                    .bind(thread).bind(generation).bind(sandbox).bind(name).bind(route).bind(super::preview::SANDBOX_GONE).execute(&mut *tx).await?;
                if rotation.is_some() {
                    // The operator ended these processes deliberately. Keep their
                    // history, but do not leave coding work marked as still running.
                    sqlx::query(&format!("UPDATE team_coding_attempts SET state='interrupted',updated_at=now() WHERE thread_id=$1 AND generation<$2 AND state IN {}", super::recovery::WRITING))
                        .bind(thread).bind(generation).execute(&mut *tx).await?;
                    super::coding_turns::interrupt(
                        &mut *tx,
                        thread,
                        super::coding_turns::Ended::Before(generation),
                    )
                    .await?;
                }
                if replacing {
                    // Failed work keeps its sandbox for `team.retry`, but only a retry
                    // runs it again: its continuation waits for one. So does blocked
                    // work, unless a spent retry budget is all that blocks it.
                    replacement_continuation(
                        &mut tx,
                        thread,
                        &env,
                        current,
                        generation,
                        input,
                        &work_state,
                    )
                    .await?;
                }
                binding
            };
            super::start_image::record(
                &mut tx,
                &super::start_image::Activated {
                    org: env.get("org_id"),
                    project: env.get("project_id"),
                    thread,
                    sandbox,
                    generation,
                },
                input.get("startImage"),
            )
            .await?;
            let mut activation = json!({"bindingId":binding,"key":binding_key(&service_secret()?, binding)?,
                "threadId":thread,"workspaceId":env.get::<Uuid,_>("workspace_id"),
                "conversationId":env.get::<Uuid,_>("conversation_id"),"generation":generation});
            // Old owners retain their private migration source; raw sign-ins no
            // longer cross the activation boundary.
            let revision:Option<i64>=sqlx::query_scalar("SELECT revision FROM provider_connections WHERE owner_user_id=$1 AND legacy_kind='codex' AND state<>'revoked' ORDER BY created_at LIMIT 1")
                .bind(env.get::<Uuid,_>("actor_id")).fetch_optional(&mut *tx).await?;
            let variables: Option<Value> = sqlx::query_scalar(
                "SELECT variables_snapshot FROM team_delivery_bindings WHERE id=$1",
            )
            .bind(binding)
            .fetch_one(&mut *tx)
            .await?;
            activation["projectVariables"] = variables.unwrap_or_else(
                || json!({"schemaVersion":1,"environment":"","values":{},"revisions":{}}),
            );
            activation["codexRevision"] = json!(revision.unwrap_or(0));
            activation["codexAuth"] = Value::Null;
            let actor = env.get::<Uuid, _>("actor_id");
            activation["codeCheckpoint"] =
                super::code_checkpoint::for_sandbox(&mut tx, thread, sandbox).await?;
            let mut restore = if activation["codeCheckpoint"].is_object() {
                crate::source::restore_sources(
                    &mut tx,
                    thread,
                    env.get("project_id"),
                    env.get("org_id"),
                    actor,
                )
                .await?
            } else {
                json!([])
            };
            if let (Some(entries), Some(saved)) = (
                restore.as_array_mut(),
                activation["codeCheckpoint"]["repositories"].as_array(),
            ) {
                entries.retain(|entry| {
                    entry["directory"].as_str().is_some_and(|directory| {
                        let path = format!("repos/{directory}");
                        saved.iter().any(|repository| repository["dir"] == path)
                    })
                });
            }
            if let Some(receipt) = activation["codeCheckpoint"].as_object_mut() {
                receipt.remove("repositories");
            }
            activation["restoreRepositories"] = restore;
            activation["gitAuthor"] = crate::source::git_author(&mut tx, actor).await?;
            // The owner publishes it with the boot, so the first coding call sees it.
            activation["hostedCoding"] = json!(crate::provider_models::hosted_coding());
            activation["codexAccountId"] = json!(
                crate::providers::selected_codex_account(
                    &state.pool,
                    env.get("org_id"),
                    Some(env.get("actor_id")),
                )
                .await?
            );
            activation["previews"] =
                super::preview::restore(&mut tx, env.get("org_id"), thread, generation).await?;
            // The runtime declares restored previews outside any turn, and may ask to
            // suspend there. Studio admits those calls on this generation's binding key
            // without the harness session, which a suspension ends, so the binding names it.
            activation["session"] = json!({"organizationId":env.get::<Uuid,_>("org_id"),
                "actorId":env.get::<Uuid,_>("actor_id"),"externalGrantId":env.get::<Uuid,_>("grant_id"),
                "sessionId":binding});
            activation
        }
        "ready" => {
            if current != generation || !matches!(phase.as_str(), "starting" | "active") {
                return Err(AppError::Conflict(
                    "Only the current starting generation can become ready.".into(),
                ));
            }
            sqlx::query("UPDATE team_delivery_environments SET phase='active',updated_at=now() WHERE thread_id=$1")
                .bind(thread).execute(&mut *tx).await?;
            if phase == "starting" {
                // A generation with no message waiting, such as one a member's preview
                // woke, runs no turn, so its runtime never asks to suspend: Studio asks for
                // it, with the draft its thread holds, and the preview defers that ask like
                // a runtime's. A message it is woken for, or one admitted later, runs a
                // turn instead and withdraws the ask (`delivered`).
                sqlx::query(&format!("WITH asked AS (INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) SELECT e.thread_id,e.generation,b.id,$2,{RECORDED_CHECKPOINT} FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.state='active' WHERE e.thread_id=$1 AND {RECORDED_CHECKPOINT} IS NOT NULL AND NOT EXISTS(SELECT 1 FROM team_deliveries d WHERE d.thread_id=e.thread_id AND d.state='queued') ON CONFLICT DO NOTHING RETURNING thread_id) UPDATE team_delivery_environments SET preview_hold_started_at=now() WHERE thread_id IN (SELECT thread_id FROM asked)"))
                    .bind(thread).bind(format!("{BACKSTOP}{generation}")).execute(&mut *tx).await?;
            }
            if let Some(preparation) = input.get("dependencyPreparation") {
                super::start_image::record_preparation(
                    &mut tx,
                    env.get("org_id"),
                    thread,
                    generation,
                    prior_sandbox.as_deref().unwrap_or_default(),
                    preparation,
                )
                .await?;
            }
            json!({"ready":true,"threadId":thread,"generation":generation})
        }
        "acknowledge" => {
            if current != generation || phase != "quiesced" {
                return Err(AppError::Conflict(
                    "Suspension is not quiesced for this generation.".into(),
                ));
            }
            sqlx::query("SELECT 1 FROM team_delivery_bindings WHERE thread_id=$1 AND generation=$2 FOR UPDATE")
                .bind(thread).bind(generation).execute(&mut *tx).await?;
            let writing: bool = sqlx::query_scalar(&format!(
                "SELECT {} FROM team_delivery_environments e WHERE e.thread_id=$1",
                writing()
            ))
            .bind(thread)
            .fetch_one(&mut *tx)
            .await?;
            // A stop past its grace period does not wait for coding either: the turn is
            // cut off (`stop_grace`), and the stopped sandbox keeps its files.
            let overdue: bool = sqlx::query_scalar(&format!(
                "SELECT {} FROM team_delivery_environments e WHERE e.thread_id=$1",
                super::stop_grace::overdue()
            ))
            .bind(thread)
            .fetch_one(&mut *tx)
            .await?;
            if writing && !overdue && !env.get::<bool, _>("archived") {
                return Err(AppError::Conflict(
                    "Coding may still be writing in this generation.".into(),
                ));
            }
            let receipt = sqlx::query("UPDATE team_delivery_suspensions SET acknowledged_at=now() WHERE thread_id=$1 AND generation=$2")
                .bind(thread).bind(generation).execute(&mut *tx).await?;
            let idle_disk = receipt.rows_affected() == 0 && !env.get::<bool, _>("archived");
            let reason = if idle_disk {
                "idle_disk_suspension"
            } else {
                "suspension_acknowledged"
            };
            let revoked = sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason=$3 WHERE thread_id=$1 AND generation=$2 AND sandbox_id=$4 AND state='active'")
                .bind(thread).bind(generation).bind(reason).bind(&prior_sandbox)
                .execute(&mut *tx).await?;
            if idle_disk && revoked.rows_affected() != 1 {
                return Err(AppError::Conflict(
                    "No active binding authorized this idle stop.".into(),
                ));
            }
            sqlx::query("UPDATE team_delivery_environments SET phase='suspending',updated_at=now() WHERE thread_id=$1")
                .bind(thread).execute(&mut *tx).await?;
            json!({"acknowledged":true,"threadId":thread,"generation":generation})
        }
        "stopped" => {
            let sandbox = text(input, "sandboxId", 256)?;
            if current != generation
                || phase != "suspending"
                || env.get::<Option<String>, _>("sandbox_id").as_deref() != Some(sandbox)
            {
                return Err(AppError::Conflict(
                    "Only an acknowledged generation can be recorded as stopped.".into(),
                ));
            }
            // No-checkpoint idle stops name the exact binding authorized at ack,
            // not the work's mutable failed/completed status.
            let checkpoint: Option<String> = sqlx::query_scalar("UPDATE team_delivery_suspensions SET stopped_at=now() WHERE thread_id=$1 AND generation=$2 RETURNING draft_checkpoint")
                .bind(thread).bind(generation).fetch_optional(&mut *tx).await?;
            let idle_disk: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_delivery_bindings WHERE thread_id=$1 AND generation=$2 AND sandbox_id=$3 AND state='revoked' AND revoke_reason='idle_disk_suspension')")
                .bind(thread).bind(generation).bind(sandbox).fetch_one(&mut *tx).await?;
            if checkpoint.is_none() && !env.get::<bool, _>("archived") && !idle_disk {
                return Err(AppError::Conflict(
                    "No suspension was requested for this generation.".into(),
                ));
            }
            // Only the physical-stop receipt ends unresolved coding history. Lease
            // expiration alone is permission to stop, not evidence that it stopped.
            sqlx::query(&format!("UPDATE team_coding_attempts SET state='interrupted',updated_at=now() WHERE thread_id=$1 AND generation=$2 AND state IN {}", super::recovery::WRITING))
                .bind(thread).bind(generation).execute(&mut *tx).await?;
            super::coding_turns::interrupt(
                &mut *tx,
                thread,
                super::coding_turns::Ended::Generation(generation),
            )
            .await?;
            sqlx::query("UPDATE team_delivery_environments SET phase='suspended',updated_at=now() WHERE thread_id=$1")
                .bind(thread).execute(&mut *tx).await?;
            // The owner, not the stopped workload, records the final provider phase.
            sqlx::query("UPDATE team_work SET workspace_observation=jsonb_set(jsonb_set(workspace_observation,'{phase}','\"suspended\"'),'{draftCheckpoint}',COALESCE(to_jsonb($2::text),workspace_observation->'draftCheckpoint','null'))||jsonb_build_object('observedAt',now()),updated_at=now() WHERE thread_id=$1 AND workspace_observation->>'sandboxId'=$3 AND (workspace_observation->>'generation')::bigint=$4")
                .bind(thread).bind(&checkpoint).bind(sandbox).bind(generation).execute(&mut *tx).await?;
            json!({"suspended":true,"threadId":thread,"generation":generation,"draftCheckpoint":checkpoint})
        }
        "retired" => {
            // The owner deleted a finished thread's environment.
            let sandbox = input["sandboxId"].as_str();
            if env.get::<Option<String>, _>("sandbox_id").as_deref() != sandbox {
                return Err(AppError::Conflict(
                    "Thread sandbox identity differs.".into(),
                ));
            }
            sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason='retired' WHERE thread_id=$1 AND state='active'")
                .bind(thread).execute(&mut *tx).await?;
            sqlx::query("UPDATE team_delivery_environments SET phase='retired',route_url=NULL,wake_requested_at=NULL,updated_at=now() WHERE thread_id=$1")
                .bind(thread).execute(&mut *tx).await?;
            // A check queued while the sandbox was there, whose wake found it gone, says so.
            super::verdict_refresh::end_waiting(&mut tx, &[thread]).await?;
            json!({"retired":true,"threadId":thread})
        }
        "lost" => {
            // The owner observed that an environment System wants serving cannot
            // serve. Revoke its key; the desired state then asks for the next
            // generation, in the same sandbox if it still exists (ADR 0010).
            let reason = text(input, "reason", 200)?;
            let serving = matches!(phase.as_str(), "starting" | "active" | "suspend_requested");
            let waking = phase == "suspended" && env.get::<bool, _>("wake_requested");
            // The owner stopped trying to bring back an environment already lost (a move or
            // start that keeps failing): the loss stands, now with why it stays lost, and a
            // pending retry is spent, so the person's next retry or message is a new ask.
            if current == generation && phase == "lost" && stopped_restarting(reason).is_some() {
                sqlx::query("UPDATE team_delivery_environments SET lost_reason=$2,wake_requested_at=NULL WHERE thread_id=$1")
                    .bind(thread).bind(reason).execute(&mut *tx).await?;
                tx.commit().await?;
                return Ok(
                    json!({"lost":true,"parked":true,"threadId":thread,"generation":generation}),
                );
            }
            if current != generation || !(serving || waking) {
                return Err(AppError::Conflict(
                    "Only an environment System wants serving can be recorded lost.".into(),
                ));
            }
            // Studio asked it to stop: a sandbox that stopped serving meanwhile is not
            // restarted. The stop goes on (`stop_grace`): the owner stops it, keeping its
            // disk, and it stays stopped until a message wakes it.
            if phase == "suspend_requested" {
                tracing::warn!(%thread, generation, reason, "a delivery sandbox asked to stop stopped serving; it stays stopped");
                super::stop_grace::quiesce(
                    &mut tx,
                    thread,
                    generation,
                    "running",
                    Some(super::stop_grace::ENDED_BY_LOSS),
                )
                .await?;
                tx.commit().await?;
                return Ok(
                    json!({"lost":false,"stopping":true,"threadId":thread,"generation":generation}),
                );
            }
            // A planned move to Docker ends the generation with its own reason, so it
            // is never counted or shown as a loss (`recovery::MOVED_TO_DOCKER`).
            let ended = if super::recovery::moves_to_docker(input)? {
                super::recovery::MOVED_TO_DOCKER
            } else {
                "provider_lost"
            };
            sqlx::query("UPDATE team_delivery_bindings SET state='revoked',revoked_at=now(),revoke_reason=$2 WHERE thread_id=$1 AND state='active'")
                .bind(thread).bind(ended).execute(&mut *tx).await?;
            // A move keeps the command that asked for Docker in its reason, so the thread
            // can say what triggered it after the old sandbox and its logs are gone.
            let reason = if ended == super::recovery::MOVED_TO_DOCKER {
                super::recovery::with_trigger(reason, input)
            } else {
                reason.to_owned()
            };
            sqlx::query("UPDATE team_delivery_environments SET phase='lost',lost_reason=$2,wake_requested_at=NULL,updated_at=now() WHERE thread_id=$1")
                .bind(thread).bind(&reason).execute(&mut *tx).await?;
            // A sandbox that ran out of memory moves up one size; the thread says so.
            if let Some(step_up) = input.get("stepUp") {
                super::sandbox_writes::record_step_up(&mut tx, &env, thread, generation, step_up)
                    .await?;
            }
            json!({"lost":true,"threadId":thread,"generation":generation,
                "moved":ended == super::recovery::MOVED_TO_DOCKER})
        }
        _ => return Err(AppError::Invalid("Unknown lifecycle action.".into())),
    };
    tx.commit().await?;
    if phase == "starting" {
        match action {
            "ready" => crate::platform_telemetry::sandbox(true),
            "lost" if result["moved"] != true => crate::platform_telemetry::sandbox(false),
            _ => {}
        }
    }
    if matches!(action, "activate" | "rotate_proof") {
        for source in result["restoreRepositories"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let source = &source["repository"];
            if source["provider"] == "our_git" {
                let repository = id(source, "repositoryId")?;
                crate::source::ensure_our_git_profile(
                    state,
                    env.get("org_id"),
                    env.get("project_id"),
                    repository,
                )
                .await?;
            }
        }
    }
    activation_identity(state, result).await
}

/// Replacement generations start with a bounded continuation: the durable thread
/// history and bound baseline remain in System, and the new generation is told
/// explicitly what became of its files (`recovery::Files`, from the owner's activation
/// `input`): kept, copied, gone unless they were checkpointed, or not known. It is also
/// told the measured capture window it recovers under. A continuation names the
/// recovery it reports (`recovery_generation`); no other delivery has one.
///
/// One continuation is pending at a time, though one a dispatch is already
/// sending can sit beside it. Earlier unsent ones describe environments since
/// lost, so they are withdrawn (`superseded`) and this one, like the thread's
/// progress, reports their recoveries too (`recovery::folded`). The caller holds
/// the thread's `team_work` row lock.
///
/// Failed work's continuation is recorded `exhausted`, so it and the deliveries
/// before it wait for a person's `team.retry` (`RETRYABLE`), and the work's state and
/// progress stay as the failure left them. Blocked work stays as its block left it
/// too, unless a spent retry budget is all that blocks it, which the new sandbox lifts:
/// its continuation waits behind a delivery still blocked, is itself blocked in place
/// of a blocked one this withdraws, and is not recorded when no retry can continue the
/// work (an ended connection, the session ceiling, a stall handed to a person).
async fn replacement_continuation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
    env: &sqlx::postgres::PgRow,
    lost_generation: i64,
    generation: i64,
    input: &Value,
    work_state: &str,
) -> AppResult<()> {
    let sandbox = text(input, "sandboxId", 256)?;
    let held = super::ended(work_state);
    let progress: String = env.get("progress");
    // Questions the lost generation asked stay answerable; restate the open ones.
    let open: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id,question FROM team_questions WHERE thread_id=$1 AND answer IS NULL ORDER BY id",
    )
    .bind(thread)
    .fetch_all(&mut **tx)
    .await?;
    let questions = if open.is_empty() {
        "none".to_owned()
    } else {
        open.iter()
            .map(|(id, q)| format!("[{id}] {q}"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let lost_sandbox = env
        .get::<Option<String>, _>("sandbox_id")
        .unwrap_or_default();
    // The same sandbox means it still existed and restarted in place.
    let restarted = lost_sandbox == sandbox;
    let checkpoint = super::code_checkpoint::for_sandbox(tx, thread, sandbox).await?;
    let lost_reason = env.get::<Option<String>, _>("lost_reason");
    super::recovery::record(
        tx,
        &super::recovery::Replacement {
            thread,
            lost_generation,
            generation,
            lost_sandbox: &lost_sandbox,
            sandbox,
            restarted,
            files: super::recovery::Files::reported(input, &lost_sandbox, sandbox),
            lost_reason: lost_reason.as_deref(),
            lost_at: env.get("lost_at"),
            checkpoint: &checkpoint,
        },
    )
    .await?;
    // Coding sessions run inside the sandbox process, so none from an earlier
    // generation survives a replacement or restart. Close them after the
    // recovery record has read them, or completion treats the thread as busy.
    sqlx::query(&format!(
        "UPDATE team_coding_attempts SET state='interrupted',updated_at=now() WHERE thread_id=$1 AND generation<$2 AND state IN {}",
        super::recovery::WRITING
    ))
    .bind(thread)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    super::coding_turns::interrupt(
        &mut **tx,
        thread,
        super::coding_turns::Ended::Before(generation),
    )
    .await?;
    // A locked dispatch, or one whose receipt is still uncertain, must settle
    // under its original identity before another continuation can be sent. Each
    // withdrawn one reports the state it was in: blocked work reads what held it.
    // An unsent session-ended continuation (`queue_session_continuation`) is withdrawn
    // the same way, but only when this recovery leaves a continuation in its place:
    // blocked work gets one only beside a delivery blocked or out of attempts.
    let replaced = work_state != "blocked"
        || sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND state IN ('blocked','exhausted'))")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?;
    let withdrawn: Vec<(String, Option<String>)> = sqlx::query_as(&format!("WITH earlier AS (SELECT d.id,d.state,d.failure_code,d.sequence FROM team_deliveries d WHERE d.thread_id=$1 AND (d.recovery_generation IS NOT NULL OR ($2 AND {})) AND d.state NOT IN ('delivered','withdrawn') AND NOT EXISTS (SELECT 1 FROM backend_operations o JOIN team_work w ON w.conversation_id=o.resource_id AND w.org_id=o.org_id AND w.actor_id=o.actor_id WHERE w.thread_id=d.thread_id AND o.operation_id='team:'||d.id::text AND o.action='agent_message' AND o.state IN ('unknown','dispatching','complete')) FOR UPDATE SKIP LOCKED), superseded AS (UPDATE team_deliveries d SET state='withdrawn',failure_code='superseded' FROM earlier WHERE d.id=earlier.id RETURNING earlier.state,earlier.failure_code,earlier.sequence) SELECT state,failure_code FROM superseded ORDER BY sequence", super::IS_SESSION_ENDED_CONTINUATION))
        .bind(thread)
        .bind(replaced)
        .fetch_all(&mut **tx)
        .await?;
    // Blocked work is released only by a member's retry, unless its block is a spent
    // retry budget (and nothing is blocked beside it): the recovery requeues that below.
    let (spent, barrier): (bool, bool) = if work_state == "blocked" {
        sqlx::query_as("SELECT EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND state='exhausted'),EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND state='blocked')")
            .bind(thread)
            .fetch_one(&mut **tx)
            .await?
    } else {
        (false, false)
    };
    let spent = spent || withdrawn.iter().any(|(state, _)| state == "exhausted");
    let blocked = work_state == "blocked" && (barrier || !spent);
    let fold = Box::pin(super::recovery::folded(&mut **tx, thread, generation))
        .await?
        .ok_or_else(|| AppError::Unavailable("The recovery was not recorded.".into()))?;
    // A blocked delivery still unsent keeps the queued continuation behind it until a
    // retry releases both, in order. Without one, the continuation takes over the
    // block of the one withdrawn above, so the retry names it; with neither, no retry
    // can continue the work and it gets none.
    let continuation = if held {
        Some(("exhausted", None))
    } else if blocked && !barrier {
        withdrawn
            .into_iter()
            .rev()
            .find(|(state, _)| state == "blocked")
            .map(|(_, code)| ("blocked", code))
    } else {
        Some(("queued", None))
    };
    if let Some((state, failure_code)) = continuation {
        sqlx::query(
            "INSERT INTO team_deliveries(id,thread_id,text,recovery_generation,state,failure_code) VALUES($1,$2,$3,$4,$5,$6)",
        )
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(fold.notice(&questions, &progress))
        .bind(generation)
        .bind(state)
        .bind(failure_code)
        .execute(&mut **tx)
        .await?;
    }
    if held || blocked {
        return Ok(());
    }
    // Deliveries that spent their retry budget on the lost environment get a
    // fresh budget for the new one; authority blocks stay for reconciliation.
    sqlx::query("UPDATE team_deliveries SET state='queued',retry_after_attempt=attempts,failure_code=NULL,next_attempt_at=now() WHERE thread_id=$1 AND state='exhausted'")
        .bind(thread)
        .execute(&mut **tx)
        .await?;
    // The continuation is queued work: dispatch moves it to running when delivered.
    sqlx::query("UPDATE team_work SET state=CASE WHEN state IN ('running','blocked') THEN 'queued' ELSE state END,progress=$2,updated_at=now() WHERE thread_id=$1")
        .bind(thread)
        .bind(fold.progress())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// What the owner should do with thread environment `e` (with its work `w`), before
/// `capacity::admit` holds back a `run` the tenant's sandbox budget has no room for.
/// A stopped thread's environment is retired in any phase: nothing will run there; so
/// is one Studio asked to retire for retained capacity (`retire_reason`, set by
/// `capacity::admit`), and a completed one whose retention ended. A wake, such as a
/// queued check's, still runs a completed one, however long it waits: its sandbox may hold
/// files nobody saved. It ends only once that sandbox is known to be gone (`GONE`), as a
/// completed thread never starts in another one. While a frozen review is pending, keep its
/// suspended sandbox so checks can reuse the original freeze. Capacity retirement or a lost
/// sandbox can still make it unavailable.
/// An archived project's environment only stops, keeping its disk (`delivery_archive`).
/// Callers join the thread's project as `p`.
pub(super) fn want() -> String {
    format!(
        "CASE WHEN p.archived_at IS NOT NULL THEN 'stop' WHEN w.state='stopped' OR e.retire_reason IS NOT NULL OR (w.state='completed' AND e.phase IN ('suspended','lost') AND e.sandbox_id IS NOT NULL AND ({} OR (e.wake_requested_at IS NULL AND NOT (COALESCE({},false) OR EXISTS(SELECT 1 FROM source_submissions s JOIN project_variables v ON v.project_id=s.project_id AND v.name='VERDICT_MODE' AND v.environment='' AND v.kind='variable' AND v.value IN ('report','enforce') JOIN team_validation_runs f ON f.thread_id=s.thread_id AND f.operation_id='scope-freeze:' || (w.scope_binding->'scope'->>'contentSha256') AND f.command->>0='/sandbox/.system-agent/bin/oss-verdict' AND f.command->>1='freeze' AND f.exit_code=0 AND f.environment->'verdictTrusted'='true'::jsonb WHERE s.thread_id=e.thread_id AND s.state='pending'))))) THEN 'retire' WHEN e.phase IN ('requested','starting','active','suspend_requested','lost') OR (e.phase='suspended' AND e.wake_requested_at IS NOT NULL) THEN 'run' ELSE 'stop' END",
        super::preview::GONE,
        super::preview::RETAINED
    )
}

/// The desired state of every live thread environment (ADR 0010). The owner
/// converges each one: `run` serves the current or next generation, `stop`
/// keeps it stopped (a planned suspension, or a start queued for capacity), `retire`
/// deletes a finished one (`want`).
// ponytail: every live environment per poll; page by updated_at if a tenant
// keeps thousands of them.
async fn desired(state: &AppState) -> AppResult<Vec<Value>> {
    super::delivery_archive::reconcile(&state.pool).await?;
    let hosted_coding = crate::provider_models::hosted_coding();
    // The owner carries `hostedCoding` into a running sandbox only on a provider refresh,
    // so a change raises each live environment's provider revision once. Delivery can hold
    // an environment's lock while it calls the runtime, so a locked row is skipped and
    // raised on a later poll.
    sqlx::query("UPDATE team_delivery_environments SET provider_revision=provider_revision+1,hosted_coding=$1 WHERE thread_id IN (SELECT thread_id FROM team_delivery_environments WHERE phase<>'retired' AND hosted_coding<>$1 FOR UPDATE SKIP LOCKED)")
        .bind(hosted_coding)
        .execute(&state.pool)
        .await?;
    let rows = sqlx::query(&format!("SELECT e.thread_id,e.phase,e.generation,e.provider_revision,e.applied_provider_revision,e.sandbox_id,e.sandbox_name,e.sandbox_wait,w.workspace_id,w.conversation_id,w.org_id,w.actor_id,w.project_id,p.delivery_docker,p.delivery_size,p.delivery_largest_size,EXISTS(SELECT 1 FROM provider_connections pc WHERE pc.owner_user_id=w.actor_id AND pc.legacy_kind='claude' AND pc.state<>'revoked') AS claude,CASE WHEN e.phase='lost' THEN e.wake_requested_at END AS resume,{} AS want,{} AS since FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE e.phase<>'retired' ORDER BY since,e.thread_id", want(), super::capacity::SINCE))
        .fetch_all(&state.pool).await?;
    // Each thread follows its project's Settings > Delivery, as far as the host offers.
    let offered = crate::delivery_settings::offered(&state.pool).await?;
    let mut environments: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({"kind":"thread","threadId":r.get::<Uuid,_>("thread_id"),
                "delivery":crate::delivery_settings::stored(r).effective(&offered).to_owner(),
                "want":r.get::<String,_>("want"),"phase":r.get::<String,_>("phase"),
                "providerRevision":r.get::<i64,_>("provider_revision"),"appliedProviderRevision":r.get::<i64,_>("applied_provider_revision"),
                "claudeSubscription":r.get::<bool,_>("claude"),"hostedCoding":hosted_coding,
                // The owner only logs it: how long a start waited.
                "requestedAt":r.get::<chrono::DateTime<chrono::Utc>,_>("since").to_rfc3339(),
                "resumeRequestedAt":r.get::<Option<chrono::DateTime<chrono::Utc>>,_>("resume").map(|at| at.to_rfc3339()),
                "generation":r.get::<i64,_>("generation"),"sandboxId":r.get::<Option<String>,_>("sandbox_id"),
                "sandboxName":r.get::<Option<String>,_>("sandbox_name"),"workspaceId":r.get::<Uuid,_>("workspace_id"),
                "conversationId":r.get::<Uuid,_>("conversation_id"),"organizationId":r.get::<Uuid,_>("org_id"),"actorId":r.get::<Uuid,_>("actor_id"),"projectId":r.get::<Uuid,_>("project_id")})
        })
        .collect();
    super::capacity::admit(&state.pool, &rows, &mut environments).await?;
    with_model_providers(state, &mut environments).await?;
    for environment in &mut environments {
        let thread: Uuid = serde_json::from_value(environment["threadId"].clone())
            .map_err(|_| AppError::Invalid("Environment thread is missing.".into()))?;
        let actor: Uuid = serde_json::from_value(environment["actorId"].clone())
            .map_err(|_| AppError::Invalid("Environment actor is missing.".into()))?;
        environment["githubProviders"] =
            json!(crate::source::providers_in(&state.pool, thread, actor).await?);
    }
    Ok(environments)
}

/// Select providers for the exact private actor or shared workspace scope.
pub(super) async fn with_model_providers(
    state: &AppState,
    environments: &mut [Value],
) -> AppResult<()> {
    let mut selected = std::collections::HashMap::new();
    for environment in environments.iter_mut() {
        let org: Uuid = serde_json::from_value(environment["organizationId"].clone())
            .map_err(|_| AppError::Invalid("Environment organization is missing.".into()))?;
        let actor: Option<Uuid> = if environment["kind"] == "thread" {
            Some(
                serde_json::from_value(environment["actorId"].clone())
                    .map_err(|_| AppError::Invalid("Environment actor is missing.".into()))?,
            )
        } else {
            None
        };
        if let std::collections::hash_map::Entry::Vacant(entry) = selected.entry((org, actor)) {
            entry.insert(crate::providers::selected(&state.pool, org, actor).await?);
            if let Some(actor) = actor {
                crate::providers::refresh_selected(state, org, actor);
            }
        }
        let providers = &selected[&(org, actor)];
        environment["modelProviders"] = json!(providers.values().collect::<Vec<_>>());
        environment["providerSlots"] = json!(providers);
        if providers.contains_key("codex") {
            environment["codexAccountId"] =
                json!(crate::providers::selected_codex_account(&state.pool, org, actor).await?);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "minion_tests.rs"]
mod contract_tests;

#[cfg(test)]
#[path = "minion_given_up_tests.rs"]
mod given_up_tests;

#[cfg(test)]
#[path = "machine_wait_tests.rs"]
mod machine_wait_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires an isolated TEST_DATABASE_URL"]
    async fn postgres_frozen_review_retains_only_its_pending_sandbox() -> anyhow::Result<()> {
        let schema = studio_db::test_util::TestSchema::empty("verdict_retention", 2).await?;
        let pool = schema.pool();
        sqlx::raw_sql("CREATE TABLE project_variables(project_id uuid,name text,environment text,kind text,value text);
            CREATE TABLE source_submissions(thread_id uuid,project_id uuid,state text);
            CREATE TABLE team_validation_runs(thread_id uuid,operation_id text,command jsonb,exit_code int,environment jsonb);
            CREATE TABLE env(thread_id uuid,phase text,sandbox_id text,lost_reason text,wake_requested_at timestamptz,retire_reason text,last_preview_at timestamptz);
            CREATE TABLE team_work(thread_id uuid,org_id uuid,grant_id uuid,state text,scope_binding jsonb);
            CREATE TABLE project(archived_at timestamptz);
            CREATE TABLE resources(org_id uuid,parent_id uuid,kind text,data jsonb,created_at timestamptz);
            CREATE TABLE team_delivery_bindings(thread_id uuid,preview_ports int[]);
            CREATE TABLE agent_connections(id uuid,actor_id uuid,revoked_at timestamptz,expires_at timestamptz,client_id text,token_hash text);
            CREATE TABLE users(id uuid,active bool);")
            .execute(&pool).await?;
        let (thread, project) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO env(thread_id,phase,sandbox_id) VALUES($1,'suspended','fixture')")
            .bind(thread)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO team_work(thread_id,state,scope_binding) VALUES($1,'completed',$2)",
        )
        .bind(thread)
        .bind(json!({"scope":{"contentSha256":"pin"}}))
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO project VALUES(NULL)")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO source_submissions VALUES($1,$2,'pending')")
            .bind(thread)
            .bind(project)
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO project_variables VALUES($1,'VERDICT_MODE','','variable','report')",
        )
        .bind(project)
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO team_validation_runs VALUES($1,'scope-freeze:pin',$2,0,$3)")
            .bind(thread)
            .bind(json!(["/sandbox/.system-agent/bin/oss-verdict", "freeze"]))
            .bind(json!({"verdictTrusted":true}))
            .execute(&pool)
            .await?;
        let query = format!(
            "SELECT {} FROM env e JOIN team_work w USING(thread_id) CROSS JOIN project p",
            want()
        );
        let desired = || sqlx::query_scalar::<_, String>(&query).fetch_one(&pool);
        assert_eq!(desired().await?, "stop");
        sqlx::query("UPDATE env SET wake_requested_at=now()")
            .execute(&pool)
            .await?;
        assert_eq!(desired().await?, "run");
        sqlx::query("UPDATE env SET wake_requested_at=now()-interval '16 minutes'")
            .execute(&pool)
            .await?;
        assert_eq!(
            desired().await?,
            "run",
            "a pending frozen review keeps its sandbox"
        );
        sqlx::query("UPDATE env SET lost_reason=$1")
            .bind(super::super::preview::SANDBOX_GONE)
            .execute(&pool)
            .await?;
        assert_eq!(
            desired().await?,
            "retire",
            "but it cannot keep one that is gone"
        );
        sqlx::query("UPDATE env SET lost_reason=NULL,wake_requested_at=NULL")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE source_submissions SET state='merged'")
            .execute(&pool)
            .await?;
        assert_eq!(desired().await?, "retire");
        // Waiting alone never ends a wake; a sandbox known to be gone does. A thread that a
        // person asked to go on is no longer finished, so its recovery may take any time.
        let gone = Some(super::super::preview::SANDBOX_GONE);
        for (work, phase, reason, wanted) in [
            ("completed", "suspended", None, "run"),
            ("completed", "suspended", gone, "retire"),
            ("completed", "lost", Some("sandbox deleted"), "retire"),
            ("queued", "lost", Some("sandbox deleted"), "run"),
        ] {
            for minutes in [0, 16, 24 * 60] {
                sqlx::query("UPDATE env SET phase=$1,lost_reason=$2,wake_requested_at=now()-make_interval(mins=>$3)")
                    .bind(phase)
                    .bind(reason)
                    .bind(minutes)
                    .execute(&pool)
                    .await?;
                sqlx::query("UPDATE team_work SET state=$1")
                    .bind(work)
                    .execute(&pool)
                    .await?;
                assert_eq!(
                    desired().await?,
                    wanted,
                    "{work} work, {phase} ({reason:?}), asked to wake {minutes} minutes ago"
                );
            }
        }
        sqlx::query("UPDATE team_work SET state='completed'")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE env SET phase='suspended',lost_reason=NULL,wake_requested_at=NULL")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE source_submissions SET state='pending'")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE project_variables SET value='off'")
            .execute(&pool)
            .await?;
        assert_eq!(desired().await?, "retire");
        sqlx::query("UPDATE project_variables SET value='report'")
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE env SET retire_reason='capacity'")
            .execute(&pool)
            .await?;
        assert_eq!(desired().await?, "retire");
        pool.close().await;
        schema.drop().await?;
        Ok(())
    }
    #[test]
    fn derived_keys_are_binding_scoped_and_hide_the_service_secret() {
        let secret = "s".repeat(64);
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let key = binding_key(&secret, a).unwrap();
        assert_eq!(key, binding_key(&secret, a).unwrap());
        assert_ne!(key, binding_key(&secret, b).unwrap());
        assert_ne!(key, binding_key(&"t".repeat(64), a).unwrap());
        assert_eq!(key.len(), 64);
        assert!(!key.contains(&secret));
    }
    #[test]
    fn binding_header_is_single_and_exact() {
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(requested_binding(&headers).unwrap(), None);
        headers.insert(BINDING_HEADER, "not-a-uuid".parse().unwrap());
        assert!(requested_binding(&headers).is_err());
        let id = Uuid::new_v4();
        headers.insert(BINDING_HEADER, id.to_string().parse().unwrap());
        assert_eq!(requested_binding(&headers).unwrap(), Some(id));
        headers.append(BINDING_HEADER, id.to_string().parse().unwrap());
        assert!(requested_binding(&headers).is_err());
    }
}
