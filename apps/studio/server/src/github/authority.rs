//! Who holds the GitHub App's key: this Studio (key mode) or the platform's
//! sandbox access, whose App this Studio learned. Each mode's behaviour lives here once, and both
//! decide with the crate's one rule: a token covers only the repositories whose
//! binder can still push to them, and a member lists only what they reach.
//! Callers never ask which mode they are in.
use super::{
    access::{Client, from_refusal},
    tokens,
};
use crate::error::{AppError, AppResult, BinderWait};
use std::{collections::BTreeMap, sync::Arc};
use system_github_authority::{
    self as authority, Ask, GitHubAccount, Outcome, Permissions,
    wire::{self, Refusal},
};
use uuid::Uuid;

/// Device authorizations a key-mode Studio holds itself.
#[cfg(not(test))]
static KEY_DEVICES: std::sync::LazyLock<authority::DeviceFlows> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(super) static KEY_DEVICE_CLOCK: std::sync::LazyLock<authority::TestClock> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
static KEY_DEVICES: std::sync::LazyLock<authority::DeviceFlows> =
    std::sync::LazyLock::new(|| authority::DeviceFlows::with_clock(KEY_DEVICE_CLOCK.clone()));

#[cfg(test)]
pub(super) fn reset_key_device_clock() {
    KEY_DEVICES.reset_clock();
}

#[derive(Clone)]
pub(crate) enum Authority {
    /// This Studio, from its own configuration.
    Key(Arc<authority::App>),
    /// Sandbox access, for this Studio's tenant only. This Studio holds no App secret.
    Access(Client),
}

pub(crate) enum DeviceAnswer {
    NotHeldByThisProcess,
    Pending { interval: Option<u64> },
    SlowDown { interval: u64 },
    Linked(wire::Linked),
}

/// A repository and the member whose linked GitHub account it stands on.
#[derive(Clone, Debug)]
pub(crate) struct Binding {
    pub repository_id: u64,
    pub member: Uuid,
    pub account: GitHubAccount,
}

/// The bindings one token stands on, all in one installation.
#[derive(Clone, Debug)]
pub(crate) struct Grant {
    pub installation: u64,
    pub binders: Vec<Binding>,
}

/// [`BinderRow`]'s columns, for `project_repositories p`.
macro_rules! binder_columns {
    () => {
        "p.installation_id,p.repository_id,p.full_name,p.added_by,g.github_user_id,g.login"
    };
}
/// The join [`binder_columns`] reads the binder's account through.
macro_rules! binder_join {
    () => {
        "LEFT JOIN member_github_accounts g ON g.user_id=p.added_by"
    };
}

pub(crate) use {binder_columns, binder_join};

/// A `project_repositories` row with its binder's linked GitHub account, if any,
/// selected as [`binder_columns`] through [`binder_join`].
#[derive(sqlx::FromRow, Clone, Debug)]
pub(crate) struct BinderRow {
    pub installation_id: i64,
    pub repository_id: i64,
    pub full_name: String,
    pub added_by: Option<Uuid>,
    pub github_user_id: Option<i64>,
    pub login: Option<String>,
}

/// A project's selected GitHub repository with its binder and base branch.
#[derive(sqlx::FromRow)]
pub(crate) struct SelectedRepository {
    #[sqlx(flatten)]
    pub binder: BinderRow,
    pub branch: String,
}

impl SelectedRepository {
    /// The project's selected GitHub repositories, or only `repository`; none
    /// while the project's source is Our Git.
    pub(crate) async fn load(
        pool: &sqlx::PgPool,
        org: Uuid,
        project: Uuid,
        repository: Option<i64>,
    ) -> AppResult<Vec<Self>> {
        Ok(sqlx::query_as(concat!(
            "SELECT ",
            binder_columns!(),
            ",COALESCE(p.base_branch,p.default_branch) AS branch FROM project_repositories p ",
            binder_join!(),
            " WHERE p.org_id=$1 AND p.project_id=$2 AND ($3::bigint IS NULL OR p.repository_id=$3) AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$2 AND selected) ORDER BY p.repository_id"
        ))
        .bind(org)
        .bind(project)
        .bind(repository)
        .fetch_all(pool)
        .await?)
    }
}

impl BinderRow {
    /// The binding this row stands on; none while its binder has no linked account.
    pub(crate) fn binding(&self) -> Option<Binding> {
        Some(Binding {
            repository_id: self.repository_id as u64,
            member: self.added_by?,
            account: GitHubAccount {
                github_user_id: self.github_user_id? as u64,
                login: self.login.clone()?,
            },
        })
    }

    /// Why this repository waits for its binder, if it does.
    pub(crate) fn wait(&self) -> Option<BinderWait> {
        match self.added_by {
            None => Some(BinderWait::Gone),
            Some(_) if self.github_user_id.is_none() || self.login.is_none() => {
                Some(BinderWait::MustLink)
            }
            Some(_) => None,
        }
    }

    /// The grant for this one repository, or why it waits for its binder.
    pub(crate) fn grant(&self) -> Result<Grant, BinderWait> {
        if let Some(wait) = self.wait() {
            return Err(wait);
        }
        let binding = self.binding().ok_or(BinderWait::MustLink)?;
        Ok(Grant {
            installation: self.installation_id as u64,
            binders: vec![binding],
        })
    }
}

impl Grant {
    /// The grant for one repository of `project`, from the binder who added it;
    /// none only when the project has no such repository.
    pub(crate) async fn load(
        pool: &sqlx::PgPool,
        org: Uuid,
        project: Uuid,
        repository: u64,
    ) -> AppResult<Option<Self>> {
        let row: Option<BinderRow> = sqlx::query_as(concat!(
            "SELECT ",
            binder_columns!(),
            " FROM project_repositories p ",
            binder_join!(),
            " WHERE p.org_id=$1 AND p.project_id=$2 AND p.repository_id=$3"
        ))
        .bind(org)
        .bind(project)
        .bind(repository as i64)
        .fetch_optional(pool)
        .await?;
        Ok(row.map(|row| row.grant()).transpose()?)
    }

    /// The member each binding stands on, as the wire names them.
    fn standings(&self) -> Vec<wire::Standing> {
        self.binders
            .iter()
            .map(|binding| wire::Standing {
                repository_id: binding.repository_id,
                member: binding.member,
            })
            .collect()
    }

    /// The binders' linked accounts, the only members key mode stands on.
    fn accounts(&self) -> BTreeMap<Uuid, GitHubAccount> {
        self.binders
            .iter()
            .map(|binding| (binding.member, binding.account.clone()))
            .collect()
    }
}

pub(crate) fn github(error: authority::Error) -> AppError {
    match error {
        authority::Error::Refused => tracing::warn!("GitHub rejected a request"),
        authority::Error::Unavailable => tracing::warn!("GitHub request failed"),
        authority::Error::Reauthenticate => {
            tracing::warn!("GitHub refused an authorization code")
        }
        authority::Error::NotFound | authority::Error::Invalid(_) => {}
    }
    from_refusal(Refusal::of(&error))
}

impl Authority {
    pub(crate) async fn installation(&self, id: u64) -> AppResult<authority::Installation> {
        match self {
            Self::Key(key) => key.installation(id).await.map_err(github),
            Self::Access(client) => client.installation(id).await,
        }
    }

    /// The repositories of an installation that `member` reaches, as GitHub
    /// listed them for the member's own token when they linked.
    pub(crate) async fn repositories(
        &self,
        pool: &sqlx::PgPool,
        id: u64,
        member: Uuid,
    ) -> AppResult<Vec<authority::Repository>> {
        match self {
            Self::Key(key) => {
                type Row = (i64, String, Option<sqlx::types::Json<authority::Reach>>);
                let row: Option<Row> = sqlx::query_as(
                    "SELECT github_user_id,login,reach FROM member_github_accounts WHERE user_id=$1",
                )
                .bind(member)
                .fetch_optional(pool)
                .await?;
                let (account, reached) = match row {
                    Some((github_user_id, login, Some(reach))) => (
                        GitHubAccount {
                            github_user_id: github_user_id as u64,
                            login,
                        },
                        reach.0.get(&id).cloned().unwrap_or_default(),
                    ),
                    // Linked before Studio recorded reach: they reconnect once.
                    Some((_, _, None)) | None => return Err(AppError::MustLinkGitHub),
                };
                key.repositories(id, &reached, &account)
                    .await
                    .map_err(github)
            }
            Self::Access(client) => client.repositories(member, id).await,
        }
    }

    /// Every binding's outcome and a token for exactly the live repositories.
    pub(crate) async fn mint(
        &self,
        grant: &Grant,
        permissions: Option<&Permissions>,
    ) -> AppResult<wire::Decided> {
        match self {
            Self::Key(key) => key
                .decide(
                    grant.installation,
                    &grant.standings(),
                    &grant.accounts(),
                    Ask::Mint(permissions),
                )
                .await
                .map_err(github),
            Self::Access(client) => {
                client
                    .tokens(&wire::TokensRequest {
                        installation: grant.installation,
                        binders: grant.standings(),
                        permissions: permissions.cloned(),
                    })
                    .await
            }
        }
    }

    /// Every binding's outcome and (when served) raw GitHub collaborator permission
    /// level. The token minted to check is given back, best effort; one that is not
    /// expires within the hour and never left the key holder.
    pub(crate) async fn check_decided(&self, grant: &Grant) -> AppResult<wire::Decided> {
        match self {
            Self::Key(key) => key
                .decide(
                    grant.installation,
                    &grant.standings(),
                    &grant.accounts(),
                    Ask::Check,
                )
                .await
                .map_err(github),
            Self::Access(client) => {
                client
                    .checks(&wire::ChecksRequest {
                        installation: grant.installation,
                        binders: grant.standings(),
                    })
                    .await
            }
        }
    }

    /// Every binding's outcome. The token minted to check is given back, best
    /// effort; one that is not expires within the hour and never left the key holder.
    pub(crate) async fn check(&self, grant: &Grant) -> AppResult<Vec<Outcome>> {
        Ok(self.check_decided(grant).await?.outcomes)
    }

    /// Exchange a member's code, read what they reach, and store their user token
    /// with refresh in their gateway.
    pub(crate) async fn link(
        &self,
        request: wire::LinkRequest,
        organization: Uuid,
    ) -> AppResult<wire::Linked> {
        let member = request.member;
        match self {
            Self::Key(key) => {
                let (token, linked) = key.link(&request).await.map_err(github)?;
                tokens::save_member(key, member, organization, &token).await?;
                Ok(linked)
            }
            Self::Access(client) => {
                let linked = client.link(&request).await?;
                // Sandbox access wrote the primary gateway; normal sandboxes need
                // their reference to it.
                tokens::mirror_member(member, organization).await?;
                Ok(linked)
            }
        }
    }

    /// Start a member's device authorization where the key is held.
    pub(crate) async fn device_start(&self, member: Uuid) -> AppResult<wire::DeviceStarted> {
        match self {
            Self::Key(key) => {
                let code = key.device_start().await.map_err(github)?;
                let handle = KEY_DEVICES.hold("", member, key.identity().app_id, &code);
                Ok(wire::DeviceStarted {
                    handle,
                    user_code: code.user_code,
                    verification_uri: code.verification_uri,
                    expires_in: code.expires_in,
                    interval: code.interval,
                })
            }
            Self::Access(client) => client.device(member).await,
        }
    }

    /// Restrict live claims to this process's App-bound handles in key mode.
    pub(crate) fn device_handles(&self) -> Option<Vec<String>> {
        match self {
            Self::Key(key) => Some(KEY_DEVICES.handles("", key.identity().app_id)),
            Self::Access(_) => None,
        }
    }

    /// Ask once whether the member approved their device authorization.
    pub(crate) async fn device_link(
        &self,
        handle: &str,
        member: Uuid,
        organization: Uuid,
    ) -> AppResult<DeviceAnswer> {
        match self {
            Self::Key(key) => {
                let (token, linked) = match KEY_DEVICES.link(key, handle, "", member).await {
                    Ok(authority::DeviceLink::NotHeld) => {
                        return Ok(DeviceAnswer::NotHeldByThisProcess);
                    }
                    Ok(authority::DeviceLink::Pending {
                        state: wire::DeviceState::SlowDown,
                        interval,
                    }) => return Ok(DeviceAnswer::SlowDown { interval }),
                    Ok(authority::DeviceLink::Pending { interval, .. }) => {
                        return Ok(DeviceAnswer::Pending {
                            interval: Some(interval),
                        });
                    }
                    Ok(authority::DeviceLink::Linked(token, linked)) => (token, linked),
                    Err(authority::Error::Unavailable) => {
                        return Err(github(authority::Error::Unavailable));
                    }
                    Err(error) => {
                        KEY_DEVICES.forget(handle);
                        return Err(github(error));
                    }
                };
                KEY_DEVICES.forget(handle);
                tokens::save_member(key, member, organization, &token).await?;
                Ok(DeviceAnswer::Linked(linked))
            }
            Self::Access(client) => {
                let answer = client.device_link(handle, member).await?;
                if matches!(&answer, DeviceAnswer::Linked(_)) {
                    tokens::mirror_member(member, organization).await?;
                }
                Ok(answer)
            }
        }
    }

    /// Re-sync a linked member's installations and reach from GitHub using their
    /// stored user token, when the key holder supports it.
    pub(crate) async fn sync(&self, member: Uuid) -> AppResult<Option<wire::Linked>> {
        match self {
            Self::Key(_) => Ok(None),
            Self::Access(client) => client.sync(member).await,
        }
    }

    /// Forget a member's GitHub account where the key is held. In key mode this
    /// Studio's own records are all there is.
    pub(crate) async fn unlink(&self, member: Uuid) -> AppResult<()> {
        match self {
            Self::Key(_) => Ok(()),
            Self::Access(client) => client.unlink(member).await,
        }
    }

    /// Disconnect an installation where the key is held. In key mode this
    /// Studio's own records are all there is.
    pub(crate) async fn disconnect(&self, installation: u64) -> AppResult<()> {
        match self {
            Self::Key(_) => Ok(()),
            Self::Access(client) => client.disconnect(installation).await,
        }
    }

    /// What sandbox access saw first-hand for this tenant; nothing to compare in key mode.
    pub(crate) async fn links(&self) -> AppResult<Option<wire::Links>> {
        match self {
            Self::Key(_) => Ok(None),
            Self::Access(client) => client.links().await.map(Some),
        }
    }

    /// Open a pull request on GitHub as the member via sandbox access (`POST /v1/github/pulls`).
    /// Key mode and access mode share one path: sandbox access reads the member's stored user
    /// token from the tenant gateway and never exposes it to Studio.
    pub(crate) async fn open_pull_request(
        &self,
        request: &wire::OpenPullRequest,
    ) -> AppResult<super::access::OpenPullOutcome> {
        match self {
            Self::Access(client) => client.open_pull_request(request).await,
            Self::Key(_) => match crate::sandbox_access::SandboxAccess::from_env() {
                Some(access) => Client::new(access).open_pull_request(request).await,
                None => Ok(super::access::OpenPullOutcome::Unsupported),
            },
        }
    }
}
