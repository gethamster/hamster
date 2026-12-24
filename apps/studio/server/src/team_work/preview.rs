//! Thread previews: the app a Delivery thread runs in its sandbox, opened by a member.
//!
//! The thread's agent declares a port with `team.preview` (`preview_open`), with the
//! command that starts the app again after a wake. Studio adds the port to the
//! generation's binding, which is what a preview authorization admits, and keeps one
//! `thread.preview` audit event per generation and port for the thread to show, like
//! `thread.start_image`. Every declaration names its start command, so while the
//! thread sleeps its latest previews keep their link, which wakes it; the next
//! generation's owner restarts those apps, whose agent declares them again, and that
//! declaration ends the earlier generation's previews. A completed thread keeps its
//! stopped sandbox while it is retained (see `RETAINED`), so its link wakes it the
//! same way; after that it retires and its previews stop. A failed thread's previews
//! open under the same retention, though its sandbox stays for a retry.
//! Members who can run both the thread and its project open
//! `/sandbox-previews/open/<thread>/<port>` on the preview runtime, which resolves the
//! thread here and authorizes the port through sandbox access. Studio serves no
//! preview traffic.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::post,
};

const ACTION: &str = "thread.preview";
const MAX_PREVIEWS: i64 = 4;
const MAX_START: usize = 1024;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/threads/{id}/previews/{port}/wake", post(wake))
}

/// Whether this installation runs a preview runtime. The tenant blueprint names it
/// only where the tenant has one; elsewhere no agent is offered `team.preview`.
pub(crate) fn offered() -> bool {
    studio_core::env::var("STUDIO_SANDBOX_PREVIEW_URL").is_ok_and(|url| !url.trim().is_empty())
}

fn valid_port(port: i64) -> bool {
    (1024..=65535).contains(&port)
        && !system_identity::RESERVED_PREVIEW_PORTS
            .map(i64::from)
            .contains(&port)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// One shell line, run again from a fresh boot of the sandbox.
fn valid_start(start: &str) -> bool {
    !start.trim().is_empty() && start.len() <= MAX_START && !start.contains(['\0', '\n', '\r'])
}

struct Declared<'a> {
    port: i64,
    name: &'a str,
    operation: &'a str,
    start: &'a str,
}

fn arguments(args: &Value) -> AppResult<Declared<'_>> {
    let port = args["port"]
        .as_i64()
        .filter(|port| valid_port(*port))
        .ok_or_else(|| AppError::Invalid("Provide an app port from 1024 to 65535.".into()))?;
    let name = args["name"]
        .as_str()
        .filter(|name| valid_name(name))
        .ok_or_else(|| {
            AppError::Invalid(
                "Provide a preview name of lowercase letters, digits or hyphens.".into(),
            )
        })?;
    let operation = text(args, "operationId", 128)?;
    let start = args["start"]
        .as_str()
        .filter(|start| valid_start(start))
        .ok_or_else(|| {
            AppError::Invalid(format!(
                "Provide the start command as one line of at most {MAX_START} bytes."
            ))
        })?;
    Ok(Declared {
        port,
        name,
        operation,
        start,
    })
}

/// `team.preview`: records a port the current generation's agent declared, in the
/// operation's transaction, which holds the thread lock.
///
/// An operation ID names one declaration, as `team.validation` does: a replay with
/// the same port, name and start command returns its record, anything else is a
/// conflict. A new operation for a port this generation already declared returns
/// that first record, so the agent can declare again without tracking its IDs.
pub(super) async fn record(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let declared = arguments(args)?;
    let replay: Option<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND data->>'operationId'=$5 ORDER BY id LIMIT 1",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(binding.generation)
    .bind(declared.operation)
    .fetch_optional(&mut **tx)
    .await?;
    let existing = match replay {
        Some((data, at)) => {
            if data["port"].as_i64() != Some(declared.port)
                || data["name"].as_str() != Some(declared.name)
                || data["start"].as_str() != Some(declared.start)
            {
                return Err(AppError::Conflict(
                    "Preview operation already names a different preview.".into(),
                ));
            }
            Some((data, at))
        }
        None => sqlx::query_as(
            "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND (data->>'port')::bigint=$5 ORDER BY id LIMIT 1",
        )
        .bind(binding.org)
        .bind(binding.thread)
        .bind(ACTION)
        .bind(binding.generation)
        .bind(declared.port)
        .fetch_optional(&mut **tx)
        .await?,
    };
    let (data, at) = match existing {
        Some(found) => found,
        None => {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(binding.generation)
            .fetch_one(&mut **tx)
            .await?;
            if count >= MAX_PREVIEWS {
                return Err(AppError::Conflict(format!(
                    "This thread already has {MAX_PREVIEWS} previews."
                )));
            }
            let data = json!({"port":declared.port,"name":declared.name,"operationId":declared.operation,
                "start":declared.start,"sandboxId":binding.sandbox_name,"generation":binding.generation});
            let at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4) RETURNING created_at",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(&data)
            .fetch_one(&mut **tx)
            .await?;
            sqlx::query("UPDATE team_delivery_bindings SET preview_ports=array_append(preview_ports,$2) WHERE id=$1 AND NOT $2=ANY(preview_ports)")
                .bind(binding.id)
                .bind(declared.port)
                .execute(&mut **tx)
                .await?;
            (data, at)
        }
    };
    let at_hand = Openable {
        latest: Some(binding.generation),
    };
    Ok(json!({"preview": item(data, at, at_hand, true)}))
}

fn item(
    mut data: Value,
    at: chrono::DateTime<chrono::Utc>,
    openable: Openable,
    can_run: bool,
) -> Value {
    let active = openable.opens(data["generation"].as_i64());
    data["at"] = json!(at);
    data["active"] = json!(active);
    data["canOpen"] = json!(active && can_run);
    data
}

/// The later of thread environment `e`'s last preview use and its work `w`'s last
/// completion (its newest delivery result), NULL when there is neither. Two paths
/// stamp `last_preview_at`: sandbox access authorizing a preview port, the renewal
/// signal while a tab stays open, and a member's open (`resolve`), which stamps while
/// the member waits for the wake so the woken generation's suspension does not beat
/// the launch. A completion stamps nothing, so it never reads as preview use;
/// retention and the idle backstop still run from it.
macro_rules! retained_from {
    () => {
        concat!(
            "GREATEST(e.last_preview_at,(SELECT max(d.created_at) FROM resources d WHERE d.org_id=w.org_id AND d.parent_id=e.thread_id AND ",
            super::completion::delivery_results!(),
            "))"
        )
    };
}
pub(super) const RETAINED_FROM: &str = retained_from!();

/// Why a completed thread's suspended environment can no longer be woken (`lost_reason`): its
/// owner offered another sandbox for the wake. It does so only once the provider confirmed the
/// recorded one is gone, or after deleting it because it never started again.
macro_rules! sandbox_gone {
    () => {
        "wake offered a different sandbox"
    };
}
pub(crate) const SANDBOX_GONE: &str = sandbox_gone!();
/// The sandbox of environment `e` is known to be gone, so no wake can land. A wake that only
/// takes long, such as one queued for a running slot (`capacity::admit`), never counts as this:
/// its sandbox may hold files nobody saved.
pub(super) const GONE: &str = concat!(
    "(e.phase='lost' OR e.lost_reason IS NOT DISTINCT FROM '",
    sandbox_gone!(),
    "')"
);

/// A completed or failed thread is retained for 14 days from the later of its last
/// preview use and its completion (`RETAINED_FROM`), as Hamster Studio keeps a
/// delivered sandbox until it has been idle 14 days. A completed thread never opened
/// is kept 14 days from completion; one with neither, such as a failed thread never
/// opened, is not retained. While retained its previews open and a link wakes it; a
/// completed thread keeps its stopped sandbox for that, however long the wake waits. Its
/// sandbox cannot be created again, so retention ends once it is known to be gone
/// (`SANDBOX_GONE`); so does it with the end of its starter's grant. A new thread
/// short of a kept sandbox ends the oldest completed thread's retention early
/// (`capacity::admit`).
/// `e` is the thread's environment and `w` its work. The grant clause repeats the
/// revocation, expiry, token and active-account checks of `agent_access::active_grant`
/// in SQL, because the owner's desired state decides every environment in one query;
/// keep the two in step. It leaves out that function's policy check and its filter on
/// smoke-test accounts, both of which `starter_can_run` applies before any link opens.
pub(super) const RETAINED: &str = concat!(
    "(",
    retained_from!(),
    ">now()-interval '14 days' AND NOT (w.state='completed' AND e.lost_reason IS NOT DISTINCT FROM '",
    sandbox_gone!(),
    "') AND EXISTS(SELECT 1 FROM team_delivery_bindings r WHERE r.thread_id=e.thread_id AND cardinality(r.preview_ports)>0) AND EXISTS(SELECT 1 FROM team_work g JOIN agent_connections c ON c.id=g.grant_id JOIN users u ON u.id=c.actor_id WHERE g.thread_id=e.thread_id AND c.revoked_at IS NULL AND (c.expires_at>now() OR c.client_id='studio-web') AND c.token_hash IS NOT NULL AND u.active))"
);

/// Which of a thread's previews open: those of the latest generation that declared
/// any, so a sleeping thread's link wakes it and its owner restarts them, until a newer
/// generation declares. A completed or failed thread's open while it is retained, or
/// while its sandbox still runs the generation that declared them; a retired or
/// stopped one, or one Studio asked to retire (`retire_reason`), opens none.
#[derive(Clone, Copy)]
struct Openable {
    latest: Option<i64>,
}

impl Openable {
    /// `starter` is whether the thread's starter can still run it (`starter_can_run`).
    async fn of(db: impl sqlx::PgExecutor<'_>, thread: Uuid, starter: bool) -> AppResult<Self> {
        let latest: Option<Option<i64>> = sqlx::query_scalar(&format!(
            "SELECT l.generation FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id CROSS JOIN LATERAL (SELECT b.generation FROM team_delivery_bindings b WHERE b.thread_id=e.thread_id AND cardinality(b.preview_ports)>0 ORDER BY b.generation DESC LIMIT 1) l WHERE e.thread_id=$1 AND e.phase<>'retired' AND e.retire_reason IS NULL AND e.sandbox_name IS NOT NULL AND w.state<>'stopped' AND (w.state NOT IN ('completed','failed') OR (e.phase='active' AND l.generation=e.generation) OR (e.phase<>'lost' AND {RETAINED}))",
        ))
        .bind(thread)
        .fetch_optional(db)
        .await?;
        Ok(Self {
            latest: latest.flatten().filter(|_| starter),
        })
    }

    /// Whether a preview of `generation` opens.
    fn opens(&self, generation: Option<i64>) -> bool {
        generation.is_some() && generation == self.latest
    }
}

/// Whether the thread's starter can still run it on an active grant. A woken thread
/// declares its previews and suspends again as its starter, so only then may a
/// member's open wake it. Reads outside any transaction: authorization locks the
/// organization row that `resolve` holds.
async fn starter_can_run(state: &AppState, thread: Uuid) -> AppResult<bool> {
    let grant: Uuid = sqlx::query_scalar("SELECT grant_id FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    let grant = match super::thread_grant(state, grant, thread).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(false),
        Err(error) => return Err(error),
    };
    let scoped = AppState {
        authz: Arc::new(
            state
                .authz
                .within_project(grant.org_id, grant.project_id, grant.id),
        ),
        ..state.clone()
    };
    match super::authorize(&scoped, &grant, thread, "execute").await {
        Ok(()) => Ok(true),
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// The thread's previews, oldest first, each marked whether it opens; only a member
/// who can run both the thread and its project may open one.
pub(super) async fn list(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Vec<Value>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    // The starter's role is read from the identity service; while it does not answer,
    // `active` and `canOpen` are false and the rest of the read goes on.
    let starter = match starter_can_run(state, thread).await {
        Err(AppError::Unavailable(_)) => false,
        starter => starter?,
    };
    let openable = Openable::of(&state.pool, thread, starter).await?;
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    let can_run = state
        .authz
        .check(actor, org, project, "execute")
        .await
        .is_ok()
        && state
            .authz
            .check(actor, org, thread, "execute")
            .await
            .is_ok();
    Ok(rows
        .into_iter()
        .map(|(data, at)| {
            let mut shown = item(data, at, openable, can_run);
            // The start command is the agent's; readers see only what opens.
            if let Some(fields) = shown.as_object_mut() {
                fields.remove("start");
            }
            shown
        })
        .collect())
}

/// The apps the owner restarts in a new generation: the latest earlier generation's
/// previews.
pub(super) async fn restore(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    thread: Uuid,
    generation: i64,
) -> AppResult<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=(SELECT max((data->>'generation')::bigint) FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint<$4) ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .bind(generation)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .iter()
        .map(|data| json!({"port":data["port"],"name":data["name"],"start":data["start"]}))
        .collect())
}

/// Sandbox access admits a thread's sandbox only for a member who can run both
/// the project and the thread; the card, resolve and wake ask the same.
async fn can_run(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<()> {
    for resource in [project, thread] {
        state
            .authz
            .check_in_tx(tx, actor, org, resource, "execute")
            .await?;
    }
    Ok(())
}

/// Resolves `port` of `thread` for a member who can run both the thread and its
/// project, asking for a wake when the sandbox sleeps and recording the use. A thread
/// the member cannot run, a preview that does not open (see `Openable`: a stopped
/// thread's, or a completed or failed one's no longer retained), and a thread its
/// starter can no longer run are all not found. A thread whose environment a sending
/// dispatch holds past the bound (`bound_waits`) is `THREAD_BUSY`, a 503 the open page
/// waits through.
pub(crate) async fn resolve(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    port: u16,
) -> AppResult<Value> {
    locate(state, actor, thread, port, true)
        .await
        .map_err(super::busy)
}

/// `resolve`, recording a use only when the member `opened` the preview: pointing at
/// the link wakes the sandbox but holds no suspension.
pub(super) async fn locate(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    port: u16,
    opened: bool,
) -> AppResult<Value> {
    let work: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id,project_id,conversation_id FROM team_work WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let (org, project, conversation) = work.ok_or(AppError::NotFound)?;
    let starter = starter_can_run(state, thread).await?;
    let mut tx = state.pool.begin().await?;
    can_run(state, &mut tx, actor, org, project, thread)
        .await
        .map_err(|error| match error {
            AppError::Forbidden => AppError::NotFound,
            other => other,
        })?;
    super::bound_waits(&mut tx).await?;
    let env: Option<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT phase,generation,sandbox_name FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
    )
    .bind(thread)
    .fetch_optional(&mut *tx)
    .await?;
    let (phase, generation, sandbox) = env.ok_or(AppError::NotFound)?;
    let openable = Openable::of(&mut *tx, thread, starter).await?;
    let declared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND (data->>'port')::bigint=$5)",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .bind(openable.latest)
    .bind(i64::from(port))
    .fetch_one(&mut *tx)
    .await?;
    let opens = declared && openable.opens(openable.latest);
    let Some(sandbox) = sandbox.filter(|_| opens) else {
        return Err(AppError::NotFound);
    };
    let serving: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_delivery_bindings WHERE thread_id=$1 AND generation=$2 AND state='active' AND $3=ANY(preview_ports))",
    )
    .bind(thread)
    .bind(generation)
    .bind(i64::from(port))
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("UPDATE team_delivery_environments SET last_preview_at=CASE WHEN $2 THEN now() ELSE last_preview_at END,wake_requested_at=CASE WHEN phase='suspended' AND NOT EXISTS(SELECT 1 FROM team_work w JOIN projects p ON p.id=w.project_id WHERE w.thread_id=$1 AND p.archived_at IS NOT NULL) THEN COALESCE(wake_requested_at,now()) ELSE wake_requested_at END WHERE thread_id=$1")
        .bind(thread)
        .bind(opened)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({
        "organization_id": org,
        "conversation_id": conversation,
        "sandbox_name": sandbox,
        "ready": phase == "active" && serving,
    }))
}

/// A member pointing at "Open preview": wake the sandbox before the click, without
/// counting it as use.
async fn wake(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((thread, port)): Path<(Uuid, u16)>,
) -> AppResult<Json<Value>> {
    let resolved = locate(&state, user.user_id, thread, port, false)
        .await
        .map_err(super::busy)?;
    Ok(Json(json!({"ready": resolved["ready"]})))
}
