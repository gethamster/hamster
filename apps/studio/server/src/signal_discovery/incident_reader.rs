//! Reads each telemetry project's Signals events for opened incidents and hands each one to
//! `chat::incident_notice::notify`. Independent of the incident hand-off: it starts no
//! analysis, job or thread. Each project's cursor (`signals_event_cursors`, consumer
//! `incident_notices`) is claimed by a lease, so pods share the work.

use super::worker::{event_head, event_page, project_binding};
use crate::{
    AppState,
    chat::incident_notice::{self, Source},
    error::{AppError, AppResult},
    integrations::clients::Clients,
    repeated_warning::Repeats,
};
use chrono::{DateTime, Utc};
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
/// After a read no server reads the project again for this long: a little under [`TICK`], so the
/// same server's next pass is not early by the time the read took.
const REST_SECS: f64 = 25.0;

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

/// One pass over every live project with telemetry that is due. Each project is claimed by a lease on its
/// cursor, so pods share the work and nothing is held across Signals calls. Whether a project
/// has telemetry is for its binding to say: a project connected to a repository before its first
/// application has no stored scope.
pub(crate) async fn pass(state: &AppState) -> AppResult<()> {
    let projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.org_id,p.id FROM projects p \
         LEFT JOIN signals_event_cursors c ON c.project_id=p.id AND c.consumer=$1 \
         WHERE p.archived_at IS NULL AND (c.claimed_until IS NULL OR c.claimed_until<=now()) ORDER BY p.id",
    )
    .bind(CONSUMER)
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
    incident_notice::prune(&state.pool).await?;
    Ok(())
}

/// A project's cursor while this pod holds it. `until` names the lease: every statement compares
/// it, so a pod whose lease ran out and was taken over changes nothing.
struct Held {
    cursor: String,
    until: DateTime<Utc>,
}

/// The project's cursor, claimed for [`LEASE_SECS`]; `None` while another pod holds it.
/// A project seen for the first time is enrolled at the current head: older incidents are not told.
async fn claim(
    state: &AppState,
    client: &Clients,
    binding: (&str, &str),
    project: Uuid,
) -> AppResult<Option<Held>> {
    let claimed: Option<(String, DateTime<Utc>)> = sqlx::query_as(
        "UPDATE signals_event_cursors SET claimed_until=now()+make_interval(secs=>$3),updated_at=now() \
         WHERE project_id=$1 AND consumer=$2 AND (claimed_until IS NULL OR claimed_until<=now()) \
         RETURNING cursor,claimed_until",
    )
    .bind(project)
    .bind(CONSUMER)
    .bind(LEASE_SECS)
    .fetch_optional(&state.pool)
    .await?;
    if let Some((cursor, until)) = claimed {
        return Ok(Some(Held { cursor, until }));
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

/// Moves the cursor to `to` and renews the lease. False when another pod took the lease.
async fn advance(state: &AppState, project: Uuid, held: &mut Held, to: &str) -> AppResult<bool> {
    let until: Option<DateTime<Utc>> = sqlx::query_scalar(
        "UPDATE signals_event_cursors SET cursor=$4,claimed_until=now()+make_interval(secs=>$5),updated_at=now() \
         WHERE project_id=$1 AND consumer=$2 AND claimed_until=$3 RETURNING claimed_until",
    )
    .bind(project)
    .bind(CONSUMER)
    .bind(held.until)
    .bind(to)
    .bind(LEASE_SECS)
    .fetch_optional(&state.pool)
    .await?;
    let Some(until) = until else {
        return Ok(false);
    };
    held.until = until;
    to.clone_into(&mut held.cursor);
    Ok(true)
}

/// Ends the lease; the project is due again after [`REST_SECS`], for any server.
async fn release(state: &AppState, project: Uuid, held: &Held) -> AppResult<()> {
    sqlx::query(
        "UPDATE signals_event_cursors SET claimed_until=now()+make_interval(secs=>$4) WHERE project_id=$1 AND consumer=$2 AND claimed_until=$3",
    )
    .bind(project)
    .bind(CONSUMER)
    .bind(held.until)
    .bind(REST_SECS)
    .execute(&state.pool)
    .await?;
    Ok(())
}

async fn read_project(state: &AppState, org: Uuid, project: Uuid) -> AppResult<()> {
    let (tenant, backend) = match project_binding(state, org, project).await {
        // No repository and no Signals of the instance's own, or archived since the pass began.
        Err(AppError::Invalid(_) | AppError::NotFound) => return Ok(()),
        binding => binding?,
    };
    let client = Clients::configured(org)?.within_signals_project(project);
    match client.signals_read_enabled(&backend, &tenant) {
        // A repository connection without Signals.
        Ok(false) | Err(AppError::Forbidden) => return Ok(()),
        enabled => enabled?,
    };
    let source = if client.uses_private_signals(&backend, &tenant)? {
        Source::Own
    } else {
        Source::Shared
    };
    let Some(mut held) = claim(state, &client, (&tenant, &backend), project).await? else {
        return Ok(());
    };
    let binding = (tenant.as_str(), backend.as_str());
    let result = read_pages(state, &client, binding, (org, project), source, &mut held).await;
    release(state, project, &held).await?;
    result
}

async fn read_pages(
    state: &AppState,
    client: &Clients,
    (tenant, backend): (&str, &str),
    (org, project): (Uuid, Uuid),
    source: Source,
    held: &mut Held,
) -> AppResult<()> {
    for _ in 0..PAGES_PER_PASS {
        let page = match event_page(client, (tenant, backend), &held.cursor).await {
            // Signals was restored or replaced. Waiting would tell nobody anything ever again.
            Err(AppError::NotFound) if !held.cursor.is_empty() => {
                let head = event_head(client, (tenant, backend)).await?;
                if advance(state, project, held, &head).await? {
                    tracing::error!(%project,
                        "Signals no longer knows where incident notices stopped reading; they start again now, and incidents opened in between were not told");
                }
                return Ok(());
            }
            page => page?,
        };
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
            // Renewed for each incident: a page can take longer than one lease.
            let cursor = held.cursor.clone();
            if !advance(state, project, held, &cursor).await? {
                return Ok(());
            }
            incident_notice::notify(state, org, project, source, &incident).await?;
        }
        if !advance(state, project, held, &page.next_cursor).await? {
            return Ok(());
        }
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
        for other in [
            "signal.incident.recovered.v1",
            "signal.incident.closed.v1",
            "signal.incident.updated.v1",
        ] {
            assert!(!super::opened(other), "{other}");
        }
    }
}
