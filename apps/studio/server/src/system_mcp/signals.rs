//! `signals` and `incidents`: what the Signals page shows, read and acted on under the
//! member's own project permissions for the grant's project only, through the same Studio
//! code the page uses.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    telemetry::{self, Browse, KnownCredentials, Search},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const SOURCES: &str = "signals.sources";
pub const TRACES: &str = "signals.traces";
pub const TRACE: &str = "signals.trace";
pub const TRACE_ERRORS: &str = "signals.trace_errors";
pub const METRICS: &str = "signals.metrics";
pub const SERIES: &str = "signals.series";
pub const ERRORS: &str = "signals.errors";
pub const ERROR: &str = "signals.error";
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

pub const OPERATIONS: [&str; 18] = [
    ISSUES,
    CREDENTIALS,
    REVOKE,
    SOURCES,
    TRACES,
    TRACE,
    TRACE_ERRORS,
    METRICS,
    SERIES,
    ERRORS,
    ERROR,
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
        Parity::Excluded(concat!(
            "POST adds an application and returns its token, which ",
            studio_core::product_name!(),
            " shows once to the person, never to an agent"
        )),
    ),
    ("/{credential}/revoke", Parity::Mcp(&[REVOKE])),
    ("/sources", Parity::Mcp(&[SOURCES])),
    ("/traces", Parity::Mcp(&[TRACES])),
    ("/traces/{trace}", Parity::Mcp(&[TRACE])),
    ("/traces/{trace}/errors", Parity::Mcp(&[TRACE_ERRORS])),
    ("/metrics", Parity::Mcp(&[METRICS])),
    ("/metrics/series", Parity::Mcp(&[SERIES])),
    ("/errors", Parity::Mcp(&[ERRORS, ERROR])),
    ("/issues/{issue}", Parity::Mcp(&[ISSUE])),
    ("/incidents/{incident}", Parity::Mcp(&[INCIDENT])),
    ("/incidents/{incident}/work", Parity::Mcp(&[INCIDENT])),
    ("/incidents/{incident}/close", Parity::Mcp(&[CLOSE])),
    (
        "/error-mutes",
        Parity::Excluded(
            "mute actions are available on the incident page; agents read mute status on the incident",
        ),
    ),
    (
        "/github",
        Parity::Excluded(
            "a project manager enables GitHub intake in Settings under their own identity",
        ),
    ),
    ("/suggestions", Parity::Mcp(&[SUGGESTIONS])),
    ("/suggestions/{id}/start", Parity::Mcp(&[START])),
    (
        "/feedback",
        Parity::Excluded(concat!(
            "the maintenance project's tool reports are triaged by its maintainers in ",
            studio_core::product_name!(),
            "; an agent reads its own reports with read feedback"
        )),
    ),
    (
        "/feedback/{id}/start",
        Parity::Excluded(concat!(
            "a maintainer starts a thread from a tool report in ",
            studio_core::product_name!(),
            "; an agent starts work with create discovery"
        )),
    ),
    (
        "/investigate",
        Parity::Excluded("an agent asks Chief to investigate with create discovery"),
    ),
    (
        "/handoff",
        Parity::Excluded(concat!(
            "a member hands their project's incidents to Chief, which works as that member, in ",
            studio_core::product_name!(),
            "; an agent never grants itself the hand-off"
        )),
    ),
    (
        "/handoff/start-work",
        Parity::Excluded(concat!(
            "the member who turned the hand-off on lets incidents start work in their name in ",
            studio_core::product_name!(),
            "; an agent never grants itself that"
        )),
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
    // No chat-origin guard is needed here: `/mcp` authenticates a member's own OAuth Grant
    // with no chat origin, whereas Chief and delivery agents call Studio via `ExecutionContext`
    // (`/internal/agent/conversations/{id}/operations`), which enforces the chat-origin guard.
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    if ![SUGGESTIONS, START, ERROR, SOURCES].contains(&operation) {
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
        SOURCES => sources(state, grant, args["repository"].as_str()).await,
        TRACES => browse(Browse::Traces).await,
        TRACE => {
            let trace = args["traceId"].as_str().unwrap_or_default();
            browse(Browse::Trace(trace)).await
        }
        TRACE_ERRORS => {
            let trace = args["traceId"].as_str().unwrap_or_default();
            browse(Browse::TraceErrors(trace)).await
        }
        METRICS => browse(Browse::Metrics).await,
        SERIES => browse(Browse::MetricSeries).await,
        ERRORS => browse(Browse::Errors).await,
        ERROR => {
            let error_id = args["errorId"].as_str().unwrap_or_default();
            crate::failure_records::lookup_for_mcp(state, grant, error_id).await
        }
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
            let (mute, unavailable) =
                telemetry::incident_error_mute(state, actor, org, project, &record).await?;
            let mut result = json!({ "incident": record, "work": work, "error_mute": mute });
            if unavailable {
                result["error_mute_unavailable"] = json!(true);
            }
            Ok(result)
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

/// The observed fields remain at the top level for existing clients. The configured
/// sources come from the credential list, whose public projection never includes tokens.
fn setup_receipt(origin: &str, project: Uuid, configured: Option<(Value, Vec<Value>)>) -> Value {
    let is_configured = configured.is_some();
    let (mut result, credentials) =
        configured.unwrap_or_else(|| (json!({"items": [], "scopes": []}), vec![]));
    let sources: Vec<Value> = credentials
        .iter()
        .map(|record| {
            let mut source = credential(record);
            source["state"] = json!(
                if !record["revoked_at"].is_null() && record["revoked_at"] != "" {
                    "revoked"
                } else if !record["last_received_at"].is_null() && record["last_received_at"] != ""
                {
                    "sending"
                } else {
                    "waiting-first-batch"
                }
            );
            source
        })
        .collect();
    let active = sources.iter().any(|source| source["state"] != "revoked");
    let link = crate::system_mcp::links::project_settings(
        origin,
        project,
        crate::system_mcp::links::ProjectSettingsPage::Telemetry,
    );
    result["configured"] = json!(is_configured);
    result["sources"] = json!(sources);
    result["types"] = json!([
        {"type":"product-telemetry", "description":"Finds application errors from telemetry.", "needs":"An application credential and telemetry from the application.", "owner":"project"},
        {"type":"controller-events", "description":"Finds problems in controller events.", "needs":"An operator-configured detection rule and observation grant.", "owner":"operator"},
        {"type":"clickstack", "description":"Finds problems from configured logs and metrics.", "needs":"An operator-configured source or metric rule.", "owner":"operator"},
        {"type":"platform-fleet", "description":"Finds problems in platform telemetry.", "needs":"An operator-configured platform source.", "owner":"operator"},
        {"type":"inference", "description":"Finds inference issues.", "needs":"Model broker telemetry.", "owner":"operator"}
    ]);
    result["nextStep"] = if !is_configured {
        json!({"action": format!("An installation administrator connects Signals. [Settings → Telemetry]({link}) shows the state."), "studioUrl": link})
    } else if !active {
        json!({"action": format!("Add an application in [Settings → Telemetry]({link}). Last received confirms its first batch."), "studioUrl": link})
    } else {
        json!({"action": format!("Check Last received on [Settings → Telemetry]({link}) to confirm telemetry is arriving."), "studioUrl": link})
    };
    result
}

/// A project with no Signals binding, or an installation with no Signals connection for it,
/// is not set up: say so as `not_configured`, so the agent tells the person instead of
/// retrying or following the binding's generic refusal.
async fn require_signals(state: &AppState, grant: &Grant) -> AppResult<()> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    state.authz.check(actor, org, project, "read").await?;
    let (tenant, backend) =
        match crate::integrations::telemetry_scope(&state.pool, org, project).await {
            Ok(scope) => scope,
            Err(AppError::NotFound) => return Err(AppError::NotFound),
            Err(_) => return Err(not_set_up(state, project)),
        };
    let connected = crate::integrations::clients::Clients::configured(org)
        .and_then(|clients| {
            clients
                .within_signals_project(project)
                .signals_read_enabled(&backend, &tenant)
        })
        .unwrap_or(false);
    if connected {
        Ok(())
    } else {
        Err(not_set_up(state, project))
    }
}

fn not_set_up(state: &AppState, project: Uuid) -> AppError {
    AppError::NotConfigured(telemetry::not_configured_message(state, project))
}

/// The setup receipt, with the shared setup guide merged in. Signals down still answers,
/// with state `unreachable`, instead of failing before the guide is built. `repository` is the
/// one the person said their app runs from.
pub(crate) async fn sources(
    state: &AppState,
    grant: &Grant,
    repository: Option<&str>,
) -> AppResult<Value> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    let origin = state.config.origin();
    let fetched = match require_signals(state, grant).await {
        Ok(()) => Some(
            match telemetry::sources_for(state, actor, org, project).await {
                Ok(observed) => telemetry::records(state, actor, org, project, Some("credentials"))
                    .await
                    .map(|credentials| (observed, credentials)),
                Err(error) => Err(error),
            },
        ),
        Err(AppError::NotConfigured(_)) => None,
        Err(error) => return Err(error),
    };
    let credentials: Vec<Value>;
    let (receipt, known) = match fetched {
        None => (
            setup_receipt(origin, project, None),
            KnownCredentials::Fetch,
        ),
        Some(Ok((observed, read))) => {
            credentials = read;
            (
                setup_receipt(origin, project, Some((observed, credentials.clone()))),
                KnownCredentials::Read(&credentials),
            )
        }
        // The read permission passed above, so a failed read here is Signals not answering:
        // the same `unreachable` Chief's guide gives. Sources are unknown, not empty.
        Some(Err(_)) => {
            let mut receipt = setup_receipt(
                origin,
                project,
                Some((json!({"items": [], "scopes": []}), vec![])),
            );
            receipt["sources"] = Value::Null;
            (receipt, KnownCredentials::Unreachable)
        }
    };
    let guide =
        // A connected agent answers its own person.
        telemetry::setup_guide_with(state, actor, &[actor], org, project, known, repository, true)
            .await?;
    Ok(merge_guide(receipt, &guide))
}

/// Copy the guide's state, setup values, copy and linked next step into the MCP receipt.
fn merge_guide(mut receipt: Value, guide: &Value) -> Value {
    for key in [
        "state",
        "applications",
        "productionState",
        "link",
        "endpoint",
        "grpcEndpoint",
        "envLines",
        "canAdd",
        "whoCanAdd",
        "offerThread",
        "threadBrief",
        "chooseRepository",
        "summary",
        "answer",
        "steps",
        "permissionNote",
        "nextStep",
    ] {
        receipt[key] = guide[key].clone();
    }
    debug_assert!(!telemetry::contains_token_key(&receipt));
    receipt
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

    #[test]
    fn setup_receipt_keeps_observed_sources_and_never_returns_tokens() {
        let project = uuid::Uuid::nil();
        let origin = "https://foundry.tryhamster.com";
        let empty = super::setup_receipt(origin, project, None);
        assert_eq!(empty["configured"], false);
        assert_eq!(empty["items"], serde_json::json!([]));
        assert_eq!(
            empty["nextStep"]["studioUrl"],
            crate::system_mcp::links::project_settings(
                origin,
                project,
                crate::system_mcp::links::ProjectSettingsPage::Telemetry
            )
        );
        let receipt = super::setup_receipt(
            origin,
            project,
            Some((
                serde_json::json!({"items":[{"scope":"product","environment":"production"}],"scopes":["product"]}),
                vec![
                    serde_json::json!({"id":"one","name":"app","environment":"production","token":"secret"}),
                    serde_json::json!({"id":"two","last_received_at":"2026-01-01T00:00:00Z"}),
                    serde_json::json!({"id":"three","revoked_at":"2026-01-01T00:00:00Z"}),
                ],
            )),
        );
        assert_eq!(receipt["items"][0]["scope"], "product");
        assert_eq!(receipt["sources"][0]["state"], "waiting-first-batch");
        assert_eq!(receipt["sources"][1]["state"], "sending");
        assert_eq!(receipt["sources"][2]["state"], "revoked");
        assert!(!receipt.to_string().contains("secret"));
        assert!(!crate::telemetry::contains_token_key(&receipt));
    }

    fn guide(state: crate::telemetry::SetupState, can_add: bool) -> serde_json::Value {
        crate::telemetry::guide_receipt(&crate::telemetry::GuideFacts {
            state,
            applications: vec![],
            project_name: "Foundry".into(),
            link: "https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000000/telemetry".into(),
            signals_link: "https://foundry.tryhamster.com/#signals&view=incidents&project=00000000-0000-0000-0000-000000000000".into(),
            endpoint: "https://foundry.tryhamster.com/otlp".into(),
            grpc_endpoint: "https://foundry.tryhamster.com".into(),
            can_add,
            who_can_add: vec!["Maya Lee".into()],
            repository: crate::telemetry::RepositoryChoice::One(
                crate::telemetry::Repository::new("gethamster/foundry".into(), false),
            ),
            audience_can_read: true,
            told: Default::default(),
            names_told: false,
        })
    }

    #[test]
    fn merge_guide_keeps_a_linked_next_action_and_the_guide_copy_in_every_state() {
        use crate::telemetry::SetupState;
        let origin = "https://foundry.tryhamster.com";
        let link = crate::system_mcp::links::project_settings(
            origin,
            uuid::Uuid::nil(),
            crate::system_mcp::links::ProjectSettingsPage::Telemetry,
        );
        for state in [
            SetupState::NotConnected,
            SetupState::PlatformSource,
            SetupState::NoApplication,
            SetupState::WaitingFirstBatch,
            SetupState::Sending,
            SetupState::Unreachable,
        ] {
            for can_add in [true, false] {
                let guide = guide(state, can_add);
                let configured = (state != SetupState::NotConnected)
                    .then(|| (serde_json::json!({"items": [], "scopes": []}), vec![]));
                let merged = super::merge_guide(
                    super::setup_receipt(origin, uuid::Uuid::nil(), configured),
                    &guide,
                );
                assert_eq!(merged["state"], state.as_str());
                assert_eq!(merged["nextStep"]["studioUrl"], link);
                let action = merged["nextStep"]["action"].as_str().unwrap();
                assert!(
                    action.contains(&format!("]({link})")),
                    "{state:?}: {action}"
                );
                for key in [
                    "answer",
                    "steps",
                    "permissionNote",
                    "envLines",
                    "threadBrief",
                ] {
                    assert_eq!(merged[key], guide[key], "{state:?} {key}");
                }
                assert!(
                    merged["answer"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("]({link})"))
                );
                assert!(!crate::telemetry::contains_token_key(&merged));
                if state == SetupState::NoApplication && !can_add {
                    assert!(action.contains("Maya Lee can do it here"), "{action}");
                }
                if state == SetupState::NoApplication && can_add {
                    assert!(action.starts_with("Add an application in [Settings → Telemetry]"));
                }
            }
        }
    }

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

    fn configure_signals(org: uuid::Uuid, project: uuid::Uuid) {
        let credentials = serde_json::json!({"project-events":{
            "organizationId":org,"tenantId":"tenant-events",
            "signalsConnection":{
                "studioProjectId":project,
                "url":"http://untrusted.example.test/",
                "token":"platform-operator"
            }
        }});
        // SAFETY: each probe runs alone in its own child process.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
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
            configure_signals(owner.org_id, owner.project_id);
            let other = member(&state, "Other project owner").await?;
            crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, owner.org_id).await?;
            for (label, roles, may_read, may_create) in [
                ("viewer", &["Viewer"][..], true, false),
                ("commenter", &["Commenter"][..], true, false),
                ("executor", &["Executor"][..], true, false),
                ("editor", &["Editor"][..], true, true),
                ("read only", &["Read only"][..], true, false),
                ("contributor", &["Contributor"][..], true, true),
                ("administrator", &["Admin"][..], true, true),
            ] {
                let actor = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor).bind(label).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(owner.org_id).bind(actor).execute(&pool).await?;
                for role in roles {
                    let inserted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                        .bind(Uuid::new_v4()).bind(owner.org_id).bind(owner.project_id)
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
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_signals_routes_enforce_read_and_management_permissions() -> anyhow::Result<()>
    {
        use crate::error::AppError;
        use crate::system_mcp::events::tests::{member, state_for};
        use serde_json::{Value, json};
        use uuid::Uuid;

        if run_in_child("system_mcp::signals::tests::postgres_signals_routes_enforce_read_and_management_permissions").await? {
            return Ok(());
        }
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("signals_routes", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Signals owner").await?;
            configure_signals(owner.org_id, owner.project_id);
            super::require_signals(&state, &owner).await?;
            let credential = Uuid::new_v4();
            let issue = Uuid::new_v4();
            let incident = Uuid::new_v4();
            let trace_id = "0123456789abcdef0123456789abcdef";
            let suggestion = Uuid::new_v4();
            sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,summary,reference,state) VALUES($1,$2,$3,$1::text,'trace','Inspect timeout','Inspect the recorded timeout','{\"scope\":\"product\",\"traceId\":\"0123456789abcdef0123456789abcdef\"}','suggested')")
                .bind(suggestion).bind(owner.org_id).bind(owner.project_id).execute(&pool).await?;
            crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, owner.org_id).await?;
            for (label, role, may_read, may_manage) in [
                ("no access", None, false, false),
                ("viewer", Some("Viewer"), true, false),
                ("contributor", Some("Contributor"), true, false),
                ("administrator", Some("Admin"), true, true),
            ] {
                let actor = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(actor).bind(label).execute(&pool).await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(owner.org_id).bind(actor).execute(&pool).await?;
                let resource = owner.project_id;
                let inserted = sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$5")
                    .bind(Uuid::new_v4()).bind(owner.org_id).bind(resource)
                    .bind(actor).bind(role).execute(&pool).await?;
                assert_eq!(inserted.rows_affected(), u64::from(role.is_some()), "{label}");
                let grant = crate::agent_access::Grant {
                    id: Uuid::new_v4(), actor_id: actor, ..owner.clone()
                };
                let snapshot = || async {
                    sqlx::query_scalar::<_, Value>(
                        "SELECT jsonb_build_object(
                            'jobs',(SELECT jsonb_agg(to_jsonb(j) ORDER BY id) FROM signals_discovery_jobs j),
                            'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY id) FROM resources r),
                            'threads',(SELECT jsonb_agg(to_jsonb(t) ORDER BY id) FROM workspace_threads t),
                            'commands',(SELECT jsonb_agg(to_jsonb(c) ORDER BY org_id,actor_id,operation_id) FROM commands c),
                            'backend_operations',(SELECT jsonb_agg(to_jsonb(b) ORDER BY to_jsonb(b)::text) FROM backend_operations b),
                            'messages',(SELECT jsonb_agg(to_jsonb(m) ORDER BY id) FROM workspace_messages m)
                        )",
                    ).fetch_one(&pool).await
                };
                // Provider-backed rows stop at local transport validation, not provider success.
                for (operation, args, manages) in [
                    (super::REVOKE, json!({"credentialId":credential,"operationId":format!("revoke-{actor}")}), true),
                    (super::CLOSE, json!({"incidentId":incident,"operationId":format!("close-{actor}"),"reason":"Resolved the permission fixture."}), true),
                    (super::SOURCES, json!({}), false),
                    (super::TRACES, json!({"scope":"product","environment":"permissions"}), false),
                    (super::TRACE, json!({"traceId":trace_id,"scope":"product","environment":"permissions"}), false),
                    (super::TRACE_ERRORS, json!({"traceId":trace_id,"scope":"product","environment":"permissions"}), false),
                    (super::METRICS, json!({"scope":"product","environment":"permissions"}), false),
                    (super::SERIES, json!({"name":"http.duration","type":"gauge","unit":"1","aggregation":"avg","scope":"product","environment":"permissions"}), false),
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
                    } else {
                        match operation {
                            super::REVOKE => assert!(
                                matches!(&result, Err(AppError::Conflict(message))
                                    if message == "This project receives telemetry from a platform source. Choose a local project to add an application."),
                                "{label}: {operation}: {result:?}"
                            ),
                            super::CREDENTIALS => {
                                let result = result?;
                                let mut expected = crate::telemetry::endpoints(&state)?;
                                expected["items"] = json!([]);
                                assert_eq!(result, expected, "{label}: {operation}");
                                assert!(result.get("token").is_none(), "{label}: {result}");
                                assert!(!result.to_string().contains("platform-operator"), "{label}: {result}");
                            }
                            super::SOURCES => assert_eq!(result?["state"], "platform_source", "{label}"),
                            super::SUGGESTIONS => {
                                let result = result?;
                                let items = result["items"].as_array().expect("suggestions list");
                                assert_eq!(items.len(), 1, "{label}: {operation}: {result}");
                                assert_eq!(items[0]["id"], suggestion.to_string(), "{label}: {result}");
                            }
                            _ => assert!(
                                matches!(&result, Err(AppError::Unavailable(message))
                                    if message == "Backend transport must be HTTPS or private loopback."),
                                "{label}: {operation}: {result:?}"
                            ),
                        }
                    }
                    assert_eq!(after, before, "{label}: {operation} changes nothing");
                }
            }
            Ok(())
        }).await
    }
}
