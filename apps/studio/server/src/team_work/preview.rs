//! Thread previews: the app a Delivery thread runs in its sandbox, opened by a member.
//!
//! The thread's agent declares a port with `team.preview` (`preview_open`), with the
//! command that starts the app again after a wake. Studio adds the port to the
//! generation's binding, which is what a preview authorization admits, and keeps one
//! `thread.preview` audit event per generation and port for the thread to show, like
//! `thread.start_image`. While the thread sleeps, its previews that recorded a start
//! command keep their link, which wakes it; the next generation's owner restarts
//! those apps, whose agent declares them again, and that declaration ends the
//! earlier generation's previews. A completed thread's previews have stopped.
//! Members who can run the thread open `/sandbox-previews/open/<thread>/<port>`
//! on the preview runtime, which resolves the thread here and authorizes the port
//! through sandbox access. Studio serves no preview traffic.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::post,
};

const ACTION: &str = "thread.preview";
const MAX_PREVIEWS: i64 = 4;
/// Ports the thread agent itself serves inside the sandbox.
const RESERVED: [i64; 2] = [18785, 18786];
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
    (1024..=65535).contains(&port) && !RESERVED.contains(&port)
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
    start: Option<&'a str>,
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
    let start = match &args["start"] {
        Value::Null => None,
        Value::String(start) if valid_start(start) => Some(start.as_str()),
        _ => {
            return Err(AppError::Invalid(format!(
                "Provide the start command as one line of at most {MAX_START} bytes."
            )));
        }
    };
    Ok(Declared {
        port,
        name,
        operation,
        start,
    })
}

/// `team.preview`: records a port the current generation's agent declared.
///
/// An operation ID names one declaration, as `team.validation` does: a replay with
/// the same port, name and start command returns its record, anything else is a
/// conflict. A new operation for a port this generation already declared returns
/// that first record, so the agent can declare again without tracking its IDs.
pub(super) async fn open(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let declared = arguments(args)?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            binding.thread,
            "execute",
        )
        .await?;
    sqlx::query("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(binding.thread)
        .fetch_one(&mut *tx)
        .await?;
    let replay: Option<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND data->>'operationId'=$5 ORDER BY id LIMIT 1",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(binding.generation)
    .bind(declared.operation)
    .fetch_optional(&mut *tx)
    .await?;
    let existing = match replay {
        Some((data, at)) => {
            if data["port"].as_i64() != Some(declared.port)
                || data["name"].as_str() != Some(declared.name)
                || data["start"].as_str() != declared.start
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
        .fetch_optional(&mut *tx)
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
            .fetch_one(&mut *tx)
            .await?;
            if count >= MAX_PREVIEWS {
                return Err(AppError::Conflict(format!(
                    "This thread already has {MAX_PREVIEWS} previews."
                )));
            }
            let mut data = json!({"port":declared.port,"name":declared.name,"operationId":declared.operation,
                "sandboxId":binding.sandbox_name,"generation":binding.generation});
            if let Some(start) = declared.start {
                data["start"] = json!(start);
            }
            let at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4) RETURNING created_at",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(&data)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query("UPDATE team_delivery_bindings SET preview_ports=array_append(preview_ports,$2) WHERE id=$1 AND NOT $2=ANY(preview_ports)")
                .bind(binding.id)
                .bind(declared.port)
                .execute(&mut *tx)
                .await?;
            (data, at)
        }
    };
    tx.commit().await?;
    let at_hand = Openable {
        latest: Some(binding.generation),
        serving: Some(binding.generation),
    };
    Ok(json!({"preview": item(data, at, at_hand, true)}))
}

fn item(
    mut data: Value,
    at: chrono::DateTime<chrono::Utc>,
    openable: Openable,
    can_run: bool,
) -> Value {
    let active = openable.opens(data["generation"].as_i64(), data.get("start").is_some());
    data["at"] = json!(at);
    data["active"] = json!(active);
    data["canOpen"] = json!(active && can_run);
    data
}

/// Which of a thread's previews open: the generation serving now, and, until a newer
/// generation declares, the previews of the latest one that declared any and recorded
/// a start command, so a sleeping thread's link wakes it and its owner restarts them.
/// A completed or retired thread opens none.
#[derive(Clone, Copy)]
struct Openable {
    latest: Option<i64>,
    serving: Option<i64>,
}

impl Openable {
    async fn of(db: impl sqlx::PgExecutor<'_>, thread: Uuid) -> AppResult<Self> {
        let row: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT (SELECT b.generation FROM team_delivery_bindings b WHERE b.thread_id=e.thread_id AND cardinality(b.preview_ports)>0 ORDER BY b.generation DESC LIMIT 1),(SELECT b.generation FROM team_delivery_bindings b WHERE b.thread_id=e.thread_id AND b.generation=e.generation AND b.state='active' AND e.phase IN ('starting','active','suspend_requested','quiesced')) FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE e.thread_id=$1 AND e.phase<>'retired' AND e.sandbox_name IS NOT NULL AND w.state<>'completed'",
        )
        .bind(thread)
        .fetch_optional(db)
        .await?;
        let (latest, serving) = row.unwrap_or_default();
        Ok(Self { latest, serving })
    }

    /// Whether a preview of `generation`, with or without a start command, opens.
    fn opens(&self, generation: Option<i64>, restartable: bool) -> bool {
        generation.is_some()
            && generation == self.latest
            && (restartable || generation == self.serving)
    }
}

/// The thread's previews, oldest first, each marked whether it opens; only a member
/// who can run the thread may open one.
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
    let openable = Openable::of(&state.pool, thread).await?;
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
/// previews that recorded a start command.
pub(super) async fn restore(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    thread: Uuid,
    generation: i64,
) -> AppResult<Value> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT data FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data ? 'start' AND (data->>'generation')::bigint=(SELECT max((data->>'generation')::bigint) FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND data ? 'start' AND (data->>'generation')::bigint<$4) ORDER BY id",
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

/// Resolves `port` of `thread` for a member who can run the thread, asking for a
/// wake when the sandbox sleeps and recording the use. A thread the member cannot
/// run, a preview that does not open (see `Openable`), and an ended thread are all
/// not found.
pub(crate) async fn resolve(
    state: &AppState,
    actor: Uuid,
    thread: Uuid,
    port: u16,
) -> AppResult<Value> {
    let work: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id,project_id,conversation_id FROM team_work WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let (org, project, conversation) = work.ok_or(AppError::NotFound)?;
    let mut tx = state.pool.begin().await?;
    can_run(state, &mut tx, actor, org, project, thread)
        .await
        .map_err(|error| match error {
            AppError::Forbidden => AppError::NotFound,
            other => other,
        })?;
    let env: Option<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT phase,generation,sandbox_name FROM team_delivery_environments WHERE thread_id=$1 FOR UPDATE",
    )
    .bind(thread)
    .fetch_optional(&mut *tx)
    .await?;
    let (phase, generation, sandbox) = env.ok_or(AppError::NotFound)?;
    let openable = Openable::of(&mut *tx, thread).await?;
    let restartable: Option<bool> = sqlx::query_scalar(
        "SELECT data ? 'start' FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND (data->>'port')::bigint=$5 ORDER BY id LIMIT 1",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .bind(openable.latest)
    .bind(i64::from(port))
    .fetch_optional(&mut *tx)
    .await?;
    let opens = restartable.is_some_and(|start| openable.opens(openable.latest, start));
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
    sqlx::query("UPDATE team_delivery_environments SET last_preview_at=now(),wake_requested_at=CASE WHEN phase='suspended' THEN COALESCE(wake_requested_at,now()) ELSE wake_requested_at END WHERE thread_id=$1")
        .bind(thread)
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

/// A member pointing at "Open preview": wake the sandbox before the click.
async fn wake(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((thread, port)): Path<(Uuid, u16)>,
) -> AppResult<Json<Value>> {
    let resolved = resolve(&state, user.user_id, thread, port).await?;
    Ok(Json(json!({"ready": resolved["ready"]})))
}
