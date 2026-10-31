//! Stable issuer-backed principals for Discovery workspaces and delivery threads.
use super::identity::ZitadelClient;
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

/// The resource to which an agent's identity is permanently bound.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Discovery,
    Delivery,
}

impl AgentKind {
    fn name(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Delivery => "delivery",
        }
    }
}

/// A persistent agent identity, independent of its current runtime session.
pub struct AgentPrincipal {
    pub id: Uuid,
    pub principal: system_identity::Principal,
}

/// Ensure one registered machine principal for an already-authorized System resource.
///
/// The caller checks permission to start that resource's work. A durable pending
/// row reserves the exact issuer and subject before contacting Zitadel, so an
/// interrupted registration cannot create a replacement identity.
pub async fn ensure(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    resource: Uuid,
    kind: AgentKind,
) -> AppResult<AgentPrincipal> {
    let zitadel = ZitadelClient::for_state(state)?;
    let scoped: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources r JOIN projects p ON p.id=$3 AND p.org_id=$2 WHERE r.id=$1 AND r.org_id=$2 AND (r.project_id=$3 OR r.id=$3))")
        .bind(resource).bind(org).bind(project).fetch_one(&state.pool).await?;
    if !scoped {
        return Err(AppError::Forbidden);
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(kind,resource_id) DO NOTHING")
        .bind(id).bind(org).bind(project).bind(resource).bind(kind.name())
        .bind(&zitadel.config.issuer).bind(id.to_string()).execute(&state.pool).await?;
    let row = sqlx::query("SELECT id,org_id,project_id,issuer,subject,state FROM agent_principals WHERE kind=$1 AND resource_id=$2")
        .bind(kind.name()).bind(resource).fetch_one(&state.pool).await?;
    let principal = system_identity::Principal::new(
        row.get::<String, _>("issuer"),
        row.get::<String, _>("subject"),
    )
    .map_err(|_| AppError::Forbidden)?;
    if row.get::<Uuid, _>("org_id") != org
        || row.get::<Uuid, _>("project_id") != project
        || principal.issuer() != zitadel.config.issuer
        || row.get::<String, _>("state") == "revoked"
    {
        return Err(AppError::Forbidden);
    }
    let id: Uuid = row.get("id");
    let path = format!("/v2/users/{}", principal.subject());
    let user = match zitadel.request(Method::GET, &path, None).await {
        Ok(user) => user,
        Err(AppError::NotFound) if row.get::<String, _>("state") == "pending" => {
            zitadel.request(Method::POST, "/v2/users/new", Some(json!({
                "userId":principal.subject(), "organizationId":zitadel.config.org_id,
                "username":format!("system-{}-{}",kind.name(),id.simple()),
                "machine":{"name":format!("System {} {resource}",kind.name()),
                    "description":"System-owned agent principal", "accessTokenType":"ACCESS_TOKEN_TYPE_JWT"}
            }))).await?;
            zitadel.request(Method::GET, &path, None).await?
        }
        Err(error) => return Err(error),
    };
    validate_machine(&user, &zitadel.config.org_id, principal.subject())?;
    let changed = sqlx::query(
        "UPDATE agent_principals SET state='active' WHERE id=$1 AND state IN ('pending','active')",
    )
    .bind(id)
    .execute(&state.pool)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(AppError::Forbidden);
    }
    Ok(AgentPrincipal { id, principal })
}

fn validate_machine(value: &Value, organization: &str, subject: &str) -> AppResult<()> {
    let user = &value["user"];
    if user["userId"].as_str() != Some(subject)
        || user["details"]["resourceOwner"].as_str() != Some(organization)
        || !user["machine"].is_object()
        || user["state"].as_str() != Some("USER_STATE_ACTIVE")
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_registration_cannot_adopt_a_human_or_foreign_identity() {
        let value = json!({"user":{"userId":"agent","details":{"resourceOwner":"org"},
            "machine":{},"state":"USER_STATE_ACTIVE"}});
        assert!(validate_machine(&value, "org", "agent").is_ok());
        assert!(validate_machine(&value, "other", "agent").is_err());
        assert!(validate_machine(&value, "org", "other").is_err());
        let mut human = value.clone();
        human["user"].as_object_mut().unwrap().remove("machine");
        assert!(validate_machine(&human, "org", "agent").is_err());
        let mut inactive = value;
        inactive["user"]["state"] = json!("USER_STATE_INACTIVE");
        assert!(validate_machine(&inactive, "org", "agent").is_err());
    }
}
