//! One setup receipt for Chief, MCP `read signals`, `not_configured` recovery, and the
//! Telemetry page. It never carries a token: env lines use the placeholder `<your token>`.
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients::Clients,
    system_mcp::links::{self, ProjectSettingsPage},
};
use serde_json::{Value, json};
use uuid::Uuid;

const TOKEN_PLACEHOLDER: &str = "<your token>";
const APP_PLACEHOLDER: &str = "<your app>";
const NAMED_ADMINS: i64 = 3;

/// The six states that drive setup copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupState {
    NotConnected,
    PlatformSource,
    NoApplication,
    WaitingFirstBatch,
    Sending,
    Unreachable,
}

impl SetupState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotConnected => "not_connected",
            Self::PlatformSource => "platform_source",
            Self::NoApplication => "no_application",
            Self::WaitingFirstBatch => "waiting_first_batch",
            Self::Sending => "sending",
            Self::Unreachable => "unreachable",
        }
    }
}

/// Facts the copy builder needs. Tests fill this without talking to Signals.
#[derive(Clone, Debug)]
pub(crate) struct GuideFacts {
    pub state: SetupState,
    pub project_name: String,
    pub link: String,
    pub signals_link: String,
    pub endpoint: String,
    pub grpc_endpoint: String,
    pub can_add: bool,
    pub who_can_add: Value,
    pub offer_thread: bool,
    pub repository: Option<String>,
    pub audience_can_read: bool,
}

/// Build the setup guide for one actor and audience. A DM uses the asker alone.
pub(crate) async fn setup_guide(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "read").await?;
    let audience_can_read = audience_reads_project(state, actor, audience, org, project).await?;
    let facts = gather(state, actor, org, project, audience_can_read).await?;
    Ok(receipt(&facts))
}

/// Absolute Telemetry Settings URL for this project.
pub(crate) fn telemetry_link(state: &AppState, project: Uuid) -> String {
    links::project_settings(
        state.config.origin(),
        project,
        ProjectSettingsPage::Telemetry,
    )
}

/// `not_configured` recovery with an absolute Telemetry link.
pub(crate) fn not_configured_message(state: &AppState, project: Uuid) -> String {
    let link = telemetry_link(state, project);
    format!(
        "Signals is not set up for this project, so it has no telemetry or incidents. An installation administrator connects it. [Settings → Telemetry]({link}) shows the state."
    )
}

async fn audience_reads_project(
    state: &AppState,
    actor: Uuid,
    audience: &[Uuid],
    org: Uuid,
    project: Uuid,
) -> AppResult<bool> {
    let members: Vec<Uuid> = if audience.is_empty() {
        vec![actor]
    } else {
        audience.to_vec()
    };
    for member in members {
        if state
            .authz
            .check(member, org, project, "read")
            .await
            .is_err()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn gather(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    audience_can_read: bool,
) -> AppResult<GuideFacts> {
    let project_name: String =
        sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
            .bind(project)
            .bind(org)
            .fetch_optional(&state.pool)
            .await?
            .unwrap_or_else(|| "this project".into());
    let origin = state.config.origin();
    let link = links::project_settings(origin, project, ProjectSettingsPage::Telemetry);
    let signals_link = format!("{origin}/#signals&view=incidents&project={project}");
    let endpoints = super::endpoints(state).unwrap_or_else(|_| {
        json!({"endpoint": format!("{}/otlp", origin.trim_end_matches('/')), "grpc_endpoint": origin})
    });
    let endpoint = endpoints["endpoint"].as_str().unwrap_or("").to_owned();
    let grpc_endpoint = endpoints["grpc_endpoint"].as_str().unwrap_or("").to_owned();
    let can_manage = state
        .authz
        .permissions(actor, org, project, &["manage_access"])
        .await
        .map(|perms| perms.allows("manage_access"))
        .unwrap_or(false);
    let repository = connected_repository(&state.pool, org, project).await?;
    let setup_state = detect_state(state, actor, org, project).await;
    let can_add = can_manage
        && audience_can_read
        && matches!(
            setup_state,
            SetupState::NoApplication | SetupState::WaitingFirstBatch | SetupState::Sending
        );
    let who_can_add = if audience_can_read {
        json!(admin_names(&state.pool, org, project).await)
    } else {
        json!("a project admin")
    };
    Ok(GuideFacts {
        state: if audience_can_read {
            setup_state
        } else {
            // Audience restriction withholds project state; copy uses generic steps.
            setup_state
        },
        project_name: if audience_can_read {
            project_name
        } else {
            "this project".into()
        },
        link,
        signals_link,
        endpoint,
        grpc_endpoint,
        can_add,
        who_can_add,
        offer_thread: audience_can_read
            && repository.is_some()
            && matches!(
                setup_state,
                SetupState::NoApplication | SetupState::WaitingFirstBatch | SetupState::Sending
            ),
        repository: if audience_can_read { repository } else { None },
        audience_can_read,
    })
}

async fn detect_state(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> SetupState {
    let Ok((tenant, backend)) =
        crate::integrations::telemetry_scope(&state.pool, org, project).await
    else {
        return SetupState::NotConnected;
    };
    let Ok(clients) = Clients::configured(org) else {
        return SetupState::NotConnected;
    };
    let clients = clients.within_signals_project(project);
    match clients.signals_read_enabled(&backend, &tenant) {
        Ok(true) => {}
        Ok(false) | Err(_) => return SetupState::NotConnected,
    }
    match clients.uses_private_signals(&backend, &tenant) {
        Ok(true) => return SetupState::PlatformSource,
        Ok(false) => {}
        Err(_) => return SetupState::Unreachable,
    }
    match super::records(state, actor, org, project, Some("credentials")).await {
        Ok(items) => classify_credentials(&items),
        Err(AppError::Unavailable(_)) | Err(AppError::Internal(_)) => SetupState::Unreachable,
        Err(_) => SetupState::Unreachable,
    }
}

pub(crate) fn classify_credentials(items: &[Value]) -> SetupState {
    let live: Vec<&Value> = items
        .iter()
        .filter(|item| {
            item["revoked_at"].is_null()
                || item["revoked_at"]
                    .as_str()
                    .is_some_and(|value| value.is_empty())
        })
        .collect();
    if live.is_empty() {
        return SetupState::NoApplication;
    }
    if live.iter().any(|item| {
        !item["last_received_at"].is_null()
            && item["last_received_at"]
                .as_str()
                .is_none_or(|value| !value.is_empty())
    }) {
        SetupState::Sending
    } else {
        SetupState::WaitingFirstBatch
    }
}

async fn connected_repository(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<String>> {
    let our_git: Option<String> = sqlx::query_scalar(
        "SELECT full_name FROM our_git_repositories WHERE project_id=$1 AND selected ORDER BY full_name LIMIT 1",
    )
    .bind(project)
    .fetch_optional(pool)
    .await?;
    if our_git.is_some() {
        return Ok(our_git);
    }
    let github: Option<String> = sqlx::query_scalar(
        "SELECT r.full_name FROM project_repositories r
         JOIN github_installations i ON i.org_id=r.org_id AND i.installation_id=r.installation_id
         WHERE r.project_id=$1 AND r.org_id=$2 ORDER BY r.full_name LIMIT 1",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(pool)
    .await?;
    Ok(github)
}

async fn admin_names(pool: &sqlx::PgPool, org: Uuid, project: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(btrim(u.name), ''), 'a project admin') FROM users u
         JOIN memberships m ON m.user_id=u.id
         WHERE m.org_id=$1 AND m.active AND u.active AND authz_member_valid($1,u.id)
         AND authz_permission_valid($1,u.id,$2,'manage_access',false,ARRAY[]::uuid[])
         ORDER BY u.name,u.id LIMIT $3",
    )
    .bind(org)
    .bind(project)
    .bind(NAMED_ADMINS)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

pub(crate) fn env_lines(endpoint: &str, grpc_endpoint: &str) -> Vec<String> {
    vec![
        format!("OTEL_EXPORTER_OTLP_ENDPOINT={endpoint} (`{grpc_endpoint}` for gRPC)"),
        "OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf".into(),
        format!("OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20{TOKEN_PLACEHOLDER}"),
        format!("OTEL_SERVICE_NAME={APP_PLACEHOLDER}"),
    ]
}

pub(crate) fn receipt(facts: &GuideFacts) -> Value {
    let env = env_lines(&facts.endpoint, &facts.grpc_endpoint);
    let copy = copy_for(facts);
    json!({
        "state": facts.audience_can_read.then_some(facts.state.as_str()),
        "link": facts.link,
        "studioUrl": facts.link,
        "endpoint": facts.endpoint,
        "grpcEndpoint": facts.grpc_endpoint,
        "envLines": env,
        "canAdd": facts.can_add,
        "whoCanAdd": facts.who_can_add,
        "offerThread": facts.offer_thread,
        "threadBrief": thread_brief(facts),
        "title": "Set up error telemetry",
        "summary": copy.summary,
        "steps": copy.steps,
        "answer": copy.answer,
        "permissionNote": copy.permission_note,
    })
}

struct Copy {
    summary: String,
    steps: Vec<String>,
    answer: String,
    permission_note: String,
}

fn md_link(label: &str, url: &str) -> String {
    format!("[{label}]({url})")
}

fn who_phrase(facts: &GuideFacts) -> String {
    if !facts.audience_can_read {
        return "a project admin".into();
    }
    match &facts.who_can_add {
        Value::Array(names) if !names.is_empty() => names
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", "),
        Value::String(text) => text.clone(),
        _ => "a project admin".into(),
    }
}

fn copy_for(facts: &GuideFacts) -> Copy {
    let telemetry = md_link("Settings → Telemetry", &facts.link);
    let signals = md_link("Signals", &facts.signals_link);
    let env = env_lines(&facts.endpoint, &facts.grpc_endpoint);
    let env_block = env
        .iter()
        .map(|line| format!("`{line}`"))
        .collect::<Vec<_>>()
        .join("\n");
    if !facts.audience_can_read {
        let summary = format!(
            "Hamster takes standard OpenTelemetry (OTLP); you need no special library. Adding an application needs a project admin. {telemetry}."
        );
        return Copy {
            summary: summary.clone(),
            steps: vec![
                format!(
                    "Ask a project admin to add an application in {telemetry}. It shows a token once. Copy it into your own secret store. Do not paste it here."
                ),
                format!("Set these where your app runs:\n{env_block}"),
            ],
            answer: summary,
            permission_note: "Adding an application needs a project admin.".into(),
        };
    }
    match facts.state {
        SetupState::NotConnected => {
            let summary = format!(
                "Signals is not connected for {}. An installation administrator connects it. {telemetry} shows the state.",
                facts.project_name
            );
            Copy {
                summary: summary.clone(),
                steps: vec![summary.clone()],
                answer: summary,
                permission_note: "An installation administrator connects Signals.".into(),
            }
        }
        SetupState::PlatformSource => {
            let summary = format!(
                "{} gets its telemetry from a platform source, so you cannot add an application to it. Add one to a project of your own: {telemetry}.",
                facts.project_name
            );
            Copy {
                summary: summary.clone(),
                steps: vec![summary.clone()],
                answer: summary,
                permission_note: "A platform source does not take an added application.".into(),
            }
        }
        SetupState::Unreachable => {
            let summary = "I cannot reach Signals now. Try again in a few minutes.".to_owned();
            Copy {
                summary: summary.clone(),
                steps: vec![summary.clone()],
                answer: summary,
                permission_note: "Signals did not answer.".into(),
            }
        }
        SetupState::NoApplication | SetupState::WaitingFirstBatch | SetupState::Sending => {
            application_copy(facts, &telemetry, &signals, &env_block)
        }
    }
}

fn application_copy(facts: &GuideFacts, telemetry: &str, signals: &str, env_block: &str) -> Copy {
    let permission_note = if facts.can_add {
        format!(
            "You can add an application in {telemetry}. It shows a token once. Copy it into your own secret store. Do not paste it here."
        )
    } else {
        format!(
            "Adding an application needs a project admin. {} can do it here: {telemetry}.",
            who_phrase(facts)
        )
    };
    let (summary, first_step) = match facts.state {
        SetupState::WaitingFirstBatch => (
            format!(
                "{} has an application waiting for its first telemetry batch. Hamster takes standard OpenTelemetry (OTLP); you need no special library.",
                facts.project_name
            ),
            format!(
                "Last received on {telemetry} confirms the first batch. Do not paste a token here."
            ),
        ),
        SetupState::Sending => (
            format!(
                "{} is sending telemetry. Hamster takes standard OpenTelemetry (OTLP); you need no special library.",
                facts.project_name
            ),
            format!("See last received on {telemetry}."),
        ),
        _ => (
            format!(
                "{} has no application sending telemetry yet. Hamster takes standard OpenTelemetry (OTLP); you need no special library.",
                facts.project_name
            ),
            if facts.can_add {
                format!(
                    "{telemetry}. It shows a token once. Copy it into your own secret store. Do not paste it here."
                )
            } else {
                format!(
                    "Adding an application needs a project admin. {} can do it here: {telemetry}.",
                    who_phrase(facts)
                )
            },
        ),
    };
    let mut steps = vec![
        first_step,
        format!("Set these where your app runs:\n{env_block}"),
        format!(
            "Hamster opens an incident when errors repeat. Today nobody is messaged about it; you see it on {signals}."
        ),
    ];
    if facts.offer_thread {
        let repo = facts.repository.as_deref().unwrap_or("this repository");
        steps.push(format!(
            "Want me to open a thread that adds OpenTelemetry to `{repo}`? It reads the endpoint and token from environment variables."
        ));
    }
    let mut answer = format!(
        "{summary}\n1. {}\n2. Set these where your app runs:\n{env_block}\n3. Hamster opens an incident when errors repeat. Today nobody is messaged about it; you see it on {signals}.",
        steps[0]
    );
    if facts.offer_thread {
        let repo = facts.repository.as_deref().unwrap_or("this repository");
        answer.push_str(&format!(
            "\n\nWant me to open a thread that adds OpenTelemetry to `{repo}`? It reads the endpoint and token from environment variables."
        ));
    }
    Copy {
        summary,
        steps,
        answer,
        permission_note,
    }
}

fn thread_brief(facts: &GuideFacts) -> String {
    let repo = facts.repository.as_deref().unwrap_or("this repository");
    format!(
        "Add OpenTelemetry to {repo}. Read the endpoint and token from environment variables. Never put a token in code, logs or the thread."
    )
}

/// True when a JSON value has a `token` key at any depth.
pub(crate) fn contains_token_key(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            map.keys().any(|key| key.eq_ignore_ascii_case("token"))
                || map.values().any(contains_token_key)
        }
        Value::Array(items) => items.iter().any(contains_token_key),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(state: SetupState, can_add: bool, audience: bool) -> GuideFacts {
        GuideFacts {
            state,
            project_name: "Foundry".into(),
            link: "https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000001/telemetry".into(),
            signals_link: "https://foundry.tryhamster.com/#signals&view=incidents&project=00000000-0000-0000-0000-000000000001".into(),
            endpoint: "https://foundry.tryhamster.com/otlp".into(),
            grpc_endpoint: "https://foundry.tryhamster.com".into(),
            can_add,
            who_can_add: if audience {
                json!(["Maya Lee"])
            } else {
                json!("a project admin")
            },
            offer_thread: audience,
            repository: audience.then(|| "gethamster/foundry".into()),
            audience_can_read: audience,
        }
    }

    fn assert_guide_shape(guide: &Value, link: &str) {
        assert_eq!(guide["link"], link);
        assert_eq!(guide["studioUrl"], link);
        assert!(guide["link"].as_str().unwrap().starts_with("https://"));
        assert!(!contains_token_key(guide), "{guide}");
        let text = guide.to_string();
        assert!(!text.to_ascii_lowercase().contains("\"token\""), "{text}");
        for line in guide["envLines"].as_array().unwrap() {
            assert!(
                line.as_str().unwrap().contains("<your token>")
                    || !line.as_str().unwrap().contains("Bearer"),
                "{line}"
            );
        }
        assert!(
            guide["envLines"]
                .as_array()
                .unwrap()
                .iter()
                .any(|line| line.as_str().unwrap().contains("<your token>"))
        );
    }

    #[test]
    fn every_state_admin_and_non_admin_receipt_has_absolute_link_and_no_token() {
        let link = "https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000001/telemetry";
        for state in [
            SetupState::NotConnected,
            SetupState::PlatformSource,
            SetupState::NoApplication,
            SetupState::WaitingFirstBatch,
            SetupState::Sending,
            SetupState::Unreachable,
        ] {
            for can_add in [true, false] {
                let guide = receipt(&facts(state, can_add, true));
                assert_eq!(guide["state"], state.as_str());
                assert_guide_shape(&guide, link);
                assert_eq!(guide["whoCanAdd"], json!(["Maya Lee"]));
            }
        }
    }

    #[test]
    fn audience_without_read_withholds_names_and_state() {
        let guide = receipt(&facts(SetupState::NoApplication, false, false));
        assert!(guide["state"].is_null());
        assert_eq!(guide["whoCanAdd"], "a project admin");
        assert_eq!(guide["canAdd"], false);
        assert_eq!(guide["offerThread"], false);
        assert!(
            guide["answer"]
                .as_str()
                .unwrap()
                .contains("a project admin")
        );
        assert!(!guide.to_string().contains("Maya Lee"));
        assert_guide_shape(
            &guide,
            "https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000001/telemetry",
        );
    }

    #[test]
    fn no_application_admin_copy_matches_the_plan() {
        let guide = receipt(&facts(SetupState::NoApplication, true, true));
        let answer = guide["answer"].as_str().unwrap();
        assert!(answer.contains("Foundry has no application sending telemetry yet"));
        assert!(answer.contains("standard OpenTelemetry (OTLP)"));
        assert!(answer.contains("you need no special library"));
        assert!(answer.contains("[Settings → Telemetry](https://foundry.tryhamster.com/#settings/projects/00000000-0000-0000-0000-000000000001/telemetry)"));
        assert!(answer.contains("Do not paste it here"));
        assert!(answer.contains("OTEL_EXPORTER_OTLP_HEADERS=Authorization=Bearer%20<your token>"));
        assert!(answer.contains("[Signals](https://foundry.tryhamster.com/#signals&view=incidents&project=00000000-0000-0000-0000-000000000001)"));
        assert!(
            answer.contains(
                "Want me to open a thread that adds OpenTelemetry to `gethamster/foundry`?"
            )
        );
        assert!(!answer.to_ascii_lowercase().contains("sdk"));
    }

    #[test]
    fn no_application_non_admin_names_who_can_add() {
        let guide = receipt(&facts(SetupState::NoApplication, false, true));
        let answer = guide["answer"].as_str().unwrap();
        assert!(
            answer
                .contains("Adding an application needs a project admin. Maya Lee can do it here:")
        );
        assert!(
            guide["permissionNote"]
                .as_str()
                .unwrap()
                .contains("Maya Lee")
        );
    }

    #[test]
    fn not_connected_platform_and_unreachable_copy() {
        let not_connected = receipt(&facts(SetupState::NotConnected, false, true));
        assert!(
            not_connected["answer"]
                .as_str()
                .unwrap()
                .contains("Signals is not connected for Foundry")
        );
        let platform = receipt(&facts(SetupState::PlatformSource, false, true));
        assert!(
            platform["answer"]
                .as_str()
                .unwrap()
                .contains("platform source")
        );
        let unreachable = receipt(&facts(SetupState::Unreachable, false, true));
        assert_eq!(
            unreachable["answer"],
            "I cannot reach Signals now. Try again in a few minutes."
        );
    }

    #[test]
    fn classify_credentials_states() {
        assert_eq!(classify_credentials(&[]), SetupState::NoApplication);
        assert_eq!(
            classify_credentials(&[json!({"revoked_at":"2026-01-01T00:00:00Z"})]),
            SetupState::NoApplication
        );
        assert_eq!(
            classify_credentials(&[json!({"id":"one"})]),
            SetupState::WaitingFirstBatch
        );
        assert_eq!(
            classify_credentials(&[json!({"id":"one","last_received_at":"2026-01-01T00:00:00Z"})]),
            SetupState::Sending
        );
    }
}

#[cfg(test)]
mod postgres_tests {
    use super::*;
    use crate::AppState;
    use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
    use serde_json::json;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    #[derive(Clone, Default)]
    struct Fixture {
        items: Arc<Mutex<Vec<Value>>>,
        down: Arc<AtomicBool>,
    }

    async fn credentials(State(fixture): State<Fixture>) -> (StatusCode, Json<Value>) {
        if fixture.down.load(Ordering::SeqCst) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error":"down"})),
            );
        }
        (
            StatusCode::OK,
            Json(json!({"items": fixture.items.lock().unwrap().clone()})),
        )
    }

    async fn start_signals(fixture: Fixture) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/telemetry/credentials", get(credentials))
            .with_state(fixture);
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        format!("http://{addr}")
    }

    async fn seed(pool: &sqlx::PgPool) -> anyhow::Result<(AppState, Uuid, Uuid, Uuid, Uuid, Uuid)> {
        let state = AppState {
            pool: pool.clone(),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "https://foundry.tryhamster.com".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "telemetry-setup-guide".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        };
        let admin = Uuid::new_v4();
        let member = Uuid::new_v4();
        let outsider = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO users(id,name) VALUES($1,'Maya Lee'),($2,'Riley Chen'),($3,'Outsider')",
        )
        .bind(admin)
        .bind(member)
        .bind(outsider)
        .execute(pool)
        .await?;
        let org = state.authz.bootstrap_org(admin).await?;
        sqlx::query(
            "INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true),($1,$3,true)",
        )
        .bind(org)
        .bind(member)
        .bind(outsider)
        .execute(pool)
        .await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Foundry','foundry')")
            .bind(project)
            .bind(org)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) VALUES($1,$2,$1,$2,'project',$3,true)")
            .bind(project)
            .bind(org)
            .bind(admin)
            .execute(pool)
            .await?;
        let admin_role: Uuid = sqlx::query_scalar(
            "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Admin' LIMIT 1",
        )
        .bind(org)
        .fetch_one(pool)
        .await?;
        let contributor: Uuid = sqlx::query_scalar(
            "SELECT id FROM authz_roles WHERE org_id=$1 AND name='Contributor' LIMIT 1",
        )
        .bind(org)
        .fetch_one(pool)
        .await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow'),($6,$2,$3,'user',$7,$8,'allow')")
            .bind(Uuid::new_v4())
            .bind(org)
            .bind(project)
            .bind(admin)
            .bind(admin_role)
            .bind(Uuid::new_v4())
            .bind(member)
            .bind(contributor)
            .execute(pool)
            .await?;
        sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id=$1")
            .bind(org)
            .execute(pool)
            .await?;
        Ok((state, org, project, admin, member, outsider))
    }

    fn configure_signals(org: Uuid, project: Uuid, url: &str, private: bool) {
        let mut grant = json!({
            "organizationId": org,
            "tenantId": "tenant-guide",
            "signalsToken": "repository-operator"
        });
        if private {
            grant["signalsConnection"] = json!({
                "studioProjectId": project,
                "url": url,
                "token": "platform-operator"
            });
        }
        let credentials = json!({ project.to_string(): grant });
        // SAFETY: this ignored probe owns process configuration for its run.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
            std::env::set_var("STUDIO_SIGNALS_URL", url);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "telemetry-setup-guide-fixture-secret-long-enough",
            );
        }
    }

    fn expected_link(project: Uuid) -> String {
        links::project_settings(
            "https://foundry.tryhamster.com",
            project,
            ProjectSettingsPage::Telemetry,
        )
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_setup_guide_covers_every_state_by_role_and_audience() -> anyhow::Result<()> {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("telemetry_setup_guide", exercise).await
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let (state, org, project, admin, member, outsider) = seed(&pool).await?;
        sqlx::query(
            "UPDATE projects SET backend_tenant_id='tenant-guide', backend_project_id=$2 WHERE id=$1",
        )
        .bind(project)
        .bind(project.to_string())
        .execute(&pool)
        .await?;
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'test','our-git','token','our-git-guide','organization',$2,'our-git-guide','our-git-guide','our-git-guide','active')")
            .bind(connection)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/foundry','main',true)")
            .bind(connection)
            .bind(project)
            .execute(&pool)
            .await?;

        unsafe {
            std::env::remove_var("STUDIO_BACKEND_CREDENTIALS_JSON");
            std::env::remove_var("STUDIO_SIGNALS_URL");
        }
        let not_connected_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(not_connected_admin["state"], "not_connected");
        assert_eq!(not_connected_admin["link"], expected_link(project));
        assert_eq!(not_connected_admin["offerThread"], false);
        assert!(!contains_token_key(&not_connected_admin));
        let not_connected_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(not_connected_member["state"], "not_connected");
        assert_eq!(not_connected_member["canAdd"], false);

        let fixture = Fixture::default();
        let url = start_signals(fixture.clone()).await;
        configure_signals(org, project, &url, false);

        let no_app_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(no_app_admin["state"], "no_application");
        assert_eq!(no_app_admin["canAdd"], true);
        assert_eq!(no_app_admin["offerThread"], true);
        assert_eq!(no_app_admin["link"], expected_link(project));
        assert!(
            no_app_admin["whoCanAdd"]
                .as_array()
                .unwrap()
                .iter()
                .any(|name| name == "Maya Lee")
        );
        assert!(!contains_token_key(&no_app_admin));

        let no_app_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(no_app_member["state"], "no_application");
        assert_eq!(no_app_member["canAdd"], false);
        assert!(
            no_app_member["answer"]
                .as_str()
                .unwrap()
                .contains("Maya Lee")
        );

        let mixed = setup_guide(&state, admin, &[admin, outsider], org, project).await?;
        assert!(mixed["state"].is_null());
        assert_eq!(mixed["whoCanAdd"], "a project admin");
        assert!(!mixed.to_string().contains("Maya Lee"));
        assert_eq!(mixed["canAdd"], false);

        *fixture.items.lock().unwrap() = vec![json!({
            "id": "cred-1",
            "name": "checkout",
            "project_id": project.to_string(),
            "tenant_id": "tenant-guide",
            "scope": "product",
            "environment": "production"
        })];
        let waiting_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(waiting_admin["state"], "waiting_first_batch");
        let waiting_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(waiting_member["state"], "waiting_first_batch");
        assert_eq!(waiting_member["canAdd"], false);

        fixture.items.lock().unwrap()[0]["last_received_at"] = json!("2026-01-01T00:00:00Z");
        let sending_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(sending_admin["state"], "sending");
        let sending_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(sending_member["state"], "sending");

        fixture.down.store(true, Ordering::SeqCst);
        let unreachable = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(unreachable["state"], "unreachable");
        fixture.down.store(false, Ordering::SeqCst);

        configure_signals(org, project, &url, true);
        let platform_admin = setup_guide(&state, admin, &[admin], org, project).await?;
        assert_eq!(platform_admin["state"], "platform_source");
        assert_eq!(platform_admin["canAdd"], false);
        assert_eq!(platform_admin["offerThread"], false);
        let platform_member = setup_guide(&state, member, &[member], org, project).await?;
        assert_eq!(platform_member["state"], "platform_source");

        Ok(())
    }
}
