//! Native model budget scope. Models cannot grant themselves budget.
use super::{Claims, ExecutionContext};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use uuid::Uuid;

fn text<'a>(value: &'a Value, key: &str, max: usize) -> AppResult<&'a str> {
    value[key]
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= max)
        .ok_or(AppError::Forbidden)
}
fn id(value: &Value, key: &str) -> AppResult<Uuid> {
    text(value, key, 64)?
        .parse()
        .map_err(|_| AppError::Forbidden)
}

pub(crate) async fn scoped(
    state: &AppState,
    scope: &Value,
) -> AppResult<(AppState, ExecutionContext)> {
    let mut state = state.clone();
    let org = id(scope, "organizationId")?;
    let actor = id(scope, "actorId")?;
    let conversation = id(scope, "conversationId")?;
    let external = scope["externalGrantId"]
        .as_str()
        .map(str::parse::<Uuid>)
        .transpose()
        .map_err(|_| AppError::Forbidden)?;
    if let Some(g) = external {
        let grant = crate::agent_access::conversation_grant(&state, g, org, conversation).await?;
        if grant.org_id != org || grant.actor_id != actor {
            return Err(crate::model_access::denied(
                "scope: grant org or actor differs",
            ));
        }
        state.authz = std::sync::Arc::new(state.authz.within_project(org, grant.project_id, g));
    }
    let claims = Claims {
        organization_id: org,
        conversation_id: conversation,
        actor_id: actor,
        session_id: text(scope, "sessionId", 256)?.into(),
        external_grant_id: external,
        root_session_id: scope["rootSessionId"].as_str().map(str::to_owned),
        parent_session_id: scope["parentSessionId"].as_str().map(str::to_owned),
        parent_call_id: scope["parentCallId"].as_str().map(str::to_owned),
        specialist: scope["specialist"].as_str().map(str::to_owned),
    };
    let context = super::native_context(&state, &claims, false, None).await?;
    if let Some(binding) = scope.get("sandboxBindingId") {
        let binding: Uuid = binding
            .as_str()
            .ok_or(AppError::Forbidden)?
            .parse()
            .map_err(|_| AppError::Forbidden)?;
        match crate::team_work::minion::active(&state, binding).await {
            Ok((binding, _))
                if binding.conversation == conversation
                    && binding.actor == actor
                    && binding.org == org
                    && external == Some(binding.grant) => {}
            Ok(_) => {
                return Err(crate::model_access::denied(
                    "scope: thread binding differs from conversation, actor, org or grant",
                ));
            }
            Err(AppError::Unauthorized) => {
                let (binding, _) = crate::team_work::workspace::active(&state, binding).await?;
                if binding.org != org
                    || !crate::team_work::workspace::admits(&state, &binding, conversation).await?
                {
                    return Err(crate::model_access::denied(
                        "scope: workspace binding does not admit conversation",
                    ));
                }
            }
            Err(error) => return Err(error),
        }
    }

    Ok((state, context))
}

/// This entry point is only mounted on the authenticated native broker, never model tools.
pub async fn execute(state: &AppState, capability: &str, args: Value) -> AppResult<Value> {
    // The agent's budget callbacks are model admission: they run on its own connections.
    let state = &crate::model_access::admission_pool::state(state);
    if let Some(result) =
        crate::provider_models::budgets::try_execute(state, capability, &args).await?
    {
        return Ok(result);
    }
    if let Some(config) = crate::model_access::vertex::from_env()? {
        return crate::model_access::vertex::execute(state, &config, capability, &args).await;
    }
    if capability == "budget.reserve" && crate::model_access::config::from_env()?.is_some() {
        return crate::model_access::reserve(state, &args).await;
    }
    unmetered(state, capability, &args).await
}

/// Without a configured model policy there is no budget to reserve against: the scope is
/// still verified, `budget.policy` reports the unmetered development path, and every other
/// budget operation is refused.
pub(crate) async fn unmetered(
    state: &AppState,
    capability: &str,
    args: &Value,
) -> AppResult<Value> {
    if capability != "budget.policy" {
        return Err(AppError::Forbidden);
    }
    scoped(state, &args["scope"]).await?;
    Ok(json!({"kind":"unmetered"}))
}

#[cfg(test)]
#[path = "budgets/smoke.rs"]
pub(crate) mod smoke;
