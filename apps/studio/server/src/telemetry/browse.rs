use super::{AppError, AppResult, AppState, Clients, CurrentUser, private, scope, signal_releases};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    response::Response,
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) fn router() -> Router<AppState> {
    const BASE: &str = "/api/v1/organizations/{org}/projects/{project}/telemetry";
    Router::new()
        .route(&format!("{BASE}/sources"), get(sources))
        .route(&format!("{BASE}/traces"), get(traces))
        .route(&format!("{BASE}/traces/{{trace}}"), get(trace))
        .route(&format!("{BASE}/metrics"), get(metrics))
        .route(&format!("{BASE}/errors"), get(errors))
        .route(&format!("{BASE}/metrics/series"), get(metric_series))
        .route(&format!("{BASE}/incidents/{{incident}}"), get(incident))
        .route(
            &format!("{BASE}/incidents/{{incident}}/work"),
            get(incident_work),
        )
        .route(&format!("{BASE}/investigate"), post(investigate))
}

pub(crate) const WINDOW: &[&str] = &["start", "end", "scope", "environment"];
pub(crate) const TRACE_QUERY: &[&str] = &["q", "cursor", "service", "status", "min_duration_ms"];
pub(crate) const TRACE_DETAIL_QUERY: &[&str] = &["cursor"];
pub(crate) const METRIC_QUERY: &[&str] = &["q", "cursor", "service"];
pub(crate) const ERROR_QUERY: &[&str] = &[
    "cursor",
    "service",
    "operation",
    "fingerprint",
    "cohort",
    "track",
    "code",
];
pub(crate) const SERIES_QUERY: &[&str] = &[
    "name",
    "type",
    "unit",
    "service",
    "aggregation",
    "attribute",
    "attribute_value",
    "group_by",
];

pub(crate) type Search = BTreeMap<String, String>;

fn pairs<'a>(query: &'a Search, extra: &[&str]) -> AppResult<Vec<(&'a str, &'a str)>> {
    query
        .iter()
        .map(|(key, value)| {
            if !(WINDOW.contains(&key.as_str()) || extra.contains(&key.as_str()))
                || value.len() > 2048
            {
                return Err(AppError::Invalid(
                    "Choose a supported telemetry filter.".into(),
                ));
            }
            Ok((key.as_str(), value.as_str()))
        })
        .collect()
}

fn check_trace_id(trace: &str) -> AppResult<()> {
    if trace.len() != 32
        || !trace.bytes().all(|b| b.is_ascii_hexdigit())
        || trace.bytes().all(|b| b == b'0')
    {
        return Err(AppError::Invalid("Enter a valid trace ID.".into()));
    }
    Ok(())
}

async fn read(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    path: &[&str],
    query: &[(&str, &str)],
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    Clients::configured(org)?
        .within_signals_project(project)
        .signals_read_query(&backend, &tenant, path, query)
        .await
}

/// One Signals telemetry read the Signals page makes.
pub(crate) enum Browse<'a> {
    Traces,
    Trace(&'a str),
    Metrics,
    MetricSeries,
    Errors,
}

/// The project's telemetry sources: each `scope` and `environment` it receives.
pub(crate) async fn sources_for(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    let data = Clients::configured(org)?
        .within_signals_project(project)
        .signals_read(&backend, &tenant, &["v1", "telemetry", "sources"])
        .await?;
    let items = data["items"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Signals returned invalid telemetry sources.".into()))?
        .iter()
        .filter(|item| item["tenant_id"] == tenant && item["project_id"] == backend)
        .map(|item| json!({"scope":item["scope"],"environment":item["environment"]}))
        .collect::<Vec<_>>();
    Ok(json!({"items":items}))
}

/// Traces, metrics or errors under the member's project read, with only the filters the
/// Signals page offers.
pub(crate) async fn browse(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    what: Browse<'_>,
    query: &Search,
) -> AppResult<Value> {
    let (path, extra): (Vec<&str>, &[&str]) = match what {
        Browse::Traces => (vec!["v1", "telemetry", "traces"], TRACE_QUERY),
        Browse::Trace(trace) => {
            check_trace_id(trace)?;
            (vec!["v1", "telemetry", "traces", trace], TRACE_DETAIL_QUERY)
        }
        Browse::Metrics => (vec!["v1", "telemetry", "metrics"], METRIC_QUERY),
        Browse::MetricSeries => (vec!["v1", "telemetry", "metrics", "series"], SERIES_QUERY),
        Browse::Errors => (vec!["v1", "telemetry", "errors"], ERROR_QUERY),
    };
    let pinned = matches!(what, Browse::Traces | Browse::Trace(_) | Browse::Errors);
    let query = window(query, pinned, Utc::now());
    let query = pairs(&query, extra)?;
    read(state, actor, org, project, &path, &query).await
}

/// The window Signals accepts: an `end` after now reads up to now, since Signals refuses a
/// window that ends in the future. A trace or error cursor carries its own window, and
/// Signals refuses a page whose window differs from it, so a paged read sends none.
fn window(query: &Search, pinned: bool, now: DateTime<Utc>) -> Search {
    let mut query = query.clone();
    if pinned && query.contains_key("cursor") {
        query.remove("start");
        query.remove("end");
    } else if let Some(end) = query
        .get("end")
        .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
        && end > now
    {
        query.insert(
            "end".into(),
            now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        );
    }
    query
}

async fn sources(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        sources_for(&state, user.user_id, org, project).await?,
    ))
}

async fn traces(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let data = browse(&state, user.user_id, org, project, Browse::Traces, &query).await?;
    Ok(private(data))
}

async fn trace(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, trace)): Path<(Uuid, Uuid, String)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let what = Browse::Trace(&trace);
    let data = browse(&state, user.user_id, org, project, what, &query).await?;
    Ok(private(data))
}

async fn metrics(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let data = browse(&state, user.user_id, org, project, Browse::Metrics, &query).await?;
    Ok(private(data))
}

async fn errors(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let data = browse(&state, user.user_id, org, project, Browse::Errors, &query).await?;
    Ok(private(data))
}

async fn metric_series(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let what = Browse::MetricSeries;
    let data = browse(&state, user.user_id, org, project, what, &query).await?;
    Ok(private(data))
}

pub(crate) async fn read_incident(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    let value = Clients::configured(org)?
        .within_signals_project(project)
        .signals_read(&backend, &tenant, &["v1", "incidents", &id.to_string()])
        .await?;
    if value["tenant_id"] != tenant
        || value["project_id"] != backend
        || value["id"] != id.to_string()
    {
        return Err(AppError::NotFound);
    }
    Ok(value)
}

async fn incident(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        read_incident(&state, user.user_id, org, project, id).await?,
    ))
}

/// The thread working on an incident and its release evidence, as the Signals page shows it.
pub(crate) async fn work_for(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    incident: &Value,
) -> AppResult<Value> {
    let Some(thread) =
        crate::signal_discovery::incident_thread(state, actor, org, project, id).await?
    else {
        return Ok(json!({"releases":[]}));
    };
    let environment = incident["environment"]
        .as_str()
        .ok_or_else(|| AppError::Unavailable("Incident environment is unavailable.".into()))?;
    match signal_releases::for_thread(state, actor, org, project, thread, environment).await {
        Ok(releases) => Ok(json!({"thread_id":thread,"releases":releases})),
        Err(error) => {
            tracing::warn!(%error, %id, "Incident release evidence unavailable");
            Ok(json!({"thread_id":thread,"releases":[],"status":"unavailable"}))
        }
    }
}

async fn incident_work(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    let incident = read_incident(&state, user.user_id, org, project, id).await?;
    Ok(private(
        work_for(&state, user.user_id, org, project, id, &incident).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Investigate {
    operation_id: Uuid,
    kind: String,
    evidence: Search,
}

async fn investigate(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Investigate>,
) -> AppResult<Response> {
    state
        .authz
        .check(user.user_id, org, project, "create")
        .await?;
    let mut query = input.evidence;
    let (tenant, backend) = scope(&state, user.user_id, org, project, false).await?;
    if Clients::configured(org)?
        .within_signals_project(project)
        .product_telemetry(&backend, &tenant)?
    {
        if query.get("scope").is_some_and(|value| value != "product") {
            return Err(AppError::Forbidden);
        }
        query.insert("scope".into(), "product".into());
    }
    for field in ["start", "end"] {
        let value = query
            .get(field)
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .ok_or_else(|| AppError::Invalid("Choose a time range to investigate.".into()))?;
        query.insert(field.into(), value.with_timezone(&Utc).to_rfc3339());
    }
    let (reference, evidence) = match input.kind.as_str() {
        "trace" => {
            let trace = query
                .remove("traceId")
                .ok_or_else(|| AppError::Invalid("Choose a trace to investigate.".into()))?;
            check_trace_id(&trace)?;
            let params = pairs(&query, &[])?;
            let mut data = read(
                &state,
                user.user_id,
                org,
                project,
                &["v1", "telemetry", "traces", &trace],
                &params,
            )
            .await?;
            if let Some(spans) = data["spans"].as_array_mut()
                && spans.len() > 24
            {
                spans.truncate(24);
                data["sample_truncated"] = json!(true);
            }
            data.as_object_mut()
                .map(|object| object.remove("next_cursor"));
            query.insert("traceId".into(), trace);
            (
                serde_json::to_value(&query).map_err(anyhow::Error::from)?,
                data,
            )
        }
        "metric" => {
            let params = pairs(&query, SERIES_QUERY)?;
            let mut data = read(
                &state,
                user.user_id,
                org,
                project,
                &["v1", "telemetry", "metrics", "series"],
                &params,
            )
            .await?;
            let mut truncated = false;
            if let Some(series) = data["series"].as_array_mut() {
                truncated = series.len() > 4;
                series.truncate(4);
                for item in series {
                    if let Some(points) = item["points"].as_array_mut()
                        && points.len() > 48
                    {
                        let stride = points.len().div_ceil(48);
                        *points = points.iter().step_by(stride).cloned().collect();
                        truncated = true;
                    }
                }
            }
            data["sample_truncated"] = json!(truncated);
            data.as_object_mut()
                .map(|object| object.remove("attributes"));
            (
                serde_json::to_value(&query).map_err(anyhow::Error::from)?,
                data,
            )
        }
        _ => {
            return Err(AppError::Invalid(
                "Choose a trace or metric to investigate.".into(),
            ));
        }
    };
    let item = crate::signal_discovery::investigate(
        &state,
        user.user_id,
        org,
        project,
        input.operation_id,
        &input.kind,
        reference,
        evidence,
    )
    .await?;
    Ok(private(item))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_cannot_supply_upstream_scope_or_other_query_keys() {
        let allowed = Search::from([
            ("scope".into(), "product".into()),
            ("q".into(), "load".into()),
        ]);
        assert!(pairs(&allowed, TRACE_QUERY).is_ok());
        for key in ["project_id", "tenant_id", "query", "sourceId"] {
            assert!(pairs(&Search::from([(key.into(), "foreign".into())]), TRACE_QUERY).is_err());
        }
        assert!(check_trace_id("00000000000000000000000000000000").is_err());
        assert!(check_trace_id("12345678123456781234567812345678").is_ok());
    }

    #[test]
    fn a_window_reads_up_to_now_and_a_cursor_keeps_its_own_window() {
        let now = DateTime::parse_from_rfc3339("2026-11-11T08:52:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let search = |pairs: &[(&str, &str)]| -> Search {
            pairs
                .iter()
                .map(|(k, v)| ((*k).into(), (*v).into()))
                .collect()
        };
        let future = search(&[
            ("start", "2026-11-11T08:00:00Z"),
            ("end", "2026-11-11T12:00:00Z"),
        ]);
        let clamped = window(&future, true, now);
        assert_eq!(clamped["end"], "2026-11-11T08:52:00.000000000Z");
        assert_eq!(clamped["start"], "2026-11-11T08:00:00Z");
        let past = search(&[("end", "2026-11-11T08:00:00Z")]);
        assert_eq!(window(&past, true, now), past);
        let mut paged = future.clone();
        paged.insert("cursor".into(), "abc".into());
        let sent = window(&paged, true, now);
        assert!(!sent.contains_key("start") && !sent.contains_key("end"));
        assert_eq!(window(&paged, false, now)["end"], clamped["end"]);
    }
}
