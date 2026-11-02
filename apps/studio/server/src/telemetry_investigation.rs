//! Diagnostic callbacks stay within the executing project's existing authority.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    operation_id: Uuid,
    action: String,
    investigation_id: Option<Uuid>,
    payload: Value,
}

pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Input = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Provide a bounded Signals investigation action.".into()))?;
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let target = context.resource_id.ok_or(AppError::Forbidden)?;
    state
        .authz
        .check(context.actor_id, context.organization_id, target, "execute")
        .await?;
    for actor in context
        .audience
        .iter()
        .chain(std::iter::once(&context.actor_id))
    {
        state
            .authz
            .check(*actor, context.organization_id, project, "read")
            .await?;
    }
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(project)
    .bind(context.organization_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Forbidden)?;
    let (tenant, backend) = crate::integrations::required_project_binding(
        row.get("backend_tenant_id"),
        row.get("backend_project_id"),
    )?;
    let client = crate::integrations::clients::Clients::configured(context.organization_id)?;
    let mut path = vec!["v1".to_string(), "investigations".to_string()];
    match input.action.as_str() {
        "claim" => {
            if input.investigation_id.is_some() {
                return Err(AppError::Forbidden);
            };
            path.push("claim".into());
        }
        "query" | "complete" => {
            path.push(
                input
                    .investigation_id
                    .ok_or(AppError::Forbidden)?
                    .to_string(),
            );
            path.push(
                if input.action == "query" {
                    "tools"
                } else {
                    "results"
                }
                .into(),
            );
        }
        _ => return Err(AppError::Forbidden),
    }
    client
        .signals_diagnosis(
            &backend,
            &tenant,
            &path.iter().map(String::as_str).collect::<Vec<_>>(),
            &input.operation_id.to_string(),
            &input.payload,
        )
        .await
}
