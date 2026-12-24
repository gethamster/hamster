use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock, time::Duration};
use uuid::Uuid;
mod retained_transport;
pub(crate) mod signals_scope;
#[cfg(test)]
mod tests;

pub use studio_core::credentials::Credentials;

// The transport carries no credentials. Every request still resolves its current
// organization and signed identity, while clones share DNS and keep-alive pools.
static HTTP: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(75))
        .build()
});
pub struct Clients {
    pub http: reqwest::Client,
    pub harness: url::Url,
    pub horde: Option<url::Url>,
    pub releases: Option<url::Url>,
    signals: Option<url::Url>,
    signals_project: Option<Uuid>,
    secret: String,
    principal: system_identity::Principal,
    audience: String,
    credentials: HashMap<String, Credentials>,
    retained_transport: HashMap<String, url::Url>,
    owner_aliases: super::runtime_owners::Aliases,
}

enum SignalsAccess {
    Operator,
    Diagnosis,
}

#[derive(Serialize)]
struct Assertion {
    organization_id: String,
    conversation_id: String,
    actor_id: String,
    /// Who sent this turn when it is not the conversation's starter (`actor_id`): a
    /// participant of a shared conversation. The session stays the starter's; the turn's
    /// tool calls act as the speaker, with their own permissions (agent-harness level 8).
    #[serde(skip_serializing_if = "Option::is_none")]
    speaker_id: Option<String>,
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
            http: HTTP.as_ref().map_err(|_| unavailable())?.clone(),
            harness: base(
                &studio_core::env::var("STUDIO_HARNESS_URL").map_err(|_| unavailable())?,
            )?,
            horde: optional_base("STUDIO_HORDE_URL")?,
            releases: optional_base("STUDIO_RELEASES_URL")?,
            signals: optional_base("STUDIO_SIGNALS_URL")?,
            signals_project: None,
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
    /// The Signals credentials of a telemetry scope: the entry keyed by the project, or for
    /// the scope `telemetry_scope` derives (the instance's tenant, this client's Studio
    /// project) the instance's own connection. Only Signals calls use the fallback.
    fn signals_grant(&self, project: &str, tenant: &str) -> AppResult<&Credentials> {
        if self.credentials.contains_key(project) {
            return self.grant(project, tenant);
        }
        let derived = self
            .signals_project
            .is_some_and(|studio| studio.to_string() == project);
        self.credentials
            .get(studio_core::project_bindings::INSTANCE_SIGNALS)
            .filter(|grant| derived && grant.tenant_id == tenant)
            .ok_or(AppError::Forbidden)
    }
    pub(crate) fn within_signals_project(mut self, project: Uuid) -> Self {
        self.signals_project = Some(project);
        self
    }

    fn private_signals<'a>(
        &self,
        grant: &'a Credentials,
    ) -> Option<&'a studio_core::credentials::SignalsConnection> {
        grant.signals_connection.as_ref().filter(|connection| {
            !connection.studio_project_id.is_nil()
                && self.signals_project == Some(connection.studio_project_id)
        })
    }

    pub(crate) fn uses_private_signals(&self, project: &str, tenant: &str) -> AppResult<bool> {
        Ok(self
            .private_signals(self.signals_grant(project, tenant)?)
            .is_some())
    }

    /// Whether the public telemetry address (`STUDIO_SIGNALS_URL`) feeds the Signals this
    /// project uses. A token one Signals issues is unknown to another.
    pub(crate) fn takes_public_telemetry(&self, project: &str, tenant: &str) -> AppResult<bool> {
        match self.private_signals(self.signals_grant(project, tenant)?) {
            Some(connection) => Ok(self.signals.as_ref() == Some(&base(&connection.url)?)),
            None => Ok(true),
        }
    }

    pub(crate) fn product_telemetry(&self, project: &str, tenant: &str) -> AppResult<bool> {
        Ok(!self.uses_private_signals(project, tenant)?)
    }

    /// The instance's own platform telemetry (System, Inference, Delivery) on shared Signals,
    /// when this client reads a Studio project of the instance's organization and tenant:
    /// Signals' address and the instance's operator token.
    fn platform_signals(&self, tenant: &str) -> Option<(url::Url, &str)> {
        self.signals_project?;
        let grant = self
            .credentials
            .get(studio_core::project_bindings::INSTANCE_SIGNALS)
            .filter(|grant| grant.tenant_id == tenant)?;
        let token = grant
            .signals_token
            .as_deref()
            .filter(|token| !token.trim().is_empty())?;
        Some((self.signals.clone()?, token))
    }

    /// Whether this Studio project can read its share of the instance's platform telemetry.
    pub(crate) fn reads_platform(&self, tenant: &str) -> bool {
        self.platform_signals(tenant).is_some()
    }

    /// This Studio project's share of the instance's platform telemetry: the traces whose spans
    /// name the project, read from the instance's own Signals project.
    async fn platform_read(
        &self,
        tenant: &str,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> AppResult<Value> {
        if let Some(answer) = signals_scope::platform_request(segments)? {
            return Ok(answer);
        }
        let studio = self.signals_project.ok_or(AppError::Forbidden)?.to_string();
        let (base, token) = self.platform_signals(tenant).ok_or(AppError::Forbidden)?;
        let data = signals_read_response(
            segments,
            self.http
                .get(endpoint(&base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .query(&[
                    (
                        "project_id",
                        studio_core::project_bindings::INSTANCE_SIGNALS,
                    ),
                    ("attributed_project", studio.as_str()),
                ])
                .query(query)
                .send()
                .await,
        )
        .await?;
        signals_scope::platform_response(data, segments, &studio)
    }

    pub fn signals_read_enabled(&self, project: &str, tenant: &str) -> AppResult<bool> {
        if self.signals.is_none()
            && !self
                .credentials
                .get(project)
                .is_some_and(|grant| self.private_signals(grant).is_some())
        {
            return Ok(false);
        }
        let grant = self.signals_grant(project, tenant)?;
        Ok(self.private_signals(grant).is_some() || grant.signals_token.is_some())
    }

    fn signals_connection(
        &self,
        project: &str,
        tenant: &str,
        access: SignalsAccess,
    ) -> AppResult<(url::Url, &str)> {
        let grant = self.signals_grant(project, tenant)?;
        let (url, token) = if let Some(connection) = self.private_signals(grant) {
            let token = match access {
                SignalsAccess::Operator => Some(connection.token.as_str()),
                SignalsAccess::Diagnosis => connection.diagnosis_token.as_deref(),
            };
            (base(&connection.url)?, token)
        } else {
            let url = self
                .signals
                .clone()
                .ok_or_else(|| AppError::Unavailable("Signals is not configured.".into()))?;
            let token = match access {
                SignalsAccess::Operator => grant.signals_token.as_deref(),
                SignalsAccess::Diagnosis => grant.signals_diagnosis_token.as_deref(),
            };
            (url, token)
        };
        let token = token
            .filter(|value| !value.trim().is_empty())
            .ok_or(AppError::Forbidden)?;
        Ok((url, token))
    }
    pub fn conversation_request(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        conversation: &super::conversations::Conversation,
        actor: Uuid,
        external_grant_id: Option<Uuid>,
    ) -> AppResult<reqwest::RequestBuilder> {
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
        // A participant of someone else's Chief conversation (`readers`) speaks in the
        // starter's session; the agent acts on their turn as them.
        let session_actor = conversation.session_actor(actor);
        let claim = Assertion {
            organization_id: conversation.org.to_string(),
            conversation_id: conversation.id.to_string(),
            actor_id: session_actor.to_string(),
            speaker_id: (session_actor != actor).then(|| actor.to_string()),
            external_grant_id: conversation.native_external_grant.or(external_grant_id),
            native_external_session: conversation
                .native_external_grant
                .and(conversation.session.clone()),
            dream_run: conversation.dream_run,
            tenant_id: conversation.tenant.clone(),
            project_id: conversation.backend_project.clone(),
            application_id: Some(conversation.application_id.clone()),
            // A workspace generation accepts only the revision it booted with.
            application_revision: conversation
                .minion
                .as_ref()
                .and_then(|route| route.revision.clone())
                .or_else(|| conversation.application_revision.clone()),
        };
        // A thread minion verifies only its own generation's derived key.
        let key = conversation
            .minion
            .as_ref()
            .map_or(self.secret.as_str(), |route| route.key.as_str());
        let assertion = system_identity::proof::SigningKey::derive_p384(key, "system-to-agent")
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
        let (base, token) = self.signals_connection(project, tenant, SignalsAccess::Diagnosis)?;
        let product = self.product_telemetry(project, tenant)?;
        let mut body = body.clone();
        if product {
            // Older Signals rejects this field before mutation; current Signals
            // enforces it in the same transaction as the diagnostic operation.
            let fields = body.as_object_mut().ok_or(AppError::Forbidden)?;
            if fields.get("scope").is_some_and(|scope| scope != "product") {
                return Err(AppError::Invalid(signals_scope::PRODUCT_ONLY.into()));
            }
            fields.insert("scope".into(), Value::String("product".into()));
        }
        let data = json_response(
            self.http
                .post(endpoint(&base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .header("Idempotency-Key", operation)
                .json(&body)
                .send()
                .await,
        )
        .await?;
        if product && signals_scope::contains_internal_scope(&data) {
            return Err(AppError::Forbidden);
        }
        Ok(data)
    }
    pub async fn signals(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
        operation: &str,
        body: &Value,
    ) -> AppResult<Value> {
        if self.product_telemetry(project, tenant)?
            && let ["v1", "findings", id, "resolutions"] = segments
        {
            self.signals_read(project, tenant, &["v1", "findings", id])
                .await?;
        }
        let (base, token) = self.signals_connection(project, tenant, SignalsAccess::Operator)?;
        json_response(
            self.http
                .post(endpoint(&base, segments)?)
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
    pub(crate) async fn signals_error_mutes(
        &self,
        project: &str,
        tenant: &str,
        method: reqwest::Method,
        body: Option<&Value>,
    ) -> AppResult<Value> {
        if signals_telemetry_off() {
            return Err(AppError::NotFound);
        }
        let (base, token) = self.signals_connection(project, tenant, SignalsAccess::Operator)?;
        let mut request = self
            .http
            .request(
                method,
                endpoint(&base, &["v1", "telemetry", "error-mutes"])?,
            )
            .bearer_auth(token)
            .header("X-Tenant-ID", tenant)
            .query(&[("project_id", project)]);
        if let Some(body) = body {
            request = request.json(body);
        }
        json_response(request.send().await)
            .await
            .map_err(|error| match error {
                AppError::Unavailable(_) => AppError::Unavailable(
                    "Signals is unavailable. Try again in a few minutes.".into(),
                ),
                other => other,
            })
    }
    pub async fn signals_read(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
    ) -> AppResult<Value> {
        self.signals_read_query(project, tenant, segments, &[])
            .await
    }

    pub(crate) async fn signals_read_query(
        &self,
        project: &str,
        tenant: &str,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> AppResult<Value> {
        if let Some(refused) = telemetry_read_while_off(segments, signals_telemetry_off()) {
            return Err(refused);
        }
        if !signals_scope::named(segments) {
            return Err(AppError::Forbidden);
        }
        if query
            .iter()
            .any(|(name, _)| matches!(*name, "project_id" | "tenant_id" | "attributed_project"))
        {
            return Err(AppError::Invalid(
                "Signals project scope comes from Studio.".into(),
            ));
        }
        let product = self.product_telemetry(project, tenant)?;
        if product && let ["v1", "findings", id, "resolutions"] = segments {
            Box::pin(self.signals_read(project, tenant, &["v1", "findings", id])).await?;
        }
        let query = if product {
            match signals_scope::query(query, self.platform_signals(tenant).is_some())? {
                signals_scope::Shared::Product(query) => query,
                signals_scope::Shared::Platform(query) => {
                    return self.platform_read(tenant, segments, &query).await;
                }
            }
        } else {
            query.to_vec()
        };
        let (base, token) = self.signals_connection(project, tenant, SignalsAccess::Operator)?;
        let data = signals_read_response(
            segments,
            self.http
                .get(endpoint(&base, segments)?)
                .bearer_auth(token)
                .header("X-Tenant-ID", tenant)
                .query(&[("project_id", project)])
                .query(&query)
                .send()
                .await,
        )
        .await?;
        if product {
            signals_scope::response(data, segments, tenant, project)
        } else {
            signals_scope::private_response(data, segments, tenant, project)
        }
    }
}
async fn signals_read_response(
    segments: &[&str],
    response: Result<reqwest::Response, reqwest::Error>,
) -> AppResult<Value> {
    let telemetry = windowed_telemetry_read(segments);
    let unavailable = || {
        AppError::Unavailable(if telemetry {
            "Signals couldn't load telemetry. Try again in a few minutes or narrow the time range."
                .into()
        } else {
            "Signals couldn't load results. Try again in a few minutes.".into()
        })
    };
    let (status, bytes) = receive(response).await.map_err(|failure| match failure {
        Transport::TooLarge if telemetry => AppError::Unavailable(
            "Signals returned too much telemetry. Narrow the time range.".into(),
        ),
        Transport::TooLarge => failure.into(),
        _ => unavailable(),
    })?;
    if matches!(segments, ["v1", "telemetry", "traces", _, "errors"])
        && status == reqwest::StatusCode::BAD_REQUEST
        && serde_json::from_slice::<Value>(&bytes).unwrap_or_default()["error"]
            == "invalid_trace_id"
    {
        // Studio checked the ID, so this is a Signals from before this read: it took
        // `<id>/errors` for a trace ID.
        return Ok(serde_json::json!({"available": false, "items": []}));
    }
    interpret(status, &bytes).map_err(|error| match error {
        AppError::Unavailable(_) | AppError::AgentSessionStarting => unavailable(),
        other => other,
    })
}

pub async fn json_response(
    response: Result<reqwest::Response, reqwest::Error>,
) -> AppResult<Value> {
    let (status, bytes) = receive(response).await?;
    interpret(status, &bytes)
}

/// Why a backend request ended without a complete response.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    /// No connection was made: the backend did not receive the request.
    Unreached,
    /// The request was sent and no response arrived: the backend may have acted.
    Lost,
    /// The response began and was cut off.
    Interrupted,
    TooLarge,
}

impl From<Transport> for AppError {
    fn from(transport: Transport) -> Self {
        AppError::Unavailable(
            match transport {
                Transport::Unreached | Transport::Lost => {
                    "Backend response was lost; retry with the same operation ID to reconcile."
                }
                Transport::Interrupted => {
                    "Backend response was interrupted; reconcile the original operation."
                }
                Transport::TooLarge => "Backend response exceeds the supported size.",
            }
            .into(),
        )
    }
}

/// Reads a backend response's status and bounded body.
pub(crate) async fn receive(
    response: Result<reqwest::Response, reqwest::Error>,
) -> Result<(reqwest::StatusCode, Vec<u8>), Transport> {
    use system_service_lifecycle::wait::{Reach, reach_of};
    let mut response = response.map_err(|error| match reach_of(&error) {
        Reach::Unreached => Transport::Unreached,
        _ => Transport::Lost,
    })?;
    let status = response.status();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Transport::Interrupted)? {
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(Transport::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((status, bytes))
}

/// What a backend's complete response means to the caller.
pub(crate) fn interpret(status: reqwest::StatusCode, bytes: &[u8]) -> AppResult<Value> {
    if !status.is_success() {
        if matches!(status.as_u16(), 401 | 403) {
            let body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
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
        // The lifecycle owner has not (re)published this environment's route, for
        // example just after it restarted: it forwarded nothing to the agent.
        if status.as_u16() == 503
            && serde_json::from_slice::<Value>(bytes).unwrap_or_default()["code"]
                == "environment_not_ready"
        {
            return Err(AppError::AgentSessionStarting);
        }
        if status.as_u16() == 409 {
            let body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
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
            400 | 422 => {
                let body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
                let message = match body["error"].as_str() {
                    Some("metric_query_too_wide") => {
                        "Narrow the time range, service, or metric labels."
                    }
                    Some("incompatible_metric_histograms") => {
                        "Select a service or label with matching histogram buckets."
                    }
                    Some("select_telemetry_scope") => "Select a telemetry source or environment.",
                    Some("invalid_trace_query" | "invalid_error_window") => {
                        "Use RFC 3339 start and end times, start before end, within the last 30 days."
                    }
                    Some("invalid_metric_query") => {
                        "Use a metric name and type from the metrics list, an aggregation that type supports, and RFC 3339 start and end times within the last 30 days."
                    }
                    Some("invalid_cursor" | "invalid_error_cursor") => {
                        "Send the cursor with the same filters, or start again without it."
                    }
                    _ => "The backend rejected this request.",
                };
                AppError::Invalid(message.into())
            }
            _ => AppError::Unavailable(
                "Backend operation may be incomplete; reconcile with the same operation ID.".into(),
            ),
        });
    }
    serde_json::from_slice(bytes).map_err(|_| {
        AppError::Unavailable(
            "Backend returned an unreadable receipt; reconcile the original operation.".into(),
        )
    })
}
pub fn endpoint(base: &url::Url, segments: &[&str]) -> AppResult<url::Url> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| {
            AppError::Unavailable(
                "Studio cannot use the backend address. Ask an administrator to check it.".into(),
            )
        })?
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
    let url = url::Url::parse(value).map_err(|_| {
        AppError::Unavailable(
            "Studio cannot use the backend address. Ask an administrator to check it.".into(),
        )
    })?;
    let name = url
        .path()
        .strip_prefix("/sandboxes/")
        .and_then(|rest| rest.strip_suffix('/'))
        .ok_or_else(|| {
            AppError::Unavailable(
                "Studio cannot use the backend address. Ask an administrator to check it.".into(),
            )
        })?;
    crate::team_work::minion::owner_route(value, name).map_err(|_| {
        AppError::Unavailable(
            "Studio cannot use the backend address. Ask an administrator to check it.".into(),
        )
    })?;
    Ok(url)
}
fn base(value: &str) -> AppResult<url::Url> {
    let url = url::Url::parse(value).map_err(|_| {
        AppError::Unavailable(
            "Studio cannot use the backend address. Ask an administrator to check it.".into(),
        )
    })?;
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

/// Whether this installation runs without Signals telemetry (ClickHouse and ClickStack),
/// as a new local install does until `system signals on`. Findings still work; traces,
/// errors and metrics need the telemetry services.
pub(crate) fn signals_telemetry_off() -> bool {
    std::env::var("STUDIO_SIGNALS_TELEMETRY").as_deref() == Ok("off")
}

/// Whether a read is a trace, error or metric read over a time window.
fn windowed_telemetry_read(segments: &[&str]) -> bool {
    matches!(
        segments,
        ["v1", "telemetry", "traces" | "errors" | "metrics", ..]
    )
}

/// The refusal a read gets while Signals telemetry is off: only trace, error and metric
/// reads; findings, issues, incidents and sources go on.
fn telemetry_read_while_off(segments: &[&str], off: bool) -> Option<AppError> {
    (off && windowed_telemetry_read(segments)).then(signals_telemetry_off_error)
}

/// The answer a trace, error or metric read gets while Signals telemetry is off.
pub(crate) fn signals_telemetry_off_error() -> AppError {
    AppError::ConflictWithRecovery {
        message: "Signals telemetry is off on this installation, so there are no traces, errors or metrics to show.".into(),
        recovery: "On the computer that runs Hamster, run `system signals on` to turn it on.".into(),
    }
}

#[cfg(test)]
mod telemetry_off_tests {
    use super::*;

    #[test]
    fn only_telemetry_reads_say_that_signals_telemetry_is_off() {
        for segments in [
            &["v1", "telemetry", "traces"][..],
            &[
                "v1",
                "telemetry",
                "traces",
                "0af7651916cd43dd8448eb211c80319c",
            ],
            &["v1", "telemetry", "errors"],
            &["v1", "telemetry", "metrics", "series"],
        ] {
            let refused = telemetry_read_while_off(segments, true).expect("refused while off");
            assert!(
                refused.to_string().contains("Signals telemetry is off"),
                "{segments:?}"
            );
            assert!(
                telemetry_read_while_off(segments, false).is_none(),
                "{segments:?}"
            );
        }
        for segments in [
            &["v1", "findings"][..],
            &["v1", "issues", "1"],
            &["v1", "incidents", "1"],
            &["v1", "telemetry", "sources"],
            &["v1", "telemetry", "credentials"],
        ] {
            assert!(
                telemetry_read_while_off(segments, true).is_none(),
                "{segments:?}"
            );
        }
    }
}
