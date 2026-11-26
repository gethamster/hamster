//! The browser sign-in for a member's Git credential: the agent kit's Git helper sends an
//! OAuth 2.0 authorization-code request with PKCE for the resource `<origin>/git`, the member
//! approves on Studio's consent page, and `/oauth/token` returns a `hog_` Git token that
//! lasts 30 days. It never returns an MCP token, and no MCP route returns a Git token.
use super::{
    git_connections::{BROWSER_LIFE_DAYS, Ceiling, Issue, insert, new_token},
    oauth::{AuthorizationRequest, TokenRequest, oauth_error},
    *,
};
use crate::auth::CurrentUser;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// The OAuth resource a Git credential is bound to: this instance's Git address.
pub(super) fn resource(state: &AppState) -> String {
    format!("{}/git", state.config.origin())
}

/// What the consent page shows for a Git request: the ceiling asked for and the machine.
pub(super) fn consent_view(request: &AuthorizationRequest, state: &AppState) -> Option<Value> {
    request.is_git(state).then(|| {
        let ceiling = Ceiling::from_scope(request.scope.as_deref()).unwrap_or(Ceiling::Write);
        json!({"ceiling":ceiling.as_str(),"label":request.label.as_deref().map(str::trim).filter(|l| !l.is_empty()),"instance":state.config.origin(),"days":BROWSER_LIFE_DAYS})
    })
}

/// The member approved: a Git connection without a token yet, and a one-time code for it.
pub(super) async fn authorize(
    state: &AppState,
    user: &CurrentUser,
    request: &AuthorizationRequest,
    client: &registration::Client,
) -> AppResult<Json<Value>> {
    let ceiling = Ceiling::from_scope(request.scope.as_deref()).ok_or_else(|| {
        AppError::Invalid(
            "Studio cannot accept this Git sign-in request. Start again from Git.".into(),
        )
    })?;
    let label = match request.label.as_deref().map(str::trim) {
        Some(machine) if !machine.is_empty() => format!("Git on {machine}"),
        _ => "Git".to_owned(),
    };
    let label: String = label.chars().take(120).collect();
    let code = random()?;
    let mut tx = state.pool.begin().await?;
    let id = insert(
        state,
        &mut tx,
        &Issue {
            user: user.user_id,
            label: &label,
            ceiling,
            days: BROWSER_LIFE_DAYS,
            issued_by: "browser",
            client_id: Some(&client.client_id),
        },
        None,
    )
    .await
    .map_err(|error| match error {
        AppError::Forbidden => AppError::Invalid(
            "You can't read Git in any project yet. Ask a project admin for Read Git.".into(),
        ),
        other => other,
    })?;
    sqlx::query("DELETE FROM git_authorization_codes WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO git_authorization_codes(code_hash,connection_id,client_id,redirect_uri,code_challenge) VALUES($1,$2,$3,$4,$5)")
        .bind(hash(&code)).bind(id).bind(&client.client_id).bind(&request.redirect_uri).bind(&request.code_challenge)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"redirectUrl":request.redirect(state.config.origin(),"code",&code)?}),
    ))
}

/// Exchanges a one-time code for the Git token, once. The code, its client, redirect and
/// PKCE verifier must all match, and the member must still be active.
pub(super) async fn token(state: &AppState, input: &TokenRequest) -> AppResult<Response> {
    let client = registration::find(state, &input.client_id).await?;
    if client.is_none_or(|c| !c.allows_redirect(&input.redirect_uri)) {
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
            .is_some_and(|r| *r != resource(state))
    {
        return Ok(oauth_error("invalid_grant"));
    }
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(input.code_verifier.as_bytes()));
    let mut tx = state.pool.begin().await?;
    let id: Option<Uuid> = sqlx::query_scalar("DELETE FROM git_authorization_codes WHERE code_hash=$1 AND client_id=$2 AND redirect_uri=$3 AND code_challenge=$4 AND expires_at>now() RETURNING connection_id")
        .bind(hash(&input.code)).bind(&input.client_id).bind(&input.redirect_uri).bind(&challenge)
        .fetch_optional(&mut *tx).await?;
    let Some(id) = id else {
        return Ok(oauth_error("invalid_grant"));
    };
    let credential = new_token()?;
    let issued: Option<(i64, String)> = sqlx::query_as("UPDATE git_connections c SET token_hash=$2 FROM users u WHERE c.id=$1 AND u.id=c.actor_id AND u.active AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NULL RETURNING floor(extract(epoch FROM c.expires_at-now()))::bigint,c.ceiling")
        .bind(id).bind(hash(&credential)).fetch_optional(&mut *tx).await?;
    let Some((remaining, ceiling)) = issued else {
        return Ok(oauth_error("invalid_grant"));
    };
    tx.commit().await?;
    let scope = Ceiling::parse(&ceiling).unwrap_or(Ceiling::Read).scope();
    Ok(Json(json!({"access_token":credential,"token_type":"Bearer","expires_in":remaining,"scope":scope})).into_response())
}
