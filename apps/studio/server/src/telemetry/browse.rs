use super::{
    AppError, AppResult, AppState, Clients, CurrentUser, private, scope, signal_releases,
    trace_errors, trace_incident,
};
use crate::integrations::clients::signals_scope;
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
        .route(
            &format!("{BASE}/traces/{{trace}}/errors"),
            get(errors_of_trace),
        )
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
pub(crate) const TRACE_ERRORS_QUERY: &[&str] = &[];
pub(crate) const METRIC_QUERY: &[&str] = &["q", "cursor", "service"];
pub(crate) const ERROR_QUERY: &[&str] = &[
    "cursor",
    "service",
    "operation",
    "fingerprint",
    "cohort",
    "track",
    "code",
    "error_id",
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

pub(super) fn check_trace_id(trace: &str) -> AppResult<()> {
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
    /// The type, message and stack of the errors an application recorded in a trace.
    TraceErrors(&'a str),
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
    let clients = Clients::configured(org)?.within_signals_project(project);
    let scopes: &[&str] =
        if clients.product_telemetry(&backend, &tenant)? && !clients.reads_platform(&tenant) {
            &signals_scope::PRODUCT_SCOPES
        } else {
            &signals_scope::PLATFORM_SCOPES
        };
    let data = clients
        .signals_read(&backend, &tenant, &["v1", "telemetry", "sources"])
        .await?;
    let items = data["items"]
        .as_array()
        .ok_or_else(|| AppError::Unavailable("Signals returned invalid telemetry sources.".into()))?
        .iter()
        .filter(|item| item["tenant_id"] == tenant && item["project_id"] == backend)
        .map(|item| json!({"scope":item["scope"],"environment":item["environment"]}))
        .collect::<Vec<_>>();
    Ok(json!({"items":items,"scopes":scopes}))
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
        Browse::TraceErrors(trace) => {
            check_trace_id(trace)?;
            (
                vec!["v1", "telemetry", "traces", trace, "errors"],
                TRACE_ERRORS_QUERY,
            )
        }
        Browse::Metrics => (vec!["v1", "telemetry", "metrics"], METRIC_QUERY),
        Browse::MetricSeries => (vec!["v1", "telemetry", "metrics", "series"], SERIES_QUERY),
        Browse::Errors => (vec!["v1", "telemetry", "errors"], ERROR_QUERY),
    };
    let pinned = matches!(what, Browse::Traces | Browse::Trace(_) | Browse::Errors);
    let mut query = window(query, pinned, Utc::now());
    let details = matches!(what, Browse::TraceErrors(_));
    if details && query.entry("scope".into()).or_insert("product".into()) != "product" {
        return Err(AppError::Invalid(
            "Error details are available for Product telemetry only. Choose Product.".into(),
        ));
    }
    let query = pairs(&query, extra)?;
    let data = read(state, actor, org, project, &path, &query).await?;
    if details {
        return trace_errors::shown(&data);
    }
    Ok(data)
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

async fn errors_of_trace(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, trace)): Path<(Uuid, Uuid, String)>,
    Query(query): Query<Search>,
) -> AppResult<Response> {
    let what = Browse::TraceErrors(&trace);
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
    let link = crate::signal_discovery::incident_link(state, actor, org, project, id).await?;
    let mut work = json!({
        "releases": [],
        "analysis_outcome": link.analysis_outcome,
    });
    if link.thread_id.is_some() || link.no_start_reason.is_some() {
        work["no_start_reason"] = json!(link.no_start_reason);
    }
    if let Some(summary) = link.analysis_summary {
        work["analysis_summary"] = json!(summary);
    }
    let Some(thread) = link.thread_id else {
        match shipping_for(state, actor, org, project, incident).await {
            Ok(shipping) => work["shipping"] = shipping,
            Err(error) => {
                tracing::warn!(%error, %id, "Incident failing revision merge verification unavailable");
                work["merge_verification_unavailable"] = json!(true);
            }
        }
        return Ok(work);
    };
    work["thread_id"] = json!(thread);
    if let Some(work_state) = link.work_state {
        work["work_state"] = json!(work_state);
    }
    let environment = incident["environment"]
        .as_str()
        .ok_or_else(|| AppError::Unavailable("Incident environment is unavailable.".into()))?;
    let (shipping_result, thread_evidence_result) = tokio::join!(
        shipping_for(state, actor, org, project, incident),
        signal_releases::for_thread(state, actor, org, project, thread, environment),
    );
    match shipping_result {
        Ok(shipping) => work["shipping"] = shipping,
        Err(error) => {
            tracing::warn!(%error, %id, "Incident failing revision merge verification unavailable");
            work["merge_verification_unavailable"] = json!(true);
        }
    }
    let (fix_merge_commit, fix_merge_unavailable, releases) = match thread_evidence_result {
        Ok(evidence) => (
            evidence.fix_merge_commit,
            evidence.fix_merge_unavailable,
            evidence.releases,
        ),
        Err(error) => (None, true, Err(error)),
    };
    if let Some(commit) = fix_merge_commit {
        work["fix_merge_commit"] = json!(commit);
    }
    if fix_merge_unavailable {
        work["merge_verification_unavailable"] = json!(true);
    }
    match releases {
        Ok(releases) => work["releases"] = json!(releases),
        Err(error) => {
            tracing::warn!(%error, %id, "Incident release evidence unavailable");
            work["status"] = json!("unavailable");
        }
    }
    Ok(work)
}

/// The approved change that shipped this incident's source revisions, or `unknown`: what
/// the Signals page shows and what Chief's analysis of the incident is given.
pub(crate) async fn shipping_for(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    incident: &Value,
) -> AppResult<Value> {
    signal_releases::shipping_change(state, actor, org, project, &source_revisions(incident)).await
}

/// When `thread`'s merged change landed, if every failing source revision on `incident` is
/// a merge Studio recorded before it on that change's repository and branch: the fix has not
/// reached the failing instances yet. None when Signals' evidence does not prove that.
pub(crate) async fn fix_not_deployed(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    incident: &Value,
) -> AppResult<Option<DateTime<Utc>>> {
    // The hold judges the sample that opened the incident; later failures don't update its evidence.
    let mut revisions = Vec::new();
    for evidence in [
        &incident["evidence"]["product"],
        &incident["evidence"]["fleet"],
    ] {
        if !evidence.is_object() {
            continue;
        }
        if evidence["errors_truncated"] == true {
            return Ok(None);
        }
        let Some(errors) = evidence["errors"]
            .as_array()
            .filter(|errors| !errors.is_empty())
        else {
            return Ok(None);
        };
        for error in errors {
            let Some(revision) = error["source_revision"]
                .as_str()
                .filter(|revision| signal_releases::is_source_revision(revision))
            else {
                return Ok(None);
            };
            revisions.push(revision.to_owned());
        }
    }
    signal_releases::merged_before_fix(state, project, thread, &revisions).await
}

/// Hex source revisions on this incident's errors. Other identifiers are not revisions.
fn source_revisions(incident: &Value) -> Vec<String> {
    let mut revisions = Vec::new();
    for errors in [
        &incident["evidence"]["product"]["errors"],
        &incident["evidence"]["fleet"]["errors"],
    ] {
        let Some(errors) = errors.as_array() else {
            continue;
        };
        for error in errors {
            let Some(revision) = error["source_revision"].as_str() else {
                continue;
            };
            if signal_releases::is_source_revision(revision)
                && !revisions.iter().any(|seen| seen == revision)
            {
                revisions.push(revision.to_string());
            }
        }
    }
    revisions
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
    if input.kind == "feedback" {
        let failed = query
            .get("investigationId")
            .and_then(|id| id.parse().ok())
            .ok_or_else(|| {
                AppError::Invalid("Choose a failed investigation to try again.".into())
            })?;
        return Ok(private(
            crate::signal_discovery::retry_feedback(&state, user.user_id, org, project, failed)
                .await?,
        ));
    }
    let (tenant, backend) = scope(&state, user.user_id, org, project, false).await?;
    if Clients::configured(org)?
        .within_signals_project(project)
        .product_telemetry(&backend, &tenant)?
    {
        if query.get("scope").is_some_and(|value| value != "product") {
            return Err(AppError::Invalid(
                "Only Product telemetry can be investigated here. Choose Product.".into(),
            ));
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
            let segments = ["v1", "telemetry", "traces", &trace];
            let (data, incident) = tokio::join!(
                read(&state, user.user_id, org, project, &segments, &params),
                trace_incident::matching(&state, user.user_id, org, project, &trace, &query),
            );
            let mut data = data?;
            if let Some(data) = data.as_object_mut() {
                data.insert("incident".into(), json!(incident));
            }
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
async fn thread_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    title: &str,
    brief: &str,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
         VALUES($1,$2,$3,$3,'thread',$4)",
    )
    .bind(id)
    .bind(org)
    .bind(project)
    .bind(actor)
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
        .bind(id)
        .bind(title)
        .bind(brief)
        .execute(&mut **tx)
        .await?;
    Ok(id)
}

#[cfg(test)]
async fn approved_merge(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    actor: Uuid,
    commit: &str,
    tree: &str,
    branch: &str,
    approved: bool,
) -> anyhow::Result<()> {
    let submission = Uuid::new_v4();
    let approver = if approved { Some(actor) } else { None };
    sqlx::query(
        "INSERT INTO source_submissions(
            id, project_id, thread_id, repository_id, base_sha, head_sha, tree_sha,
            state, requested_by, approved_by, approved_at, merge_sha
         ) VALUES($1,$2,$3,$4,$5,$5,$6,'merged',$7,$8,$9,$5)",
    )
    .bind(submission)
    .bind(project)
    .bind(thread)
    .bind(repository)
    .bind(commit)
    .bind(tree)
    .bind(actor)
    .bind(approver)
    .bind(approved.then(chrono::Utc::now))
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO source_merged_revisions(
            project_id, provider, repository_id, branch_ref, commit_sha, tree_sha,
            approval_reference, merged_at
         ) VALUES($1,'our_git',$2,$3,$4,$5,$6,now())",
    )
    .bind(project)
    .bind(repository.to_string())
    .bind(branch)
    .bind(commit)
    .bind(tree)
    .bind(format!("our_git:{submission}"))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::{approved_merge, thread_row};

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
        let error_filter = Search::from([
            ("scope".into(), "system".into()),
            ("error_id".into(), "err-123".into()),
        ]);
        assert!(pairs(&error_filter, ERROR_QUERY).is_ok());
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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_incident_detail_shows_saved_analysis_outcome() -> anyhow::Result<()> {
        studio_db::test_util::isolated("signals_outcome_read", |pool| async move {
            let state = AppState {
                authz: std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
                config: std::sync::Arc::new(crate::config::Config {
                    local_auth: Default::default(),
                    federation: Default::default(),
                    bind: "127.0.0.1:0".parse()?,
                    database_url: String::new(),
                    public_origin: "http://localhost".into(),
                    web_dir: "web/dist".into(),
                    google_client_id: None,
                    google_client_secret: None,
                    bootstrap_subject: None,
                    installation: "signals-outcome-read".into(),
                    smoke_token: None,
                    local_container: false,
                    agent_oauth_clients: vec![],
                    harness_service_secret: None,
                }),
                pool,
            };
            let (actor, project, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
            let mut tx = state.pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Project owner')")
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
            for id in [project, other] {
                sqlx::query(
                    "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Signals',$3)",
                )
                .bind(id)
                .bind(org)
                .bind(format!("signals-{}", id.simple()))
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)",
                )
                .bind(id)
                .bind(org)
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            }
            let cases = [
                (Uuid::new_v4(), Some("failed"), "failed"),
                (
                    Uuid::new_v4(),
                    Some("insufficient_evidence"),
                    "insufficient_evidence",
                ),
                (Uuid::new_v4(), Some("suggested"), "suggested"),
                (Uuid::new_v4(), None, "unknown"),
            ];
            for (incident, stored, _) in cases {
                sqlx::query(
                    "INSERT INTO signals_discovery_jobs(
                        id, org_id, project_id, source_key, kind, incident_id,
                        title, summary, reference, state, analysis_outcome
                     ) VALUES($1,$2,$3,$4,'incident',$5,'Incident','','{}','started',$6)",
                )
                .bind(Uuid::new_v4())
                .bind(org)
                .bind(project)
                .bind(format!("incident:{incident}"))
                .bind(incident)
                .bind(stored)
                .execute(&mut *tx)
                .await?;
            }
            let shared = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO signals_discovery_jobs(
                    id, org_id, project_id, source_key, kind, incident_id,
                    title, summary, reference, state, analysis_outcome
                 ) VALUES($1,$2,$3,$4,'incident',$5,'Incident','','{}','started','failed')",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(other)
            .bind(format!("incident:{shared}"))
            .bind(shared)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            for (incident, _, expected) in cases {
                let work = work_for(&state, actor, org, project, incident, &json!({})).await?;
                assert_eq!(work["analysis_outcome"], expected);
                assert!(work.get("thread_id").is_none());
                assert_eq!(work["releases"], json!([]));
                assert_eq!(work["shipping"]["status"], "unknown");
                assert!(work["shipping"].get("thread_id").is_none());
            }
            let unseen = work_for(&state, actor, org, project, shared, &json!({})).await?;
            assert_eq!(unseen["analysis_outcome"], "unknown");
            let deliveries: i64 =
                sqlx::query_scalar("SELECT COUNT(*)::bigint FROM team_work")
                    .fetch_one(&state.pool)
                    .await?;
            assert_eq!(deliveries, 0);
            Ok(())
        })
        .await
    }

    #[test]
    fn source_revisions_are_only_hex_revisions_on_the_incident() {
        let incident = json!({
            "thread_id": "ee".repeat(20),
            "evidence": {
                "product": {"errors": [
                    {"source_revision": "ab".repeat(20), "release": "1.2.3"},
                    {"source_revision": "not-a-revision"},
                    {"source_revision": "ab".repeat(20)}
                ]},
                "fleet": {"errors": [{"source_revision": "cd".repeat(32)}]}
            }
        });
        assert_eq!(
            super::source_revisions(&incident),
            vec!["ab".repeat(20), "cd".repeat(32)]
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_shipping_thread_is_the_approved_change_not_a_nearby_or_issue_thread()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("signals_shipping_read", |pool| async move {
            let state = AppState {
                authz: std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
                config: std::sync::Arc::new(crate::config::Config {
                    local_auth: Default::default(),
                    federation: Default::default(),
                    bind: "127.0.0.1:0".parse()?,
                    database_url: String::new(),
                    public_origin: "http://localhost".into(),
                    web_dir: "web/dist".into(),
                    google_client_id: None,
                    google_client_secret: None,
                    bootstrap_subject: None,
                    installation: "signals-shipping-read".into(),
                    smoke_token: None,
                    local_container: false,
                    agent_oauth_clients: vec![],
                    harness_service_secret: None,
                }),
                pool,
            };
            let (actor, project) = (Uuid::new_v4(), Uuid::new_v4());
            let mut tx = state.pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Project owner')")
                .bind(actor)
                .execute(&mut *tx)
                .await?;
            let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Signals',$3)")
                .bind(project)
                .bind(org)
                .bind(format!("signals-{}", project.simple()))
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id)
                 VALUES($1,$2,$2,$1,'project',$3)",
            )
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            let repository = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO provider_connections(
                    id, tenant_id, library_id, method, slot, scope, org_id, created_by,
                    label, provider_name, profile_name, state
                 ) VALUES($1,'signals-shipping','our-git','token',$2,'organization',$3,$4,
                    'Our Git','our-git','default','active')",
            )
            .bind(repository)
            .bind(format!("source-{repository}"))
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch)
                 VALUES($1,$2,'orders/api','main')",
            )
            .bind(repository)
            .bind(project)
            .execute(&mut *tx)
            .await?;
            let ship = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "Ship title",
                "Charge once after the gateway accepts",
            )
            .await?;
            let nearby = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "Nearby title",
                "Unrelated catalog copy",
            )
            .await?;
            let issue = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "Issue title",
                "Signals incident analysis",
            )
            .await?;
            let first_ambiguous = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "First title",
                "First ambiguous brief",
            )
            .await?;
            let second_ambiguous = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "Second title",
                "Second ambiguous brief",
            )
            .await?;
            let held = thread_row(&mut tx, org, project, actor, "Held title", "Held brief").await?;
            let mismatched = thread_row(
                &mut tx,
                org,
                project,
                actor,
                "Mismatch title",
                "Mismatch brief",
            )
            .await?;
            let shipped = "11".repeat(20);
            let near = "22".repeat(20);
            let github_only = "33".repeat(20);
            let ambiguous = "44".repeat(20);
            let unapproved = "55".repeat(20);
            let tree_mismatch = "66".repeat(20);
            let tree = "aa".repeat(20);
            approved_merge(
                &mut tx,
                project,
                ship,
                repository,
                actor,
                &shipped,
                &tree,
                "refs/heads/main",
                true,
            )
            .await?;
            approved_merge(
                &mut tx,
                project,
                nearby,
                repository,
                actor,
                &near,
                &tree,
                "refs/heads/main",
                true,
            )
            .await?;
            approved_merge(
                &mut tx,
                project,
                first_ambiguous,
                repository,
                actor,
                &ambiguous,
                &tree,
                "refs/heads/main",
                true,
            )
            .await?;
            approved_merge(
                &mut tx,
                project,
                second_ambiguous,
                repository,
                actor,
                &ambiguous,
                &tree,
                "refs/heads/release",
                true,
            )
            .await?;
            approved_merge(
                &mut tx,
                project,
                held,
                repository,
                actor,
                &unapproved,
                &tree,
                "refs/heads/main",
                false,
            )
            .await?;
            approved_merge(
                &mut tx,
                project,
                mismatched,
                repository,
                actor,
                &tree_mismatch,
                &tree,
                "refs/heads/main",
                true,
            )
            .await?;
            sqlx::query(
                "UPDATE source_submissions SET tree_sha=$1
                 WHERE thread_id=$2 AND merge_sha=$3",
            )
            .bind("bb".repeat(20))
            .bind(mismatched)
            .bind(&tree_mismatch)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO source_merged_revisions(
                    project_id, provider, repository_id, branch_ref, commit_sha, tree_sha,
                    approval_reference, merged_at
                 ) VALUES($1,'github',$2,'refs/heads/main',$3,$4,'github:9',now())",
            )
            .bind(project)
            .bind(repository.to_string())
            .bind(&shipped)
            .bind(&tree)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO source_merged_revisions(
                    project_id, provider, repository_id, branch_ref, commit_sha, tree_sha,
                    approval_reference, merged_at
                 ) VALUES($1,'github',$2,'refs/heads/main',$3,$4,'github:10',now())",
            )
            .bind(project)
            .bind(repository.to_string())
            .bind(&github_only)
            .bind(&tree)
            .execute(&mut *tx)
            .await?;
            let incident = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO signals_discovery_jobs(
                    id, org_id, project_id, source_key, kind, incident_id, thread_id,
                    title, summary, reference, state, analysis_outcome
                 ) VALUES($1,$2,$3,$4,'incident',$5,$6,'Incident','','{}','started','suggested')",
            )
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(format!("incident:{incident}"))
            .bind(incident)
            .bind(issue)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            let read = async |revision: Option<&str>| {
                let evidence = match revision {
                    Some(revision) => json!({
                        "environment": "production",
                        "evidence": {"product": {"errors": [{"source_revision": revision}]}}
                    }),
                    None => json!({"environment": "production"}),
                };
                work_for(&state, actor, org, project, incident, &evidence).await
            };
            let found = read(Some(&shipped)).await?;
            assert_eq!(found["thread_id"], json!(issue));
            assert_eq!(found["shipping"]["status"], "verified");
            assert_eq!(found["shipping"]["thread_id"], json!(ship));
            assert_eq!(found["shipping"]["commit"], json!(shipped));
            assert_eq!(
                found["shipping"]["rationale"],
                "Charge once after the gateway accepts"
            );
            assert!(!found["shipping"].to_string().contains(&nearby.to_string()));
            assert!(
                !found["shipping"]
                    .to_string()
                    .contains("Unrelated catalog copy")
            );
            assert!(!found["shipping"].to_string().contains("Signals incident"));
            assert!(!found["shipping"].to_string().contains("Ship title"));
            let near_change = read(Some(&near)).await?;
            assert_eq!(near_change["shipping"]["thread_id"], json!(nearby));
            assert_ne!(near_change["shipping"]["thread_id"], json!(ship));
            assert_eq!(
                near_change["shipping"]["rationale"],
                "Unrelated catalog copy"
            );
            for revision in [
                github_only.as_str(),
                unapproved.as_str(),
                tree_mismatch.as_str(),
            ] {
                let missing = read(Some(revision)).await?;
                assert_eq!(missing["shipping"]["status"], "unknown", "{revision}");
                assert!(missing["shipping"].get("thread_id").is_none(), "{revision}");
            }
            let both = work_for(
                &state,
                actor,
                org,
                project,
                incident,
                &json!({
                    "environment": "production",
                    "evidence": {"product": {"errors": [
                        {"source_revision": shipped},
                        {"source_revision": near}
                    ]}}
                }),
            )
            .await?;
            assert_eq!(both["shipping"]["status"], "unknown");
            assert!(both["shipping"].get("thread_id").is_none());
            let split = read(Some(&ambiguous)).await?;
            assert_eq!(split["shipping"]["status"], "unknown");
            assert!(!split["shipping"].to_string().contains("First ambiguous"));
            assert!(!split["shipping"].to_string().contains("Second ambiguous"));
            let absent = read(None).await?;
            assert_eq!(absent["shipping"]["status"], "unknown");
            assert_eq!(absent["thread_id"], json!(issue));

            let reader = Uuid::new_v4();
            let access_project = Uuid::new_v4();
            let mut tx = state.pool.begin().await?;
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Incident reader')")
                .bind(reader)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(org)
                .bind(reader)
                .execute(&mut *tx)
                .await?;
            state
                .authz
                .grant_owner_in_tx(&mut tx, org, project, reader)
                .await?;
            sqlx::query(
                "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Original project',$3)",
            )
            .bind(access_project)
            .bind(org)
            .bind(format!("original-{access_project}"))
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id)
                 VALUES($1,$2,$2,$1,'project',$3)",
            )
            .bind(access_project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE our_git_repositories SET access_project_id=$1 WHERE id=$2")
                .bind(access_project)
                .bind(repository)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;

            let evidence = json!({
                "environment": "production",
                "evidence": {"product": {"errors": [{"source_revision": shipped}]}}
            });
            assert_eq!(
                crate::signal_discovery::visible_thread(&state, reader, org, Some(ship)).await?,
                Some(ship)
            );
            assert!(matches!(
                crate::source::require_our_git_access(
                    &state, reader, org, project, repository, "git_read",
                )
                .await,
                Err(AppError::Forbidden)
            ));
            let restricted = work_for(&state, reader, org, project, incident, &evidence).await?;
            assert_eq!(restricted["thread_id"], json!(issue));
            assert_eq!(restricted["analysis_outcome"], "suggested");
            assert_eq!(restricted["shipping"], json!({"status": "unknown"}));
            let authorized = work_for(&state, actor, org, project, incident, &evidence).await?;
            assert_eq!(authorized["shipping"], found["shipping"]);

            // The fix has not reached the failing instances when every failing revision is a
            // merge recorded before the thread's newest approved merge, on its repository and
            // branch. Anything else proves nothing.
            sqlx::query("UPDATE source_merged_revisions SET merged_at=now()-interval '1 day' WHERE commit_sha=$1")
                .bind(&near)
                .execute(&state.pool)
                .await?;
            let fixed_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "SELECT merged_at FROM source_merged_revisions WHERE commit_sha=$1 AND provider='our_git'",
            )
            .bind(&shipped)
            .fetch_one(&state.pool)
            .await?;
            let failing = |revisions: &[&str]| {
                json!({"evidence": {"product": {"errors": revisions.iter()
                    .map(|revision| json!({"source_revision": revision})).collect::<Vec<_>>()}}})
            };
            let not_deployed =
                async |revisions: &[&str]| super::fix_not_deployed(&state, project, ship, &failing(revisions)).await;
            assert_eq!(not_deployed(&[&near]).await?, Some(fixed_at));
            assert_eq!(not_deployed(&[&near, &near]).await?, Some(fixed_at), "a repeated revision counts once");
            assert_eq!(not_deployed(&[&near, &shipped]).await?, None, "an instance runs the fix");
            assert_eq!(not_deployed(&[&github_only]).await?, None, "not an earlier merge on the fix's branch");
            assert_eq!(not_deployed(&[]).await?, None, "no revision proves nothing");
            for product in [
                json!({"errors":[{"source_revision":near},{}]}),
                json!({"errors":[{"source_revision":near},{"source_revision":""}]}),
                json!({"errors":[{"source_revision":near},{"source_revision":"unknown"}]}),
                json!({"errors":[{"source_revision":near}],"errors_truncated":true}),
            ] {
                let record = json!({"evidence":{"product":product}});
                assert_eq!(super::fix_not_deployed(&state, project, ship, &record).await?, None, "{record}");
            }

            assert!(authorized.get("fix_merge_commit").is_none(), "the work thread has no merge");
            let mut tx = state.pool.begin().await?;
            let fix = "77".repeat(20);
            approved_merge(
                &mut tx,
                project,
                issue,
                repository,
                actor,
                &fix,
                &tree,
                "refs/heads/main",
                true,
            )
            .await?;
            sqlx::query("UPDATE source_submissions SET head_sha=$1 WHERE thread_id=$2")
                .bind("88".repeat(20))
                .bind(issue)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;

            let work = work_for(&state, actor, org, project, incident, &evidence).await?;
            assert_eq!(
                work["fix_merge_commit"],
                json!(fix),
                "use the landed commit, not the approved head"
            );
            assert_eq!(work["shipping"]["commit"], json!(shipped));
            let unreadable = work_for(&state, reader, org, project, incident, &evidence).await?;
            assert!(unreadable.get("fix_merge_commit").is_none(), "repository access is required");

            sqlx::query("UPDATE source_submissions SET thread_id=$1 WHERE thread_id=$2")
                .bind(issue)
                .bind(nearby)
                .execute(&state.pool)
                .await?;
            let ambiguous = work_for(&state, actor, org, project, incident, &evidence).await?;
            assert!(ambiguous.get("fix_merge_commit").is_none(), "two merged changes are ambiguous");

            let handoff = crate::agent_access::create_internal(
                &state, reader, project, "incident-handoff", "Incident hand-off",
            )
            .await?;
            sqlx::query(
                "UPDATE signals_discovery_jobs SET grant_id=$1,no_start_reason='capacity'
                 WHERE incident_id=$2",
            )
            .bind(handoff.id)
            .bind(incident)
            .execute(&state.pool)
            .await?;
            let recipient = work_for(&state, reader, org, project, incident, &evidence).await?;
            assert_eq!(recipient["no_start_reason"], "capacity");
            let peer = work_for(&state, actor, org, project, incident, &evidence).await?;
            assert_eq!(peer["no_start_reason"], "blocked");

            let deliveries: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM team_work")
                .fetch_one(&state.pool)
                .await?;
            assert_eq!(deliveries, 0);

            let conversation = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
                 VALUES($1,$2,$3,$4,'conversation',$5)",
            )
            .bind(conversation)
            .bind(org)
            .bind(project)
            .bind(issue)
            .bind(reader)
            .execute(&state.pool)
            .await?;

            sqlx::query(
                "INSERT INTO agent_conversations(
                    id,org_id,project_id,thread_id,creator_id,creation_operation
                 ) VALUES($1,$2,$3,$4,$5,'incident-delivery-fixture')",
            )
            .bind(conversation)
            .bind(org)
            .bind(project)
            .bind(issue)
            .bind(reader)
            .execute(&state.pool)
            .await?;
            sqlx::query(
                "INSERT INTO team_work(
                    thread_id,org_id,project_id,conversation_id,actor_id,grant_id,
                    start_operation,request_sha256,state
                 ) VALUES($1,$2,$3,$4,$5,$6,'incident-delivery-fixture',$7,'running')",
            )
            .bind(issue)
            .bind(org)
            .bind(project)
            .bind(conversation)
            .bind(reader)
            .bind(handoff.id)
            .bind("a".repeat(64))
            .execute(&state.pool)
            .await?;
            let running = work_for(&state, reader, org, project, incident, &evidence).await?;
            assert_eq!(running["work_state"], "running");
            assert!(running["no_start_reason"].is_null(), "a saved refusal no longer asks for action");

            sqlx::query("UPDATE resources SET private=true WHERE id=$1")
                .bind(issue)
                .execute(&state.pool)
                .await?;
            sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
                .bind(org)
                .execute(&state.pool)
                .await?;
            assert_eq!(
                crate::signal_discovery::visible_thread(&state, reader, org, Some(issue)).await?,
                None,
                "the reader cannot open the linked thread"
            );
            let hidden = work_for(&state, reader, org, project, incident, &evidence).await?;
            assert!(hidden.get("thread_id").is_none());
            assert!(hidden.get("work_state").is_none());
            assert!(
                hidden.get("no_start_reason").is_none(),
                "an older refusal is stale even if the reader cannot see the delivery: {hidden}"
            );

            Ok(())
        })
        .await
    }
}
