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
    operation_id: String,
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
    if !valid_operation_id(&input.operation_id) {
        return Err(AppError::Invalid(
            "Provide a stable Signals operation ID.".into(),
        ));
    }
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
    let (tenant, backend) = crate::integrations::telemetry_scope(
        context.organization_id,
        project,
        row.get("backend_tenant_id"),
        row.get("backend_project_id"),
    )?;
    let client = crate::integrations::clients::Clients::configured(context.organization_id)?
        .within_signals_project(project);
    if input.action == "errors" {
        let query = error_query(&input.payload)?;
        let query = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        return client
            .signals_read_query(&backend, &tenant, &["v1", "telemetry", "errors"], &query)
            .await;
    }
    let mut path = vec!["v1".to_string(), "investigations".to_string()];
    match input.action.as_str() {
        "claim" => {
            if input.investigation_id.is_some_and(|id| {
                input.payload["investigation_id"].as_str() != Some(id.to_string().as_str())
            }) {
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
    let request = serde_json::json!({"action":&input.action,
        "investigationId":input.investigation_id,"payload":&input.payload});
    let operation = format!("signals.{}", input.action);
    let confirmed = crate::integrations::operations::begin(
        state,
        context.organization_id,
        target,
        context.actor_id,
        &input.operation_id,
        &operation,
        &request,
    )
    .await?;
    let lease = match confirmed {
        crate::integrations::operations::Reservation::Complete(receipt)
            if input.action == "complete" =>
        {
            return Ok(receipt);
        }
        crate::integrations::operations::Reservation::Complete(_) => None,
        crate::integrations::operations::Reservation::Held(lease) => Some(lease),
    };
    let result = client
        .signals_diagnosis(
            &backend,
            &tenant,
            &path.iter().map(String::as_str).collect::<Vec<_>>(),
            &input.operation_id,
            &input.payload,
        )
        .await;
    // Keep lifecycle acknowledgements durable. Query receipts retain only their
    // evidence identity; raw telemetry remains in its retention-owned store.
    if let Some(lease) = &lease {
        let recorded = result
            .as_ref()
            .ok()
            .map(|value| Ok(recorded_receipt(&input.action, value)));
        crate::integrations::operations::finish(
            state,
            context.organization_id,
            context.actor_id,
            &input.operation_id,
            lease,
            recorded.as_ref().unwrap_or(&result),
        )
        .await?;
    }
    result
}

fn error_query(payload: &Value) -> AppResult<Vec<(String, String)>> {
    let fields = payload
        .as_object()
        .ok_or_else(|| AppError::Invalid("Provide Signals error filters.".into()))?;
    fields
        .iter()
        .map(|(key, value)| {
            let value = value.as_str().filter(|value| value.len() <= 2048);
            if !matches!(
                key.as_str(),
                "start"
                    | "end"
                    | "scope"
                    | "environment"
                    | "service"
                    | "operation"
                    | "fingerprint"
                    | "cohort"
                    | "track"
                    | "code"
                    | "cursor"
            ) || value.is_none()
            {
                return Err(AppError::Invalid(
                    "Choose a supported Signals error filter.".into(),
                ));
            }
            Ok((key.clone(), value.unwrap_or_default().to_owned()))
        })
        .collect()
}

fn recorded_receipt(action: &str, value: &Value) -> Value {
    if action == "query" {
        serde_json::json!({"evidence_id":value["evidence_id"]})
    } else {
        value.clone()
    }
}

fn valid_operation_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_receipts_do_not_duplicate_raw_telemetry() {
        let result = serde_json::json!({"evidence_id":"query-1", "result":{"body":"private"}});
        assert_eq!(
            super::recorded_receipt("query", &result),
            serde_json::json!({"evidence_id":"query-1"})
        );
        assert_eq!(super::recorded_receipt("complete", &result), result);
    }
    #[test]
    fn operation_ids_match_the_signals_contract() {
        for id in [
            "query-logs-1",
            "claim:stable_2",
            "ef5e3f71-8f35-4f96-88ac-48af7fc1642c",
        ] {
            assert!(super::valid_operation_id(id));
        }
        for id in ["", " invalid", "../query", "query/1", "é", &"x".repeat(129)] {
            assert!(!super::valid_operation_id(id));
        }
    }
}
