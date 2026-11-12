//! `signals` and `incidents`: what the Signals page shows, read and acted on under the
//! member's own project permissions for the grant's project only, through the same Studio
//! code the page uses.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    telemetry::{self, Browse, Search},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const SOURCES: &str = "signals.sources";
pub const TRACES: &str = "signals.traces";
pub const TRACE: &str = "signals.trace";
pub const METRICS: &str = "signals.metrics";
pub const SERIES: &str = "signals.series";
pub const ERRORS: &str = "signals.errors";
pub const INFERENCE: &str = "signals.inference";
pub const ISSUES: &str = "signals.issues";
pub const ISSUE: &str = "signals.issue";
pub const SUGGESTIONS: &str = "signals.suggestions";
pub const START: &str = "signals.start";
pub const INCIDENTS: &str = "incidents.list";
pub const INCIDENT: &str = "incidents.get";
pub const CLOSE: &str = "incidents.close";
pub const CREDENTIALS: &str = "signals.credentials";
pub const REVOKE: &str = "signals.revoke";

/// The only credential fields an agent sees. Never a token: Studio shows a new token once,
/// to the person, in Settings.
const CREDENTIAL_FIELDS: [&str; 6] = [
    "id",
    "name",
    "scope",
    "environment",
    "revoked_at",
    "last_received_at",
];

pub const OPERATIONS: [&str; 16] = [
    ISSUES,
    CREDENTIALS,
    REVOKE,
    SOURCES,
    TRACES,
    TRACE,
    METRICS,
    SERIES,
    ERRORS,
    INFERENCE,
    ISSUE,
    SUGGESTIONS,
    START,
    INCIDENTS,
    INCIDENT,
    CLOSE,
];

#[cfg(test)]
/// What serves one Signals page endpoint here.
pub(super) enum Parity {
    /// These MCP operations.
    Mcp(&'static [&'static str]),
    /// Deliberately not exposed, and why.
    Excluded(&'static str),
}

#[cfg(test)]
/// Every Signals page endpoint, by its path after `/projects/{project}/telemetry`, and what
/// serves it here. A test fails when the page gains an endpoint this table does not name,
/// so a new Signals feature reaches the MCP or records why it does not.
pub(super) const ENDPOINT_PARITY: &[(&str, Parity)] = &[
    (
        "",
        Parity::Mcp(&[CREDENTIALS, ISSUES, INCIDENTS, INFERENCE]),
    ),
    (
        "",
        Parity::Excluded(
            "POST adds an application and returns its token, which Supabuild shows once to the person, never to an agent",
        ),
    ),
    ("/{credential}/revoke", Parity::Mcp(&[REVOKE])),
    ("/sources", Parity::Mcp(&[SOURCES])),
    ("/traces", Parity::Mcp(&[TRACES])),
    ("/traces/{trace}", Parity::Mcp(&[TRACE])),
    ("/metrics", Parity::Mcp(&[METRICS])),
    ("/metrics/series", Parity::Mcp(&[SERIES])),
    ("/errors", Parity::Mcp(&[ERRORS])),
    ("/issues/{issue}", Parity::Mcp(&[ISSUE])),
    ("/incidents/{incident}", Parity::Mcp(&[INCIDENT])),
    ("/incidents/{incident}/work", Parity::Mcp(&[INCIDENT])),
    ("/incidents/{incident}/close", Parity::Mcp(&[CLOSE])),
    ("/suggestions", Parity::Mcp(&[SUGGESTIONS])),
    ("/suggestions/{id}/start", Parity::Mcp(&[START])),
    (
        "/investigate",
        Parity::Excluded("an agent asks Chief to investigate with create discovery"),
    ),
];

#[cfg(test)]
/// Each `?view=` list the Signals page reads, and the MCP operation that serves it.
pub(super) const VIEW_PARITY: [(&str, &str); 4] = [
    ("credentials", CREDENTIALS),
    ("issues", ISSUES),
    ("incidents", INCIDENTS),
    ("inference", INFERENCE),
];

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    if ![SUGGESTIONS, START].contains(&operation) {
        require_signals(state, grant).await?;
    }
    let id = |name: &str| {
        args[name]
            .as_str()
            .and_then(|text| Uuid::parse_str(text).ok())
            .ok_or(AppError::NotFound)
    };
    let filters: Search = args
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !matches!(name.as_str(), "traceId"))
        .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
        .collect();
    let browse = |what| telemetry::browse(state, actor, org, project, what, &filters);
    let items = |view| async move {
        let items = telemetry::records(state, actor, org, project, Some(view)).await?;
        Ok::<_, AppError>(json!({ "items": items }))
    };
    match operation {
        SOURCES => telemetry::sources_for(state, actor, org, project).await,
        TRACES => browse(Browse::Traces).await,
        TRACE => {
            let trace = args["traceId"].as_str().unwrap_or_default();
            browse(Browse::Trace(trace)).await
        }
        METRICS => browse(Browse::Metrics).await,
        SERIES => browse(Browse::MetricSeries).await,
        ERRORS => browse(Browse::Errors).await,
        INFERENCE => items("inference").await,
        ISSUES => items("issues").await,
        ISSUE => telemetry::issue(state, actor, org, project, id("issueId")?).await,
        SUGGESTIONS => crate::signal_discovery::suggestions_for(state, actor, org, project).await,
        START => {
            let suggestion = id("suggestionId")?;
            crate::signal_discovery::start_suggested(state, actor, org, project, suggestion).await
        }
        INCIDENTS => {
            let mut listed = items("incidents").await?;
            if let Some(status) = args["status"].as_str() {
                let all = listed["items"].as_array().cloned().unwrap_or_default();
                listed["items"] = all.into_iter().filter(|i| i["status"] == status).collect();
            }
            Ok(listed)
        }
        INCIDENT => {
            let incident = id("incidentId")?;
            let record = telemetry::read_incident(state, actor, org, project, incident).await?;
            let work = telemetry::work_for(state, actor, org, project, incident, &record).await?;
            Ok(json!({ "incident": record, "work": work }))
        }
        CLOSE => {
            let incident = id("incidentId")?;
            let key = args["operationId"].as_str().unwrap_or_default();
            let operation = super::tools::change_operation(CLOSE, grant, key);
            let reason = args["reason"].as_str().unwrap_or_default().trim();
            if reason.is_empty() {
                return Err(AppError::Invalid(
                    "Say why the incident is closed in body.".into(),
                ));
            }
            telemetry::close(state, actor, org, project, incident, operation, reason).await
        }
        CREDENTIALS => {
            let items = telemetry::records(state, actor, org, project, Some("credentials")).await?;
            let mut data = telemetry::endpoints(state)?;
            data["items"] = items.iter().map(credential).collect();
            Ok(data)
        }
        REVOKE => {
            let id = id("credentialId")?;
            let key = args["operationId"].as_str().unwrap_or_default();
            let operation = super::tools::change_operation(REVOKE, grant, key);
            let receipt =
                telemetry::revoke_credential(state, actor, org, project, id, operation).await?;
            Ok(credential(&receipt))
        }
        _ => Err(AppError::NotFound),
    }
}

/// A project with no Signals binding, or an installation with no Signals connection for it,
/// is not set up: say so as `not_configured`, so the agent tells the person instead of
/// retrying or following the binding's generic refusal.
async fn require_signals(state: &AppState, grant: &Grant) -> AppResult<()> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    state.authz.check(actor, org, project, "read").await?;
    let binding: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let (tenant, backend) = match binding.ok_or(AppError::NotFound)? {
        (Some(tenant), Some(backend)) if !tenant.is_empty() && !backend.is_empty() => {
            (tenant, backend)
        }
        _ => return Err(not_set_up()),
    };
    let connected = crate::integrations::clients::Clients::configured(org)
        .and_then(|clients| {
            clients
                .within_signals_project(project)
                .signals_read_enabled(&backend, &tenant)
        })
        .unwrap_or(false);
    if connected { Ok(()) } else { Err(not_set_up()) }
}

fn not_set_up() -> AppError {
    AppError::NotConfigured(
        "Signals is not set up for this project, so it has no telemetry or incidents. An administrator must set up Signals for this project.".into(),
    )
}

fn credential(record: &Value) -> Value {
    CREDENTIAL_FIELDS
        .iter()
        .map(|field| ((*field).to_owned(), record[*field].clone()))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::{ENDPOINT_PARITY, OPERATIONS, Parity, VIEW_PARITY};

    /// The Signals page's endpoint paths, after `/projects/{project}/telemetry`, read from
    /// the router sources so a new endpoint cannot be missed.
    fn page_endpoints() -> Vec<String> {
        const PREFIX: &str = "/api/v1/organizations/{org}/projects/{project}/telemetry";
        let sources = [
            include_str!("../telemetry.rs"),
            include_str!("../telemetry/browse.rs"),
            include_str!("../signal_discovery/mod.rs"),
        ];
        let mut paths = Vec::new();
        for source in sources {
            for (start, marker) in [
                (0, format!("\"{PREFIX}")),
                (0, "format!(\"{BASE}".to_owned()),
            ] {
                let mut rest = &source[start..];
                while let Some(at) = rest.find(&marker) {
                    rest = &rest[at + marker.len()..];
                    let end = rest.find('"').unwrap();
                    paths.push(rest[..end].replace("{{", "{").replace("}}", "}"));
                }
            }
        }
        paths.sort();
        paths.dedup();
        paths
    }

    #[test]
    fn the_mcp_names_every_signals_page_endpoint_and_view() {
        let endpoints = page_endpoints();
        assert!(
            endpoints.len() >= 15,
            "found the page's routes: {endpoints:?}"
        );
        for path in &endpoints {
            assert!(
                ENDPOINT_PARITY.iter().any(|(p, _)| p == path),
                "Signals page endpoint {path} has no MCP path: add one, or add it to ENDPOINT_PARITY as Excluded with why"
            );
        }
        for (path, parity) in ENDPOINT_PARITY {
            assert!(
                endpoints.iter().any(|p| p == path),
                "{path} is no longer a page endpoint"
            );
            if let Parity::Excluded(why) = parity {
                assert!(!why.is_empty(), "{path} says why it is excluded");
            }
        }
        for view in crate::telemetry::VIEWS {
            assert!(
                VIEW_PARITY.iter().any(|(v, _)| *v == view),
                "Signals view {view} has no MCP path"
            );
        }
        for operation in OPERATIONS {
            let served = ENDPOINT_PARITY
                .iter()
                .any(|(_, parity)| matches!(parity, Parity::Mcp(ops) if ops.contains(&operation)));
            assert!(served, "{operation} serves no Signals page endpoint");
        }
    }

    #[test]
    fn a_credential_never_carries_its_token() {
        let record = serde_json::json!({"id":"c1","name":"api","token":"secret","secret":"s","token_hash":"h"});
        let shown = super::credential(&record);
        assert_eq!(shown["name"], "api");
        assert!(!shown.to_string().contains("secret") && shown.get("token").is_none());
    }
}
