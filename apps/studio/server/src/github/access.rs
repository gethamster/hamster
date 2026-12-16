//! Studio's typed client of sandbox access's GitHub authority, for a Studio
//! with no GitHub App settings of its own: it asks which App sandbox access
//! holds and calls it for everything that App's key does.
use super::app::unavailable;
use crate::{
    error::{AppError, AppResult},
    sandbox_access::{Error, SandboxAccess},
};
use reqwest::Method;
use serde::{Serialize, de::DeserializeOwned};
use system_github_authority::{
    Installation, Repository,
    wire::{self, Refusal},
};
use uuid::Uuid;

#[cfg(test)]
#[path = "access_tests.rs"]
pub(crate) mod tests;

/// Typed outcome of `POST /v1/github/pulls` on sandbox access (interface level 3).
#[derive(Debug)]
pub(crate) enum OpenPullOutcome {
    /// GitHub created the pull request as the member.
    Opened(wire::OpenedPullRequest),
    /// GitHub reported 422 "pull request already exists" (e.g. concurrent raise race).
    AlreadyExists,
    /// Timeout or 5xx on POST: outcome on GitHub is unknown; caller should re-list before failing.
    Uncertain(AppError),
    /// Member has no linked GitHub account or stored user token is unusable/revoked.
    MustLinkGitHub,
    /// Empty-body 404 from an older sandbox access (level 1 or 2) without `/v1/github/pulls`.
    Unsupported,
    /// GitHub refused PR creation (422, e.g. no commits ahead or branch missing).
    Refused,
    /// GitHub returned 404 for the repository or branch under the member's token.
    NotFound,
    /// GitHub returned 403 / refused under the member's token.
    Forbidden,
}

#[derive(Clone)]
pub(crate) struct Client {
    access: SandboxAccess,
}

/// No request body.
const NONE: Option<&()> = None;

/// What a change of App is refused with while anything is connected.
pub(super) const CONNECTED: &str = "Disconnect GitHub for everyone before you change the App.";

impl Client {
    pub(crate) fn new(access: SandboxAccess) -> Self {
        Self { access }
    }

    /// The App sandbox access holds for this Studio's tenant. A sandbox access
    /// older than its GitHub routes answers a bare 404: it holds no App.
    pub(super) async fn identity(&self) -> AppResult<wire::AppIdentity> {
        let path = wire::route::APP;
        match self.access.github(Method::GET, path, NONE).await {
            // A sandbox access without its GitHub routes holds no App.
            Err(Error::Http {
                status: 404,
                code: None,
                ..
            }) => Err(from_refusal(Refusal::GitHubNotConfigured)),
            answered => answered.map_err(|error| failed(path, error)),
        }
    }

    async fn send<Req: Serialize, Res: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Req>,
    ) -> AppResult<Res> {
        self.access
            .github(method, path, body)
            .await
            .map_err(|error| failed(path, error))
    }

    pub(crate) async fn installation(&self, id: u64) -> AppResult<Installation> {
        let path = wire::path(wire::route::INSTALLATION, &[("id", &id.to_string())]);
        self.send(Method::GET, &path, NONE).await
    }

    /// The repositories of an installation that `member` reaches.
    pub(crate) async fn repositories(&self, member: Uuid, id: u64) -> AppResult<Vec<Repository>> {
        let path = wire::path(
            wire::route::REPOSITORIES,
            &[("member", &member.to_string()), ("id", &id.to_string())],
        );
        let listed: wire::Repositories = self.send(Method::GET, &path, NONE).await?;
        Ok(listed.repositories)
    }

    /// Outcomes and a token standing on the request's binders.
    pub(crate) async fn tokens(&self, request: &wire::TokensRequest) -> AppResult<wire::Decided> {
        self.decided(wire::route::TOKENS, request, request.binders.len())
            .await
    }

    /// Outcomes (and additive collaborator levels when served) for the request's binders, with no token.
    pub(crate) async fn checks(&self, request: &wire::ChecksRequest) -> AppResult<wire::Decided> {
        self.decided(
            wire::route::CHECKS_WITH_LEVELS,
            request,
            request.binders.len(),
        )
        .await
    }

    async fn decided<Req: Serialize>(
        &self,
        path: &str,
        request: &Req,
        binders: usize,
    ) -> AppResult<wire::Decided> {
        let decided: wire::Decided = self.send(Method::POST, path, Some(request)).await?;
        // A short answer would let the callers' `zip` skip binders never checked.
        if decided.outcomes.len() != binders {
            return Err(AppError::Internal(anyhow::anyhow!(
                "sandbox access answered {} outcomes for {binders} binders",
                decided.outcomes.len(),
            )));
        }
        if !decided.levels.is_empty() && decided.levels.len() != binders {
            return Err(AppError::Internal(anyhow::anyhow!(
                "sandbox access answered {} levels for {binders} binders",
                decided.levels.len(),
            )));
        }
        Ok(decided)
    }

    pub(crate) async fn link(&self, request: &wire::LinkRequest) -> AppResult<wire::Linked> {
        self.send(Method::POST, wire::route::LINK, Some(request))
            .await
    }

    /// Refresh a linked member's installations and reach from GitHub via
    /// `POST /v1/github/links/{member}/sync` (interface level 4).
    /// Returns `Ok(None)` when talking to an older sandbox access (empty-body 404)
    /// or when the member has no usable stored user token yet.
    pub(crate) async fn sync(&self, member: Uuid) -> AppResult<Option<wire::Linked>> {
        let path = wire::path(wire::route::MEMBER_SYNC, &[("member", &member.to_string())]);
        match self
            .access
            .github::<_, wire::Linked>(Method::POST, &path, NONE)
            .await
        {
            Ok(linked) => Ok(Some(linked)),
            Err(Error::Http {
                status: 404,
                code: None,
                empty_body: true,
                ..
            }) => Ok(None),
            Err(Error::Http {
                code: Some(code), ..
            }) if matches!(
                Refusal::from_code(&code),
                Some(Refusal::MemberNotLinked | Refusal::MemberCredentialUnusable)
            ) =>
            {
                Ok(None)
            }
            Err(error) => Err(failed(&path, error)),
        }
    }

    pub(crate) async fn device(&self, member: Uuid) -> AppResult<wire::DeviceStarted> {
        let request = wire::DeviceRequest { member };
        self.send(Method::POST, wire::route::DEVICE, Some(&request))
            .await
    }

    pub(crate) async fn device_link(
        &self,
        handle: &str,
        member: Uuid,
    ) -> AppResult<super::authority::DeviceAnswer> {
        let request = wire::DeviceLinkRequest {
            handle: handle.to_owned(),
            member,
        };
        use super::authority::DeviceAnswer;
        match self
            .access
            .github(Method::POST, wire::route::DEVICE_LINK, Some(&request))
            .await
        {
            Ok(linked) => Ok(DeviceAnswer::Linked(linked)),
            Err(Error::Http {
                code: Some(code),
                device_state,
                interval,
                ..
            }) if Refusal::from_code(&code) == Some(Refusal::DevicePending) => {
                let state = device_state.and_then(|state| {
                    serde_json::from_value::<wire::DeviceState>(serde_json::Value::String(state))
                        .ok()
                });
                Ok(match (state, interval) {
                    (Some(wire::DeviceState::NotHeld), _) => DeviceAnswer::NotHeldByThisProcess,
                    (Some(wire::DeviceState::SlowDown), Some(interval)) => {
                        DeviceAnswer::SlowDown { interval }
                    }
                    _ => DeviceAnswer::Pending { interval },
                })
            }
            Err(Error::Http {
                code: Some(code),
                device_state,
                ..
            }) if Refusal::from_code(&code) == Some(Refusal::CodeRefused) => {
                let state = device_state.and_then(|state| {
                    serde_json::from_value::<wire::DeviceState>(serde_json::Value::String(state))
                        .ok()
                });
                if state == Some(wire::DeviceState::Refused) {
                    Err(AppError::ReauthenticationRequired)
                } else {
                    // Legacy holders used this refusal for both a lost secret
                    // and GitHub's rejection; only the stored deadline is conclusive.
                    Ok(DeviceAnswer::NotHeldByThisProcess)
                }
            }
            Err(error) => Err(failed(wire::route::DEVICE_LINK, error)),
        }
    }

    pub(crate) async fn unlink(&self, member: Uuid) -> AppResult<()> {
        let path = wire::path(wire::route::MEMBER, &[("member", &member.to_string())]);
        self.send(Method::DELETE, &path, NONE).await
    }

    pub(crate) async fn disconnect(&self, installation: u64) -> AppResult<()> {
        let path = wire::path(
            wire::route::INSTALLATION,
            &[("id", &installation.to_string())],
        );
        self.send(Method::DELETE, &path, NONE).await
    }

    pub(crate) async fn links(&self) -> AppResult<wire::Links> {
        self.send(Method::GET, wire::route::LINKS, NONE).await
    }

    /// Give sandbox access the tenant's own App in place of the platform App.
    pub(crate) async fn set_app(&self, own: &wire::OwnApp) -> AppResult<wire::AppIdentity> {
        self.send(Method::PUT, wire::route::APP, Some(own)).await
    }

    /// Return the tenant to the platform App.
    pub(crate) async fn remove_app(&self) -> AppResult<()> {
        self.send(Method::DELETE, wire::route::APP, NONE).await
    }

    /// Open a pull request on GitHub as the member via `POST /v1/github/pulls` (interface level 3).
    /// Treats only an empty-body 404 as older sandbox access; a 404 with a fixed refusal code is
    /// handled as its real refusal. Timeouts and 5xx answers return [`OpenPullOutcome::Uncertain`]
    /// so the caller can re-list before reporting a failure.
    pub(crate) async fn open_pull_request(
        &self,
        request: &wire::OpenPullRequest,
    ) -> AppResult<OpenPullOutcome> {
        let path = wire::route::PULLS;
        match self
            .access
            .github::<_, wire::OpenedPullRequest>(Method::POST, path, Some(request))
            .await
        {
            Ok(opened) => Ok(OpenPullOutcome::Opened(opened)),
            Err(Error::Http {
                status: 404,
                code: None,
                empty_body: true,
                ..
            }) => Ok(OpenPullOutcome::Unsupported),
            Err(Error::Http {
                code: Some(code),
                status,
                ..
            }) => match Refusal::from_code(&code) {
                Some(Refusal::PullRequestExists) => Ok(OpenPullOutcome::AlreadyExists),
                Some(Refusal::MemberNotLinked | Refusal::MemberCredentialUnusable) => {
                    Ok(OpenPullOutcome::MustLinkGitHub)
                }
                Some(Refusal::PullRequestRefused) => Ok(OpenPullOutcome::Refused),
                Some(Refusal::GitHubNotFound) => Ok(OpenPullOutcome::NotFound),
                Some(Refusal::GitHubRefused) => Ok(OpenPullOutcome::Forbidden),
                Some(Refusal::GitHubUnavailable) => Ok(OpenPullOutcome::Uncertain(from_refusal(
                    Refusal::GitHubUnavailable,
                ))),
                Some(other) if status >= 500 => Ok(OpenPullOutcome::Uncertain(from_refusal(other))),
                _ => Err(answer(status, Some(&code))),
            },
            Err(error @ Error::Unavailable) => Ok(OpenPullOutcome::Uncertain(failed(path, error))),
            Err(error @ Error::Http { status, .. }) if status >= 500 => {
                Ok(OpenPullOutcome::Uncertain(failed(path, error)))
            }
            Err(error) => Err(failed(path, error)),
        }
    }
}

/// The member has not approved their device authorization yet.
pub(super) const DEVICE_PENDING: &str = "The GitHub device code is not approved yet.";

/// The error a failed sandbox access GitHub request means.
fn failed(path: &str, error: Error) -> AppError {
    match error {
        Error::Http { status, code, .. } => answer(status, code.as_deref()),
        Error::Decode => {
            tracing::error!(
                path,
                "sandbox access answered a GitHub body this Studio cannot read"
            );
            AppError::Internal(anyhow::anyhow!("sandbox access GitHub contract mismatch"))
        }
        other => {
            tracing::warn!(error = %other, "sandbox access GitHub request failed");
            unavailable()
        }
    }
}

/// The error a refusal means, whichever mode refused: sandbox access by its
/// fixed code, or this Studio's own key through [`Refusal::of`].
pub(super) fn from_refusal(refusal: Refusal) -> AppError {
    match refusal {
        Refusal::InstallationNotConnected | Refusal::GitHubNotFound => AppError::NotFound,
        // Refused only when listing what a member reaches.
        Refusal::MemberNotLinked => AppError::MustLinkGitHub,
        Refusal::GitHubRefused | Refusal::PermissionsExceedInstallation => AppError::Forbidden,
        Refusal::GitHubUnavailable | Refusal::CredentialStoreFailed | Refusal::StoreUnavailable => {
            unavailable()
        }
        Refusal::GitHubNotConfigured => AppError::NotConfigured(
            "Sandbox access has no GitHub App configured; its operator must set `github_app`."
                .into(),
        ),
        Refusal::CodeRefused => AppError::ReauthenticationRequired,
        Refusal::AppConnected => AppError::Conflict(CONNECTED.into()),
        Refusal::CredentialAttached => super::tokens::attached(),
        Refusal::AppRefused => AppError::Invalid(
            "GitHub did not accept this GitHub App. Check its App ID, client ID, slug, private key and client secret, then try again."
                .into(),
        ),
        Refusal::DevicePending => AppError::Conflict(DEVICE_PENDING.into()),
        // Pull-request creation refusals (interface level 3); handled directly in
        // `Client::open_pull_request` and mapped here for completeness.
        Refusal::MemberCredentialUnusable => AppError::ReauthenticationRequired,
        Refusal::PullRequestExists | Refusal::PullRequestRefused => {
            AppError::Conflict(refusal.code().into())
        }
        Refusal::InvalidRequest => {
            AppError::Invalid("Sandbox access refused the GitHub request.".into())
        }
    }
}

/// The error a sandbox access answer means. The expected refusals stay quiet
/// here: GitHub settings show them, sandbox access logged GitHub's own
/// refusals, and a sandbox access holding no App is GitHub not configured. Its own outages
/// warn; an answer outside the contract is an error only an operator fixes.
fn answer(status: u16, code: Option<&str>) -> AppError {
    let Some(refusal) = code.and_then(Refusal::from_code) else {
        if matches!(status, 401 | 429) || status >= 500 {
            tracing::warn!(status, "sandbox access could not answer a GitHub request");
            return unavailable();
        }
        tracing::error!(
            status,
            "sandbox access answered a GitHub request outside the contract"
        );
        return AppError::Internal(anyhow::anyhow!(
            "sandbox access answered HTTP {status} outside the GitHub contract"
        ));
    };
    if refusal == Refusal::StoreUnavailable {
        tracing::warn!(
            status,
            code = refusal.code(),
            "sandbox access could not answer a GitHub request"
        );
    }
    from_refusal(refusal)
}
