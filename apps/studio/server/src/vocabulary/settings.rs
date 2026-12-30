//! Per-project vocabulary settings: the operator pause, the capture switch, the
//! learning schedule and the counters status reports. Learning is on by default.
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

/// Hours between scheduled learning runs for a project with new evidence.
pub const CADENCE_HOURS: i32 = 6;
/// Hours between review passes over existing terms.
pub const REVIEW_HOURS: i32 = 24;

pub struct Settings {
    pub paused: bool,
    pub capture: bool,
}

/// The project's settings row, created on first use.
pub async fn ensure(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    project: Uuid,
) -> AppResult<Settings> {
    sqlx::query("INSERT INTO vocabulary_settings(project_id,org_id,next_due_at,review_due_at) VALUES($1,$2,now()+make_interval(hours=>$3),now()+make_interval(hours=>$4)) ON CONFLICT(project_id) DO NOTHING")
        .bind(project).bind(org).bind(CADENCE_HOURS).bind(REVIEW_HOURS).execute(&mut **tx).await?;
    let row = sqlx::query("SELECT paused,capture FROM vocabulary_settings WHERE project_id=$1")
        .bind(project)
        .fetch_one(&mut **tx)
        .await?;
    Ok(Settings {
        paused: row.get("paused"),
        capture: row.get("capture"),
    })
}

/// Makes a project due now for a reason that is not the schedule: a person's correction waits, or
/// its vocabulary is being bootstrapped. Scheduled runs wait; these do not.
pub async fn due_now(state: &AppState, org: Uuid, project: Uuid, reason: &str) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    ensure(&mut tx, org, project).await?;
    sqlx::query("UPDATE vocabulary_settings SET next_due_at=now(),due_reason=$2,updated_at=now() WHERE project_id=$1")
        .bind(project).bind(reason).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// An operator's or project manager's change to the pause or capture switch.
pub async fn update(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    paused: Option<bool>,
    capture: Option<bool>,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    ensure(&mut tx, org, project).await?;
    let row = sqlx::query("UPDATE vocabulary_settings SET paused=COALESCE($2,paused),capture=COALESCE($3,capture),updated_by=$4,updated_at=now() WHERE project_id=$1 RETURNING paused,capture")
        .bind(project).bind(paused).bind(capture).bind(actor).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"paused":row.get::<bool,_>("paused"),"capture":row.get::<bool,_>("capture")}))
}
