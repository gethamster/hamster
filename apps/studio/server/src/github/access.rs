//! Studio's typed client of sandbox access's GitHub authority (access mode).
//! It refuses to call anything before sandbox access proved it holds the App
//! this Studio's settings name.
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

pub(crate) struct Client {
    access: SandboxAccess,
    expected: wire::AppIdentity,
    verified: tokio::sync::OnceCell<()>,
}

/// No request body.
const NONE: Option<&()> = None;

/// Why sandbox access is not yet known to hold this Studio's App.
#[derive(Debug)]
pub(crate) enum Unverified {
    /// It holds another App than Studio's settings name, which stops startup.
    AnotherApp,
    /// It could not answer as asked; the next call asks again.
    Failed(AppError),
}

impl From<Unverified> for AppError {
    fn from(unverified: Unverified) -> Self {
        match unverified {
            Unverified::AnotherApp => AppError::NotConfigured(
                "Studio's GitHub App settings name another App than sandbox access holds.".into(),
            ),
            Unverified::Failed(error) => error,
        }
    }
}

impl Client {
    pub(crate) fn new(access: SandboxAccess, expected: wire::AppIdentity) -> Self {
        Self {
            access,
            expected,
            verified: tokio::sync::OnceCell::new(),
        }
    }

    /// The App this Studio's settings name.
    #[cfg(test)]
    pub(crate) fn expected(&self) -> &wire::AppIdentity {
        &self.expected
    }

    /// Sandbox access must hold the App Studio builds authorization URLs for; a
    /// different one would refuse every member's code. Another App is
    /// [`Unverified::AnotherApp`], which stops startup and is `NotConfigured` to
    /// every call. A sandbox access holding no App is `NotConfigured` with its
    /// own message, which only an operator can fix but does not stop startup.
    /// Any other failure is unavailable and is asked again on the next call; an
    /// answer outside the contract is logged at error level first.
    pub(crate) async fn verify(&self) -> Result<(), Unverified> {
        self.verified
            .get_or_try_init(|| async {
                let held: wire::AppIdentity = match self
                    .send(Method::GET, wire::route::APP, NONE)
                    .await
                {
                    Ok(held) => held,
                    Err(error @ (AppError::Unavailable(_) | AppError::NotConfigured(_))) => {
                        return Err(Unverified::Failed(error));
                    }
                    Err(error) => {
                        tracing::error!(%error, "sandbox access answered the GitHub App check outside the contract");
                        return Err(Unverified::Failed(unavailable()));
                    }
                };
                if held == self.expected {
                    return Ok(());
                }
                tracing::error!(
                    studio_app_id = self.expected.app_id,
                    access_app_id = held.app_id,
                    "STUDIO_GITHUB_APP_ID or STUDIO_GITHUB_CLIENT_ID names another GitHub App than sandbox access holds"
                );
                Err(Unverified::AnotherApp)
            })
            .await
            .map(|_| ())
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
            .map_err(|error| match error {
                Error::Http { status, code } => answer(status, code.as_deref()),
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
            })
    }

    async fn call<Req: Serialize, Res: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<&Req>,
    ) -> AppResult<Res> {
        self.verify().await?;
        self.send(method, path, body).await
    }

    pub(crate) async fn installation(&self, id: u64) -> AppResult<Installation> {
        let path = wire::path(wire::route::INSTALLATION, &[("id", &id.to_string())]);
        self.call(Method::GET, &path, NONE).await
    }

    /// The repositories of an installation that `member` reaches.
    pub(crate) async fn repositories(&self, member: Uuid, id: u64) -> AppResult<Vec<Repository>> {
        let path = wire::path(
            wire::route::REPOSITORIES,
            &[("member", &member.to_string()), ("id", &id.to_string())],
        );
        let listed: wire::Repositories = self.call(Method::GET, &path, NONE).await?;
        Ok(listed.repositories)
    }

    /// Outcomes and a token standing on the request's binders.
    pub(crate) async fn tokens(&self, request: &wire::TokensRequest) -> AppResult<wire::Decided> {
        self.decided(wire::route::TOKENS, request, request.binders.len())
            .await
    }

    /// Outcomes for the request's binders, with no token.
    pub(crate) async fn checks(&self, request: &wire::ChecksRequest) -> AppResult<wire::Decided> {
        self.decided(wire::route::CHECKS, request, request.binders.len())
            .await
    }

    async fn decided<Req: Serialize>(
        &self,
        path: &str,
        request: &Req,
        binders: usize,
    ) -> AppResult<wire::Decided> {
        let decided: wire::Decided = self.call(Method::POST, path, Some(request)).await?;
        // A short answer would let the callers' `zip` skip binders never checked.
        if decided.outcomes.len() != binders {
            return Err(AppError::Internal(anyhow::anyhow!(
                "sandbox access answered {} outcomes for {binders} binders",
                decided.outcomes.len(),
            )));
        }
        Ok(decided)
    }

    pub(crate) async fn link(&self, request: &wire::LinkRequest) -> AppResult<wire::Linked> {
        self.call(Method::POST, wire::route::LINK, Some(request))
            .await
    }

    pub(crate) async fn unlink(&self, member: Uuid) -> AppResult<()> {
        let path = wire::path(wire::route::MEMBER, &[("member", &member.to_string())]);
        self.call(Method::DELETE, &path, NONE).await
    }

    pub(crate) async fn disconnect(&self, installation: u64) -> AppResult<()> {
        let path = wire::path(
            wire::route::INSTALLATION,
            &[("id", &installation.to_string())],
        );
        self.call(Method::DELETE, &path, NONE).await
    }

    pub(crate) async fn links(&self) -> AppResult<wire::Links> {
        self.call(Method::GET, wire::route::LINKS, NONE).await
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
        Refusal::InvalidRequest => {
            AppError::Invalid("Sandbox access refused the GitHub request.".into())
        }
    }
}

/// The error a sandbox access answer means. The expected refusals stay quiet
/// here: GitHub settings show them, and sandbox access logged GitHub's own
/// refusals. Its own outages warn; a sandbox access holding no App, or an answer
/// outside the contract, is an error only an operator fixes.
fn answer(status: u16, code: Option<&str>) -> AppError {
    let Some(refusal) = code.and_then(Refusal::from_code) else {
        if matches!(status, 401 | 429) || status >= 500 {
            tracing::warn!(
                status,
                code,
                "sandbox access could not answer a GitHub request"
            );
            return unavailable();
        }
        tracing::error!(
            status,
            code,
            "sandbox access answered a GitHub request outside the contract"
        );
        return AppError::Internal(anyhow::anyhow!(
            "sandbox access answered HTTP {status} outside the GitHub contract"
        ));
    };
    match refusal {
        Refusal::GitHubNotConfigured => tracing::error!(
            status,
            "sandbox access holds no GitHub App while Studio is set to use it"
        ),
        Refusal::StoreUnavailable => tracing::warn!(
            status,
            code = refusal.code(),
            "sandbox access could not answer a GitHub request"
        ),
        _ => {}
    }
    from_refusal(refusal)
}
