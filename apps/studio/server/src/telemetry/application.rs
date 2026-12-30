//! Adds an application (a Signals telemetry credential) to a project. Settings → Telemetry and
//! the Slack Set it up dialog both come here, so both check `manage_access`, open the same
//! diagnostics thread and record who created the key.
use super::{Clients, add_refusal, scope, sending::plain_environment};
use crate::chat::incident_notice::code;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

/// Environments the Slack dialog offers, production first. Settings takes any name.
pub(crate) const ENVIRONMENTS: [&str; 4] = ["production", "staging", "preview", "development"];

/// The dialog's name field takes no more, and Slack refuses a dialog that opens with more.
pub(crate) const NAME_MAX: usize = 128;

/// An environment as the dialog names it, from the short form people type.
pub(crate) fn environment(typed: &str) -> String {
    match typed.trim().to_ascii_lowercase().as_str() {
        "prod" => "production".into(),
        "stage" => "staging".into(),
        "dev" => "development".into(),
        other => other.into(),
    }
}

/// The application a person asked to add, in their own words. What they left out is `None`, and
/// the form asks for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewApplication {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

impl NewApplication {
    /// Without what a chat reads as formatting, a link or a mention. A name Signals would refuse
    /// stays: the form says why. So does an environment the Slack dialog does not have
    /// ([`Self::settings_environment`]).
    pub(crate) fn cleaned(self) -> Self {
        let name = self.name.map(|name| {
            let name = name.replace(['`', '<', '>', '&'], "");
            name.split_whitespace().collect::<Vec<_>>().join(" ")
        });
        Self {
            name: name.filter(|name| {
                !name.is_empty()
                    && name.chars().count() <= NAME_MAX
                    && !name.chars().any(char::is_control)
            }),
            environment: self
                .environment
                .map(|typed| plain_environment(&environment(&typed)))
                .filter(|name| !name.is_empty()),
        }
    }

    /// The environment, when only Settings can add it: the Slack dialog does not have it.
    pub(crate) fn settings_environment(&self) -> Option<&str> {
        self.environment
            .as_deref()
            .filter(|name| !ENVIRONMENTS.contains(name))
    }

    /// "`shop` (staging) as another application", or what is known of it.
    pub(crate) fn as_another(&self) -> String {
        match (&self.name, &self.environment) {
            (Some(name), Some(environment)) => {
                format!("{} ({environment}) as another application", code(name))
            }
            (Some(name), None) => format!("{} as another application", code(name)),
            (None, Some(environment)) => format!("another application in {environment}"),
            (None, None) => "another application".into(),
        }
    }

    /// The Telemetry page's link with its form open and filled in.
    pub(crate) fn form_link(&self, page: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("add", self.name.as_deref().unwrap_or_default())
            .extend_pairs(self.environment.iter().map(|value| ("environment", value)))
            .finish();
        format!("{page}?{query}")
    }
}

/// Creates the application and its key under the actor's `manage_access`, once per
/// `operation`. The result holds the key (`token`) only on the first answer: a replay
/// answers the same application without it.
pub(crate) async fn create(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    operation: &str,
    environment: &str,
    name: &str,
) -> AppResult<Value> {
    scope(state, actor, org, project, true).await?;
    let (tenant, backend) = crate::integrations::telemetry_scope(&state.pool, org, project).await?;
    let client = Clients::configured(org)?.within_signals_project(project);
    if let Some(reason) = add_refusal(&client, &backend, &tenant)? {
        return Err(AppError::Conflict(reason.into()));
    }
    let thread_id = diagnostics_thread(state, actor, org, project).await?;
    client
        .signals(
            &backend,
            &tenant,
            &["v1", "telemetry", "sources"],
            operation,
            &json!({"project_id":backend,"scope":"product","environment":environment,"thread_id":thread_id}),
        )
        .await?;
    let result = client
        .signals(
            &backend,
            &tenant,
            &["v1", "telemetry", "credentials"],
            operation,
            &json!({"project_id":backend,"scope":"product","environment":environment,"name":name}),
        )
        .await?;
    crate::integrations::keep_telemetry_scope(&state.pool, project, &tenant, &backend).await?;
    if let Some(credential) = result["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    {
        record_creator(state, actor, org, project, credential, environment, name).await?;
        sqlx::query(
            "INSERT INTO telemetry_applications(credential_id,project_id,environment,created_by) \
             VALUES($1,$2,$3,$4) ON CONFLICT (credential_id) DO NOTHING",
        )
        .bind(credential)
        .bind(project)
        .bind(environment)
        .bind(actor)
        .execute(&state.pool)
        .await?;
    }
    Ok(result)
}

/// One audit event per application: who created its key, and where.
async fn record_creator(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    credential: Uuid,
    environment: &str,
    name: &str,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) \
         SELECT $1,$2,$3,'telemetry.application_created',$4 \
         WHERE NOT EXISTS(SELECT 1 FROM audit_events WHERE org_id=$1 AND resource_id=$3 AND action='telemetry.application_created')",
    )
    .bind(org)
    .bind(actor)
    .bind(credential)
    .bind(json!({"projectId":project,"environment":environment,"name":name}))
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// The project's one "Telemetry investigations" thread, created on first use.
async fn diagnostics_thread(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<String> {
    let idea = "Telemetry investigations";
    let operation_id = format!("telemetry-diagnostics:{project}");
    let with_thread_kind = json!({"orgId":org,"projectId":project,"idea":idea,"threadKind":"work","parentThreadIds":[]});
    let mut with_scope_parent = with_thread_kind.clone();
    with_scope_parent["scopeParentId"] = json!(project);
    let recorded: Option<Value> = sqlx::query_scalar(
        "SELECT result FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND kind='thread_create' AND state='complete' AND request IN ($4,$5)",
    )
    .bind(org)
    .bind(actor)
    .bind(&operation_id)
    .bind(&with_thread_kind)
    .bind(&with_scope_parent)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let thread = match recorded {
        Some(result) => {
            state.authz.check(actor, org, project, "create").await?;
            let id = crate::workspace::payload_id(&result, "id")?;
            crate::workspace::project_thread(state, actor, id).await?
        }
        None => {
            crate::workspace::create_thread_as(
                state,
                actor,
                crate::workspace::CreateThread {
                    org_id: org,
                    project_id: Some(project),
                    idea: idea.into(),
                    operation_id,
                    attachment_ids: vec![],
                },
            )
            .await?
        }
    };
    thread["id"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::Unavailable("Diagnostic thread was not created.".into()))
}
