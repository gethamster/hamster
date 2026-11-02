//! A narrowing effect bound frozen in owning invocation arguments, never in model input.
use super::{ExecutionContext, automation_permits, coordination};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

pub(crate) const DIAGNOSIS_MARKER: &str = "execution.signals_diagnosis";
pub(super) const MARKER: &str = "execution.read_only";

pub(crate) fn validate(action: &str, arguments: &Value) -> AppResult<bool> {
    if let Some(id) = arguments.get("signalsDiagnosis") {
        if action != "agent.invoke"
            || arguments["readOnly"] != true
            || id.as_str().and_then(|v| Uuid::parse_str(v).ok()).is_none()
        {
            return Err(AppError::Invalid(
                "Signals diagnosis requires a fixed investigation and read-only invocation.".into(),
            ));
        }
    }
    let Some(value) = arguments.get("readOnly") else {
        return Ok(false);
    };
    if !matches!(action, "agent.invoke" | "agent.continue") {
        return Err(AppError::Invalid(
            "Read-only execution requires an agent action.".into(),
        ));
    }
    value
        .as_bool()
        .ok_or_else(|| AppError::Invalid("readOnly must be a boolean.".into()))
}

pub(crate) async fn validate_approved_in_tx(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    grant: Uuid,
    action: &str,
    arguments: &Value,
) -> AppResult<()> {
    validate(action, arguments)?;
    let proposals: Vec<Value> = sqlx::query_scalar("SELECT proposal FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'")
        .bind(org).bind(grant).fetch_all(&mut *conn).await?;
    for proposal in proposals {
        validate(
            proposal["action"].as_str().ok_or(AppError::Forbidden)?,
            &proposal["arguments"],
        )?;
        if proposal["arguments"].get("readOnly") != arguments.get("readOnly") {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}

pub(super) async fn apply(
    state: &AppState,
    context: &mut ExecutionContext,
    root: &str,
    grant_action: &str,
) -> AppResult<()> {
    let grant = context.automation_grant_id.ok_or(AppError::Forbidden)?;
    let rows = sqlx::query("SELECT * FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND actor_id=$3 AND work_ref->>'conversationId'=$4 AND work_ref->>'sessionId'=$5")
        .bind(context.organization_id).bind(grant).bind(context.actor_id)
        .bind(context.conversation_id.ok_or(AppError::Forbidden)?.to_string()).bind(root)
        .fetch_all(&state.pool).await?;
    let mut restricted = false;
    let mut diagnosis = false;
    for row in &rows {
        let action: String = row.get("action");
        let arguments: Value = row.get("arguments");
        let read_only = validate(&action, &arguments)?;
        if read_only {
            if rows.len() != 1
                || action != grant_action
                || row.get::<String, _>("state") != "running"
                || row.get::<chrono::DateTime<chrono::Utc>, _>("deadline") <= chrono::Utc::now()
                || row.get::<Value, _>("work_ref")["cancelConfirmed"] == true
                || !row.get::<Value, _>("work_ref")["nativeRuntimeTerminal"].is_null()
            {
                return Err(AppError::Forbidden);
            }
            let mut tx = state.pool.begin().await?;
            coordination::grant_authorized(
                state,
                &mut tx,
                context,
                grant,
                row.get("target_id"),
                &action,
            )
            .await?;
            let current =
                sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR SHARE")
                    .bind(row.get::<Uuid, _>("id"))
                    .fetch_one(&mut *tx)
                    .await?;
            let reference: Value = current.get("work_ref");
            if current.get::<Uuid, _>("org_id") != context.organization_id
                || current.get::<Uuid, _>("grant_id") != grant
                || current.get::<Uuid, _>("actor_id") != context.actor_id
                || current.get::<String, _>("action") != action
                || current.get::<Value, _>("arguments") != arguments
                || current.get::<String, _>("state") != "running"
                || current.get::<chrono::DateTime<chrono::Utc>, _>("deadline") <= chrono::Utc::now()
                || reference["conversationId"] != context.conversation_id.unwrap().to_string()
                || reference["sessionId"] != root
                || reference["cancelConfirmed"] == true
                || !reference["nativeRuntimeTerminal"].is_null()
            {
                return Err(AppError::Forbidden);
            }
            validate_approved_in_tx(&mut tx, context.organization_id, grant, &action, &arguments)
                .await?;
            tx.commit().await?;
            restricted = true;
            diagnosis = arguments.get("signalsDiagnosis").is_some();
        }
    }
    // An approved read-only grant cannot be borrowed by an unbound replacement root.
    let approved: Vec<Value> = sqlx::query_scalar("SELECT proposal FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'")
        .bind(context.organization_id).bind(grant).fetch_all(&state.pool).await?;
    for proposal in approved {
        let approved_only = validate(
            proposal["action"].as_str().ok_or(AppError::Forbidden)?,
            &proposal["arguments"],
        )?;
        if approved_only != restricted {
            return Err(AppError::Forbidden);
        }
        if let Some(expected) = proposal["arguments"].get("readOnly")
            && (rows.len() != 1
                || rows[0].get::<Value, _>("arguments").get("readOnly") != Some(expected))
        {
            return Err(AppError::Forbidden);
        }
    }
    if restricted {
        if diagnosis {
            narrow_diagnosis(context);
        } else {
            narrow(context);
        }
    }
    Ok(())
}

pub(crate) fn narrow_diagnosis(context: &mut ExecutionContext) {
    context.capabilities.retain(|cap| {
        matches!(
            cap.as_str(),
            "signals.investigate" | "invocation.finish" | "invocation.get"
        )
    });
    context.capabilities.push(DIAGNOSIS_MARKER.into());
}
pub(crate) fn narrow(context: &mut ExecutionContext) {
    context.capabilities.retain(|cap| permits(cap));
    context.capabilities.push(MARKER.into());
}

pub(super) async fn own_lifecycle(
    state: &AppState,
    context: &ExecutionContext,
    capability: &str,
    arguments: &Value,
) -> AppResult<()> {
    if !context
        .capabilities
        .iter()
        .any(|cap| cap == MARKER || cap == DIAGNOSIS_MARKER)
        || capability != "invocation.get"
    {
        return Ok(());
    }
    let id = coordination::id(arguments, "id")?;
    let matches: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_invocations WHERE id=$1 AND org_id=$2 AND actor_id=$3 AND grant_id=$4 AND work_ref->>'conversationId'=$5)")
        .bind(id).bind(context.organization_id).bind(context.actor_id).bind(context.automation_grant_id)
        .bind(context.conversation_id.ok_or(AppError::Forbidden)?.to_string()).fetch_one(&state.pool).await?;
    if !matches {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

pub(super) fn permits(capability: &str) -> bool {
    capability == "context"
        || capability == "invocation.finish"
        || automation_permits("knowledge.read", capability)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnosis_is_bound_to_a_read_only_invocation_and_fixed_job() {
        let id = Uuid::new_v4();
        assert!(
            validate(
                "agent.invoke",
                &serde_json::json!({"readOnly":true,"signalsDiagnosis":id})
            )
            .unwrap()
        );
        for input in [
            serde_json::json!({"signalsDiagnosis":id}),
            serde_json::json!({"readOnly":false,"signalsDiagnosis":id}),
            serde_json::json!({"readOnly":true,"signalsDiagnosis":"arbitrary"}),
        ] {
            assert!(validate("agent.invoke", &input).is_err());
        }
        assert!(
            validate(
                "work.submit",
                &serde_json::json!({"readOnly":true,"signalsDiagnosis":id})
            )
            .is_err()
        );
    }
    #[test]
    fn validates_narrowing_argument_before_authorization() {
        assert!(!validate("agent.invoke", &serde_json::json!({})).unwrap());
        assert!(!validate("agent.continue", &serde_json::json!({"readOnly":false})).unwrap());
        assert!(validate("agent.invoke", &serde_json::json!({"readOnly":true})).unwrap());
        for value in [
            serde_json::json!("true"),
            serde_json::json!(null),
            serde_json::json!(1),
            serde_json::json!({}),
        ] {
            assert!(validate("agent.invoke", &serde_json::json!({"readOnly":value})).is_err());
        }
        assert!(validate("work.submit", &serde_json::json!({"readOnly":true})).is_err());
    }
}
