//! Thread holds (decision "Agents help each other's threads", phase 1, items 5-6).
//!
//! A member places a hold from the thread it affects: one Releases track, build or rollout that
//! the thread's project owns. It needs no approval and its owner hears at once; a release
//! controller counts it from its next promotion pass. Only Foundry's controller reads holds today.
//! It ends when its cause resolves (the thread closes, or its release check passes on that
//! build), when the holder, the thread's owner or a project admin lifts it, or at its backstop
//! expiry. Every place, renew, lift and end is a `hold` entry on the thread with the actor.
//! Trusted release controllers read the holds in force through [`super::holds`].
//!
//! Who may hold: a member with `execute` on the thread (never a guest or non-member), and only
//! a target of a Releases scope this Studio manages for the thread's project. The scope comes
//! from the project, never from the request, so a hold cannot reach another project or tenant.
use super::*;
use crate::agent_access::Grant;
use chrono::{DateTime, Utc};

const REASON_MAX: usize = 1000;
const LOCK: &str = "studio.thread-holds";
const SWEEP: std::time::Duration = std::time::Duration::from_secs(60);
use super::hold_terms::hours;
pub use super::hold_terms::{
    DEFAULT_HOURS_SETTING, MAX_HOURS_SETTING, backstop, cause, target, target_words,
};

/// A Releases scope the thread's project owns and this Studio manages.
#[derive(Clone, Debug)]
struct Scope {
    tenant: String,
    backend: String,
    repository: Option<String>,
}

/// The managed Releases scopes of a project: its per-repository scopes, else its own backend
/// binding, else the instance default of organization and project, each only when this Studio
/// holds the managed credential for it.
async fn scopes(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Scope>> {
    let mapped: Vec<(Option<String>, String, String)> = sqlx::query_as("SELECT repository_id,backend_tenant_id,backend_project_id FROM source_release_scopes WHERE project_id=$1 ORDER BY repository_id")
        .bind(project).fetch_all(&state.pool).await?;
    let candidates: Vec<Scope> = if mapped.is_empty() {
        let bound: Option<(Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL",
        )
        .bind(project)
        .bind(org)
        .fetch_optional(&state.pool)
        .await?;
        match bound {
            Some((Some(tenant), Some(backend))) => vec![Scope {
                tenant,
                backend,
                repository: None,
            }],
            Some((None, None)) => vec![Scope {
                tenant: org.to_string(),
                backend: project.to_string(),
                repository: None,
            }],
            _ => Vec::new(),
        }
    } else {
        mapped
            .into_iter()
            .map(|(repository, tenant, backend)| Scope {
                tenant,
                backend,
                repository,
            })
            .collect()
    };
    let mut managed = Vec::new();
    for scope in candidates {
        if client::token_for(org, &scope.tenant, &scope.backend)
            .ok()
            .flatten()
            .is_some()
        {
            managed.push(scope);
        }
    }
    Ok(managed)
}

fn pick(scopes: Vec<Scope>, repository: Option<&str>) -> AppResult<Scope> {
    if scopes.is_empty() {
        return Err(AppError::Invalid(
            "This project's releases are not managed by this Hamster instance, so it has no track, release or rollout to hold. Nothing was held. Ask about the hold in a help entry on the thread instead.".into(),
        ));
    }
    match repository {
        Some(id) => scopes
            .into_iter()
            .find(|scope| scope.repository.as_deref() == Some(id))
            .ok_or_else(|| AppError::Invalid("That repository has no Releases scope in this project. Nothing was held. Use a repositoryId from read source.".into())),
        None if scopes.len() == 1 => Ok(scopes.into_iter().next().expect("one scope")),
        None => Err(AppError::Invalid(format!(
            "This project releases from several repositories. Nothing was held. Add &repository=<repositoryId>, one of: {}.",
            scopes.iter().filter_map(|s| s.repository.clone()).collect::<Vec<_>>().join(", ")
        ))),
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    thread_id: Uuid,
    backend_tenant_id: String,
    backend_project_id: String,
    target: Value,
    cause: Value,
    holder_id: Uuid,
    holder_name: Option<String>,
    reason: String,
    placed_at: DateTime<Utc>,
    renewed_at: Option<DateTime<Utc>>,
    expires_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
    end_reason: Option<String>,
}

const COLUMNS: &str = "h.id,h.thread_id,h.backend_tenant_id,h.backend_project_id,h.target,h.cause,h.holder_id,u.name AS holder_name,h.reason,h.placed_at,h.renewed_at,h.expires_at,h.ended_at,h.end_reason";

fn at(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// The hold record of `contracts/v1/release-hold.schema.json`.
fn record(state: &AppState, row: &Row) -> Value {
    let mut hold = json!({
        "schema_version": 1,
        "hold_id": row.id,
        "tenant_id": row.backend_tenant_id,
        "project_id": row.backend_project_id,
        "target": row.target,
        "holder": {"member_id": row.holder_id, "name": row.holder_name.clone().unwrap_or_else(|| "A member".into())},
        "reason": row.reason,
        "thread": {"thread_id": row.thread_id, "url": crate::team_work::actions::thread_link(state, row.thread_id)},
        "cause": row.cause,
        "placed_at": at(row.placed_at),
        "expires_at": at(row.expires_at),
    });
    if let Some(renewed) = row.renewed_at {
        hold["renewed_at"] = json!(at(renewed));
    }
    hold
}

/// The holds in force on one Releases scope, for the controller read.
pub(crate) async fn in_force(
    state: &AppState,
    org: Uuid,
    tenant: &str,
    backend: &str,
) -> AppResult<Vec<Value>> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM release_holds h LEFT JOIN users u ON u.id=h.holder_id \
         WHERE h.org_id=$1 AND h.backend_tenant_id=$2 AND h.backend_project_id=$3 \
         AND h.ended_at IS NULL AND h.expires_at>now() ORDER BY h.placed_at,h.id LIMIT 200"
    ))
    .bind(org)
    .bind(tenant)
    .bind(backend)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.iter().map(|row| record(state, row)).collect())
}

/// The holds placed from a thread that are in force now, as its readers see them; empty for a
/// thread that holds nothing, so the thread read adds nothing then.
pub(crate) async fn in_force_on_thread(state: &AppState, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM release_holds h LEFT JOIN users u ON u.id=h.holder_id \
         WHERE h.thread_id=$1 AND h.ended_at IS NULL AND h.expires_at>now() ORDER BY h.placed_at,h.id LIMIT 50"
    ))
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.iter().map(|row| view(state, row)).collect())
}

/// A hold as a thread reader sees it: the record, whether it is in force, and how it ended.
fn view(state: &AppState, row: &Row) -> Value {
    let mut hold = record(state, row);
    let in_force = row.ended_at.is_none() && row.expires_at > Utc::now();
    hold["state"] = json!(match (&row.end_reason, in_force) {
        (Some(reason), _) => reason.as_str(),
        (None, true) => "in_force",
        (None, false) => "expired",
    });
    hold["holds"] = json!(target_words(&row.target));
    if let Some(ended) = row.ended_at {
        hold["ended_at"] = json!(at(ended));
    }
    hold
}

async fn owner(conn: &mut sqlx::PgConnection, thread: Uuid) -> AppResult<Option<Uuid>> {
    crate::thread_conversation::help::owner(conn, thread).await
}

/// One `hold` entry on the thread: who did what to which hold, addressed to who must hear.
#[allow(clippy::too_many_arguments)]
async fn entry(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    actor: Option<Uuid>,
    addressed: Vec<Uuid>,
    action: &str,
    row: &Row,
    body: Option<&str>,
    operation: String,
) -> AppResult<Uuid> {
    crate::thread_conversation::record(
        conn,
        crate::thread_conversation::Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor,
            kind: "hold",
            subject: None,
            addressed,
            body,
            data: json!({
                "holdId": row.id,
                "action": action,
                "target": row.target,
                "holds": target_words(&row.target),
                "cause": row.cause,
                "expiresAt": at(row.expires_at),
                "endReason": row.end_reason,
            }),
            operation,
        },
    )
    .await
}

fn reason(text: Option<&str>, what: &str) -> AppResult<String> {
    let text = text
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| AppError::Invalid(format!("Say why in body: {what}. Nothing was held.")))?;
    if text.chars().count() > REASON_MAX {
        return Err(AppError::Invalid(format!(
            "Keep the reason to {REASON_MAX} characters. Nothing was held."
        )));
    }
    Ok(text.to_owned())
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn operation(args: &Value) -> AppResult<&str> {
    let op =
        text(args, "operationId").ok_or_else(|| AppError::Invalid("Add ?key=<key>.".into()))?;
    crate::integrations::operations::validate_operation(op)?;
    Ok(op)
}

fn hold_id(args: &Value) -> AppResult<Uuid> {
    text(args, "holdId")
        .and_then(|id| id.parse().ok())
        .ok_or(AppError::NotFound)
}

/// The System MCP operations on a thread's holds.
pub(crate) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let thread =
        crate::integrations::external_agents::target(state, grant, args, "threadId").await?;
    match operation {
        "threads.holds" => list(state, thread).await,
        "threads.holds.place" => place(state, grant, thread, args).await,
        "threads.holds.renew" => renew(state, grant, thread, args).await,
        "threads.holds.lift" => lift(state, grant, thread, args).await,
        _ => Err(AppError::Invalid("Unsupported hold operation.".into())),
    }
}

async fn list(state: &AppState, thread: Uuid) -> AppResult<Value> {
    let rows: Vec<Row> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM release_holds h LEFT JOIN users u ON u.id=h.holder_id WHERE h.thread_id=$1 ORDER BY h.placed_at DESC,h.id LIMIT 50"
    ))
    .bind(thread)
    .fetch_all(&state.pool)
    .await?;
    let (default, most) = backstop();
    Ok(json!({
        "threadId": thread,
        "holds": rows.iter().map(|row| view(state, row)).collect::<Vec<_>>(),
        "backstop": {"defaultHours": default, "maxHours": most, "settings": [DEFAULT_HOURS_SETTING, MAX_HOURS_SETTING]},
        "guidance": format!("A hold ends when the thread closes or its release check passes, when its holder, the thread's owner or a project admin lifts it, or at expires_at: a backstop of {default} hours by default and {most} at most, for a hold nobody remembers. Renew one with a reason to keep it."),
    }))
}

/// Placing and renewing need `execute` on the thread: no guest or member without it.
async fn may_hold(state: &AppState, grant: &Grant, thread: Uuid) -> AppResult<()> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, thread, "execute")
        .await
        .map_err(|_| AppError::ForbiddenBecause("Placing or renewing a hold needs the execute permission on this thread's project. Nothing was held. Add a help entry on the thread instead.".into()))
}

/// A closed thread could never end a hold with it, so it takes no new or renewed hold.
async fn refuse_closed(conn: &mut sqlx::PgConnection, thread: Uuid) -> AppResult<()> {
    let closed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_closures WHERE thread_id=$1 AND state='closed')",
    )
    .bind(thread)
    .fetch_one(&mut *conn)
    .await?;
    if closed {
        return Err(AppError::Conflict(
            "This thread is closed, so a hold from it could never end with it. Nothing was held. Hold from the thread that carries the work now, or reopen this one first.".into(),
        ));
    }
    Ok(())
}

async fn place(state: &AppState, grant: &Grant, thread: Uuid, args: &Value) -> AppResult<Value> {
    may_hold(state, grant, thread).await?;
    let target = target(text(args, "target").unwrap_or_default())?;
    let cause = cause(text(args, "cause"))?;
    let hours = hours(args.get("hours").and_then(Value::as_i64))?;
    let why = reason(
        text(args, "reason"),
        "what is wrong and what the hold protects",
    )?;
    let op = format!("hold:{}:{}", grant.actor_id, operation(args)?);
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(&state.pool)
        .await?;
    let project = project.ok_or_else(|| {
        AppError::Invalid(
            "This thread belongs to no project, so it has no release track, build or rollout to hold. Nothing was held.".into(),
        )
    })?;
    let scope = pick(
        scopes(state, grant.org_id, project).await?,
        text(args, "repository"),
    )?;
    let mut tx = state.pool.begin().await?;
    let replay: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM release_holds WHERE operation_id=$1)")
            .bind(&op)
            .fetch_one(&mut *tx)
            .await?;
    if !replay {
        refuse_closed(&mut tx, thread).await?;
    }
    let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO release_holds(org_id,project_id,thread_id,backend_tenant_id,backend_project_id,target,cause,holder_id,reason,expires_at,operation_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,now()+make_interval(hours=>$10::int),$11) ON CONFLICT(operation_id) DO NOTHING RETURNING id")
        .bind(grant.org_id).bind(project).bind(thread).bind(&scope.tenant).bind(&scope.backend)
        .bind(&target).bind(&cause).bind(grant.actor_id).bind(&why).bind(hours as i32).bind(&op)
        .fetch_optional(&mut *tx).await?;
    let id = match inserted {
        Some(id) => id,
        None => sqlx::query_scalar(
            "SELECT id FROM release_holds WHERE operation_id=$1 AND thread_id=$2",
        )
        .bind(&op)
        .bind(thread)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            AppError::Conflict(
                "This key placed another hold. Nothing was held. Use a new key.".into(),
            )
        })?,
    };
    let row = one(&mut tx, id).await?;
    if inserted.is_some() {
        let addressed = owner(&mut tx, thread).await?.into_iter().collect();
        entry(
            &mut tx,
            grant.org_id,
            project,
            thread,
            Some(grant.actor_id),
            addressed,
            "placed",
            &row,
            Some(&why),
            format!("{op}:placed"),
        )
        .await?;
        crate::thread_conversation::take_part(
            &mut tx,
            grant.org_id,
            thread,
            grant.actor_id,
            crate::thread_conversation::Reason::Commented,
        )
        .await?;
    }
    tx.commit().await?;
    let mut hold = view(state, &row);
    hold["guidance"] = json!(
        "The hold is placed and the thread's owner heard of it. Where this instance's release controller reads holds, it counts from the next promotion pass and keeps the target where it is until the hold ends: when the thread closes or its release check passes, when it is lifted, or at expires_at, a backstop. Most controllers do not read holds yet. If you cannot tell, treat the hold as a notice and do not rely on it to stop a release. A rollout hold keeps an installed Hamster on what it runs only when that install shares its host with the release controller that reads the hold, and only for standalone-linux-x86_64 with no install named. It can take about two minutes to act. No other install follows one yet, neither a customer's own nor a hosted one. Renew it with a reason to keep it longer."
    );
    Ok(hold)
}

async fn one(conn: &mut sqlx::PgConnection, id: Uuid) -> AppResult<Row> {
    Ok(sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM release_holds h LEFT JOIN users u ON u.id=h.holder_id WHERE h.id=$1"
    ))
    .bind(id)
    .fetch_one(&mut *conn)
    .await?)
}

/// The hold on this thread, locked, with whether the actor may renew or lift it: its holder, the
/// thread's owner or a project admin.
async fn mine(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant: &Grant,
    thread: Uuid,
    id: Uuid,
) -> AppResult<(Row, Uuid, Option<Uuid>)> {
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT holder_id,project_id FROM release_holds WHERE id=$1 AND thread_id=$2 AND org_id=$3 FOR UPDATE",
    )
    .bind(id)
    .bind(thread)
    .bind(grant.org_id)
    .fetch_optional(&mut **tx)
    .await?;
    let (holder, project) = found.ok_or(AppError::NotFound)?;
    let owner = owner(tx, thread).await?;
    let admin = state
        .authz
        .check_in_tx(tx, grant.actor_id, grant.org_id, project, "manage_access")
        .await
        .is_ok();
    if grant.actor_id != holder && owner != Some(grant.actor_id) && !admin {
        return Err(AppError::ForbiddenBecause(
            "Only the hold's holder, the thread's owner or a project admin can renew or lift it. Nothing changed. Add a help entry on the thread instead.".into(),
        ));
    }
    Ok((one(tx, id).await?, project, owner))
}

async fn renew(state: &AppState, grant: &Grant, thread: Uuid, args: &Value) -> AppResult<Value> {
    let id = hold_id(args)?;
    let hours = hours(args.get("hours").and_then(Value::as_i64))?;
    let why = reason(text(args, "reason"), "why the hold is still needed")?;
    // The key names this hold too: the same key renews this hold once, and on another hold it
    // is another renewal, never a replay of this one.
    let op = format!("hold:{}:{id}:{}", grant.actor_id, operation(args)?);
    may_hold(state, grant, thread).await?;
    let mut tx = state.pool.begin().await?;
    let (_, project, owner) = mine(state, &mut tx, grant, thread, id).await?;
    // The same key renews one hold once; used on another hold it is refused, never applied.
    let earlier: Option<Option<String>> = sqlx::query_scalar(
        "SELECT data->>'holdId' FROM thread_activity WHERE org_id=$1 AND operation_id=$2",
    )
    .bind(grant.org_id)
    .bind(format!("{op}:renewed"))
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(renewed) = earlier {
        if renewed != Some(id.to_string()) {
            return Err(AppError::Conflict(
                "This key renewed another hold. Nothing changed. Use a new key.".into(),
            ));
        }
    } else {
        refuse_closed(&mut tx, thread).await?;
        // One clock: the database renews the hold only while it is still in force.
        let renewed = sqlx::query("UPDATE release_holds SET renewed_at=now(),expires_at=now()+make_interval(hours=>$2::int) WHERE id=$1 AND ended_at IS NULL AND expires_at>now()")
            .bind(id).bind(hours as i32).execute(&mut *tx).await?;
        if renewed.rows_affected() != 1 {
            return Err(AppError::Conflict("This hold has ended. Nothing changed. Place a new hold with a reason if it is still needed.".into()));
        }
        let row = one(&mut tx, id).await?;
        let addressed = [owner, Some(row.holder_id)].into_iter().flatten().collect();
        entry(
            &mut tx,
            grant.org_id,
            project,
            thread,
            Some(grant.actor_id),
            addressed,
            "renewed",
            &row,
            Some(&why),
            format!("{op}:renewed"),
        )
        .await?;
    }
    let row = one(&mut tx, id).await?;
    tx.commit().await?;
    Ok(view(state, &row))
}

async fn lift(state: &AppState, grant: &Grant, thread: Uuid, args: &Value) -> AppResult<Value> {
    let id = hold_id(args)?;
    let note = text(args, "note")
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned);
    // The key names this hold too, so the same key on another hold is another lift.
    let op = format!("hold:{}:{id}:{}", grant.actor_id, operation(args)?);
    let mut tx = state.pool.begin().await?;
    let (row, project, owner) = mine(state, &mut tx, grant, thread, id).await?;
    if row.ended_at.is_none() {
        // A hold past its backstop that the sweep has not ended yet ended there, not now.
        let ended: String = sqlx::query_scalar(
            "UPDATE release_holds SET ended_at=now(),ended_by=CASE WHEN expires_at<=now() THEN NULL ELSE $2::uuid END,end_reason=CASE WHEN expires_at<=now() THEN 'expired' ELSE 'lifted' END WHERE id=$1 RETURNING end_reason",
        )
        .bind(id)
        .bind(grant.actor_id)
        .fetch_one(&mut *tx)
        .await?;
        let row = one(&mut tx, id).await?;
        let addressed = [owner, Some(row.holder_id)].into_iter().flatten().collect();
        let (action, body) = if ended == "expired" {
            ("ended", Some("Its backstop expiry passed with no renewal."))
        } else {
            ("lifted", note.as_deref())
        };
        entry(
            &mut tx,
            grant.org_id,
            project,
            thread,
            (action == "lifted").then_some(grant.actor_id),
            addressed,
            action,
            &row,
            body,
            format!("{op}:{action}"),
        )
        .await?;
    }
    let row = one(&mut tx, id).await?;
    tx.commit().await?;
    Ok(view(state, &row))
}

/// Ends the holds whose cause is this thread when it closes. A hold caused by a release check
/// keeps waiting for that check to pass, or for its backstop.
pub(crate) async fn end_for_closed_thread(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    thread: Uuid,
) -> AppResult<()> {
    let ended: Vec<Uuid> = sqlx::query_scalar("UPDATE release_holds SET ended_at=now(),end_reason='resolved' WHERE thread_id=$1 AND ended_at IS NULL AND cause->>'kind'='thread' RETURNING id")
        .bind(thread).fetch_all(&mut **tx).await?;
    for id in ended {
        let row = one(tx, id).await?;
        let (org, project): (Uuid, Uuid) =
            sqlx::query_as("SELECT org_id,project_id FROM release_holds WHERE id=$1")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        let addressed = vec![row.holder_id];
        entry(
            tx,
            org,
            project,
            thread,
            None,
            addressed,
            "ended",
            &row,
            Some("The thread closed."),
            format!("hold:{id}:ended"),
        )
        .await?;
    }
    Ok(())
}

/// Ends holds whose backstop passed, and holds whose release check passed on their build.
/// Runs forever, one pass a minute; one Studio at a time.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(SWEEP);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = sweep(&state).await {
            tracing::warn!(%error, "Thread hold sweep pending");
        }
    }
}

pub(crate) async fn sweep(state: &AppState) -> AppResult<()> {
    let Some(alone) = crate::db_lock::Exclusive::try_take(&state.pool, LOCK).await? else {
        return Ok(());
    };
    let expired = end_where(state, "expires_at<=now()", "expired", None).await;
    alone.release().await?;
    expired?;
    // Releases is asked outside the lock, once per build; ending is idempotent per hold.
    let passed = passed_checks(state).await?;
    if passed.is_empty() {
        return Ok(());
    }
    let Some(alone) = crate::db_lock::Exclusive::try_take(&state.pool, LOCK).await? else {
        return Ok(());
    };
    let ended = end_where(state, "cause->>'kind'='check'", "resolved", Some(&passed)).await;
    alone.release().await?;
    ended
}

async fn end_where(
    state: &AppState,
    condition: &str,
    end: &str,
    ids: Option<&[Uuid]>,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let ended: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(&format!(
        "UPDATE release_holds SET ended_at=now(),end_reason=$1 WHERE ended_at IS NULL AND {condition} AND ($2::uuid[] IS NULL OR id=ANY($2)) RETURNING id,org_id,project_id,thread_id"
    ))
    .bind(end)
    .bind(ids)
    .fetch_all(&mut *tx)
    .await?;
    for (id, org, project, thread) in ended {
        let row = one(&mut tx, id).await?;
        let owner = owner(&mut tx, thread).await?;
        let addressed = [owner, Some(row.holder_id)].into_iter().flatten().collect();
        let body = if end == "expired" {
            "Its backstop expiry passed with no renewal."
        } else {
            "Its release check passed."
        };
        entry(
            &mut tx,
            org,
            project,
            thread,
            None,
            addressed,
            "ended",
            &row,
            Some(body),
            format!("hold:{id}:ended"),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// A hold caused by a release check ends when that check passed on its build and deployment
/// target, as the Releases build reports it (`releases-check-results`). A build Releases does
/// not answer for, or with no such result yet, leaves the hold to its other ends.
async fn passed_checks(state: &AppState) -> AppResult<Vec<Uuid>> {
    type Waiting = (Uuid, DateTime<Utc>, Uuid, String, String, String, String);
    type Build = (Uuid, String, String, String);
    let mut waiting: Vec<(Uuid, Build, String)> = Vec::new();
    let mut after: Option<(DateTime<Utc>, Uuid)> = None;
    // Every check-caused hold in force, oldest first, a page at a time.
    loop {
        let page: Vec<Waiting> = sqlx::query_as("SELECT id,placed_at,org_id,backend_tenant_id,backend_project_id,cause->>'build_id',cause->>'deployment_target' FROM release_holds WHERE ended_at IS NULL AND cause->>'kind'='check' AND ($1::timestamptz IS NULL OR (placed_at,id)>($1,$2)) ORDER BY placed_at,id LIMIT 50")
            .bind(after.map(|a| a.0)).bind(after.map(|a| a.1)).fetch_all(&state.pool).await?;
        let Some(last) = page.last() else {
            break;
        };
        after = Some((last.1, last.0));
        waiting.extend(
            page.into_iter()
                .map(|(id, _, org, tenant, backend, build, target)| {
                    (id, (org, tenant, backend, build), target)
                }),
        );
    }
    // One build read per build, however many holds wait on it.
    let mut builds: std::collections::HashMap<Build, Option<Value>> =
        std::collections::HashMap::new();
    for (_, build, _) in &waiting {
        if !builds.contains_key(build) {
            let read = build_read(build).await;
            builds.insert(build.clone(), read);
        }
    }
    Ok(waiting
        .into_iter()
        .filter(|(_, build, target)| {
            builds
                .get(build)
                .and_then(Option::as_ref)
                .is_some_and(|read| check_passed(read, target))
        })
        .map(|(id, _, _)| id)
        .collect())
}

/// The Releases build read, or None when Releases does not answer for it.
async fn build_read(
    (org, tenant, backend, build): &(Uuid, String, String, String),
) -> Option<Value> {
    let client = client::Client::configured(*org, tenant, backend).ok()??;
    client
        .get_segments(&["builds", build])
        .await
        .ok()
        .map(|detail| detail["build"].clone())
}

/// Whether a Releases build's check results say the check passed for a deployment target.
pub(crate) fn check_passed(build: &Value, target: &str) -> bool {
    build["check_results"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|result| result["deployment_target"] == target && result["status"] == "passed")
}

#[cfg(test)]
#[path = "thread_holds_tests.rs"]
mod tests;
