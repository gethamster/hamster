//! The GitHub App's private key and client secret, and the rules for spending
//! them. An installation token leaves only through [`App::decide`], for the
//! repositories whose binder's GitHub account still holds write; a member's
//! own user token leaves only through [`App::link`], to be stored where the
//! gateway refreshes it.
//! Studio uses this in-process with its own key; a hosted installation's sandbox
//! access uses it on behalf of every tenant, through the same calls.
//!
//! Nothing here logs or returns the key, an authorization code, or a token it
//! minted only to check something. The client secret leaves only inside the
//! gateway's refresh material ([`App::refresh`]).
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};
use uuid::Uuid;

pub mod pulls;
pub mod wire;

#[cfg(any(test, feature = "test-util"))]
pub mod fake;
#[cfg(test)]
mod tests;

/// Installation permissions by name, each `read`, `write` or `admin`.
pub type Permissions = BTreeMap<String, String>;

/// What one member can reach through this App, as GitHub listed it for them with
/// their own token when they linked: per installation, the repositories they can
/// push to. Only then is their token at hand; every mint still asks GitHub again.
pub type Reach = BTreeMap<u64, BTreeSet<u64>>;

/// The member provider Studio attaches to that member's threads.
pub const USER_PROVIDER_TYPE: &str = "github-user";
pub const USER_CREDENTIAL: &str = "GITHUB_USER_TOKEN";
/// Refresh material the gateway stores as secrets.
const SECRET_MATERIAL_KEYS: [&str; 2] = ["client_secret", "refresh_token"];

/// Every member provider's name starts with this.
pub const USER_PROVIDER_PREFIX: &str = "github-user-";

/// The first 12 hex digits of an id, which is all a provider name carries of it.
fn compact(id: Uuid) -> String {
    id.simple().to_string()[..12].to_owned()
}

/// The gateway provider holding `member`'s GitHub user token.
pub fn user_provider(member: Uuid) -> String {
    format!("{USER_PROVIDER_PREFIX}{}", compact(member))
}

/// The project provider holding its one-hour installation token.
pub const REPO_PROVIDER_TYPE: &str = "github-installation";
pub const REPO_CREDENTIAL: &str = "GITHUB_INSTALLATION_TOKEN";
/// Every project provider's name starts with this.
pub const REPO_PROVIDER_PREFIX: &str = "github-repo-";

/// The gateway provider holding `project`'s installation token.
pub fn repo_provider(project: Uuid) -> String {
    format!("{REPO_PROVIDER_PREFIX}{}", compact(project))
}

/// GitHub's own hosts. Studio and sandbox access must name the same ones.
pub const DEFAULT_API: &str = "https://api.github.com";
pub const DEFAULT_WEB: &str = "https://github.com";

/// Most pages read from one GitHub listing.
const MAX_PAGES: u32 = 20;
/// Repositories outside a member's reach checked for write per listing.
const MAX_NEW_REACH: usize = 20;
/// Maximum concurrent collaborator permission checks while discovering new reach.
const NEW_REACH_CONCURRENCY: usize = 8;
/// GitHub's largest page.
const PER_PAGE: usize = 100;
/// Pages of one listing read at once after the first, once its `total_count`
/// says how many there are. A 474-repository installation took five sequential
/// page reads of about a second each.
const PAGE_CONCURRENCY: usize = 4;

/// Durable polling ownership, independent of GitHub's requested polling pace.
pub const DEVICE_POLL_LEASE: Duration = Duration::from_secs(60);
pub const DEVICE_POLL_RENEW: Duration = Duration::from_secs(20);
pub const DEVICE_POLL_ACQUIRE: Duration = Duration::from_secs(5);

/// Keep one safety margin on GitHub's initial requested interval.
pub fn device_poll_interval(interval: u64) -> u64 {
    interval.max(5).saturating_add(5)
}

/// What a paged listing read, and whether it read to the end within [`MAX_PAGES`].
struct Listing<T> {
    items: Vec<T>,
    complete: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found on GitHub")]
    NotFound,
    #[error("GitHub refused the request")]
    Refused,
    #[error("GitHub is unavailable")]
    Unavailable,
    #[error("GitHub refused the authorization code")]
    Reauthenticate,
    #[error("{0}")]
    Invalid(&'static str),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// The App as GitHub registered it. Secrets are given inline; reading them is the caller's job.
pub struct Config {
    pub app_id: u64,
    pub client_id: String,
    /// The App's URL name ([`valid_slug`]).
    pub slug: String,
    /// The one callback the Studios this App serves share, if any
    /// ([`check_shared_callback`]).
    pub callback_url: Option<String>,
    pub client_secret: String,
    pub private_key_pem: String,
    pub api: String,
    pub web: String,
    /// Who GitHub sees calling: Studio, or sandbox access on every tenant's behalf.
    pub user_agent: String,
}

pub struct App {
    app_id: u64,
    client_id: String,
    slug: String,
    callback_url: Option<String>,
    client_secret: String,
    key: jsonwebtoken::EncodingKey,
    algorithm: jsonwebtoken::Algorithm,
    api: String,
    web: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for App {
    /// Only what identifies the App; never its key or client secret.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("App")
            .field("app_id", &self.app_id)
            .field("client_id", &self.client_id)
            .field("api", &self.api)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub login: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub id: u64,
    pub account: Account,
    pub app_id: u64,
    #[serde(default)]
    pub permissions: Permissions,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    /// The repositories it covers, as GitHub names them now.
    #[serde(default)]
    pub repositories: Vec<Repository>,
}

#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub id: u64,
    pub full_name: String,
    pub default_branch: String,
    pub private: bool,
}

/// GitHub's OAuth grant type for a device authorization.
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A device authorization GitHub started: what the member enters, where, and
/// the device code. Whoever holds the device code gets the member's token once
/// they approve, so it stays with the App's holder ([`DeviceFlows`]) and has no
/// `Debug`.
#[derive(Deserialize)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// A shared manual monotonic clock for device-flow integration tests.
#[cfg(any(test, feature = "test-util"))]
#[derive(Clone)]
pub struct TestClock(std::sync::Arc<std::sync::Mutex<std::time::Instant>>);

#[cfg(any(test, feature = "test-util"))]
impl Default for TestClock {
    fn default() -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(
            std::time::Instant::now(),
        )))
    }
}

#[cfg(any(test, feature = "test-util"))]
impl TestClock {
    pub fn now(&self) -> std::time::Instant {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn advance(&self, duration: Duration) {
        let mut now = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *now += duration;
    }

    pub fn reset(&self) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = std::time::Instant::now();
    }
}

/// Device authorizations in progress, each by an opaque handle bound to the
/// owner (a tenant), member and App that started it.
// ponytail: in memory; a restart drops them and the member starts again.
#[derive(Default)]
pub struct DeviceFlows(
    std::sync::Mutex<BTreeMap<String, HeldDevice>>,
    #[cfg(any(test, feature = "test-util"))] Option<TestClock>,
);

struct HeldDevice {
    owner: String,
    member: Uuid,
    app_id: u64,
    device_code: String,
    expires: std::time::Instant,
    interval: u64,
    next_poll: std::time::Instant,
    in_flight: bool,
}

pub enum DeviceLink {
    NotHeld,
    Pending {
        state: wire::DeviceState,
        interval: u64,
    },
    Linked(UserToken, wire::Linked),
}

enum DeviceReply {
    Pending,
    SlowDown,
    Refused(&'static str),
    Linked(UserToken, wire::Linked),
}

struct DevicePoll<'a> {
    flows: &'a DeviceFlows,
    handle: &'a str,
}

impl Drop for DevicePoll<'_> {
    fn drop(&mut self) {
        let mut held = self
            .flows
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(device) = held.get_mut(self.handle) {
            device.in_flight = false;
            #[cfg(not(any(test, feature = "test-util")))]
            {
                device.next_poll = std::time::Instant::now() + Duration::from_secs(device.interval);
            }
            #[cfg(any(test, feature = "test-util"))]
            {
                device.next_poll = self.flows.now() + Duration::from_secs(device.interval);
            }
        }
    }
}

impl DeviceFlows {
    /// Use the same manual clock as the OAuth provider in integration tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_clock(clock: TestClock) -> Self {
        Self(std::sync::Mutex::default(), Some(clock))
    }

    #[cfg(any(test, feature = "test-util"))]
    pub fn reset_clock(&self) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        if let Some(clock) = &self.1 {
            clock.reset();
        }
    }

    #[cfg(any(test, feature = "test-util"))]
    fn now(&self) -> std::time::Instant {
        #[cfg(any(test, feature = "test-util"))]
        if let Some(clock) = &self.1 {
            return clock.now();
        }
        std::time::Instant::now()
    }

    /// Keep `code` until expiry, or until its in-flight redemption finishes.
    pub fn hold(&self, owner: &str, member: Uuid, app_id: u64, code: &DeviceCode) -> String {
        let handle = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        #[cfg(not(any(test, feature = "test-util")))]
        let now = std::time::Instant::now();
        #[cfg(any(test, feature = "test-util"))]
        let now = self.now();
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.retain(|_, device| device.in_flight || device.expires > now);
        held.insert(
            handle.clone(),
            HeldDevice {
                owner: owner.to_owned(),
                member,
                app_id,
                device_code: code.device_code.clone(),
                expires: now + Duration::from_secs(code.expires_in),
                interval: device_poll_interval(code.interval),
                next_poll: now,
                in_flight: false,
            },
        );
        handle
    }

    /// The holder alone decides whether a request may reach GitHub. Older
    /// Studios can ignore interval metadata without causing early redemption.
    pub async fn link(
        &self,
        app: &App,
        handle: &str,
        owner: &str,
        member: Uuid,
    ) -> Result<DeviceLink> {
        let code = {
            let mut held = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            #[cfg(not(any(test, feature = "test-util")))]
            let Some(device) = held.get_mut(handle).filter(|device| {
                device.owner == owner
                    && device.member == member
                    && device.app_id == app.identity().app_id
                    && device.expires > std::time::Instant::now()
            }) else {
                return Ok(DeviceLink::NotHeld);
            };
            #[cfg(any(test, feature = "test-util"))]
            let Some(device) = held.get_mut(handle).filter(|device| {
                device.owner == owner
                    && device.member == member
                    && device.app_id == app.identity().app_id
                    && device.expires > self.now()
            }) else {
                return Ok(DeviceLink::NotHeld);
            };
            #[cfg(not(any(test, feature = "test-util")))]
            if device.in_flight || device.next_poll > std::time::Instant::now() {
                return Ok(DeviceLink::Pending {
                    state: wire::DeviceState::Pending,
                    interval: device.interval,
                });
            }
            #[cfg(any(test, feature = "test-util"))]
            if device.in_flight || device.next_poll > self.now() {
                return Ok(DeviceLink::Pending {
                    state: wire::DeviceState::Pending,
                    interval: device.interval,
                });
            }
            device.in_flight = true;
            device.device_code.clone()
        };
        let _poll = DevicePoll {
            flows: self,
            handle,
        };
        let reply = app.device_link(&code).await?;
        let interval = {
            let mut held = self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(device) = held.get_mut(handle) else {
                return Ok(DeviceLink::NotHeld);
            };
            if matches!(reply, DeviceReply::SlowDown) {
                device.interval = device.interval.saturating_add(5);
            }
            device.interval
        };
        match reply {
            DeviceReply::Pending => Ok(DeviceLink::Pending {
                state: wire::DeviceState::Pending,
                interval,
            }),
            DeviceReply::SlowDown => {
                tracing::info!(
                    oauth_code = "slow_down",
                    interval,
                    "GitHub device authorization answered"
                );
                Ok(DeviceLink::Pending {
                    state: wire::DeviceState::SlowDown,
                    interval,
                })
            }
            DeviceReply::Refused(oauth_code) => {
                tracing::info!(oauth_code, interval, "GitHub device authorization answered");
                Err(Error::Reauthenticate)
            }
            DeviceReply::Linked(token, linked) => {
                tracing::info!(
                    oauth_code = "success",
                    interval,
                    "GitHub device authorization answered"
                );
                Ok(DeviceLink::Linked(token, linked))
            }
        }
    }

    /// Opaque handles held for this owner and App; never expose device secrets.
    pub fn handles(&self, owner: &str, app_id: u64) -> Vec<String> {
        #[cfg(not(any(test, feature = "test-util")))]
        let now = std::time::Instant::now();
        #[cfg(any(test, feature = "test-util"))]
        let now = self.now();
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(_, device)| {
                device.owner == owner && device.app_id == app_id && device.expires > now
            })
            .map(|(handle, _)| handle.clone())
            .collect()
    }

    /// Drop `handle` once it linked or failed: GitHub answers a device code once.
    pub fn forget(&self, handle: &str) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(handle);
    }
}

#[derive(Deserialize)]
pub struct UserToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
}

/// How the gateway refreshes one member's user token itself.
pub struct Refresh {
    /// The OAuth refresh material, exactly as the gateway stores it.
    pub material: BTreeMap<String, String>,
    /// Which material names the gateway keeps secret.
    pub secret_keys: &'static [&'static str],
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
struct User {
    pub id: u64,
    pub login: String,
}

/// The GitHub account a binding stands on, as seen when its member linked GitHub.
/// The id decides; the login is only how GitHub is asked, and may have changed.
#[derive(Deserialize, Serialize, Clone, Debug, PartialEq, Eq)]
pub struct GitHubAccount {
    pub github_user_id: u64,
    pub login: String,
}

/// What the key holder saw first-hand for one tenant: each linked member's
/// GitHub account and what GitHub listed them reaching, both from that member's
/// own code exchange. An installation is connected for the tenant only while a
/// linked member reaches it. Repository bindings stay Studio's.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitHubTenant {
    #[serde(default)]
    pub links: BTreeMap<Uuid, GitHubLink>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct GitHubLink {
    pub account: GitHubAccount,
    pub reach: Reach,
}

impl GitHubTenant {
    /// The installations at least one linked member reaches.
    pub fn installations(&self) -> BTreeSet<u64> {
        self.links
            .values()
            .flat_map(|link| link.reach.keys().copied())
            .collect()
    }

    /// Each linked member's account, as [`App::decide`] takes them.
    pub fn accounts(&self) -> BTreeMap<Uuid, GitHubAccount> {
        self.links
            .iter()
            .map(|(member, link)| (*member, link.account.clone()))
            .collect()
    }

    /// The tenant's connected installations and linked members.
    pub fn links(&self) -> wire::Links {
        wire::Links {
            installations: self.installations().into_iter().collect(),
            members: self.links.keys().copied().collect(),
        }
    }

    /// The live installation, only while a linked member reaches it;
    /// [`App::installation`] answers only this App's own.
    pub async fn installation(&self, app: &App, id: u64) -> Result<Installation, wire::Refusal> {
        if !self.installations().contains(&id) {
            return Err(wire::Refusal::InstallationNotConnected);
        }
        match app.installation(id).await {
            Ok(found) => Ok(found),
            Err(Error::NotFound) => Err(wire::Refusal::InstallationNotConnected),
            Err(error) => Err(wire::Refusal::of(&error)),
        }
    }

    /// The repositories of a connected installation that a linked `member` can push to:
    /// their [`Reach`] and, see [`App::repositories`], ones added since.
    pub async fn repositories(
        &self,
        app: &App,
        member: Uuid,
        id: u64,
    ) -> Result<Vec<Repository>, wire::Refusal> {
        self.installation(app, id).await?;
        let link = self
            .links
            .get(&member)
            .ok_or(wire::Refusal::MemberNotLinked)?;
        let reach = link.reach.get(&id).cloned().unwrap_or_default();
        app.repositories(id, &reach, &link.account)
            .await
            .map_err(|error| wire::Refusal::of(&error))
    }

    /// Every named binder's outcome on a connected installation, and with
    /// [`Ask::Mint`] a token, decided on the members this tenant linked.
    pub async fn decide(
        &self,
        app: &App,
        installation: u64,
        binders: &[wire::Standing],
        ask: Ask<'_>,
    ) -> Result<wire::Decided, wire::Refusal> {
        if binders.is_empty() || binders.len() > MAX_BINDERS {
            return Err(wire::Refusal::InvalidRequest);
        }
        if !self.installations().contains(&installation) {
            return Err(wire::Refusal::InstallationNotConnected);
        }
        // A key-mode Studio asks only for its own fixed sets; a tenant may ask
        // anything. Only that check needs the live installation: GitHub refuses
        // a mint for one that is gone itself.
        if let Ask::Mint(Some(permissions)) = ask
            && !within(
                permissions,
                &self.installation(app, installation).await?.permissions,
            )
        {
            return Err(wire::Refusal::PermissionsExceedInstallation);
        }
        app.decide(installation, binders, &self.accounts(), ask)
            .await
            .map_err(|error| wire::Refusal::of(&error))
    }
}

/// More binders than any one project names.
pub const MAX_BINDERS: usize = 100;

/// One binding to re-check before minting: a repository id and the account that
/// bound it. Which repository the id is, GitHub says when the token is minted.
struct Bound<'a> {
    repository_id: u64,
    account: &'a GitHubAccount,
}

/// What a request asks of its binders: a token with these permissions (all the
/// installation granted when none), or only their outcomes.
#[derive(Clone, Copy, Debug)]
pub enum Ask<'a> {
    Mint(Option<&'a Permissions>),
    Check,
}

/// What one named binding decided.
#[derive(Deserialize, Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    /// The binder's account holds write: the repository is live.
    Write,
    /// GitHub answered that this binder no longer authorizes the repository:
    /// their account cannot push to it, or is gone.
    Denied,
    /// The repository is no longer in the installation: its scope changed, not
    /// the binder's access.
    NotCovered,
    /// The member never linked GitHub where the key is held, so nothing is
    /// minted on them. It is no revocation.
    NotLinked,
}

/// What GitHub's permission answer says, before it becomes an outcome.
#[derive(Debug, PartialEq, Eq)]
enum Access {
    /// GitHub answered with a collaborator permission level (`admin`, `write`, `read`, `none`).
    Answered(String),
    Denied,
    Unknown,
}

/// A repository as an installation lists it, with whether GitHub still takes pushes to it.
#[derive(Deserialize)]
struct Listed {
    #[serde(flatten)]
    repository: Repository,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    disabled: bool,
}

/// A token as GitHub mints it: the repositories it covers, by id and current name.
#[derive(Deserialize)]
struct Minted {
    token: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    repositories: Option<Vec<Repository>>,
}

/// `admin` and `write` are the levels that may push.
fn grants_write(permission: &str) -> bool {
    matches!(permission, "write" | "admin")
}

fn level(permission: &str) -> Option<u8> {
    match permission {
        "read" => Some(1),
        "write" => Some(2),
        "admin" => Some(3),
        _ => None,
    }
}

/// Whether every requested permission is at or below what the installation granted.
pub fn within(requested: &Permissions, granted: &Permissions) -> bool {
    requested.iter().all(|(name, wanted)| {
        match (
            level(wanted),
            granted.get(name).and_then(|have| level(have)),
        ) {
            (Some(wanted), Some(have)) => wanted <= have,
            _ => false,
        }
    })
}

fn public_webhook_url(origins: &[String]) -> Option<String> {
    origins.iter().find_map(|origin| {
        let parsed = url::Url::parse(origin).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed.host_str()?;
        if matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]") {
            return None;
        }
        Some(format!(
            "{}/api/v1/github/webhook",
            origin.trim_end_matches('/')
        ))
    })
}

/// The App System needs, as a GitHub App manifest: read and write code and pull
/// requests, with signed events for public HTTPS origins. Its callbacks are `<origin>/api/v1/github/callback`
/// for each of `origins`, the first is its homepage, and GitHub returns the
/// manifest code to `redirect_url`.
pub fn manifest(name: &str, origins: &[String], redirect_url: &str, public: bool) -> Value {
    let callbacks: Vec<String> = origins
        .iter()
        .map(|origin| format!("{origin}/api/v1/github/callback"))
        .collect();
    let mut app = json!({
        "name": name,
        "url": origins.first(),
        "redirect_url": redirect_url,
        "callback_urls": callbacks,
        // GitHub redirects installs to the first callback URL, so only a
        // single-origin App can safely request user authorization on install.
        // Multi-origin Apps keep it off and connect installations through OAuth.
        "request_oauth_on_install": origins.len() == 1,
        "public": public,
        // Approving a pull request in Studio needs its checks and commit statuses read.
        "default_permissions": {"contents": "write", "pull_requests": "write", "metadata": "read", "checks": "read", "statuses": "read"},
        "default_events": [],
    });
    // GitHub rejects even inactive localhost hooks. Only request the extra
    // read permissions where Studio can actually receive events.
    if let Some(url) = public_webhook_url(origins) {
        app["hook_attributes"] = json!({"url": url, "active": true});
        app["default_permissions"]["issues"] = json!("read");
        app["default_permissions"]["actions"] = json!("read");
        app["default_events"] = json!([
            "pull_request",
            "pull_request_review",
            "issues",
            "issue_comment",
            "workflow_run",
            "check_run",
            "repository"
        ]);
    }
    app
}

/// Where a browser posts [`manifest`] to create the App on GitHub at `web`,
/// under `organization` or the signed-in account.
pub fn new_app_url(web: &str, organization: Option<&str>, state: &str) -> String {
    let web = base(web);
    let state = urlencode(state);
    match organization {
        Some(organization) => format!(
            "{web}/organizations/{}/settings/apps/new?state={state}",
            urlencode(organization)
        ),
        None => format!("{web}/settings/apps/new?state={state}"),
    }
}

/// Exchange the code GitHub returned for an App created from [`manifest`] for
/// that App's credentials. The code works once, within an hour.
pub async fn convert_manifest(
    code: &str,
    api: &str,
    user_agent: &str,
) -> Result<wire::AppCredentials> {
    #[derive(Deserialize)]
    struct Converted {
        id: u64,
        slug: String,
        client_id: String,
        client_secret: String,
        pem: String,
    }
    let response = reqwest::Client::new()
        .post(format!(
            "{}/app-manifests/{}/conversions",
            base(api),
            urlencode(code)
        ))
        .header("accept", "application/vnd.github+json")
        .header("x-github-api-version", "2022-11-28")
        .header("user-agent", user_agent)
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|_| Error::Unavailable)?;
    classify(response.status(), response.headers())?;
    let converted: Converted = response.json().await.map_err(|_| Error::Unavailable)?;
    Ok(wire::AppCredentials {
        app_id: converted.id,
        client_id: converted.client_id,
        slug: converted.slug,
        private_key: converted.pem,
        client_secret: converted.client_secret,
    })
}

/// The App's URL name, as its install page uses it.
pub fn valid_slug(slug: &str) -> bool {
    !slug.is_empty() && slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The one callback many Studios share: exactly `https://<host>/api/v1/github/callback`,
/// with no credentials, query or fragment, since GitHub sends the authorization
/// code to it. `http` only on `localhost` or `127.0.0.1`, as GitHub allows for a
/// callback served on the developer's own machine. Answers why not.
pub fn check_shared_callback(callback: &str) -> std::result::Result<(), &'static str> {
    let url = url::Url::parse(callback).map_err(|_| "must be a URL")?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1"));
    if (url.scheme() == "https" || (url.scheme() == "http" && loopback))
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/api/v1/github/callback"
        && url.query().is_none()
        && url.fragment().is_none()
    {
        Ok(())
    } else {
        Err("must be https://<host>/api/v1/github/callback (http only on localhost or 127.0.0.1)")
    }
}

/// `owner/repo` with GitHub's name characters, so it is safe in a URL path.
pub fn valid_full_name(full_name: &str) -> bool {
    let mut parts = full_name.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(owner), Some(repo), None)
            if !owner.is_empty()
                && !repo.is_empty()
                && [owner, repo].iter().all(|part| {
                    part.len() <= 128
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                })
    )
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn base(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

/// What GitHub's answer status means: success, or the error it is. The App's
/// rate limit is unavailable, not a refusal: GitHub answers it with 429, or
/// with 403 and these headers.
pub fn classify(status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> Result<()> {
    if status == reqwest::StatusCode::NOT_FOUND {
        return Err(Error::NotFound);
    }
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || (status == reqwest::StatusCode::FORBIDDEN
            && (headers
                .get("x-ratelimit-remaining")
                .is_some_and(|left| left == "0")
                || headers.contains_key("retry-after")))
    {
        return Err(Error::Unavailable);
    }
    if status.is_client_error() {
        return Err(Error::Refused);
    }
    if !status.is_success() {
        return Err(Error::Unavailable);
    }
    Ok(())
}

impl App {
    pub fn new(config: Config) -> Result<Self> {
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(config.private_key_pem.as_bytes())
            .map_err(|_| Error::Invalid("the GitHub App private key is not an RSA PEM key"))?;
        if config.client_secret.is_empty() || config.client_id.is_empty() {
            return Err(Error::Invalid(
                "the GitHub App client ID and secret are required",
            ));
        }
        Ok(Self {
            app_id: config.app_id,
            client_id: config.client_id,
            slug: config.slug,
            callback_url: config.callback_url,
            client_secret: config.client_secret,
            key,
            algorithm: jsonwebtoken::Algorithm::RS256,
            api: base(&config.api),
            web: base(&config.web),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent(config.user_agent)
                .build()
                .map_err(|_| Error::Unavailable)?,
        })
    }

    /// An App against a fake GitHub. It signs its JWTs with a shared secret, which
    /// only a fake accepts.
    #[cfg(any(test, feature = "test-util"))]
    pub fn fixture(app_id: u64, api: &str) -> Self {
        Self {
            app_id,
            client_id: fake::CLIENT_ID.into(),
            slug: "fixture".into(),
            callback_url: None,
            client_secret: fake::CLIENT_SECRET.into(),
            key: jsonwebtoken::EncodingKey::from_secret(b"fixture"),
            algorithm: jsonwebtoken::Algorithm::HS256,
            api: base(api),
            web: base(api),
            http: reqwest::Client::new(),
        }
    }

    /// What a Studio with none of its own settings learns of this App.
    pub fn identity(&self) -> wire::AppIdentity {
        wire::AppIdentity {
            app_id: self.app_id,
            client_id: self.client_id.clone(),
            slug: self.slug.clone(),
            callback_url: self.callback_url.clone(),
            own: Some(false),
        }
    }

    /// The GitHub API and web hosts this App calls.
    pub fn hosts(&self) -> (&str, &str) {
        (&self.api, &self.web)
    }

    /// Ask GitHub, signed with this App's key, which App it is, and whether
    /// the client secret is that App's. Only the App GitHub has under this ID,
    /// with this client ID, slug and client secret, passes.
    pub async fn verify(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Registered {
            id: u64,
            slug: String,
            client_id: String,
        }
        let registered: Registered = self
            .send(self.request(reqwest::Method::GET, "/app", &self.jwt()?))
            .await?;
        if registered.id != self.app_id
            || registered.slug != self.slug
            || registered.client_id != self.client_id
        {
            return Err(Error::Invalid(
                "the GitHub App ID, client ID and slug are not one App",
            ));
        }
        // GitHub checks the client secret before the code, so exchanging no
        // code tells a wrong secret from the App's own and grants nothing.
        match self.token(&[("code", "")]).await?["error"].as_str() {
            Some("bad_verification_code") => Ok(()),
            Some("incorrect_client_credentials") => Err(Error::Invalid(
                "the GitHub App's client secret is not its own",
            )),
            _ => Err(Error::Unavailable),
        }
    }

    /// The gateway's OAuth refresh material for one member's refresh token.
    fn refresh_material(&self, refresh_token: &str) -> BTreeMap<String, String> {
        [
            ("client_id".to_owned(), self.client_id.clone()),
            ("client_secret".to_owned(), self.client_secret.clone()),
            ("refresh_token".to_owned(), refresh_token.to_owned()),
        ]
        .into()
    }

    /// How the gateway refreshes a member's user token; none for a token that
    /// does not expire. With one, the gateway may already refresh an earlier
    /// credential of the member and refuse to overwrite it: arming this refresh
    /// replaces that grant, so the refusal is no failure. Without one it is.
    pub fn refresh(&self, token: &UserToken) -> Option<Refresh> {
        let refresh_token = token.refresh_token.as_deref()?;
        let expires_at = chrono::Utc::now()
            .checked_add_signed(chrono::TimeDelta::try_seconds(token.expires_in?)?)?;
        Some(Refresh {
            material: self.refresh_material(refresh_token),
            secret_keys: &SECRET_MATERIAL_KEYS,
            expires_at,
        })
    }

    fn jwt(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Claims {
            iat: i64,
            exp: i64,
            iss: String,
        }
        let now = chrono::Utc::now().timestamp();
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(self.algorithm),
            // Backdated for clock drift; GitHub allows at most ten minutes.
            &Claims {
                iat: now - 60,
                exp: now + 540,
                iss: self.app_id.to_string(),
            },
            &self.key,
        )
        .map_err(|_| Error::Unavailable)
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        bearer: &str,
    ) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.api))
            .bearer_auth(bearer)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
    }

    async fn send<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let response = request.send().await.map_err(|_| Error::Unavailable)?;
        classify(response.status(), response.headers())?;
        response.json().await.map_err(|_| Error::Unavailable)
    }

    /// One page of a paged listing: its items under `key`, and GitHub's count of the whole listing.
    async fn page<T: DeserializeOwned>(
        &self,
        path: &str,
        key: &str,
        bearer: &str,
        page: u32,
    ) -> Result<(Vec<T>, Option<u64>)> {
        let value: Value = self
            .send(self.request(
                reqwest::Method::GET,
                &format!("{path}?per_page={PER_PAGE}&page={page}"),
                bearer,
            ))
            .await?;
        let batch: Vec<T> =
            serde_json::from_value(value[key].clone()).map_err(|_| Error::Unavailable)?;
        Ok((batch, value["total_count"].as_u64()))
    }

    /// Every item under `key` of a paged listing. The first page's `total_count` says how
    /// many pages follow; they are read [`PAGE_CONCURRENCY`] at a time, in order.
    async fn pages<T: DeserializeOwned>(
        &self,
        path: &str,
        key: &str,
        bearer: &str,
    ) -> Result<Listing<T>> {
        use futures::stream::{self, StreamExt, TryStreamExt};
        let (first, total) = self.page::<T>(path, key, bearer, 1).await?;
        if let Some(total) = total
            && first.len() == PER_PAGE
            && total > PER_PAGE as u64
        {
            let needed = u32::try_from(total.div_ceil(PER_PAGE as u64)).unwrap_or(u32::MAX);
            let last = needed.min(MAX_PAGES);
            let rest: Vec<Vec<T>> = stream::iter(2..=last)
                .map(|page| async move {
                    self.page::<T>(path, key, bearer, page)
                        .await
                        .map(|(batch, _)| batch)
                })
                .buffered(PAGE_CONCURRENCY)
                .try_collect()
                .await?;
            let items: Vec<T> = first
                .into_iter()
                .chain(rest.into_iter().flatten())
                .collect();
            let complete = needed <= MAX_PAGES || items.len() as u64 >= total;
            return Ok(Listing { items, complete });
        }
        self.pages_from(path, key, bearer, first, total).await
    }

    /// [`App::pages`] one page at a time after `first`, for a listing whose count GitHub did not give.
    async fn pages_from<T: DeserializeOwned>(
        &self,
        path: &str,
        key: &str,
        bearer: &str,
        first: Vec<T>,
        first_total: Option<u64>,
    ) -> Result<Listing<T>> {
        let mut items = Vec::new();
        let mut next = Some((first, first_total));
        for page in 1..=MAX_PAGES {
            let (batch, total) = match next.take() {
                Some(read) => read,
                None => self.page::<T>(path, key, bearer, page).await?,
            };
            let last = batch.len() < PER_PAGE;
            items.extend(batch);
            // GitHub counts the whole listing; a short page also ends it.
            let counted = total.is_some_and(|total| items.len() as u64 >= total);
            if last || counted {
                return Ok(Listing {
                    items,
                    complete: true,
                });
            }
        }
        Ok(Listing {
            items,
            complete: false,
        })
    }

    /// The App's view of one of its own installations, including what it granted.
    pub async fn installation(&self, id: u64) -> Result<Installation> {
        let found: Installation = self
            .send(self.request(
                reqwest::Method::GET,
                &format!("/app/installations/{id}"),
                &self.jwt()?,
            ))
            .await?;
        if found.app_id != self.app_id || found.id != id {
            return Err(Error::NotFound);
        }
        Ok(found)
    }

    /// A token for some repositories, or for all of them when `repositories` is None.
    async fn mint(
        &self,
        installation: u64,
        repositories: Option<&[u64]>,
        permissions: Option<&Permissions>,
    ) -> Result<Minted> {
        let mut body = json!({});
        if let Some(repositories) = repositories {
            body["repository_ids"] = json!(repositories);
        }
        if let Some(permissions) = permissions {
            body["permissions"] = json!(permissions);
        }
        self.send(
            self.request(
                reqwest::Method::POST,
                &format!("/app/installations/{installation}/access_tokens"),
                &self.jwt()?,
            )
            .json(&body),
        )
        .await
    }

    /// Give back a token before it expires. Best effort: an unrevoked one still
    /// expires within the hour and was never handed out.
    async fn revoke(&self, token: &str) {
        let _ = self
            .request(reqwest::Method::DELETE, "/installation/token", token)
            .send()
            .await;
    }

    /// The repositories a minted token covers, as GitHub names them now.
    async fn covered(&self, minted: &Minted) -> Result<Vec<Repository>> {
        match &minted.repositories {
            Some(listed) => Ok(listed.clone()),
            None => Ok(self
                .pages("/installation/repositories", "repositories", &minted.token)
                .await?
                .items),
        }
    }

    /// Every repository an installation grants, read with a metadata-only token
    /// that never leaves this function.
    async fn granted(&self, installation: u64) -> Result<Listing<Listed>> {
        let metadata = metadata();
        let minted = self.mint(installation, None, Some(&metadata)).await?;
        let listed = self
            .pages("/installation/repositories", "repositories", &minted.token)
            .await;
        self.revoke(&minted.token).await;
        listed
    }

    /// The repositories of an installation that one member can push to: GitHub's
    /// listing now, by current name, narrowed to that member's [`Reach`],
    /// leaving out repositories GitHub has archived or disabled, which take no pushes.
    /// A repository added to the installation after the member linked is
    /// listed too when GitHub answers that their account holds write on it,
    /// the same check a mint makes. At most [`MAX_NEW_REACH`] such repositories
    /// are checked per listing, newest first; the rest wait for the member to link again.
    /// An installation absent from their reach stays unreached.
    pub async fn repositories(
        &self,
        installation: u64,
        reach: &BTreeSet<u64>,
        account: &GitHubAccount,
    ) -> Result<Vec<Repository>> {
        if reach.is_empty() {
            return Ok(Vec::new());
        }
        let metadata = metadata();
        let minted = self.mint(installation, None, Some(&metadata)).await?;
        let listed = self
            .pages::<Listed>("/installation/repositories", "repositories", &minted.token)
            .await;
        let listed = match listed {
            Ok(listed) => listed.items,
            Err(error) => {
                self.revoke(&minted.token).await;
                return Err(error);
            }
        };
        let pushable: Vec<Listed> = listed
            .into_iter()
            .filter(|listed| !listed.archived && !listed.disabled)
            .collect();
        // Newest first: GitHub ids grow, so a repository created since the link
        // is checked before older ones the member may only read.
        let mut outside: Vec<&Repository> = pushable
            .iter()
            .map(|listed| &listed.repository)
            .filter(|repository| {
                !reach.contains(&repository.id) && valid_full_name(&repository.full_name)
            })
            .collect();
        outside.sort_by_key(|repository| std::cmp::Reverse(repository.id));
        let to_check: Vec<(u64, String)> = outside
            .into_iter()
            .take(MAX_NEW_REACH)
            .map(|repository| (repository.id, repository.full_name.clone()))
            .collect();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let token = &minted.token;
        let stop_ref = &stop;
        let written: BTreeSet<u64> = {
            use futures::stream::{self, StreamExt};
            stream::iter(to_check)
                .map(|(repo_id, full_name)| async move {
                    if stop_ref.load(std::sync::atomic::Ordering::Relaxed) {
                        return None;
                    }
                    match self.binder_access(token, &full_name, account).await {
                        Access::Answered(level) if grants_write(&level) => Some(repo_id),
                        Access::Answered(_) | Access::Denied => None,
                        // GitHub stopped answering (rate limit or outage): ask no more.
                        Access::Unknown => {
                            stop_ref.store(true, std::sync::atomic::Ordering::Relaxed);
                            None
                        }
                    }
                })
                .buffer_unordered(NEW_REACH_CONCURRENCY)
                .filter_map(|id| async move { id })
                .collect()
                .await
        };
        self.revoke(&minted.token).await;
        Ok(pushable
            .into_iter()
            .map(|listed| listed.repository)
            .filter(|repository| reach.contains(&repository.id) || written.contains(&repository.id))
            .collect())
    }

    /// A token naming `repositories`. GitHub refuses the whole request when one
    /// of them has left the installation (422), so on a refusal only the ids
    /// still granted are minted; the others are not covered. Answers the token
    /// and the ids it names; none when no id is still granted.
    async fn mint_named(
        &self,
        installation: u64,
        repositories: &[u64],
        permissions: Option<&Permissions>,
    ) -> Result<Option<(Minted, Vec<u64>)>> {
        match self
            .mint(installation, Some(repositories), permissions)
            .await
        {
            Err(Error::Refused) => {
                let listed = self.granted(installation).await?;
                // GitHub does not say which named repository left, and a listing cut
                // at MAX_PAGES cannot show it: refuse whole rather than drop bindings.
                if !listed.complete {
                    tracing::warn!(
                        installation,
                        "the installation lists more repositories than are read; refusing instead of unbinding"
                    );
                    return Err(Error::Refused);
                }
                let granted: BTreeSet<u64> = listed
                    .items
                    .iter()
                    .map(|listed| listed.repository.id)
                    .collect();
                let still: Vec<u64> = repositories
                    .iter()
                    .copied()
                    .filter(|id| granted.contains(id))
                    .collect();
                if still.len() == repositories.len() {
                    return Err(Error::Refused);
                }
                if still.is_empty() {
                    return Ok(None);
                }
                let minted = self.mint(installation, Some(&still), permissions).await?;
                Ok(Some((minted, still)))
            }
            minted => minted.map(|minted| Some((minted, repositories.to_vec()))),
        }
    }

    /// GitHub's answer to a token request with this App's client ID and secret.
    async fn token(&self, grant: &[(&str, &str)]) -> Result<Value> {
        let client = [
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
        ];
        self.oauth("login/oauth/access_token", &[&client[..], grant].concat())
            .await
    }

    /// GitHub's JSON answer to a form posted to one of its OAuth endpoints.
    async fn oauth(&self, endpoint: &str, form: &[(&str, &str)]) -> Result<Value> {
        let response = self
            .http
            .post(format!("{}/{endpoint}", self.web))
            .header("accept", "application/json")
            .form(form)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        response.json().await.map_err(|_| Error::Unavailable)
    }

    /// Start a member's device authorization: they enter its user code on
    /// GitHub, with no redirect back to Studio. GitHub refuses it while the
    /// App's device flow is off.
    pub async fn device_start(&self) -> Result<DeviceCode> {
        let value = self
            .oauth(
                "login/device/code",
                &[("client_id", self.client_id.as_str())],
            )
            .await?;
        if value.get("error").is_some() {
            return Err(Error::Refused);
        }
        serde_json::from_value(value).map_err(|_| Error::Unavailable)
    }

    /// One actual OAuth request; holder pacing and diagnostics live in [`DeviceFlows::link`].
    async fn device_link(&self, device_code: &str) -> Result<DeviceReply> {
        let value = self
            .oauth(
                "login/oauth/access_token",
                &[
                    ("client_id", self.client_id.as_str()),
                    ("device_code", device_code),
                    ("grant_type", DEVICE_GRANT),
                ],
            )
            .await?;
        match value.get("error").and_then(Value::as_str) {
            None => {}
            Some("authorization_pending") => return Ok(DeviceReply::Pending),
            Some("slow_down") => return Ok(DeviceReply::SlowDown),
            Some(code) => {
                return Ok(DeviceReply::Refused(match code {
                    "expired_token" => "expired_token",
                    "access_denied" => "access_denied",
                    "incorrect_device_code" => "incorrect_device_code",
                    _ => "unexpected_error",
                }));
            }
        }
        let token: UserToken = serde_json::from_value(value).map_err(|_| Error::Unavailable)?;
        let (token, linked) = self.linked(token, None).await?;
        Ok(DeviceReply::Linked(token, linked))
    }

    /// Exchange an authorization code for the member's user token.
    async fn exchange(&self, code: &str, redirect: &str) -> Result<UserToken> {
        let value = self
            .token(&[("code", code), ("redirect_uri", redirect)])
            .await?;
        if value.get("error").is_some() {
            return Err(Error::Reauthenticate);
        }
        serde_json::from_value(value).map_err(|_| Error::Unavailable)
    }

    async fn user(&self, token: &str) -> Result<User> {
        self.send(self.request(reqwest::Method::GET, "/user", token))
            .await
    }

    /// A member's link: exchange their code, read their account, and ask GitHub,
    /// with their own token, what they can reach through this App. Nothing is
    /// stored here; the caller stores the user token and records the link.
    /// `installation` is the one installation GitHub named on the callback, if any.
    pub async fn link(&self, request: &wire::LinkRequest) -> Result<(UserToken, wire::Linked)> {
        let token = self.exchange(&request.code, &request.redirect_uri).await?;
        self.linked(token, request.installation).await
    }

    /// The link a member's fresh user token makes: their account, and what
    /// they reach in this App's installations (only `named`, when given).
    async fn linked(
        &self,
        token: UserToken,
        named: Option<u64>,
    ) -> Result<(UserToken, wire::Linked)> {
        let (user, (reach, installations)) = futures::try_join!(
            self.user(&token.access_token),
            self.reach(&token.access_token),
        )?;
        let installations: Vec<Installation> = installations
            .into_iter()
            .filter(|found| named.is_none_or(|named| named == found.id))
            .collect();
        Ok((
            token,
            wire::Linked {
                account: GitHubAccount {
                    github_user_id: user.id,
                    login: user.login,
                },
                forbidden: named.is_some() && installations.is_empty(),
                installations,
                reach,
            },
        ))
    }

    /// Re-read what a linked member's existing user token reaches across all
    /// installations of this App (for example, after adding a new organization
    /// or repository on GitHub's installation settings page).
    pub async fn sync(&self, user_token: &str) -> Result<wire::Linked> {
        let (user, (reach, installations)) =
            futures::try_join!(self.user(user_token), self.reach(user_token))?;
        Ok(wire::Linked {
            account: GitHubAccount {
                github_user_id: user.id,
                login: user.login,
            },
            forbidden: false,
            installations,
            reach,
        })
    }

    /// The member's [`Reach`], and the installations of this App in it: those
    /// where GitHub lists, for their own token, a repository they can push to.
    /// `/user/installations` also lists installations they can only read. An
    /// installation GitHub cannot answer for fails the link, since the stored
    /// reach is replaced and must not quietly shrink.
    async fn reach(&self, user_token: &str) -> Result<(Reach, Vec<Installation>)> {
        const REACH_CONCURRENCY: usize = 8;
        #[derive(Deserialize)]
        struct Listed {
            id: u64,
        }
        #[derive(Deserialize)]
        struct Reachable {
            id: u64,
            #[serde(default)]
            permissions: BTreeMap<String, bool>,
        }
        let listed: Vec<Listed> = self
            .pages("/user/installations", "installations", user_token)
            .await?
            .items;
        use futures::stream::{self, StreamExt};
        type InstallationReach = (usize, u64, BTreeSet<u64>, Installation);
        let checked: Vec<Result<Option<InstallationReach>>> =
            stream::iter(listed.into_iter().enumerate())
                .map(|(index, item)| {
                    let id = item.id;
                    async move {
                        let reachable: Vec<Reachable> = match self
                            .pages(
                                &format!("/user/installations/{id}/repositories"),
                                "repositories",
                                user_token,
                            )
                            .await
                        {
                            Ok(reachable) => reachable.items,
                            Err(Error::NotFound) => return Ok(None),
                            Err(error) => return Err(error),
                        };
                        let pushable: BTreeSet<u64> = reachable
                            .iter()
                            .filter(|repository| {
                                repository.permissions.get("push") == Some(&true)
                                    || repository.permissions.get("admin") == Some(&true)
                            })
                            .map(|repository| repository.id)
                            .collect();
                        if pushable.is_empty() {
                            return Ok(None);
                        }
                        match self.installation(id).await {
                            Ok(found) => Ok(Some((index, id, pushable, found))),
                            Err(Error::NotFound) => Ok(None),
                            Err(error) => Err(error),
                        }
                    }
                })
                .buffer_unordered(REACH_CONCURRENCY)
                .collect()
                .await;
        let mut ordered = Vec::new();
        for item in checked {
            if let Some(found) = item? {
                ordered.push(found);
            }
        }
        ordered.sort_by_key(|(index, _, _, _)| *index);
        let mut reach = Reach::new();
        let mut installations = Vec::new();
        for (_, id, pushable, found) in ordered {
            installations.push(found);
            reach.insert(id, pushable);
        }
        Ok((reach, installations))
    }

    /// GitHub's permission answer for one login on one repository.
    async fn permission(&self, token: &str, full_name: &str, login: &str) -> Result<(String, u64)> {
        #[derive(Deserialize)]
        struct Answer {
            permission: String,
            user: User,
        }
        let answer: Answer = self
            .send(self.request(
                reqwest::Method::GET,
                &format!(
                    "/repos/{full_name}/collaborators/{}/permission",
                    urlencode(login)
                ),
                token,
            ))
            .await?;
        Ok((answer.permission, answer.user.id))
    }

    /// The binder's access to one repository, read with `token`, an installation
    /// token that covers it, and `full_name`, GitHub's own name for it. GitHub
    /// answers a non-collaborator with 200 and `none`. When the stored login no
    /// longer names the account (404, or another id), the account's current login
    /// is asked once more; the account is gone only if GitHub has no user by its id.
    async fn binder_access(&self, token: &str, full_name: &str, account: &GitHubAccount) -> Access {
        let decide = |answer: Result<(String, u64)>| match answer {
            Ok((permission, id)) if id == account.github_user_id => {
                Some(Access::Answered(permission))
            }
            Ok(_) | Err(Error::NotFound) => None,
            Err(_) => Some(Access::Unknown),
        };
        if let Some(access) = decide(self.permission(token, full_name, &account.login).await) {
            return access;
        }
        let current: Result<User> = self
            .send(self.request(
                reqwest::Method::GET,
                &format!("/user/{}", account.github_user_id),
                token,
            ))
            .await;
        let login = match current {
            Ok(user) if user.id == account.github_user_id => user.login,
            Ok(_) | Err(Error::NotFound) => return Access::Denied,
            Err(_) => return Access::Unknown,
        };
        decide(self.permission(token, full_name, &login).await).unwrap_or(Access::Denied)
    }

    /// Each binding's outcome and raw GitHub permission level, checked with `minted`
    /// against GitHub's own name for its repository id. An id the token does not cover,
    /// having left the installation, is not covered. Any unanswered check revokes the
    /// token and answers nothing.
    async fn outcomes(
        &self,
        minted: &Minted,
        bound: &[Bound<'_>],
    ) -> Result<(Vec<Outcome>, Vec<Option<String>>)> {
        let covered = match self.covered(minted).await {
            Ok(covered) => covered,
            Err(error) => {
                self.revoke(&minted.token).await;
                return Err(error);
            }
        };
        let mut outcomes = Vec::with_capacity(bound.len());
        let mut levels = Vec::with_capacity(bound.len());
        for binding in bound {
            let Some(repository) = covered
                .iter()
                .find(|repository| repository.id == binding.repository_id)
            else {
                outcomes.push(Outcome::NotCovered);
                levels.push(None);
                continue;
            };
            let access = if valid_full_name(&repository.full_name) {
                self.binder_access(&minted.token, &repository.full_name, binding.account)
                    .await
            } else {
                Access::Denied
            };
            match access {
                Access::Answered(level) => {
                    outcomes.push(if grants_write(&level) {
                        Outcome::Write
                    } else {
                        Outcome::Denied
                    });
                    levels.push(Some(level));
                }
                Access::Denied => {
                    outcomes.push(Outcome::Denied);
                    levels.push(None);
                }
                Access::Unknown => {
                    self.revoke(&minted.token).await;
                    return Err(Error::Unavailable);
                }
            }
        }
        Ok((outcomes, levels))
    }

    /// The bound repository ids, sorted. A repository has one binder.
    fn requested(bound: &[Bound<'_>]) -> Result<Vec<u64>> {
        let mut repositories: Vec<u64> = bound.iter().map(|b| b.repository_id).collect();
        repositories.sort_unstable();
        repositories.dedup();
        if repositories.len() != bound.len() {
            return Err(Error::Invalid("a repository is named twice"));
        }
        Ok(repositories)
    }

    /// Mint one token for every bound repository, re-check every binding with it,
    /// and hand out a token for exactly the repositories whose binder kept write.
    /// When none of them is still in the installation, every binding is not
    /// covered and nothing is minted. Any unanswered check gives out nothing.
    async fn mint_checked(
        &self,
        installation: u64,
        bound: &[Bound<'_>],
        permissions: Option<&Permissions>,
    ) -> Result<wire::Decided> {
        let repositories = Self::requested(bound)?;
        let Some((minted, named)) = (if repositories.is_empty() {
            None
        } else {
            self.mint_named(installation, &repositories, permissions)
                .await?
        }) else {
            return Ok(wire::Decided {
                outcomes: vec![Outcome::NotCovered; bound.len()],
                token: None,
                levels: vec![None; bound.len()],
            });
        };
        let (outcomes, levels) = self.outcomes(&minted, bound).await?;
        let mut live: Vec<u64> = bound
            .iter()
            .zip(&outcomes)
            .filter(|(_, outcome)| **outcome == Outcome::Write)
            .map(|(binding, _)| binding.repository_id)
            .collect();
        live.sort_unstable();
        let token = if live == named {
            Some(minted)
        } else {
            self.revoke(&minted.token).await;
            if live.is_empty() {
                None
            } else {
                Some(self.mint(installation, Some(&live), permissions).await?)
            }
        };
        Ok(wire::Decided {
            outcomes,
            token: token.map(|minted| InstallationToken {
                token: minted.token,
                expires_at: minted.expires_at,
                repositories: minted.repositories.unwrap_or_default(),
            }),
            levels,
        })
    }

    /// Each binding's outcome and raw permission level, from one metadata-only token
    /// that never leaves here; every binding is not covered when none is still in the
    /// installation.
    async fn check_binders(
        &self,
        installation: u64,
        bound: &[Bound<'_>],
    ) -> Result<(Vec<Outcome>, Vec<Option<String>>)> {
        let repositories = Self::requested(bound)?;
        let metadata = metadata();
        let Some((minted, _)) = (if repositories.is_empty() {
            None
        } else {
            self.mint_named(installation, &repositories, Some(&metadata))
                .await?
        }) else {
            return Ok((
                vec![Outcome::NotCovered; bound.len()],
                vec![None; bound.len()],
            ));
        };
        let (outcomes, levels) = self.outcomes(&minted, bound).await?;
        self.revoke(&minted.token).await;
        Ok((outcomes, levels))
    }

    /// Decide what `binders` ask of `installation`, standing only on members in
    /// `links`, the accounts the key holder saw linked itself. A member not in
    /// `links` is `NotLinked` and never asked about, whatever GitHub would say.
    /// A linked binder is `Write`, `Denied`, or `NotCovered` when its repository
    /// has left the installation.
    pub async fn decide(
        &self,
        installation: u64,
        binders: &[wire::Standing],
        links: &BTreeMap<Uuid, GitHubAccount>,
        ask: Ask<'_>,
    ) -> Result<wire::Decided> {
        let linked: Vec<(usize, Bound)> = binders
            .iter()
            .enumerate()
            .filter_map(|(index, standing)| {
                Some((
                    index,
                    Bound {
                        repository_id: standing.repository_id,
                        account: links.get(&standing.member)?,
                    },
                ))
            })
            .collect();
        let (indices, bound): (Vec<usize>, Vec<Bound>) = linked.into_iter().unzip();
        let decided = match ask {
            Ask::Mint(permissions) => self.mint_checked(installation, &bound, permissions).await?,
            Ask::Check => {
                let (outcomes, levels) = self.check_binders(installation, &bound).await?;
                wire::Decided {
                    outcomes,
                    token: None,
                    levels,
                }
            }
        };
        let mut outcomes = vec![Outcome::NotLinked; binders.len()];
        let mut levels = vec![None; binders.len()];
        for (index, (outcome, level)) in indices
            .into_iter()
            .zip(decided.outcomes.into_iter().zip(decided.levels))
        {
            outcomes[index] = outcome;
            levels[index] = level;
        }
        Ok(wire::Decided {
            outcomes,
            token: decided.token,
            levels,
        })
    }
}

fn metadata() -> Permissions {
    [("metadata".to_owned(), "read".to_owned())].into()
}
