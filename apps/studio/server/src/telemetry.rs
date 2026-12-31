//! Project-authorized Signals management and standard public OTLP forwarding.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::clients::Clients,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::LazyLock, time::Duration};
use uuid::Uuid;

// Shared OTLP forwarding transport: carries no credentials; retains DNS and keep-alive pools.
static OTLP_HTTP: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
});

pub(crate) mod application;
mod browse;
pub(crate) mod exporter;
pub(crate) mod host;
mod incident_answer;
mod incident_destinations;
mod installation;
#[cfg(test)]
mod instance_scope_tests;
#[cfg(test)]
pub(crate) mod investigate_tests;
#[cfg(test)]
mod platform_source_tests;
mod sending;
#[cfg(test)]
mod settings_page_tests;
mod setup_guide;
pub(crate) mod setups;
mod signal_releases;
mod trace_errors;
mod trace_incident;
pub(crate) mod trace_snapshot;

pub(crate) use setup_guide::{
    ANOTHER, CHECK_FIRST, KnownCredentials, RepositoryChoice, admin_names, answer_above_card,
    connected_repositories, contains_token_key, drop_thread_offer, env_block, env_lines,
    full_answer_if_short, merge_order_ask, names_with, not_configured_message, setup_guide_with,
    telemetry_link,
};
#[cfg(test)]
pub(crate) use setup_guide::{GuideFacts, Repository, SetupState, receipt as guide_receipt};

pub(crate) use browse::{
    Browse, ERROR_QUERY, METRIC_QUERY, SERIES_QUERY, Search, TRACE_DETAIL_QUERY,
    TRACE_ERRORS_QUERY, TRACE_QUERY, WINDOW, browse, fix_not_deployed, read_incident, shipping_for,
    sources_for, work_for,
};
pub(crate) use incident_answer::execute as answer_incidents;
pub use installation::retire as retire_installation_projects;
pub(crate) use signal_releases::is_source_revision;
pub use signal_releases::watch::run as watch_releases;

/// Applications added from Slack: their first batch, or what to check after 24 hours.
pub async fn watch_setups(state: AppState) {
    crate::chat::slack::views::telemetry_setup::watch(state).await
}
#[cfg(test)]
pub(crate) use signal_releases::watch::tell_for_test as tell_checks_for_test;
#[cfg(test)]
pub(crate) use signal_releases::watch::waiting_for_test as watched_changes_for_test;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(crate::telemetry_grpc::router())
        .merge(crate::signal_discovery::router())
        .merge(browse::router())
        .merge(setups::router())
        .merge(incident_destinations::router())
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry",
            get(list).post(create),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/{credential}/revoke",
            post(revoke),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/issues/{issue}",
            get(issue_detail),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/incidents/{incident}/close",
            post(close_incident),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/telemetry/error-mutes",
            get(error_mutes).post(mute_error).delete(unmute_error),
        )
        .route(
            "/otlp/v1/{signal}",
            post(ingest).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
}
pub(crate) async fn scope(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    manage: bool,
) -> AppResult<(String, String)> {
    state
        .authz
        .check(
            actor,
            org,
            project,
            if manage { "manage_access" } else { "read" },
        )
        .await?;
    crate::integrations::telemetry_scope(&state.pool, org, project).await
}
pub(crate) fn private(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}
#[derive(Deserialize)]
struct Selection {
    view: Option<String>,
}
/// The record lists the Signals page reads with `?view=`. The System MCP names each one
/// (`system_mcp::signals::VIEW_PARITY`).
pub(crate) const VIEWS: [&str; 4] = ["credentials", "issues", "incidents", "inference"];

/// A Signals record list: `credentials`, `issues`, `incidents` or `inference`, only this
/// project's records.
pub(crate) async fn records(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    view: Option<&str>,
) -> AppResult<Vec<Value>> {
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    let name = match view.unwrap_or("credentials") {
        "credentials" => "telemetry/credentials",
        view if VIEWS.contains(&view) => view,
        _ => return Err(AppError::Invalid("Choose a supported Signals view.".into())),
    };
    let data = client
        .signals_read(
            &backend,
            &tenant,
            &std::iter::once("v1")
                .chain(name.split('/'))
                .collect::<Vec<_>>(),
        )
        .await?;
    Ok(data["items"]
        .as_array()
        .ok_or_else(|| {
            AppError::Unavailable(
                "Signals sent data Studio cannot read. Ask an administrator to check Signals."
                    .into(),
            )
        })?
        .iter()
        .filter(|item| item["project_id"] == backend && item["tenant_id"] == tenant)
        .cloned()
        .collect())
}
/// Where applications send telemetry: the OTLP HTTP and gRPC endpoints.
pub(crate) fn endpoints(state: &AppState) -> AppResult<Value> {
    let origin = &state.config.public_origin;
    let endpoint = format!("{}/otlp", origin.trim_end_matches('/'));
    let configured = studio_core::env::var("STUDIO_OTLP_GRPC_ORIGIN").ok();
    let grpc = grpc_endpoint(origin, configured.as_deref())?;
    Ok(json!({"endpoint":endpoint,"grpc_endpoint":grpc}))
}
async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(selection): Query<Selection>,
) -> AppResult<Response> {
    let view = selection.view.as_deref();
    let items = records(&state, user.user_id, org, project, view).await?;
    let mut data = endpoints(&state)?;
    data["items"] = json!(items);
    if view.unwrap_or("credentials") == "credentials" {
        let endpoint = data["endpoint"].as_str().unwrap_or_default();
        data["envLines"] = json!(setup_guide::env_lines(endpoint));
        let (tenant, backend) =
            crate::integrations::telemetry_scope(&state.pool, org, project).await?;
        let client = Clients::configured(org)?.within_signals_project(project);
        data["addRefusal"] = json!(add_refusal(&client, &backend, &tenant)?);
        // A row knows only its own token; the application's state covers a replaced one too.
        data["applications"] = json!(
            sending::applications(&items, chrono::Utc::now())
                .iter()
                .map(sending::Application::json)
                .collect::<Vec<_>>()
        );
    }
    Ok(private(data))
}
fn grpc_endpoint(default: &str, configured: Option<&str>) -> AppResult<String> {
    let Some(origin) = configured else {
        return Ok(default.to_owned());
    };
    let url = url::Url::parse(origin).map_err(|_| {
        AppError::Unavailable(
            "Studio cannot use the telemetry address. Ask an administrator to check it.".into(),
        )
    })?;
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
    {
        return Err(AppError::Unavailable(
            "Studio cannot use the telemetry address. Ask an administrator to check it.".into(),
        ));
    }
    Ok(origin.trim_end_matches('/').to_owned())
}
#[cfg(test)]
mod endpoint_tests {
    use super::grpc_endpoint;
    #[test]
    fn split_local_grpc_origin_excludes_credentials_and_remote_plaintext() {
        assert_eq!(
            grpc_endpoint("https://studio.example", None).unwrap(),
            "https://studio.example"
        );
        assert_eq!(
            grpc_endpoint("http://localhost:28765", Some("http://127.0.0.1:28800")).unwrap(),
            "http://127.0.0.1:28800"
        );
        for origin in [
            "http://remote.example",
            "https://secret@studio.example",
            "https://studio.example/?token=secret",
            "https://studio.example/otlp",
        ] {
            assert!(grpc_endpoint("unused", Some(origin)).is_err());
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    operation_id: Uuid,
    environment: String,
    name: String,
}
async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Create>,
) -> AppResult<Response> {
    let created = application::create(
        &state,
        user.user_id,
        org,
        project,
        &input.operation_id.to_string(),
        &input.environment,
        &input.name,
    )
    .await?;
    Ok(private(created))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Revoke {
    operation_id: Uuid,
}
async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, credential)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<Revoke>,
) -> AppResult<Response> {
    let (actor, operation) = (user.user_id, input.operation_id);
    Ok(private(
        revoke_credential(&state, actor, org, project, credential, operation).await?,
    ))
}

/// Revokes one of the project's application credentials under the member's
/// `manage_access`, once per operation. Its token stops working; this cannot be undone.
pub(crate) async fn revoke_credential(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    credential: Uuid,
    operation: Uuid,
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, true).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    let id = credential.to_string();
    // The read refuses a credential that is not this project's (`signals_scope`).
    let record = client
        .signals_read(&backend, &tenant, &["v1", "telemetry", "credentials", &id])
        .await?;
    // People add product applications only; the installer makes the others for the services
    // this platform runs.
    if record["scope"] != "product" {
        return Err(AppError::Conflict(
            "The platform uses this application, so it cannot be revoked here. Ask an installation administrator to change it.".into(),
        ));
    }
    let revoked = client
        .signals(
            &backend,
            &tenant,
            &["v1", "telemetry", "credentials", &id, "revoke"],
            &operation.to_string(),
            &json!({}),
        )
        .await?;
    // A Slack setup waiting on this key ends with it, wherever it was revoked; the watcher
    // also catches a revoke Studio did not make.
    setups::close_for_credential(state, credential).await?;
    Ok(revoked)
}

/// Why an application added to this project could not work, or `None`. A project can keep its
/// telemetry in a Signals of its own; when the public telemetry address feeds another one, a
/// token issued there is refused.
pub(crate) fn add_refusal(
    client: &Clients,
    backend: &str,
    tenant: &str,
) -> AppResult<Option<&'static str>> {
    Ok((!client.takes_public_telemetry(backend, tenant)?).then_some(
        "This project's telemetry is kept in a separate Signals, which your app cannot reach. Add the application in another project.",
    ))
}

async fn ingest(
    State(_state): State<AppState>,
    Path(signal): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    if !["logs", "traces", "metrics"].contains(&signal.as_str()) {
        return Err(AppError::NotFound);
    }
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Err(AppError::Forbidden);
    }
    let authorization = headers
        .get(header::AUTHORIZATION)
        .ok_or(AppError::Forbidden)?;
    let base = studio_core::env::var("STUDIO_SIGNALS_URL").map_err(|_| {
        AppError::Unavailable(
            "Telemetry is not set up for this installation. Ask an administrator to set it up."
                .into(),
        )
    })?;
    let url = url::Url::parse(&base).map_err(|_| {
        AppError::Unavailable(
            "Telemetry is not set up for this installation. Ask an administrator to set it up."
                .into(),
        )
    })?;
    if !["http", "https"].contains(&url.scheme())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(AppError::Unavailable(
            "Studio cannot use the telemetry address. Ask an administrator to check it.".into(),
        ));
    }
    let client = OTLP_HTTP
        .as_ref()
        .map_err(|error| anyhow::anyhow!("OTLP HTTP client unavailable: {error}"))?;
    let mut request = client
        .post(format!("{}/otlp/v1/{signal}", base.trim_end_matches('/')))
        .header(header::AUTHORIZATION, authorization);
    for key in [header::CONTENT_TYPE, header::CONTENT_ENCODING] {
        if let Some(value) = headers.get(&key) {
            request = request.header(key, value)
        }
    }
    let upstream = request.body(body).send().await.map_err(|_| {
        AppError::Unavailable(
            "The telemetry collector is unavailable. Try again in a few minutes.".into(),
        )
    })?;
    let status = StatusCode::from_u16(upstream.status().as_u16()).map_err(anyhow::Error::from)?;
    let forwarded_headers = [header::CONTENT_TYPE, header::RETRY_AFTER]
        .into_iter()
        .filter_map(|key| {
            upstream
                .headers()
                .get(&key)
                .cloned()
                .map(|value| (key, value))
        })
        .collect::<HeaderMap>();
    let mut upstream = upstream;
    let mut body = Vec::new();
    while let Some(chunk) = upstream.chunk().await.map_err(|_| {
        AppError::Unavailable("The telemetry response stopped early. Try again.".into())
    })? {
        if body.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(AppError::Unavailable(
                "The telemetry response is too large. Narrow the filter, then try again.".into(),
            ));
        }
        body.extend_from_slice(&chunk)
    }
    let mut response = (status, body).into_response();
    response.headers_mut().extend(forwarded_headers);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    Ok(response)
}

/// One issue with its finding, occurrences, incidents, investigations and resolutions.
pub(crate) async fn issue(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    issue: Uuid,
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    Clients::configured(org)?
        .within_signals_project(project)
        .signals_read(&backend, &tenant, &["v1", "issues", &issue.to_string()])
        .await
}

async fn issue_detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Response> {
    Ok(private(
        issue(&state, user.user_id, org, project, id).await?,
    ))
}

/// Closes an incident under the member's `manage_access`, once per operation.
pub(crate) async fn close(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    incident: Uuid,
    operation: Uuid,
    reason: &str,
) -> AppResult<Value> {
    let (tenant, backend) = scope(state, actor, org, project, true).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    let id = incident.to_string();
    // The read refuses an incident that is not this project's (`signals_scope`).
    client
        .signals_read(&backend, &tenant, &["v1", "incidents", &id])
        .await?;
    let result = client
        .signals(
            &backend,
            &tenant,
            &["v1", "incidents", &id, "close"],
            &operation.to_string(),
            &json!({"reason":reason}),
        )
        .await?;
    crate::chat::unfurl::mark_dirty(&state.pool, "incident", incident).await;
    Ok(result)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseIncident {
    operation_id: Uuid,
    reason: String,
}
async fn close_incident(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, incident)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<CloseIncident>,
) -> AppResult<Response> {
    let (actor, operation) = (user.user_id, input.operation_id);
    Ok(private(
        close(
            &state,
            actor,
            org,
            project,
            incident,
            operation,
            &input.reason,
        )
        .await?,
    ))
}

async fn error_mutes(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Response> {
    let (tenant, backend) = scope(&state, user.user_id, org, project, false).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    let mut result = match client
        .signals_error_mutes(&backend, &tenant, reqwest::Method::GET, None)
        .await
    {
        Ok(value) => value,
        Err(AppError::NotFound) => return Ok(private(json!({"supported":false}))),
        Err(error) => return Err(error),
    };
    error_mute_names(&state, org, &mut result).await?;
    result["supported"] = json!(true);
    result["canManage"] = json!(
        state
            .authz
            .check(user.user_id, org, project, "manage_access")
            .await
            .is_ok()
    );
    Ok(private(result))
}

async fn error_mute_names(state: &AppState, org: Uuid, value: &mut Value) -> AppResult<()> {
    let Some(items) = value["items"].as_array_mut() else {
        return Ok(());
    };
    let ids: Vec<Uuid> = items
        .iter()
        .filter_map(|item| item["muted_by"].as_str()?.parse().ok())
        .collect();
    let names: std::collections::HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT u.id, u.name FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 AND u.id=ANY($2)",
    ).bind(org).bind(ids).fetch_all(&state.pool).await.map_err(anyhow::Error::from)?.into_iter().collect();
    for item in items {
        let name = item["muted_by"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            .and_then(|id| names.get(&id));
        item["muted_by_name"] = json!(name);
    }
    Ok(())
}

pub(crate) async fn incident_error_mute(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    record: &Value,
) -> AppResult<(Value, bool)> {
    if record["scope"] != "product" || record["kind"] != "service.error_log" {
        return Ok((Value::Null, false));
    }
    let (tenant, backend) = scope(state, actor, org, project, false).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    let result = client
        .signals_error_mutes(&backend, &tenant, reqwest::Method::GET, None)
        .await;
    incident_mute_status(project, record, result)
}

fn incident_mute_status(
    project: Uuid,
    record: &Value,
    result: AppResult<Value>,
) -> AppResult<(Value, bool)> {
    let result = match result {
        Ok(result) => result,
        Err(AppError::NotFound) => return Ok((Value::Null, false)),
        Err(error @ AppError::Unavailable(_)) => {
            tracing::warn!(%error, %project, "Incident error mute unavailable");
            return Ok((Value::Null, true));
        }
        Err(error) => return Err(error),
    };
    let mute = result["items"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["issue_id"] == record["issue_id"])
        })
        .cloned()
        .unwrap_or(Value::Null);
    Ok((mute, false))
}

#[cfg(test)]
#[test]
fn incident_mute_lookup_distinguishes_unavailable_from_unmuted() {
    let project = Uuid::new_v4();
    let record = json!({"issue_id": "test-issue"});
    assert_eq!(
        incident_mute_status(project, &record, Ok(json!({"items": []}))).unwrap(),
        (Value::Null, false),
    );
    assert_eq!(
        incident_mute_status(project, &record, Err(AppError::NotFound)).unwrap(),
        (Value::Null, false),
    );
    assert_eq!(
        incident_mute_status(
            project,
            &record,
            Err(AppError::Unavailable("Signals unavailable".into())),
        )
        .unwrap(),
        (Value::Null, true),
    );
}

fn required_mute_reason(reason: Option<&str>) -> AppResult<&str> {
    reason
        .map(str::trim)
        .filter(|reason| !reason.is_empty() && reason.len() <= 1024)
        .ok_or_else(|| AppError::Invalid("Enter a reason for muting this error.".into()))
}

#[cfg(test)]
#[test]
fn error_mute_requires_a_reason() {
    assert_eq!(
        required_mute_reason(Some(" Known issue ")).unwrap(),
        "Known issue"
    );
    assert!(required_mute_reason(Some(" ")).is_err());
    assert!(required_mute_reason(None).is_err());
    assert!(required_mute_reason(Some(&"x".repeat(1025))).is_err());
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ErrorMuteChange {
    incident_id: Uuid,
    days: Option<u8>,
    reason: Option<String>,
}

async fn mute_error(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(change): Json<ErrorMuteChange>,
) -> AppResult<Response> {
    change_error_mute(&state, user.user_id, org, project, change, false).await
}

async fn unmute_error(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(change): Json<ErrorMuteChange>,
) -> AppResult<Response> {
    change_error_mute(&state, user.user_id, org, project, change, true).await
}

async fn change_error_mute(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    change: ErrorMuteChange,
    end: bool,
) -> AppResult<Response> {
    let (tenant, backend) = scope(state, actor, org, project, true).await?;
    let days = change.days.unwrap_or(7);
    if !end && !matches!(days, 1 | 7 | 30) {
        return Err(AppError::Invalid("Choose 1, 7, or 30 days.".into()));
    }
    let method = if end {
        reqwest::Method::DELETE
    } else {
        reqwest::Method::POST
    };
    let reason = if end {
        ""
    } else {
        required_mute_reason(change.reason.as_deref())?
    };
    let mut result = Clients::configured(org)?
        .within_signals_project(project)
        .signals_error_mutes(
            &backend,
            &tenant,
            method,
            Some(&json!({
                "incident_id": change.incident_id, "actor": actor, "reason": reason, "days": days,
            })),
        )
        .await?;
    error_mute_names(state, org, &mut result).await?;
    result["supported"] = json!(true);
    result["canManage"] = json!(true);
    Ok(private(result))
}

/// Starts Studio's own OTLP export when the standard OpenTelemetry variables configure it.
/// Call once inside the server's runtime, before serving.
pub fn start_own_export() {
    crate::telemetry_http::own::start();
}
