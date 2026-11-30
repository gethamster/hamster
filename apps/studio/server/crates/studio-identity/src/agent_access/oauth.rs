use super::*;
use crate::auth::CurrentUser;
use axum::{
    Form,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

/// Unrecognized parameters are ignored, as RFC 6749 requires; only these round-trip consent.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct AuthorizationRequest {
    pub response_type: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub state: Option<String>,
    pub scope: Option<String>,
    pub resource: Option<String>,
    /// Studio's extension for the Git helper: the machine it runs on, shown on the consent
    /// page and kept as the Git connection's name.
    pub label: Option<String>,
}
impl AuthorizationRequest {
    pub(super) async fn validate(&self, state: &AppState) -> AppResult<registration::Client> {
        let client = registration::find(state, &self.client_id)
            .await?
            .ok_or_else(|| {
                AppError::Invalid(
                    "Studio does not recognize this agent app. Start again from the agent.".into(),
                )
            })?;
        if self.response_type != "code"
            || self.code_challenge_method != "S256"
            || self.code_challenge.len() != 43
            || URL_SAFE_NO_PAD.decode(&self.code_challenge).is_err()
            || !client.allows_redirect(&self.redirect_uri)
            || self.state.as_ref().is_some_and(|s| s.len() > 2048)
            // `scope` is not checked: clients such as ChatGPT also ask for `openid email
            // offline_access`. RFC 6749 §3.3 lets the server grant less than requested, and
            // the token response reports the granted `system:access`.
            || self.label.as_ref().is_some_and(|l| l.len() > 200)
            || !self.resource_fits(state, &client)
        {
            return Err(AppError::Invalid(
                "Studio cannot accept this agent sign-in request. Start again from the agent."
                    .into(),
            ));
        }
        Ok(client)
    }
    /// Whether this request asks for a member's Git credential rather than an MCP connection.
    pub(super) fn is_git(&self, state: &AppState) -> bool {
        self.resource.as_deref() == Some(git_oauth::resource(state).as_str())
    }
    /// The Git helper asks only for the Git resource with a Git scope, and only the Git
    /// helper may ask for it. Every other client asks for the MCP resource or names none.
    fn resource_fits(&self, state: &AppState, client: &registration::Client) -> bool {
        if client.client_id == registration::GIT_CLIENT_ID {
            return self.is_git(state)
                && git_connections::Ceiling::from_scope(self.scope.as_deref()).is_some();
        }
        self.resource
            .as_ref()
            .is_none_or(|r| *r == state.config.agent_mcp_url())
    }
    /// The client's redirect with this response, its `state`, and the RFC 9207 `iss`, so a
    /// client talking to several authorization servers can tell which one answered.
    pub(super) fn redirect(&self, issuer: &str, key: &str, value: &str) -> AppResult<String> {
        let mut url = url::Url::parse(&self.redirect_uri).map_err(|_| {
            AppError::Invalid(
                "Studio does not allow this redirect address. Start again from the agent.".into(),
            )
        })?;
        url.query_pairs_mut().append_pair(key, value);
        if let Some(state) = &self.state {
            url.query_pairs_mut().append_pair("state", state);
        }
        url.query_pairs_mut().append_pair("iss", issuer);
        Ok(url.to_string())
    }
}
pub(super) async fn metadata(State(state): State<AppState>) -> AppResult<Response> {
    // The RFC 8414 `issuer`: every authorization response repeats it as `iss`, and protected
    // resource metadata names it as the authorization server.
    let origin = state.config.origin();
    let mut metadata = json!({
        "issuer":origin,"authorization_endpoint":format!("{origin}/oauth/authorize"),
        "token_endpoint":format!("{origin}/oauth/token"),"response_types_supported":["code"],
        "grant_types_supported":["authorization_code",git_device::GRANT_TYPE],"code_challenge_methods_supported":["S256"],
        "token_endpoint_auth_methods_supported":["none"],"scopes_supported":["system:access","git:read","git:write"],
        "revocation_endpoint":format!("{origin}/oauth/revoke"),"device_authorization_endpoint":format!("{origin}/oauth/device_authorization"),"revocation_endpoint_auth_methods_supported":["none"],
        "authorization_response_iss_parameter_supported":true
    });
    if registration::open() {
        metadata["registration_endpoint"] = json!(format!("{origin}/oauth/register"));
        metadata["client_id_metadata_document_supported"] = json!(true);
    }
    Ok(([(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")], Json(metadata)).into_response())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Consent {
    pub request: AuthorizationRequest,
    pub project_id: Option<Uuid>,
    /// Further projects of the same organization the connection also covers.
    #[serde(default)]
    pub also_project_ids: Vec<Uuid>,
    pub approve: bool,
}
pub(super) async fn authorize(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Consent>,
) -> AppResult<Json<Value>> {
    let client = match input.request.validate(&state).await {
        Ok(client) => client,
        Err(error) => {
            let (outcome, error_code) = studio_core::onboarding::classify_error(&error);
            tracing::warn!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.mcp_oauth",
                stage = "authorize",
                channel = "browser",
                user_id = %user.user_id,
                client_id = %input.request.client_id,
                outcome,
                error_code,
                "MCP OAuth authorize validation rejected"
            );
            return Err(error);
        }
    };
    if !input.approve {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "authorize",
            channel = "browser",
            user_id = %user.user_id,
            client_id = %client.client_id,
            client_name = %client.name,
            outcome = "rejected",
            error_code = "access_denied",
            "MCP OAuth consent denied by user"
        );
        return Ok(Json(
            json!({"redirectUrl":input.request.redirect(state.config.origin(),"error","access_denied")?}),
        ));
    }
    if input.request.is_git(&state) {
        return git_oauth::authorize(&state, &user, &input.request, &client).await;
    }
    let project_id = input
        .project_id
        .ok_or_else(|| AppError::Invalid("Choose a project.".into()))?;
    let org_id = project(&state, user.user_id, project_id).await?;
    studio_core::onboarding::record_actor(Some(user.user_id), Some(org_id));
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: user.user_id,
        org_id,
        project_id,
        client_id: client.client_id.clone(),
    };
    let code = random()?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            "read",
        )
        .await?;
    connections::insert(&mut tx, &grant, &client.name, None).await?;
    connections::cover(&state, &mut tx, &grant, &input.also_project_ids).await?;
    sqlx::query("DELETE FROM agent_authorization_codes WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO agent_authorization_codes(code_hash,connection_id,client_id,redirect_uri,resource,code_challenge) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(hash(&code)).bind(grant.id).bind(&client.client_id).bind(&input.request.redirect_uri)
        .bind(state.config.agent_mcp_url()).bind(&input.request.code_challenge).execute(&mut *tx).await?;
    tx.commit().await?;
    if let Some(osid) = studio_core::onboarding::current_session_id() {
        studio_core::onboarding::link_oauth_grant(grant.id, &client.client_id, &client.name, &osid);
    }
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.mcp_oauth",
        stage = "authorize",
        channel = "browser",
        user_id = %grant.actor_id,
        org_id = %grant.org_id,
        project_id = %grant.project_id,
        client_id = %client.client_id,
        client_name = %client.name,
        outcome = "ok",
        "MCP OAuth consent granted"
    );
    Ok(Json(
        json!({"redirectUrl":input.request.redirect(state.config.origin(),"code",&code)?}),
    ))
}
/// Unrecognized parameters (such as an empty `client_secret`) are ignored, as RFC 6749 requires.
#[derive(Deserialize)]
pub(super) struct TokenRequest {
    pub(super) grant_type: String,
    pub(super) client_id: String,
    #[serde(default)]
    pub(super) redirect_uri: String,
    #[serde(default)]
    pub(super) code: String,
    #[serde(default)]
    pub(super) code_verifier: String,
    pub(super) resource: Option<String>,
    /// The device grant's code (RFC 8628 §3.4).
    #[serde(default)]
    pub(super) device_code: String,
}
pub(super) fn oauth_error(code: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error":code}))).into_response()
}
pub(super) async fn token(
    State(state): State<AppState>,
    Form(input): Form<TokenRequest>,
) -> AppResult<Response> {
    if input.grant_type == git_device::GRANT_TYPE {
        return git_device::token(&state, &input.client_id, &input.device_code).await;
    }
    if input.grant_type != "authorization_code" {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            outcome = "rejected",
            error_code = "unsupported_grant_type",
            "MCP OAuth token exchange rejected"
        );
        return Ok(oauth_error("unsupported_grant_type"));
    }
    if input.client_id == registration::GIT_CLIENT_ID {
        return git_oauth::token(&state, &input).await;
    }
    let client = match registration::find(&state, &input.client_id).await {
        Err(AppError::Invalid(_)) => None,
        found => found?,
    };
    let client_name = client.as_ref().map(|c| c.name.clone()).unwrap_or_default();
    if client.is_none_or(|c| !c.allows_redirect(&input.redirect_uri)) {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            client_name = %client_name,
            outcome = "rejected",
            error_code = "invalid_client",
            "MCP OAuth token exchange rejected"
        );
        return Ok(oauth_error("invalid_client"));
    }
    if input.code.len() != 43
        || !(43..=128).contains(&input.code_verifier.len())
        || !input
            .code_verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
        || input
            .resource
            .as_ref()
            .is_some_and(|r| *r != state.config.agent_mcp_url())
    {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            client_name = %client_name,
            outcome = "rejected",
            error_code = "invalid_grant",
            "MCP OAuth token exchange rejected"
        );
        return Ok(oauth_error("invalid_grant"));
    }
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(input.code_verifier.as_bytes()));
    let id: Option<Uuid> = sqlx::query_scalar("SELECT connection_id FROM agent_authorization_codes WHERE code_hash=$1 AND client_id=$2 AND redirect_uri=$3 AND code_challenge=$4 AND resource=$5 AND expires_at>now()")
        .bind(hash(&input.code)).bind(&input.client_id).bind(&input.redirect_uri).bind(&challenge)
        .bind(state.config.agent_mcp_url()).fetch_optional(&state.pool).await?;
    let Some(id) = id else {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            client_name = %client_name,
            outcome = "rejected",
            error_code = "invalid_grant",
            "MCP OAuth token exchange rejected: code not found or expired"
        );
        return Ok(oauth_error("invalid_grant"));
    };
    // No call can run on a connection without a token, so there is nothing to wait for. The
    // token UPDATE below rechecks `revoked_at` under the row lock, so a revoke still wins.
    let mut tx = state.pool.begin().await?;
    let deleted = sqlx::query("DELETE FROM agent_authorization_codes WHERE code_hash=$1 AND connection_id=$2 AND expires_at>now()")
        .bind(hash(&input.code)).bind(id).execute(&mut *tx).await?;
    if deleted.rows_affected() != 1 {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            client_name = %client_name,
            outcome = "rejected",
            error_code = "invalid_grant",
            "MCP OAuth token exchange rejected: code already consumed"
        );
        return Ok(oauth_error("invalid_grant"));
    }
    let grant=sqlx::query_as::<_,Grant>("SELECT c.id,c.actor_id,c.org_id,c.project_id,c.client_id FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.id=$1 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NULL AND u.active AND (u.google_subject IS NULL OR u.google_subject NOT LIKE 'smoke:%' OR $2)")
        .bind(id).bind(state.config.smoke_token.is_some()).fetch_optional(&mut *tx).await?;
    let Some(grant) = grant else {
        tracing::warn!(
            target: studio_core::onboarding::LOG_TARGET,
            event = "onboarding.mcp_oauth",
            stage = "token",
            channel = "agent",
            client_id = %input.client_id,
            client_name = %client_name,
            outcome = "rejected",
            error_code = "invalid_grant",
            "MCP OAuth token exchange rejected: grant inactive"
        );
        return Ok(oauth_error("invalid_grant"));
    };
    if let Err(err) = state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            "read",
        )
        .await
    {
        return match err {
            AppError::Forbidden | AppError::Unauthorized => {
                tracing::warn!(
                    target: studio_core::onboarding::LOG_TARGET,
                    event = "onboarding.mcp_oauth",
                    stage = "token",
                    channel = "agent",
                    user_id = %grant.actor_id,
                    org_id = %grant.org_id,
                    project_id = %grant.project_id,
                    client_id = %input.client_id,
                    client_name = %client_name,
                    outcome = "rejected",
                    error_code = "invalid_grant",
                    "MCP OAuth token exchange rejected: authorization denied"
                );
                Ok(oauth_error("invalid_grant"))
            }
            other => Err(other),
        };
    }
    let credential = random()?;
    let remaining:i64=sqlx::query_scalar("UPDATE agent_connections SET token_hash=$2 WHERE id=$1 AND revoked_at IS NULL AND expires_at>now() AND token_hash IS NULL RETURNING floor(extract(epoch FROM expires_at-now()))::bigint")
        .bind(id).bind(hash(&credential)).fetch_optional(&mut *tx).await?.ok_or(AppError::Unauthorized)?;
    registration::used(&mut tx, &input.client_id).await?;
    tx.commit().await?;
    let linked = studio_core::onboarding::lookup_oauth_grant(grant.id, &input.client_id);
    let linked_osid = linked
        .as_ref()
        .map(|l| l.onboarding_session_id.as_str())
        .unwrap_or("");
    let resolved_name = linked
        .as_ref()
        .filter(|l| !l.client_name.is_empty())
        .map(|l| l.client_name.as_str())
        .unwrap_or(client_name.as_str());
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.mcp_oauth",
        stage = "token",
        channel = "agent",
        onboarding_session_id = %linked_osid,
        user_id = %grant.actor_id,
        org_id = %grant.org_id,
        project_id = %grant.project_id,
        client_id = %input.client_id,
        client_name = %resolved_name,
        outcome = "ok",
        "MCP OAuth token exchanged"
    );
    Ok(Json(json!({"access_token":credential,"token_type":"Bearer","expires_in":remaining,"scope":"system:access"})).into_response())
}

/// RFC 7009 token revocation. Only Git tokens are revoked this way; the answer is the same
/// for any token, so it tells a caller nothing.
#[derive(Deserialize)]
pub(super) struct RevocationRequest {
    token: String,
}
pub(super) async fn revoke(
    State(state): State<AppState>,
    Form(input): Form<RevocationRequest>,
) -> AppResult<StatusCode> {
    git_connections::revoke_token(&state, &input.token).await?;
    Ok(StatusCode::OK)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::sync::Arc;

    pub(in crate::agent_access) async fn state(
        origin: &str,
        agent_oauth_clients: Vec<OAuthClient>,
    ) -> anyhow::Result<AppState> {
        let pool =
            sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
        Ok(AppState {
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            pool,
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:18420".parse()?,
                database_url: "unused".into(),
                public_origin: origin.into(),
                web_dir: "/nonexistent".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "agent-access".into(),
                smoke_token: None,
                local_container: false,
                agent_oauth_clients,
                harness_service_secret: None,
            }),
        })
    }

    #[tokio::test]
    async fn authorization_redirects_carry_the_issuer() -> anyhow::Result<()> {
        let state = state("https://studio.example/", vec![]).await?;
        let request = AuthorizationRequest {
            response_type: "code".into(),
            client_id: "dcr_x".into(),
            redirect_uri: "https://chatgpt.com/connector_platform_oauth_redirect".into(),
            code_challenge: "c".repeat(43),
            code_challenge_method: "S256".into(),
            state: Some("s 1".into()),
            scope: None,
            resource: None,
            label: None,
        };
        let iss = state.config.origin();
        assert_eq!(iss, "https://studio.example");
        for (key, value) in [("code", "abc"), ("error", "access_denied")] {
            let url = request.redirect(iss, key, value)?;
            assert_eq!(
                url,
                format!(
                    "https://chatgpt.com/connector_platform_oauth_redirect?{key}={value}&state=s+1&iss=https%3A%2F%2Fstudio.example"
                )
            );
        }
        let stateless = AuthorizationRequest {
            state: None,
            ..request
        };
        assert!(
            stateless
                .redirect(iss, "code", "abc")?
                .ends_with("?code=abc&iss=https%3A%2F%2Fstudio.example")
        );

        let response = metadata(State(state.clone())).await?;
        let body = axum::body::to_bytes(response.into_body(), 4096).await?;
        let metadata: Value = serde_json::from_slice(&body)?;
        assert_eq!(
            metadata["authorization_response_iss_parameter_supported"],
            true
        );
        assert_eq!(metadata["issuer"], iss);
        assert_eq!(
            metadata["authorization_endpoint"],
            "https://studio.example/oauth/authorize"
        );
        assert_eq!(metadata["client_id_metadata_document_supported"], true);
        Ok(())
    }
}
