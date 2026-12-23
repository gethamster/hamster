//! `models`: what Settings → Personal → Inference / Instance → Inference (Models tab) shows and changes, the model each job (Default, Discovery,
//! Built-in coding, Decisions) runs on; a delivery runs on the Discovery model, through the same Studio code under the member's own role. Only an
//! installation administrator changes the instance's defaults; every member changes their own.
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    provider_models::{self, Save},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const SETTINGS: &str = "models.settings";
pub const CATALOG: &str = "models.catalog";
pub const SAVE: &str = "models.save";
pub const CLEAR: &str = "models.clear";
pub const OPERATIONS: [&str; 4] = [SETTINGS, CATALOG, SAVE, CLEAR];

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    let member = grant.actor_id;
    let admin = crate::auth::identity::installation_administrator(&state.pool, member).await?;
    match operation {
        // The page names administrators across every organization the member belongs to, which
        // reach beyond this connection's organization, so they stay with the person.
        SETTINGS => {
            let mut settings = provider_models::settings_for(state, member, admin).await?;
            if let Some(settings) = settings.as_object_mut() {
                settings.remove("administrators");
            }
            Ok(settings)
        }
        CATALOG => provider_models::catalog_for(state, member, id(args, "connectionId")?).await,
        SAVE | CLEAR => {
            let save = operation == SAVE;
            let model = args["body"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty());
            if save && model.is_none() {
                return Err(AppError::Invalid(
                    "Give the exact model ID as body, from read models/connections/<connectionId>/catalog.".into(),
                ));
            }
            if !matches!(
                args["job"].as_str(),
                Some("system" | "discovery" | "delivery" | "decisions" | "coding")
            ) || !matches!(args["scope"].as_str(), Some("personal" | "instance"))
            {
                return Err(AppError::Invalid(
                    "Use models/defaults/<job> with job system, discovery, coding or decisions, and ?scope=personal or ?scope=instance (coding and decisions: only instance). Delivery runs on the Discovery model.".into(),
                ));
            }
            let input = Save {
                scope: text(args, "scope")?.to_owned(),
                role: text(args, "job")?.to_owned(),
                connection_id: if save {
                    Some(id(args, "connectionId")?)
                } else {
                    None
                },
                model_id: model.filter(|_| save).map(str::to_owned),
            };
            let (scope, job) = (input.scope.clone(), input.role.clone());
            provider_models::save_default(state, member, admin, input).await?;
            Ok(json!({"job": job, "scope": scope, "saved": save, "cleared": !save}))
        }
        _ => Err(AppError::Invalid("Unsupported models operation.".into())),
    }
}

fn text<'a>(args: &'a Value, name: &str) -> AppResult<&'a str> {
    args[name]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::Invalid(format!("Give ?{name}=.")))
}

fn id(args: &Value, name: &str) -> AppResult<Uuid> {
    args[name]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            AppError::Invalid(format!("{name} must be a connection id from read models."))
        })
}
