//! Open a GitHub pull request with a member's own user token.
//!
//! This is a free function rather than a method on [`crate::App`] so sandbox
//! access can serve `POST /v1/github/pulls` in both key mode (no held App) and
//! access mode through one path.
//!
//! Uses GitHub's documented `POST /repos/{owner}/{repo}/pulls` endpoint
//! (matching every other REST call in this crate and Studio) rather than the
//! undocumented `/repositories/{id}/pulls` path, which is not part of GitHub's
//! documented REST API and cannot be relied on with redirects disabled.
//! Strict `full_name` validation plus post-POST verification of
//! `base.repo.id == repository_id && head.repo.id == repository_id` closes the
//! rename window without following any redirect with the bearer token attached.
use crate::{base, valid_full_name, wire};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BRANCH_BYTES: usize = 255;
const MAX_TITLE_CHARS: usize = 256;
const MAX_BODY_BYTES: usize = 64 * 1024;

/// Validate all caller-supplied fields of [`wire::OpenPullRequest`] before any
/// credential is read from the gateway or any request is sent to GitHub.
pub fn validate(request: &wire::OpenPullRequest) -> std::result::Result<(), wire::Refusal> {
    if request.repository_id == 0
        || !valid_repository_full_name(&request.full_name)
        || !valid_branch(&request.head)
        || !valid_branch(&request.base)
        || request.head == request.base
        || !valid_title(&request.title)
        || request
            .body
            .as_deref()
            .is_some_and(|body| body.len() > MAX_BODY_BYTES || body.contains('\0'))
    {
        return Err(wire::Refusal::InvalidRequest);
    }
    Ok(())
}

/// `owner/repo` accepted by [`valid_full_name`], excluding `.` and `..` path segments.
fn valid_repository_full_name(full_name: &str) -> bool {
    if !valid_full_name(full_name) {
        return false;
    }
    let Some((owner, repo)) = full_name.split_once('/') else {
        return false;
    };
    !matches!(owner, "." | "..") && !matches!(repo, "." | "..")
}

/// A same-repository branch name: bounded, no `:` fork form, no control or
/// whitespace characters, and no path-traversal / empty segments.
fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= MAX_BRANCH_BYTES
        && !branch.contains(':')
        && !branch
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        && !branch.starts_with('/')
        && !branch.ends_with('/')
        && !branch.contains("//")
        && !branch.contains("..")
}

/// A single-line pull request title of 1 to 256 characters.
fn valid_title(title: &str) -> bool {
    !title.trim().is_empty()
        && title.chars().count() <= MAX_TITLE_CHARS
        && !title.chars().any(char::is_control)
}

#[derive(Serialize)]
struct CreatePullBody<'a> {
    title: &'a str,
    head: &'a str,
    base: &'a str,
    body: &'a str,
}

#[derive(Deserialize)]
struct CreatedPull {
    number: u64,
    html_url: String,
    user: PullUser,
    base: PullRef,
    head: PullRef,
}

#[derive(Deserialize)]
struct PullUser {
    id: u64,
}

#[derive(Deserialize)]
struct PullRef {
    repo: Option<PullRepo>,
}

#[derive(Deserialize)]
struct PullRepo {
    id: u64,
}

#[derive(Deserialize)]
struct ValidationBody {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    errors: Vec<ValidationError>,
}

#[derive(Deserialize)]
struct ValidationError {
    #[serde(default)]
    message: Option<String>,
}

fn is_already_exists(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("pull request already exists")
}

/// Send one fixed `POST {api}/repos/{fullName}/pulls` with the member's own
/// GitHub user token. Never retries on POST, never follows redirects with the
/// token attached, and never exposes the token or GitHub's raw response body.
pub async fn open(
    api: &str,
    user_agent: &str,
    token: &str,
    request: &wire::OpenPullRequest,
) -> std::result::Result<wire::OpenedPullRequest, wire::Refusal> {
    validate(request)?;
    if token.is_empty() {
        return Err(wire::Refusal::MemberCredentialUnusable);
    }
    let http = reqwest::Client::builder()
        .timeout(TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(user_agent)
        .build()
        .map_err(|_| wire::Refusal::GitHubUnavailable)?;
    let url = format!("{}/repos/{}/pulls", base(api), request.full_name);
    let payload = CreatePullBody {
        title: &request.title,
        head: &request.head,
        base: &request.base,
        body: request.body.as_deref().unwrap_or(""),
    };
    let response = http
        .post(url)
        .bearer_auth(token)
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .json(&payload)
        .send()
        .await
        .map_err(|_| wire::Refusal::GitHubUnavailable)?;

    let status = response.status();
    if status.is_success() {
        let created: CreatedPull = response
            .json()
            .await
            .map_err(|_| wire::Refusal::GitHubUnavailable)?;
        if created.number == 0 || created.html_url.is_empty() {
            return Err(wire::Refusal::GitHubUnavailable);
        }
        let base_id = created.base.repo.as_ref().map(|repo| repo.id);
        let head_id = created.head.repo.as_ref().map(|repo| repo.id);
        if base_id != Some(request.repository_id) || head_id != Some(request.repository_id) {
            return Err(wire::Refusal::GitHubRefused);
        }
        return Ok(wire::OpenedPullRequest {
            number: created.number,
            url: created.html_url,
            author_id: created.user.id,
        });
    }

    if status == StatusCode::UNAUTHORIZED {
        return Err(wire::Refusal::MemberCredentialUnusable);
    }
    if status == StatusCode::UNPROCESSABLE_ENTITY {
        let parsed = response.json::<ValidationBody>().await.ok();
        let exists = parsed.is_some_and(|body| {
            body.errors
                .iter()
                .any(|error| error.message.as_deref().is_some_and(is_already_exists))
                || body.message.as_deref().is_some_and(is_already_exists)
        });
        return Err(if exists {
            wire::Refusal::PullRequestExists
        } else {
            wire::Refusal::PullRequestRefused
        });
    }
    if status == StatusCode::NOT_FOUND {
        return Err(wire::Refusal::GitHubNotFound);
    }
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|left| left == "0")
                || response.headers().contains_key("retry-after")))
    {
        return Err(wire::Refusal::GitHubUnavailable);
    }
    if status.is_redirection() || status.is_client_error() {
        return Err(wire::Refusal::GitHubRefused);
    }
    Err(wire::Refusal::GitHubUnavailable)
}
