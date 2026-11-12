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

    async fn run_in_child(test: &str) -> anyhow::Result<bool> {
        const CHILD: &str = "STUDIO_SIGNALS_PERMISSION_TEST_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(test) {
            return Ok(false);
        }
        let output = tokio::process::Command::new(std::env::current_exe()?)
            .args([test, "--exact", "--ignored", "--nocapture"])
            .env(CHILD, test)
            .env_remove("STUDIO_BACKEND_CREDENTIALS_JSON")
            .env_remove("STUDIO_SIGNALS_URL")
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(true)
    }

    fn configure_signals(org: uuid::Uuid, origin: &str, token: &str) {
        let credentials = serde_json::json!({"project-events":{
            "organizationId":org,"tenantId":"tenant-events","signalsToken":token
        }});
        // SAFETY: each probe runs alone in its own child process.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
            std::env::set_var("STUDIO_SIGNALS_URL", origin);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "signals-permission-fixture-secret-long-enough",
            );
        }
    }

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

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_starting_a_suggested_thread_requires_create() -> anyhow::Result<()> {
        use crate::error::AppError;
        use crate::system_mcp::events::tests::{member, state_for};
        use serde_json::{Value, json};
        use uuid::Uuid;

        if run_in_child(
            "system_mcp::signals::tests::postgres_starting_a_suggested_thread_requires_create",
        )
        .await?
        {
            return Ok(());
        }
        let _identity = crate::identity_fixture::Fixture::start().await?;

        studio_db::test_util::isolated("signals_permissions", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Suggestion owner").await?;
            configure_signals(owner.org_id, "http://127.0.0.1:1", "suggestion-fixture-token");
            let other = member(&state, "Other project owner").await?;
            for (label, roles, may_read, may_create) in [
                ("viewer", &["Viewer"][..], true, false),
                ("commenter", &["Commenter"][..], true, false),
                ("executor", &["Executor"][..], true, false),
                ("editor", &["Editor"][..], true, true),
                ("administrator", &["Organization administrator"][..], false, false),
            ] {
                let actor = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor).bind(label).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(owner.org_id).bind(actor).execute(&pool).await?;
                for role in roles {
                    let resource = if *role == "Organization administrator" {
                        owner.org_id
                    } else {
                        owner.project_id
                    };
                    let inserted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                        .bind(Uuid::new_v4()).bind(owner.org_id).bind(resource)
                        .bind(actor).bind(role).execute(&pool).await?;
                    assert_eq!(inserted.rows_affected(), 1, "{label}: {role}");
                }
                let grant = crate::agent_access::Grant {
                    id: Uuid::new_v4(),
                    actor_id: actor,
                    ..owner.clone()
                };
                let suggestion = Uuid::new_v4();
                let incident = Uuid::new_v4();
                let foreign = Uuid::new_v4();
                for (id, org, project, kind) in [
                    (suggestion, owner.org_id, owner.project_id, "trace"),
                    (incident, owner.org_id, owner.project_id, "incident"),
                    (foreign, other.org_id, other.project_id, "trace"),
                ] {
                    sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state) VALUES($1,$2,$3,$1::text,$4,'Investigate timeout','Inspect the recorded timeout','{\"scope\":\"product\",\"traceId\":\"0123456789abcdef0123456789abcdef\"}'::jsonb,'suggested')")
                        .bind(id).bind(org).bind(project).bind(kind).execute(&pool).await?;
                }
                let snapshot = || async {
                    sqlx::query_scalar::<_, Value>(
                        "SELECT jsonb_build_object(
                            'jobs',(SELECT jsonb_agg(to_jsonb(j) ORDER BY id) FROM signals_discovery_jobs j),
                            'threads',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM workspace_threads t),
                            'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM resources r),
                            'commands',(SELECT jsonb_agg(to_jsonb(c) ORDER BY org_id,actor_id,operation_id) FROM commands c),
                            'messages',(SELECT jsonb_agg(to_jsonb(m) ORDER BY id) FROM workspace_messages m)
                        )",
                    ).fetch_one(&pool).await
                };
                let before_read = snapshot().await?;
                let read = super::execute(&state, &grant, super::SUGGESTIONS, &json!({})).await;
                if may_read {
                    let read = read?;
                    let items = read["items"].as_array().expect("suggestions list");
                    assert!(items.iter().any(|item| item["id"] == suggestion.to_string()), "{label}: {read}");
                    assert!(items.iter().all(|item| item["kind"] != "incident"), "{label}: {read}");
                    assert!(!items.iter().any(|item| item["id"] == foreign.to_string()), "{label}: {read}");
                } else {
                    assert!(matches!(read, Err(AppError::Forbidden)), "{label}: {read:?}");
                }
                assert_eq!(snapshot().await?, before_read, "{label}: listing is read-only");

                let before_start = snapshot().await?;
                let args = json!({"suggestionId":suggestion});
                let started = super::execute(&state, &grant, super::START, &args).await;
                if may_create {
                    let started = started?;
                    assert_eq!(started["id"], suggestion.to_string(), "{label}: {started}");
                    assert_eq!(started["status"], "started", "{label}: {started}");
                    let thread: Uuid = serde_json::from_value(started["thread_id"].clone())?;
                    let persisted: (String, Option<Uuid>, Option<Uuid>) = sqlx::query_as(
                        "SELECT state,start_actor_id,thread_id FROM signals_discovery_jobs WHERE id=$1",
                    ).bind(suggestion).fetch_one(&pool).await?;
                    assert_eq!(persisted, ("started".into(), Some(actor), Some(thread)), "{label}");
                    let saved: (Uuid, Uuid, String) = sqlx::query_as(
                        "SELECT r.project_id,r.creator_id,t.brief FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.id=$1",
                    ).bind(thread).fetch_one(&pool).await?;
                    assert_eq!(saved.0, owner.project_id, "{label}");
                    assert_eq!(saved.1, actor, "{label}");
                    assert!(saved.2.contains(&suggestion.to_string()), "{label}: {saved:?}");
                    let after_start = snapshot().await?;
                    let replay = super::execute(&state, &grant, super::START, &args).await?;
                    assert_eq!(replay, started, "{label}: replay");
                    assert_eq!(snapshot().await?, after_start, "{label}: replay creates nothing");
                    let foreign_start = super::execute(&state, &grant, super::START, &json!({"suggestionId":foreign})).await;
                    assert!(matches!(foreign_start, Err(AppError::NotFound)), "{label}: {foreign_start:?}");
                    assert_eq!(snapshot().await?, after_start, "{label}: foreign suggestion is unchanged");
                } else {
                    let after_start = snapshot().await?;
                    assert!(
                        matches!(started, Err(AppError::Forbidden)),
                        "{label}: signals.start returned {started:?}; before={before_start}; after={after_start}"
                    );
                    assert_eq!(after_start, before_start, "{label}: refusal changes nothing");
                }
            }
            Ok(())
        }).await
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL and TEST_SIGNALS_FIXTURE_FILE for an isolated native Signals stack"]
    async fn postgres_signals_routes_enforce_read_and_management_permissions() -> anyhow::Result<()>
    {
        use crate::error::AppError;
        use crate::system_mcp::events::tests::{member, state_for};
        use serde_json::{Value, json};
        use uuid::Uuid;

        if run_in_child("system_mcp::signals::tests::postgres_signals_routes_enforce_read_and_management_permissions").await? {
            return Ok(());
        }
        let fixture: Value =
            serde_json::from_slice(&std::fs::read(std::env::var("TEST_SIGNALS_FIXTURE_FILE")?)?)?;
        let origin = fixture["url"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Signals fixture needs url"))?
            .to_owned();
        let token = fixture["token"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Signals fixture needs token"))?
            .to_owned();
        let reset = fixture["reset_program"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Signals fixture needs reset_program"))?;
        let output = tokio::process::Command::new(reset).output().await?;
        anyhow::ensure!(
            output.status.success(),
            "Signals fixture reset: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("signals_routes", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Signals owner").await?;
            configure_signals(owner.org_id, &origin, &token);
            super::require_signals(&state, &owner).await?;
            let http = reqwest::Client::new();
            let get = |path: String| {
                let (http, origin, token) = (http.clone(), origin.clone(), token.clone());
                async move {
                    anyhow::Ok(http.get(format!("{origin}{path}"))
                        .bearer_auth(token).header("X-Tenant-ID", "tenant-events")
                        .send().await?.error_for_status()?.json::<Value>().await?)
                }
            };
            let producer: Value = http.post(format!("{origin}/v1/telemetry/credentials"))
                .bearer_auth(&token).header("X-Tenant-ID", "tenant-events")
                .header("Idempotency-Key", Uuid::new_v4().to_string())
                .json(&json!({"project_id":"project-events","scope":"product","environment":"permissions","name":"permission-telemetry"}))
                .send().await?.error_for_status()?.json().await?;
            let producer_token = producer["token"].as_str()
                .ok_or_else(|| anyhow::anyhow!("Signals did not issue the producer token"))?;
            let now = chrono::Utc::now();
            let trace_id = Uuid::new_v4().simple().to_string();
            let metric_name = format!("http.duration.{}", Uuid::new_v4().simple());
            let error_code = format!("permission-fixture-{}", Uuid::new_v4());
            let fingerprint = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let nanos = now.timestamp_nanos_opt()
                .ok_or_else(|| anyhow::anyhow!("Telemetry timestamp is out of range"))?;
            let attributes = json!([{"key":"service.name","value":{"stringValue":"permission-api"}}]);
            let trace = json!({"resourceSpans":[{
                "resource":{"attributes":attributes},
                "scopeSpans":[{"scope":{"name":"studio.permissions"},"spans":[{
                    "traceId":trace_id,"spanId":"0123456789abcdef",
                    "name":"gen_ai.client.inference","kind":3,
                    "startTimeUnixNano":(nanos-100_000_000).to_string(),"endTimeUnixNano":nanos.to_string(),
                    "attributes":[
                        {"key":"gen_ai.request.model","value":{"stringValue":"permission-model"}},
                        {"key":"gen_ai.provider.name","value":{"stringValue":"permission-provider"}},
                        {"key":"inference.outcome","value":{"stringValue":"completed"}}
                    ],"status":{"code":1}
                }]}]
            }]});
            let metric = json!({"resourceMetrics":[{
                "resource":{"attributes":attributes},
                "scopeMetrics":[{"scope":{"name":"studio.permissions"},"metrics":[{
                    "name":metric_name,"unit":"1",
                    "gauge":{"dataPoints":[{"timeUnixNano":nanos.to_string(),"asDouble":2}]}
                }]}]
            }]});
            let error = json!({"resourceLogs":[{
                "resource":{"attributes":attributes},
                "scopeLogs":[{"scope":{"name":"hamster.platform.telemetry"},"logRecords":[{
                    "timeUnixNano":nanos.to_string(),"severityNumber":17,"severityText":"ERROR",
                    "body":{"stringValue":"Permission fixture error"},
                    "attributes":[
                        {"key":"platform.error.id","value":{"stringValue":Uuid::new_v4().to_string()}},
                        {"key":"operation","value":{"stringValue":"permission-test"}},
                        {"key":"error.code","value":{"stringValue":error_code}},
                        {"key":"exception.type","value":{"stringValue":"PermissionFixture"}},
                        {"key":"exception.message","value":{"stringValue":"Permission fixture error"}},
                        {"key":"error.fingerprint","value":{"stringValue":fingerprint}},
                        {"key":"error.count","value":{"intValue":"1"}},
                        {"key":"error.first_seen","value":{"stringValue":now.to_rfc3339()}},
                        {"key":"error.last_seen","value":{"stringValue":now.to_rfc3339()}}
                    ]
                }]}]
            }]});
            for (signal, payload) in [("traces", trace), ("metrics", metric), ("logs", error)] {
                http.post(format!("{origin}/otlp/v1/{signal}"))
                    .bearer_auth(producer_token).json(&payload)
                    .send().await?.error_for_status()?;
            }
            tokio::time::timeout(std::time::Duration::from_secs(20), async {
                loop {
                    let inference = get("/v1/inference?project_id=project-events&scope=product&environment=permissions".into()).await?;
                    let metrics = get("/v1/telemetry/metrics?project_id=project-events&scope=product&environment=permissions".into()).await?;
                    let errors = get("/v1/telemetry/errors?project_id=project-events&scope=product&environment=permissions".into()).await?;
                    if inference["items"].as_array().is_some_and(|items| items.iter()
                        .any(|item| item["trace_id"] == trace_id))
                        && metrics["items"].as_array().is_some_and(|items| items.iter()
                            .any(|item| item["name"] == metric_name))
                        && errors["items"].as_array().is_some_and(|items| items.iter()
                            .any(|item| item["error_code"] == error_code))
                    {
                        break anyhow::Ok(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }).await??;
            let issues = get("/v1/issues".into()).await?;
            let incidents = get("/v1/incidents".into()).await?;
            let issue = issues["items"].as_array()
                .and_then(|items| items.iter().find(|item|
                    item["scope"] == "product" && item["project_id"] == "project-events"))
                .ok_or_else(|| anyhow::anyhow!("Signals fixture needs a Product issue for project-events"))?;
            let incident = incidents["items"].as_array()
                .and_then(|items| items.iter().find(|item|
                    item["scope"] == "product" && item["project_id"] == "project-events"
                        && item["status"] == "open"))
                .ok_or_else(|| anyhow::anyhow!("Signals fixture needs an open Product incident for project-events"))?;
            let issue: Uuid = serde_json::from_value(issue["id"].clone())?;
            let incident: Uuid = serde_json::from_value(incident["id"].clone())?;
            let suggestion = Uuid::new_v4();
            sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state) VALUES($1,$2,$3,$1::text,'trace','Inspect timeout','Inspect the recorded timeout','{\"scope\":\"product\"}','suggested')")
                .bind(suggestion).bind(owner.org_id).bind(owner.project_id).execute(&pool).await?;
            for (label, role, may_read, may_manage) in [
                ("administrator", "Organization administrator", false, false),
                ("viewer", "Viewer", true, false),
                ("steward", "Content steward", true, true),
            ] {
                let actor = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor).bind(label).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(owner.org_id).bind(actor).execute(&pool).await?;
                let resource = if role == "Organization administrator" {
                    owner.org_id
                } else {
                    owner.project_id
                };
                let inserted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                    .bind(Uuid::new_v4()).bind(owner.org_id).bind(resource)
                    .bind(actor).bind(role).execute(&pool).await?;
                assert_eq!(inserted.rows_affected(), 1, "{label}");
                let grant = crate::agent_access::Grant {
                    id: Uuid::new_v4(), actor_id: actor, ..owner.clone()
                };
                let issued: Value = http.post(format!("{origin}/v1/telemetry/credentials"))
                    .bearer_auth(&token).header("X-Tenant-ID", "tenant-events")
                    .header("Idempotency-Key", Uuid::new_v4().to_string())
                    .json(&json!({"project_id":"project-events","scope":"product","environment":"permissions","name":label}))
                    .send().await?.error_for_status()?.json().await?;
                let credential: Uuid = serde_json::from_value(issued["id"].clone())?;
                let snapshot = || async {
                    let local: Value = sqlx::query_scalar(
                        "SELECT jsonb_build_object(
                            'jobs',(SELECT jsonb_agg(to_jsonb(j) ORDER BY id) FROM signals_discovery_jobs j),
                            'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM resources r),
                            'threads',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM workspace_threads t),
                            'commands',(SELECT jsonb_agg(to_jsonb(c) ORDER BY org_id,actor_id,operation_id) FROM commands c),
                            'messages',(SELECT jsonb_agg(to_jsonb(m) ORDER BY id) FROM workspace_messages m)
                        )",
                    ).fetch_one(&pool).await?;
                    anyhow::Ok(json!({
                        "local":local,
                        "credential":get(format!("/v1/telemetry/credentials/{credential}")).await?,
                        "incident":get(format!("/v1/incidents/{incident}")).await?,
                        "issue":get(format!("/v1/issues/{issue}")).await?,
                    }))
                };
                for (operation, args, manages) in [
                    (super::REVOKE, json!({"credentialId":credential,"operationId":format!("revoke-{actor}")}), true),
                    (super::CLOSE, json!({"incidentId":incident,"operationId":format!("close-{actor}"),"reason":"Resolved the permission fixture."}), true),
                    (super::SOURCES, json!({}), false),
                    (super::TRACES, json!({"scope":"product","environment":"permissions"}), false),
                    (super::TRACE, json!({"traceId":trace_id,"scope":"product","environment":"permissions"}), false),
                    (super::METRICS, json!({"scope":"product","environment":"permissions"}), false),
                    (super::SERIES, json!({"name":metric_name,"type":"gauge","unit":"1","aggregation":"avg","scope":"product","environment":"permissions"}), false),
                    (super::ERRORS, json!({"scope":"product","environment":"permissions"}), false),
                    (super::INFERENCE, json!({}), false),
                    (super::ISSUES, json!({}), false),
                    (super::ISSUE, json!({"issueId":issue}), false),
                    (super::CREDENTIALS, json!({}), false),
                    (super::SUGGESTIONS, json!({}), false),
                    (super::START, json!({"suggestionId":suggestion}), false),
                    (super::INCIDENTS, json!({}), false),
                    (super::INCIDENT, json!({"incidentId":incident}), false),
                ] {
                    if may_read && operation == super::START {
                        continue;
                    }
                    let before = snapshot().await?;
                    let result = super::execute(&state, &grant, operation, &args).await;
                    let after = snapshot().await?;
                    if (manages && !may_manage) || !may_read {
                        assert!(matches!(result, Err(AppError::Forbidden)),
                            "{label}: {operation} returned {result:?}; before={before}; after={after}");
                        assert_eq!(after, before, "{label}: {operation} refusal changes nothing");
                    } else {
                        let result = result?;
                        if manages {
                            if operation == super::REVOKE {
                                assert_eq!(result["id"], credential.to_string());
                                assert!(result.get("token").is_none());
                                assert!(!after["credential"]["revoked_at"].is_null());
                                assert_ne!(after["credential"], before["credential"]);
                                assert_eq!(after["incident"], before["incident"]);
                            } else {
                                assert_eq!(result["id"], incident.to_string());
                                assert_eq!(after["incident"]["status"], "closed");
                                assert_eq!(after["incident"]["closure_reason"], "Resolved the permission fixture.");
                                assert_ne!(after["incident"], before["incident"]);
                                assert_eq!(after["credential"], before["credential"]);
                            }
                            assert_eq!(after["local"], before["local"]);
                        } else {
                            match operation {
                                super::SOURCES => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["scope"] == "product" && item["environment"] == "permissions"),
                                    "{label}: {operation}: {result}"),
                                super::TRACES => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["trace_id"] == trace_id),
                                    "{label}: {operation}: {result}"),
                                super::TRACE => {
                                    assert_eq!(result["trace_id"], trace_id);
                                    assert!(result["spans"].as_array().unwrap().iter()
                                        .any(|span| span["span_id"] == "0123456789abcdef"
                                            && span["operation"] == "gen_ai.client.inference"),
                                        "{label}: {operation}: {result}");
                                }
                                super::METRICS => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["name"] == metric_name && item["type"] == "gauge"),
                                    "{label}: {operation}: {result}"),
                                super::SERIES => assert!(result["series"].as_array().unwrap().iter()
                                    .any(|series| series["points"].as_array().unwrap().iter()
                                        .any(|point| point["value"] == json!(2))),
                                    "{label}: {operation}: {result}"),
                                super::ERRORS => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["error_code"] == error_code
                                        && item["fingerprint"] == fingerprint),
                                    "{label}: {operation}: {result}"),
                                super::INFERENCE => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["trace_id"] == trace_id
                                        && item["model"] == "permission-model"),
                                    "{label}: {operation}: {result}"),
                                super::ISSUES => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["id"] == issue.to_string()),
                                    "{label}: {operation}: {result}"),
                                super::INCIDENTS => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["id"] == incident.to_string()),
                                    "{label}: {operation}: {result}"),
                                super::SUGGESTIONS => assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["id"] == suggestion.to_string()),
                                    "{label}: {operation}: {result}"),
                                super::ISSUE => assert_eq!(result["issue"]["id"], issue.to_string()),
                                super::INCIDENT => assert_eq!(result["incident"]["id"], incident.to_string()),
                                _ => assert!(result["items"].is_array(), "{label}: {operation}: {result}"),
                            }
                            if operation == super::CREDENTIALS {
                                assert!(result["items"].as_array().unwrap().iter()
                                    .any(|item| item["id"] == credential.to_string()));
                                assert!(!result.to_string().contains(issued["token"].as_str().unwrap()));
                            }
                            assert_eq!(after, before, "{label}: {operation} is read-only");
                        }
                    }
                }
            }
            Ok(())
        }).await
    }
}
