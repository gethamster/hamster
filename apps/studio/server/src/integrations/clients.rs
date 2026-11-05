use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;
mod retained_transport;
#[cfg(test)]
mod tests;

pub use studio_core::credentials::Credentials;
pub struct Clients {
    pub http: reqwest::Client,
    pub harness: url::Url,
    pub horde: Option<url::Url>,
    pub releases: Option<url::Url>,
    pub signals: Option<url::Url>,
    secret: String,
    principal: system_identity::Principal,
    audience: String,
    credentials: HashMap<String, Credentials>,
    retained_transport: HashMap<String, url::Url>,
    owner_aliases: super::runtime_owners::Aliases,
}
#[derive(Serialize)]
struct Assertion {
    organization_id: String,
    conversation_id: String,
    actor_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    automation_grant_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    invocation_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    initiating_actor_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_grant_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_external_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dream_run: Option<&'static str>,
    tenant_id: String,
    project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    application_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    application_revision: Option<String>,
}
impl Clients {
    pub fn configured(organization: Uuid) -> AppResult<Self> {
        let unavailable =
            || AppError::Unavailable("Agent connection has not been configured.".into());
        let secret =
            studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET").map_err(|_| unavailable())?;
        if secret.len() < 32 {
            return Err(unavailable());
        }
        let mut credentials: HashMap<String, Credentials> = serde_json::from_str(
            &studio_core::env::var("STUDIO_BACKEND_CREDENTIALS_JSON")
                .unwrap_or_else(|_| "{}".into()),
        )
        .map_err(|_| AppError::Unavailable("Backend credentials are unavailable.".into()))?;
        credentials.retain(|_, grant| grant.organization_id == organization);
        Ok(Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(75))
                .build()
                .map_err(|_| unavailable())?,
            harness: base(
                &studio_core::env::var("STUDIO_HARNESS_URL").map_err(|_| unavailable())?,
            )?,
            horde: optional_base("STUDIO_HORDE_URL")?,
            releases: optional_base("STUDIO_RELEASES_URL")?,
            signals: optional_base("STUDIO_SIGNALS_URL")?,
            secret,
            principal: crate::agent_access::local_principal()?,
            audience: studio_core::env::var("STUDIO_HARNESS_SERVICE_AUDIENCE")
                .unwrap_or_else(|_| "adam-studio".into()),
            credentials,
            retained_transport: retained_transport::configured()?,
            owner_aliases: super::runtime_owners::Aliases::configured()?,
        })
    }
    pub fn grant(&self, project: &str, tenant: &str) -> AppResult<&Credentials> {
        self.credentials
            .get(project)
            .filter(|g| g.tenant_id == tenant)
            .ok_or(AppError::Forbidden)
    }
    pub fn signals_read_enabled(&self, project: &str, tenant: &str) -> AppResult<bool> {
        Ok(self.grant(project, tenant)?.signals_token.is_some())
    }
    pub fn conversation_request(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        conversation: &super::conversations::Conversation,
        actor: Uuid,
        external_grant_id: Option<Uuid>,
    ) -> AppResult<reqwest::RequestBuilder> {
        self.conversation_request_with_attributes(
            method,
            segments,
            conversation,
            actor,
            external_grant_id,
            None,
        )
    }
    /// Only canonical server-issued continuation metadata is carried into the signed assertion.
    pub fn conversation_request_with_attributes(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        conversation: &super::conversations::Conversation,
        actor: Uuid,
        external_grant_id: Option<Uuid>,
        attributes: Option<&Value>,
    ) -> AppResult<reqwest::RequestBuilder> {
        let attribute = |key: &str| -> AppResult<Option<Uuid>> {
            attributes
                .and_then(|v| v.get(key))
                .map(|v| {
                    v.as_str()
                        .and_then(|s| s.parse().ok())
                        .ok_or(AppError::Forbidden)
                })
                .transpose()
        };
        if attributes.is_some_and(|v| {
            v.as_object().is_none_or(|o| {
                o.keys().any(|k| {
                    !matches!(
                        k.as_str(),
                        "automationGrantId" | "invocationId" | "initiatingActorId"
                    )
                })
            })
        }) {
            return Err(AppError::Forbidden);
        }
        let automation_grant_id = attribute("automationGrantId")?;
        let invocation_id = attribute("invocationId")?;
        let initiating_actor_id = attribute("initiatingActorId")?;
        if automation_grant_id.is_some() != invocation_id.is_some()
            || automation_grant_id.is_some() != initiating_actor_id.is_some()
        {
            return Err(AppError::Forbidden);
        }
        if let (Some(bound), Some(caller)) = (conversation.native_external_grant, external_grant_id)
            && bound != caller
        {
            return Err(AppError::Forbidden);
        }
        if conversation.application_id == "branch-agent" {
            self.grant(&conversation.backend_project, &conversation.tenant)?;
        } else if conversation.application_id != "system-agent" {
            return Err(AppError::Unavailable(
                "Conversation application is unavailable.".into(),
            ));
        }
        let now = chrono::Utc::now().timestamp().max(0) as u64;
        let claim = Assertion {
            organization_id: conversation.org.to_string(),
            conversation_id: conversation.id.to_string(),
            actor_id: actor.to_string(),
            automation_grant_id,
            invocation_id,
            initiating_actor_id,
            external_grant_id: conversation.native_external_grant.or(external_grant_id),
            native_external_session: conversation
                .native_external_grant
                .and(conversation.session.clone()),
            dream_run: conversation.dream_run,
            tenant_id: conversation.tenant.clone(),
            project_id: conversation.backend_project.clone(),
            application_id: Some(conversation.application_id.clone()),
            application_revision: conversation.application_revision.clone(),
        };
        // A thread minion verifies only its own generation's derived key.
        let key = conversation
            .minion
            .as_ref()
            .map_or(self.secret.as_str(), |route| route.key.as_str());
        let assertion = system_identity::proof::SigningKey::derive(key, "system-to-agent")
            .and_then(|key| key.sign(&self.principal, &self.audience, &claim, now))
            .map_err(|_| AppError::Unavailable("Agent authentication is unavailable.".into()))?;
        if let Some(route) = &conversation.minion {
            return Ok(self
                .http
                .request(method, endpoint(&environment_route(&route.url)?, segments)?)
                .header("x-studio-assertion", assertion)
                .header("x-adam-tenant", &conversation.tenant)
                .header("x-adam-project", &conversation.backend_project));
        }
        let owner_url = base(&conversation.runtime_url)?;
        let alias_transport = if conversation.application_id == "system-agent" {
            self.owner_aliases.transport(
                conversation.org,
                &crate::intelligence::runtime_affinity::Profile {
                    runtime_url: conversation.runtime_url.clone(),
                    application_id: conversation.application_id.clone(),
                    application_revision: conversation
                        .application_revision
                        .clone()
                        .ok_or(AppError::Forbidden)?,
                    tenant_id: conversation.tenant.clone(),
                    project_id: conversation.backend_project.clone(),
                },
            )?
        } else {
            None
        };
        let transport = alias_transport
            .as_ref()
            .or_else(|| self.retained_transport.get(owner_url.as_str()))
            .unwrap_or(&owner_url);
        Ok(self
            .http
            .request(method, endpoint(transport, segments)?)
            .header("x-studio-assertion", assertion)
            .header("x-adam-tenant", &conversation.tenant)
            .header("x-adam-project", &conversation.backend_project))
    }
    pub async fn horde(
        &self,
        project: &str,
        tenant: &str,
        operation: &str,
        args: &Value,
    ) -> AppResult<Value> {
        let base = self
            .horde
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Delivery is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .horde_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        json_response(
            self.http
                .post(endpoint(
                    base,
                    &["v1", "projects", project, "operations", operation],
                )?)
                .bearer_auth(token)
                .json(args)
                .send()
                .await,
        )
        .await
    }
    pub async fn releases(
        &self,
        project: &str,
        tenant: &str,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<&Value>,
    ) -> AppResult<Value> {
        let base = self
            .releases
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Releases is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .releases_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        let request = self
            .http
            .request(method, endpoint(base, segments)?)
            .bearer_auth(token);
        json_response(
            match body {
                Some(body) => request.json(body),
                None => request,
            }
            .send()
            .await,
        )
        .await
    }
    pub async fn signals_diagnosis(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
        operation: &str,
        body: &Value,
    ) -> AppResult<Value> {
        let base = self
            .signals
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Signals is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .signals_diagnosis_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        json_response(
            self.http
                .post(endpoint(base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .header("Idempotency-Key", operation)
                .json(body)
                .send()
                .await,
        )
        .await
    }
    pub async fn signals(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
        operation: &str,
        body: &Value,
    ) -> AppResult<Value> {
        let base = self
            .signals
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Signals is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .signals_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        json_response(
            self.http
                .post(endpoint(base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .header("Idempotency-Key", operation)
                .json(body)
                .send()
                .await,
        )
        .await
    }
    pub async fn release_status(&self, project: &str, tenant: &str, key: &str) -> AppResult<Value> {
        let base = self
            .releases
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Releases is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .releases_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        json_response(
            self.http
                .get(endpoint(base, &["v1", "releases", key])?)
                .bearer_auth(token)
                .query(&[("tenant_id", tenant), ("project_id", project)])
                .send()
                .await,
        )
        .await
    }
    pub async fn signals_read(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
    ) -> AppResult<Value> {
        let base = self
            .signals
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("Signals is not configured.".into()))?;
        let token = self
            .grant(project, tenant)?
            .signals_token
            .as_ref()
            .ok_or(AppError::Forbidden)?;
        json_response(
            self.http
                .get(endpoint(base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .query(&[("project_id", project)])
                .send()
                .await,
        )
        .await
    }
}
pub async fn json_response(
    response: Result<reqwest::Response, reqwest::Error>,
) -> AppResult<Value> {
    let mut response = response.map_err(|_| {
        AppError::Unavailable(
            "Backend response was lost; retry with the same operation ID to reconcile.".into(),
        )
    })?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        AppError::Unavailable(
            "Backend response was interrupted; reconcile the original operation.".into(),
        )
    })? {
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(AppError::Unavailable(
                "Backend response exceeds the supported size.".into(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if !status.is_success() {
        if matches!(status.as_u16(), 401 | 403) {
            let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
            let rejection = match body["error"].as_str() {
                Some("Session access denied.") => "session_owner",
                Some("This deployment does not accept a forwarded principal.") => {
                    "forwarded_principal"
                }
                _ => "authorization",
            };
            tracing::warn!(
                status = status.as_u16(),
                rejection,
                "Agent rejected authenticated request"
            );
        }
        if status.as_u16() == 409 {
            let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
            match body["code"].as_str() {
                // Eve guarantees these rejections have not delivered this message.
                // A starting session must retain its original delivery identity.
                Some("session_not_ready") => return Err(AppError::AgentSessionStarting),
                // A terminal runtime session cannot accept a retry. The owning
                // conversation may preserve its history and start a new generation.
                Some("session_not_active") => return Err(AppError::AgentSessionEnded),
                _ => {}
            }
        }
        return Err(match status.as_u16() {
            401 | 403 => AppError::Forbidden,
            404 => AppError::NotFound,
            409 => AppError::Conflict(
                "The backend rejected a conflicting operation or version.".into(),
            ),
            400 | 422 => AppError::Invalid("The backend rejected this request.".into()),
            _ => AppError::Unavailable(
                "Backend operation may be incomplete; reconcile with the same operation ID.".into(),
            ),
        });
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        AppError::Unavailable(
            "Backend returned an unreadable receipt; reconcile the original operation.".into(),
        )
    })
}
pub fn endpoint(base: &url::Url, segments: &[&str]) -> AppResult<url::Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| AppError::Unavailable("Invalid backend URL.".into()))?
        .pop_if_empty()
        .extend(segments);
    Ok(url)
}
fn optional_base(key: &str) -> AppResult<Option<url::Url>> {
    studio_core::env::var(key)
        .ok()
        .map(|v| base(&v))
        .transpose()
}
/// A thread or team environment's route, validated when the owner activated it.
fn environment_route(value: &str) -> AppResult<url::Url> {
    let url =
        url::Url::parse(value).map_err(|_| AppError::Unavailable("Invalid backend URL.".into()))?;
    let name = url
        .path()
        .strip_prefix("/sandboxes/")
        .and_then(|rest| rest.strip_suffix('/'))
        .ok_or_else(|| AppError::Unavailable("Invalid backend URL.".into()))?;
    crate::team_work::minion::owner_route(value, name)
        .map_err(|_| AppError::Unavailable("Invalid backend URL.".into()))?;
    Ok(url)
}
fn base(value: &str) -> AppResult<url::Url> {
    let url =
        url::Url::parse(value).map_err(|_| AppError::Unavailable("Invalid backend URL.".into()))?;
    let private = url.scheme() == "http"
        && url.host_str().is_some_and(|h| {
            matches!(h, "localhost" | "127.0.0.1" | "::1" | "[::1]")
                || h.ends_with(".svc.cluster.local")
        });
    if !(url.scheme() == "https" || private)
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(AppError::Unavailable(
            "Backend transport must be HTTPS or private loopback.".into(),
        ));
    }
    Ok(url)
}

/// Trusted organization execution namespace; it is not a repository binding.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OrganizationExecution {
    pub tenant_id: String,
    pub project_id: String,
    pub runtime_url: String,
    pub application_id: String,
    pub revision: String,
}
pub fn organization_execution(org: Uuid) -> AppResult<OrganizationExecution> {
    let raw = studio_core::env::var("STUDIO_ORGANIZATION_EXECUTION_JSON").map_err(|_| {
        AppError::Unavailable("Chief has not been configured for this organization.".into())
    })?;
    let mappings: HashMap<Uuid, OrganizationExecution> =
        serde_json::from_str(&raw).map_err(|_| {
            AppError::Unavailable("Organization execution configuration is invalid.".into())
        })?;
    let route = mappings.get(&org).cloned().ok_or_else(|| {
        AppError::Unavailable("Chief has not been configured for this organization.".into())
    })?;
    base(&route.runtime_url)?;
    if route.application_id != "system-agent"
        || [&route.tenant_id, &route.project_id, &route.revision]
            .iter()
            .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
    {
        return Err(AppError::Unavailable(
            "Organization execution configuration is invalid.".into(),
        ));
    }
    Ok(route)
}
