//! The contract between a tenant's Studio and sandbox access's `/v1/github/*`,
//! typed once for both sides: the routes, the bodies, and every refusal with its
//! status and fixed code.
use crate::{
    Error, GitHubAccount, Installation, InstallationToken, Outcome, Permissions, Reach, Repository,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The routes as the router declares them; [`path`] fills in their parameters.
pub mod route {
    /// `GET` the App sandbox access holds for the tenant, `PUT` the tenant's own
    /// App in its place ([`OwnApp`]), `DELETE` it to return to the platform App.
    pub const APP: &str = "/v1/github/app";
    pub const LINK: &str = "/v1/github/link";
    /// `POST` starts a member's device authorization ([`super::DeviceRequest`]).
    pub const DEVICE: &str = "/v1/github/device";
    /// `POST` asks once whether the member approved it ([`super::DeviceLinkRequest`]).
    pub const DEVICE_LINK: &str = "/v1/github/device/link";
    pub const LINKS: &str = "/v1/github/links";
    pub const MEMBER: &str = "/v1/github/links/{member}";
    /// `POST` refreshes a linked member's installations and reach from GitHub using their stored
    /// user token (interface level 4).
    pub const MEMBER_SYNC: &str = "/v1/github/links/{member}/sync";
    pub const REPOSITORIES: &str = "/v1/github/links/{member}/installations/{id}/repositories";
    pub const INSTALLATION: &str = "/v1/github/installations/{id}";
    pub const TOKENS: &str = "/v1/github/tokens";
    pub const CHECKS: &str = "/v1/github/checks";
    /// Opt-in query for [`CHECKS`] requesting the additive `levels` field on [`super::Decided`]
    /// (interface level 2). Older `sandbox-access` servers ignore the query and omit `levels`;
    /// newer servers omit `levels` unless opted in, so older Studios with `deny_unknown_fields`
    /// keep deserializing `Decided` cleanly.
    pub const CHECKS_WITH_LEVELS: &str = "/v1/github/checks?levels=1";
    /// `POST` opens a pull request on GitHub as the calling member ([`super::OpenPullRequest`],
    /// interface level 3).
    pub const PULLS: &str = "/v1/github/pulls";
}

/// A route with its `{name}` parameters filled in.
pub fn path(route: &str, parameters: &[(&str, &str)]) -> String {
    parameters
        .iter()
        .fold(route.to_owned(), |path, (name, value)| {
            path.replace(&format!("{{{name}}}"), value)
        })
}

/// Defines [`Refusal`], its codes and [`Refusal::from_code`] from one table, so
/// a variant cannot exist without its code or be missing from `from_code`.
macro_rules! refusals {
    ($($(#[$doc:meta])* $variant:ident => $code:literal,)*) => {
        /// Every refusal particular to `/v1/github/*`, each with one status and one code.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Refusal {
            $($(#[$doc])* $variant,)*
        }

        impl Refusal {
            #[cfg(test)]
            pub(crate) const ALL: &[Self] = &[$(Self::$variant,)*];

            pub const fn code(self) -> &'static str {
                match self {
                    $(Self::$variant => $code,)*
                }
            }

            /// The refusal a code names; none for a code outside this contract.
            pub fn from_code(code: &str) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

refusals! {
    /// The installation is not connected for the tenant: no member linked there
    /// reaches it, or it is not this App's.
    InstallationNotConnected => "installation_not_connected",
    /// The member named is not linked for the tenant.
    MemberNotLinked => "member_not_linked",
    GitHubNotFound => "github_not_found",
    GitHubRefused => "github_refused",
    GitHubUnavailable => "github_unavailable",
    /// GitHub refused the authorization code, or the tenant's App changed
    /// while the member authorized: the member starts again.
    CodeRefused => "github_code_refused",
    InvalidRequest => "invalid_request",
    PermissionsExceedInstallation => "permissions_exceed_installation",
    CredentialStoreFailed => "credential_store_failed",
    /// Sandbox access holds no GitHub App: only its operator can fix that.
    GitHubNotConfigured => "github_not_configured",
    /// Sandbox access could not read or write its own record of the tenant.
    StoreUnavailable => "store_unavailable",
    /// GitHub did not accept the tenant's own App: its manifest code, or its
    /// ID, client ID, slug, private key and client secret together. Nothing
    /// changed.
    AppRefused => "github_app_refused",
    /// The tenant's App changes only while no member is linked. Nothing
    /// changed: Studio disconnects GitHub for everyone first.
    AppConnected => "github_app_connected",
    /// A running sandbox still uses the member's credential, so it was not
    /// removed and the member stays linked.
    CredentialAttached => "github_credential_attached",
    /// The member has not approved the device authorization yet: ask again later.
    DevicePending => "github_device_pending",
    /// The member's stored GitHub credential cannot be renewed or GitHub
    /// rejected it (401): the member links GitHub again.
    MemberCredentialUnusable => "github_member_credential_unusable",
    /// GitHub already has an open pull request for this head and base (422).
    PullRequestExists => "github_pull_request_exists",
    /// GitHub refused to open the pull request (422, for example no commits
    /// ahead of base or branch missing).
    PullRequestRefused => "github_pull_request_refused",
}

impl Refusal {
    pub const fn status(self) -> StatusCode {
        match self {
            Self::InstallationNotConnected | Self::MemberNotLinked | Self::GitHubNotFound => {
                StatusCode::NOT_FOUND
            }
            Self::GitHubRefused | Self::PermissionsExceedInstallation => StatusCode::FORBIDDEN,
            Self::GitHubUnavailable | Self::GitHubNotConfigured | Self::StoreUnavailable => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            // Not 422: axum answers that for a body it cannot read.
            Self::CodeRefused
            | Self::AppConnected
            | Self::CredentialAttached
            | Self::DevicePending
            | Self::MemberCredentialUnusable
            | Self::PullRequestExists
            | Self::PullRequestRefused => StatusCode::CONFLICT,
            Self::InvalidRequest | Self::AppRefused => StatusCode::BAD_REQUEST,
            Self::CredentialStoreFailed => StatusCode::BAD_GATEWAY,
        }
    }

    /// How sandbox access answers a GitHub error.
    pub fn of(error: &Error) -> Self {
        match error {
            Error::NotFound => Self::GitHubNotFound,
            Error::Refused => Self::GitHubRefused,
            Error::Unavailable => Self::GitHubUnavailable,
            Error::Reauthenticate => Self::CodeRefused,
            Error::Invalid(_) => Self::InvalidRequest,
        }
    }
}

/// `GET /v1/github/app`: the App sandbox access holds, which a Studio without
/// App settings of its own learns and uses.
/// Unknown fields are ignored: Studio and sandbox access ship separately, and a
/// field added here later must not stop deployed Studios from learning the App.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppIdentity {
    pub app_id: u64,
    pub client_id: String,
    /// The App's URL name, for its install page.
    pub slug: String,
    /// The one callback shared by every Studio, when the App has one; without
    /// it each Studio's own `/api/v1/github/callback` is the callback.
    pub callback_url: Option<String>,
    /// Whether this is the tenant's own App, which it gave in place of the
    /// platform App. None from a sandbox access older than tenant Apps, which
    /// cannot take one.
    #[serde(default)]
    pub own: Option<bool>,
}

/// `PUT /v1/github/app`: the tenant's own App. Its secrets pass through Studio
/// once and stay only in sandbox access, so this has no `Debug`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub enum OwnApp {
    /// The code GitHub gave Studio when an administrator created the App from
    /// its manifest. Sandbox access exchanges it for the App's credentials.
    Manifest { code: String },
    /// An App the tenant already has.
    Credentials(AppCredentials),
}

/// A GitHub App's identity and secrets, as an administrator gives them or
/// GitHub returns them for a manifest code. No `Debug`, as [`OwnApp`].
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct AppCredentials {
    pub app_id: u64,
    pub client_id: String,
    pub slug: String,
    pub private_key: String,
    pub client_secret: String,
}

/// `POST /v1/github/link`.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct LinkRequest {
    pub code: String,
    pub redirect_uri: String,
    pub member: Uuid,
    /// The one installation GitHub named on the callback, if any.
    pub installation: Option<u64>,
}

#[derive(Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Linked {
    pub account: GitHubAccount,
    /// The installations of this App the member can push in; with an
    /// installation named, only that one.
    pub installations: Vec<Installation>,
    /// The installation GitHub named is not one the member can push in.
    pub forbidden: bool,
    pub reach: Reach,
}

/// `POST /v1/github/device`.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DeviceRequest {
    pub member: Uuid,
}

/// A started device authorization: what the member enters and where. The
/// device code stays where the App is held; `handle` names it.
#[derive(Deserialize, Serialize, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DeviceStarted {
    pub handle: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// `POST /v1/github/device/link`: answers [`Linked`] or [`Refusal::DevicePending`].
/// Optional `error.deviceState` distinguishes nonterminal outcomes for newer Studios.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DeviceLinkRequest {
    pub handle: String,
    pub member: Uuid,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Pending,
    NotHeld,
    Refused,
    SlowDown,
}

/// A member a request stands on for one repository. Names the member, never
/// their GitHub account: sandbox access stands only on accounts it saw linked
/// itself, and asks GitHub which repository the id is.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Standing {
    pub repository_id: u64,
    pub member: Uuid,
}

/// `POST /v1/github/tokens`.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct TokensRequest {
    pub installation: u64,
    pub binders: Vec<Standing>,
    pub permissions: Option<Permissions>,
}

/// `POST /v1/github/checks`. Names no permissions: a check mints only metadata access.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ChecksRequest {
    pub installation: u64,
    pub binders: Vec<Standing>,
}

/// One outcome per named binder, in order, and a token for exactly the
/// repositories whose binder kept write (never from `checks`).
///
/// `levels` (interface level 2) carries the raw GitHub collaborator permission
/// level for each binder (`"admin"`, `"write"`, `"read"`, `"none"`, or `None`
/// when GitHub was not asked or the repository was not covered). Omitted when
/// empty for backwards compatibility with older callers.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Decided {
    pub outcomes: Vec<Outcome>,
    pub token: Option<InstallationToken>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<Option<String>>,
}

/// `GET /v1/github/links`: the members linked for the tenant, and the
/// installations at least one of them reaches.
#[derive(Deserialize, Serialize, Debug, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Links {
    pub members: Vec<Uuid>,
    pub installations: Vec<u64>,
}

impl Links {
    /// Whether `member` is linked where the key is held.
    pub fn linked(&self, member: Uuid) -> bool {
        self.members.contains(&member)
    }
}

/// `GET /v1/github/links/{member}/installations/{id}/repositories`: what that
/// member reaches in that installation.
#[derive(Deserialize, Serialize, Debug)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Repositories {
    pub repositories: Vec<Repository>,
}

/// `POST /v1/github/pulls`: open a pull request on GitHub as `member` (interface level 3).
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OpenPullRequest {
    pub member: Uuid,
    pub repository_id: u64,
    /// Studio's GitHub API host; compared with sandbox access's own host and never dialled.
    pub api: String,
    pub full_name: String,
    pub head: String,
    pub base: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
}

/// Answer from `POST /v1/github/pulls` (interface level 3).
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OpenedPullRequest {
    pub number: u64,
    pub url: String,
    pub author_id: u64,
}
