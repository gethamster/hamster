//! Real-time GitHub `pull_request` webhook synchronization for adopted external PRs.
//!
//! Public route (`POST /api/v1/github/webhook`) authenticated solely by GitHub's
//! `X-Hub-Signature-256` HMAC-SHA256 signature over the raw request body. Fails
//! closed (401) whenever the webhook secret is unconfigured or the signature is
//! missing/invalid. Unmatched repositories, installations, or PRs return `200 OK`
//! with no side effects and no information disclosure.
use crate::{
    AppState,
    error::AppResult,
    github::app::GitHub,
    source::changes::{
        cache,
        external::{self, Host},
    },
};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[cfg(test)]
#[path = "webhook_tests.rs"]
mod tests;

/// Maximum accepted GitHub webhook payload size (1 MiB).
pub(super) const BODY_LIMIT: usize = 1024 * 1024;

type HmacSha256 = Hmac<Sha256>;

/// Why HMAC-SHA256 verification failed. Never carries the secret or digest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VerifyError {
    Unconfigured,
    MissingSignature,
    InvalidSignature,
}

/// Computes `sha256=<lowercase-hex>` for `body` under `secret`.
#[cfg(test)]
pub(crate) fn sign_payload(secret: &[u8], body: &[u8]) -> String {
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC accepts any key size");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verifies GitHub's `X-Hub-Signature-256` header against `body` using constant-time comparison.
/// Fails closed if `secret` is missing/empty or `signature` is missing/malformed/mismatched.
pub(crate) fn verify_signature(
    secret: Option<&[u8]>,
    signature: Option<&str>,
    body: &[u8],
) -> Result<(), VerifyError> {
    let secret = secret.filter(|s| !s.is_empty()).ok_or(VerifyError::Unconfigured)?;
    let signature = signature.ok_or(VerifyError::MissingSignature)?;
    let hex_digest = signature
        .strip_prefix("sha256=")
        .ok_or(VerifyError::InvalidSignature)?;
    let provided = hex::decode(hex_digest).map_err(|_| VerifyError::InvalidSignature)?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| VerifyError::Unconfigured)?;
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    if provided.len() == expected.len() && bool::from(expected.as_slice().ct_eq(&provided)) {
        Ok(())
    } else {
        Err(VerifyError::InvalidSignature)
    }
}

#[derive(Deserialize)]
struct PullRequestEvent {
    action: String,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    installation: Option<EventInstallation>,
    repository: EventRepository,
    pull_request: EventPullRequest,
}

#[derive(Deserialize)]
struct EventInstallation {
    id: i64,
}

#[derive(Deserialize)]
struct EventRepository {
    id: i64,
}

#[derive(Deserialize)]
struct EventPullRequest {
    number: u64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    merged_at: Option<DateTime<Utc>>,
    #[serde(default)]
    closed_at: Option<DateTime<Utc>>,
    head: EventHead,
    #[serde(default)]
    base: Option<EventBase>,
}

#[derive(Deserialize)]
struct EventHead {
    sha: String,
    #[serde(default, deserialize_with = "deserialize_present_option")]
    repo: Option<Option<EventRepository>>,
}

#[derive(Deserialize)]
struct EventBase {
    #[serde(default, deserialize_with = "deserialize_present_option")]
    repo: Option<Option<EventRepository>>,
}

fn deserialize_present_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn matches_repo(repo: Option<&Option<EventRepository>>, repo_id: i64) -> bool {
    match repo {
        None => true,
        Some(Some(repo)) => repo.id == repo_id,
        Some(None) => false,
    }
}

/// `POST /api/v1/github/webhook`.
pub(super) async fn receive(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let secret = GitHub::configured_webhook_secret();
    handle_with_secret(&state, secret.as_deref().map(str::as_bytes), &headers, &body).await
}

/// Core webhook handler with explicit secret injection for unit and integration tests.
pub(crate) async fn handle_with_secret(
    state: &AppState,
    secret: Option<&[u8]>,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let signature = headers
        .get("x-hub-signature-256")
        .and_then(|value| value.to_str().ok());
    if let Err(reason) = verify_signature(secret, signature, body) {
        tracing::debug!(?reason, "rejected GitHub webhook delivery");
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let event = headers
        .get("x-github-event")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if event == "ping" || event != "pull_request" {
        return StatusCode::OK.into_response();
    }

    let payload: PullRequestEvent = match serde_json::from_slice(body) {
        Ok(payload) => payload,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };

    if !matches!(payload.action.as_str(), "closed" | "reopened" | "synchronize") {
        return StatusCode::OK.into_response();
    }

    match sync_pull_request(state, &payload).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => {
            tracing::warn!(
                action = %payload.action,
                repository = payload.repository.id,
                pr = payload.pull_request.number,
                %error,
                "failed to synchronize adopted GitHub pull request from webhook"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

async fn sync_pull_request(state: &AppState, event: &PullRequestEvent) -> AppResult<()> {
    let Some(installation_id) = event.installation.as_ref().map(|i| i.id) else {
        // Fail closed on payloads without an installation id so a non-App or malformed
        // delivery can never fan out across tenants/installations.
        return Ok(());
    };
    let repo_id = event.repository.id;
    // Reject fork PRs (including deleted-fork `head.repo: null`) and cross-repository bases.
    if !matches_repo(event.pull_request.head.repo.as_ref(), repo_id)
        || !matches_repo(
            event.pull_request.base.as_ref().and_then(|b| b.repo.as_ref()),
            repo_id,
        )
    {
        return Ok(());
    }
    let repo_str = repo_id.to_string();
    let pr_str = event.pull_request.number.to_string();

    // Match only projects that currently select this repository under a connected
    // installation matching the webhook's installation id and have not switched to Our Git.
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT x.project_id
         FROM thread_external_changes x
         JOIN project_repositories r
           ON r.project_id = x.project_id
          AND r.repository_id = $1
         JOIN github_installations i
           ON i.org_id = r.org_id
          AND i.installation_id = r.installation_id
         JOIN projects p
           ON p.id = x.project_id
          AND p.org_id = r.org_id
         WHERE x.provider = 'github'
           AND x.external_repository_id = $2
           AND x.external_change_id = $3
           AND r.installation_id = $4
           AND NOT EXISTS (
             SELECT 1 FROM our_git_repositories og
             WHERE og.project_id = x.project_id AND og.selected
           )",
    )
    .bind(repo_id)
    .bind(&repo_str)
    .bind(&pr_str)
    .bind(installation_id)
    .fetch_all(&state.pool)
    .await?;

    if projects.is_empty() {
        return Ok(());
    }

    let title = if event.pull_request.title.trim().is_empty() {
        format!("Pull request #{}", event.pull_request.number)
    } else {
        event.pull_request.title.clone()
    };
    let head = event.pull_request.head.sha.trim();

    for project in projects {
        match event.action.as_str() {
            "closed" if event.pull_request.merged => {
                // Record same-repository merges (including stacked PRs targeting another branch
                // in the same repository) as merged so webhook state matches lazy reconcile and
                // Studio-driven merges.
                let merged_at = event.pull_request.merged_at.unwrap_or_else(Utc::now);
                let mut tx = state.pool.begin().await?;
                external::record_merged_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    merged_at,
                    None,
                    &title,
                    head,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
            }
            "closed" => {
                let closed_at = event.pull_request.closed_at.unwrap_or_else(Utc::now);
                let mut tx = state.pool.begin().await?;
                external::record_closed_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    closed_at,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
            }
            "reopened" => {
                let mut tx = state.pool.begin().await?;
                external::record_reopened_in_tx(&mut tx, project, Host::Github, &repo_str, &pr_str)
                    .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
            }
            "synchronize" => {
                if !matches!(head.len(), 40 | 64)
                    || !head.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    cache::invalidate_project(project);
                    continue;
                }
                let previous = event
                    .before
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let mut tx = state.pool.begin().await?;
                external::record_updated_in_tx(
                    &mut tx,
                    project,
                    Host::Github,
                    &repo_str,
                    &pr_str,
                    &title,
                    head,
                    previous,
                )
                .await?;
                tx.commit().await?;
                cache::invalidate_project(project);
            }
            _ => {}
        }
    }

    Ok(())
}
