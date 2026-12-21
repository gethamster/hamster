//! Reads each telemetry project's Signals events for opened incidents and hands each one to
//! `chat::incident_notice::notify`. Independent of the incident hand-off: it starts no
//! analysis, job or thread. Each project's cursor (`signals_event_cursors`, consumer
//! `incident_notices`) is claimed by a lease, so pods share the work.

use super::worker::{event_head, event_page, project_binding};
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients::Clients,
    repeated_warning::Repeats,
};
use serde_json::Value;
use std::time::Duration;
use tokio::task::JoinHandle;
use uuid::Uuid;

const TICK: Duration = Duration::from_secs(30);
/// Pages read per project per pass; the rest waits for the next pass.
const PAGES_PER_PASS: usize = 10;
const OPENED: &str = "signal.incident.opened.v1";
/// This reader's row in `signals_event_cursors`.
const CONSUMER: &str = "incident_notices";
/// How long one pod holds a project's cursor while it reads.
const LEASE_SECS: f64 = 120.0;

static FAILURES: Repeats<Uuid> = Repeats::new();

pub fn start(state: AppState) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            if let Err(error) = pass(&state).await {
                tracing::warn!(%error, "incident notices could not read projects");
            }
        }
    })
}

/// One pass over every live telemetry project. Each project is claimed by a lease on its
/// cursor, so pods share the work and nothing is held across Signals calls.
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    let projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT p.org_id,p.id FROM project_telemetry_scopes s \
         JOIN projects p ON p.id=s.project_id AND p.archived_at IS NULL",
    )
    .fetch_all(&state.pool)
    .await?;
    for (org, project) in projects {
        match read_project(state, org, project).await {
            Ok(()) => {
                if FAILURES.recovered(&project) {
                    tracing::info!(%project, "incident notices read the project again");
                }
            }
            Err(error) => {
                if FAILURES.failed(project, &error.to_string()) {
                    tracing::warn!(%project, %error,
                        "incident notices wait for this project; logged again when the error changes");
                }
            }
        }
    }
    crate::chat::incident_notice::prune(&state.pool).await?;
    Ok(())
}

/// The project's cursor, claimed for [`LEASE_SECS`]; `None` while another pod holds it.
/// A project seen for the first time is enrolled at the current head: older incidents are not told.
async fn claim(state: &AppState, client: &Clients, binding: (&str, &str), project: Uuid) -> AppResult<Option<String>> {
    let claimed: Option<String> = sqlx::query_scalar(
        "UPDATE signals_event_cursors SET claimed_until=now()+make_interval(secs=>$3),updated_at=now() \
         WHERE project_id=$1 AND consumer=$2 AND (claimed_until IS NULL OR claimed_until<=now()) \
         RETURNING cursor",
    )
    .bind(project)
    .bind(CONSUMER)
    .bind(LEASE_SECS)
    .fetch_optional(&state.pool)
    .await?;
    if claimed.is_some() {
        return Ok(claimed);
    }
    let enrolled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM signals_event_cursors WHERE project_id=$1 AND consumer=$2)",
    )
    .bind(project)
    .bind(CONSUMER)
    .fetch_one(&state.pool)
    .await?;
    if !enrolled {
        let head = event_head(client, binding).await?;
        sqlx::query(
            "INSERT INTO signals_event_cursors(project_id,consumer,cursor) VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
        )
        .bind(project)
        .bind(CONSUMER)
        .bind(&head)
        .execute(&state.pool)
        .await?;
    }
    Ok(None)
}

/// Moves the cursor while this pod still holds the lease, and keeps the lease.
async fn advance(state: &AppState, project: Uuid, from: &str, to: &str) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE signals_event_cursors SET cursor=$4,claimed_until=now()+make_interval(secs=>$5),updated_at=now() \
         WHERE project_id=$1 AND consumer=$2 AND cursor=$3",
    )
    .bind(project)
    .bind(CONSUMER)
    .bind(from)
    .bind(to)
    .bind(LEASE_SECS)
    .execute(&state.pool)
    .await?
    .rows_affected()
        == 1)
}

async fn release(state: &AppState, project: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE signals_event_cursors SET claimed_until=NULL WHERE project_id=$1 AND consumer=$2")
        .bind(project)
        .bind(CONSUMER)
        .execute(&state.pool)
        .await?;
    Ok(())
}

async fn read_project(state: &AppState, org: Uuid, project: Uuid) -> AppResult<()> {
    let (tenant, backend) = project_binding(state, org, project).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    if !client.product_telemetry(&backend, &tenant)? {
        return Ok(());
    }
    let Some(cursor) = claim(state, &client, (&tenant, &backend), project).await? else {
        return Ok(());
    };
    let result = read_pages(state, &client, (&tenant, &backend), org, project, cursor).await;
    release(state, project).await?;
    result
}

async fn read_pages(
    state: &AppState,
    client: &Clients,
    (tenant, backend): (&str, &str),
    org: Uuid,
    project: Uuid,
    mut cursor: String,
) -> AppResult<()> {
    for _ in 0..PAGES_PER_PASS {
        let page = event_page(client, (tenant, backend), &cursor).await?;
        if page.items.is_empty() {
            break;
        }
        for event in page.items.iter().filter(|e| opened(&e.event_type)) {
            let Some(id) = event.payload["incident_id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
            else {
                continue;
            };
            // A failed read stops the cursor here; the next pass reads the page again and the
            // notices already sent are not sent twice.
            let incident = match client
                .signals_read(backend, tenant, &["v1", "incidents", &id.to_string()])
                .await
            {
                Ok(incident) => incident,
                Err(AppError::NotFound) => continue,
                Err(error) => return Err(error),
            };
            if !same_incident(&incident, id, tenant, backend) {
                return Err(AppError::Forbidden);
            }
            crate::chat::incident_notice::notify(state, org, project, &incident).await?;
        }
        if !advance(state, project, &cursor, &page.next_cursor).await? {
            return Ok(());
        }
        cursor = page.next_cursor;
    }
    Ok(())
}

/// Only an opened incident is told: recovery and close events send nothing.
pub(crate) fn opened(event_type: &str) -> bool {
    event_type == OPENED
}

fn same_incident(incident: &Value, id: Uuid, tenant: &str, backend: &str) -> bool {
    incident["id"] == id.to_string()
        && incident["project_id"] == backend
        && incident["tenant_id"] == tenant
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_opened_events_are_told() {
        assert!(super::opened("signal.incident.opened.v1"));
        for other in ["signal.incident.recovered.v1", "signal.incident.closed.v1", "signal.incident.updated.v1"] {
            assert!(!super::opened(other), "{other}");
        }
    }
}
