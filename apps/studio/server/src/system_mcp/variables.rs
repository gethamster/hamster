//! `variables` and `secrets`: what Settings > Variables and secrets shows and changes, for an
//! agent of an admin of this instance, in the grant's project, through the code that page uses
//! (`variables::agent`). A plain variable's value passes through this connection. A secret's
//! value never does: `read variables` gives the page where the person adds or replaces one.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    variables::agent::{self, Saved},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const LIST: &str = "variables.list";
pub const CREATE: &str = "variables.create";
pub const UPDATE: &str = "variables.update";
pub const REMOVE: &str = "variables.remove";
pub const REMOVE_SECRET: &str = "secrets.remove";
pub const OPERATIONS: [&str; 5] = [LIST, CREATE, UPDATE, REMOVE, REMOVE_SECRET];

/// What `read variables` tells the agent about secrets.
const SECRET_GUIDANCE: &str = concat!(
    "Secret values never pass through this connection. \
    To add or replace a secret, give the person connectUrl. \
    They add it in ",
    studio_core::product_name!(),
    ", under Variables and secrets."
);

/// Why a variables operation did not apply.
pub(super) enum Refusal {
    App(AppError),
    /// `create variables` found a variable or secret with this name and environment.
    Taken {
        name: String,
        id: Uuid,
        secret: bool,
        revision: i64,
    },
}

impl From<AppError> for Refusal {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl Refusal {
    /// The refusal's message and the next call, for a `Taken` name.
    pub(super) fn taken(&self) -> Option<(String, String)> {
        let Self::Taken {
            name,
            id,
            secret,
            revision,
        } = self
        else {
            return None;
        };
        Some(if *secret {
            (
                format!("A secret named {name} exists for this environment. Nothing changed."),
                "Use a different name. To replace the secret, read variables and give the person connectUrl.".into(),
            )
        } else {
            (
                format!("A variable named {name} exists for this environment. Nothing changed."),
                format!(
                    "To change its value, read its row settings/project/variables/{id} through the same project path as this call, then update it there with ?expectedValue=<the revision that read shows> (it was {revision} when this call ran) and the whole row form as body. Confirm with the person first."
                ),
            )
        })
    }
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> Result<Value, Refusal> {
    let (actor, org, project) = (grant.actor_id, grant.org_id, grant.project_id);
    let consumers = consumers(args);
    let value = args["value"].as_str().unwrap_or_default();
    match operation {
        LIST => {
            let mut result = agent::list(state, actor, org, project).await?;
            result["connectUrl"] = json!(connect_url(state, project));
            result["guidance"] = json!(SECRET_GUIDANCE);
            Ok(result)
        }
        CREATE => {
            let key = args["operationId"].as_str().unwrap_or_default();
            let id = super::tools::change_operation(CREATE, grant, key);
            let name = args["name"].as_str().unwrap_or_default();
            let environment = args["environment"].as_str().unwrap_or_default();
            let target = (name, environment);
            let saved = agent::create(
                state,
                actor,
                org,
                project,
                id,
                target,
                value,
                consumers.as_deref(),
            )
            .await?;
            match saved {
                Saved::Written(row) => Ok(json!({"variable": row, "created": true})),
                Saved::Replayed(row) => Ok(json!({"variable": row, "created": false})),
                Saved::Taken { id, kind, revision } => Err(Refusal::Taken {
                    name: name.into(),
                    id,
                    secret: kind == "secret",
                    revision,
                }),
            }
        }
        UPDATE => {
            let target = (id(args, "variableId")?, revision(args)?);
            let row = agent::update(
                state,
                actor,
                org,
                project,
                target,
                value,
                consumers.as_deref(),
                Some(crate::variables::WriteGrant::Legacy(grant)),
            )
            .await?;
            Ok(json!({"variable": row}))
        }
        REMOVE => {
            let target = (id(args, "variableId")?, revision(args)?);
            agent::remove(
                state,
                actor,
                org,
                project,
                target,
                Some(crate::variables::WriteGrant::Legacy(grant)),
            )
            .await?;
            Ok(json!({"variableId": target.0, "removed": true}))
        }
        REMOVE_SECRET => {
            let target = (id(args, "secretId")?, revision(args)?);
            agent::remove_secret(
                state,
                actor,
                org,
                project,
                target,
                Some(crate::variables::WriteGrant::Legacy(grant)),
            )
            .await?;
            Ok(json!({"secretId": target.0, "removed": true}))
        }
        _ => Err(AppError::Invalid("Unsupported variables operation.".into()).into()),
    }
}

/// `{origin}/#settings/projects/<id>/variables`: Settings → Project → Variables and secrets.
fn connect_url(state: &AppState, project: Uuid) -> String {
    super::links::ProjectSettingsPage::Variables.url(state.config.origin(), project)
}

fn consumers(args: &Value) -> Option<Vec<String>> {
    args.get("consumers")?.as_array().map(|items| {
        items
            .iter()
            .filter_map(|item| item.as_str().map(String::from))
            .collect()
    })
}

fn id(args: &Value, name: &str) -> AppResult<Uuid> {
    args[name]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| AppError::Invalid(format!("{name} must be an ID from read variables.")))
}

fn revision(args: &Value) -> AppResult<i64> {
    args["revision"]
        .as_i64()
        .filter(|revision| *revision >= 1)
        .ok_or_else(|| AppError::Invalid("Give ?revision=<n> from read variables.".into()))
}
