//! The installation's GitHub App: its configuration and the GitHub API calls
//! Studio makes with installation tokens its authority minted (in-process in
//! key mode, by sandbox access when Studio learned the App from it). Tokens are
//! returned to callers and never logged.
use super::access::Client;
use super::authority::{Authority, Grant};
use crate::error::{AppError, AppResult};
use crate::sandbox_access::SandboxAccess;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant},
};
use system_github_authority as authority;

pub use authority::{
    Account, GitHubAccount, Installation, InstallationToken, Permissions, Repository,
};

#[path = "source.rs"]
mod source;
pub use source::MergedCommit;
#[path = "pull_request.rs"]
mod pull_request;
pub use pull_request::PullRequest;
#[path = "reviews.rs"]
mod reviews;
#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;

/// Error returned when downloading a GitHub commit tarball.
#[derive(Debug)]
pub(crate) enum TarballError {
    /// The archive exceeded the caller's byte limit (via `Content-Length` or streamed bytes).
    TooLarge { max_bytes: usize },
    /// Any other authentication, HTTP status, or transport error.
    Other(AppError),
}

/// Branches of a GitHub repository, with `default_branch` sorted first.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RepositoryBranches {
    pub branches: Vec<String>,
    pub default_branch: String,
    pub empty: bool,
}

fn sort_branches(branches: &mut Vec<String>, default_branch: &str) {
    branches.sort();
    branches.dedup();
    if let Some(pos) = branches.iter().position(|b| b == default_branch) {
        let default = branches.remove(pos);
        branches.insert(0, default);
    }
}

/// Who GitHub sees calling, for this Studio's own calls and its key's.
const USER_AGENT: &str = "hamster-system-studio";

/// Operator configuration. Every value comes from the App GitHub created.
#[derive(Clone)]
pub struct GitHubApp {
    pub slug: String,
    pub client_id: String,
    /// What sandbox access answered when this App was learned from it; none
    /// in key mode.
    pub(crate) answered: Option<Box<authority::wire::AppIdentity>>,
    pub(crate) authority: Authority,
    api: String,
    web: String,
    /// How GitHub's redirect returns to this Studio, or why it never can. A
    /// shared callback (`STUDIO_GITHUB_CALLBACK_URL` in key mode, or the one
    /// sandbox access names with its App) forwards it to the Studio its `state`
    /// names.
    route: Result<Route, String>,
    http: reqwest::Client,
}

/// Where this Studio's App comes from, as its settings say. Nothing is guessed:
/// all of its own settings are key mode, and only with none of them does it
/// learn the App sandbox access holds.
pub(crate) enum Source {
    /// All of its own settings: this Studio holds the App's key.
    Key(GitHubApp),
    /// None of its own settings, and sandbox access configured.
    Access {
        access: SandboxAccess,
        api: String,
        web: String,
    },
    /// Neither: this installation has no GitHub App.
    None,
}

/// This Studio's GitHub App as start-up set it up: the App itself in key mode,
/// or how to learn it from sandbox access, which is asked at the first use and
/// kept once it answers with an App. [`GitHub::current`] learns it again.
pub(crate) struct GitHub {
    app: RwLock<Option<Arc<GitHubApp>>>,
    lookup: Option<Lookup>,
    origin: String,
    /// Shared secret for verifying GitHub `X-Hub-Signature-256` webhook deliveries.
    /// Never logged or returned.
    webhook_secret: Option<String>,
    /// The last lookup. Only one runs at a time: callers during one wait for
    /// it and share its answer.
    last: tokio::sync::Mutex<Last>,
}

/// The last lookup of the App sandbox access holds.
#[derive(Default)]
struct Last {
    /// When it started. A caller that arrived before then takes its answer.
    started: Option<Instant>,
    /// That it found no App or failed, and when. Callers of [`GitHub::app`]
    /// within [`MISS_KEPT`] of it get its answer without asking again;
    /// [`GitHub::current`] asks again unless it went unanswered.
    miss: Option<(Instant, Miss)>,
}

/// How long a lookup that found no App, or failed, answers for later callers
/// of [`GitHub::app`], and how long [`GitHub::current`] leaves a sandbox
/// access that did not answer alone. Shorter than the token rotation loop's
/// minute, so each of its passes asks again and an App added to sandbox
/// access is learned within about a minute.
const MISS_KEPT: Duration = Duration::from_secs(30);

/// How long one lookup may take, connecting included, before GitHub is
/// unavailable: sandbox access answers it from memory.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the last lookup learned no App.
#[derive(Clone, Copy)]
enum Miss {
    NoApp,
    Unavailable,
}

/// How a Studio with none of its own settings learns its App.
struct Lookup {
    client: Client,
    api: String,
    web: String,
}

/// Default GitHub web host when no GitHub App is configured.
pub(crate) const DEFAULT_WEB: &str = authority::DEFAULT_WEB;

/// Set once by [`super::start`]; the same pattern as `knowledge_files::Storage`.
static GITHUB: OnceLock<GitHub> = OnceLock::new();

#[cfg(test)]
static TEST_APP: RwLock<Option<Arc<GitHubApp>>> = RwLock::new(None);

/// Installs a fixture [`GitHubApp`] for [`GitHubApp::configured`] in tests until the guard drops.
#[cfg(test)]
pub(crate) struct TestAppGuard {
    previous: Option<Arc<GitHubApp>>,
}

#[cfg(test)]
impl Drop for TestAppGuard {
    fn drop(&mut self) {
        *TEST_APP
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.previous.take();
    }
}

#[cfg(test)]
pub(crate) fn install_test_app(app: Arc<GitHubApp>) -> TestAppGuard {
    let mut slot = TEST_APP
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = slot.replace(app);
    TestAppGuard { previous }
}

#[cfg(test)]
static TEST_WEBHOOK_SECRET: RwLock<Option<Option<String>>> = RwLock::new(None);

/// Installs a fixture webhook secret (or explicit `None` for unconfigured) until dropped.
#[cfg(test)]
pub(crate) struct TestWebhookSecretGuard {
    previous: Option<Option<String>>,
}

#[cfg(test)]
impl Drop for TestWebhookSecretGuard {
    fn drop(&mut self) {
        *TEST_WEBHOOK_SECRET
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.previous.take();
    }
}

#[cfg(test)]
pub(crate) fn install_test_webhook_secret(secret: Option<String>) -> TestWebhookSecretGuard {
    let mut slot = TEST_WEBHOOK_SECRET
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let previous = slot.replace(secret);
    TestWebhookSecretGuard { previous }
}

impl GitHub {
    /// The App from `source`, for this Studio at `origin`.
    pub(crate) fn new(source: Source, origin: &str) -> Self {
        let (app, lookup) = match source {
            Source::Key(app) => (Some(Arc::new(app)), None),
            Source::Access { access, api, web } => (
                None,
                Some(Lookup {
                    client: Client::new(access),
                    api,
                    web,
                }),
            ),
            Source::None => (None, None),
        };
        Self {
            app: RwLock::new(app),
            lookup,
            origin: origin.trim_end_matches('/').to_owned(),
            webhook_secret: None,
            last: tokio::sync::Mutex::default(),
        }
    }

    /// Attach the configured GitHub webhook secret, if any.
    pub(crate) fn with_webhook_secret(mut self, secret: Option<String>) -> Self {
        self.webhook_secret = secret.filter(|s| !s.is_empty());
        self
    }

    /// Read `STUDIO_GITHUB_WEBHOOK_SECRET_FILE` or `STUDIO_GITHUB_WEBHOOK_SECRET`.
    pub(crate) fn webhook_secret_from_env() -> anyhow::Result<Option<String>> {
        Self::webhook_secret_from(var)
    }

    fn webhook_secret_from(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> anyhow::Result<Option<String>> {
        let get = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        if let Some(path) = get("STUDIO_GITHUB_WEBHOOK_SECRET_FILE") {
            let value = std::fs::read_to_string(&path).map_err(|_| {
                anyhow::anyhow!("STUDIO_GITHUB_WEBHOOK_SECRET_FILE is not readable")
            })?;
            let trimmed = value.trim().to_owned();
            return Ok((!trimmed.is_empty()).then_some(trimmed));
        }
        Ok(get("STUDIO_GITHUB_WEBHOOK_SECRET"))
    }

    /// The configured GitHub webhook secret for this process, if any.
    pub(crate) fn configured_webhook_secret() -> Option<String> {
        #[cfg(test)]
        if let Some(secret) = TEST_WEBHOOK_SECRET
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return secret.filter(|s| !s.is_empty());
        }
        GITHUB
            .get()
            .and_then(|github| github.webhook_secret.clone())
            .filter(|s| !s.is_empty())
    }

    /// Set up once for the process; an error when it already was.
    pub(super) fn install(self) -> anyhow::Result<()> {
        GITHUB
            .set(self)
            .map_err(|_| anyhow::anyhow!("GitHub was already set up"))
    }

    /// This process's GitHub, as [`super::start`] set it up.
    pub(crate) fn get() -> AppResult<&'static Self> {
        GITHUB.get().ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "GitHub was never set up: studio::github::start did not run"
            ))
        })
    }

    /// Sandbox access, when this Studio learns its App there.
    pub(crate) fn access(&self) -> Option<&Client> {
        self.lookup.as_ref().map(|lookup| &lookup.client)
    }

    /// This Studio's address.
    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    /// The GitHub web host an App this Studio learns lives on.
    pub(crate) fn web(&self) -> Option<&str> {
        self.lookup.as_ref().map(|lookup| lookup.web.as_str())
    }

    pub(super) fn held(&self) -> Option<Arc<GitHubApp>> {
        self.app
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The App: built at start-up in key mode, or learned from sandbox access
    /// once it answers with one, then kept until it is learned again. Not
    /// configured while there is no App; unavailable while sandbox access can't
    /// answer.
    pub(crate) async fn app(&self) -> AppResult<Arc<GitHubApp>> {
        if let Some(app) = self.held() {
            return Ok(app);
        }
        let Some(lookup) = &self.lookup else {
            return Err(no_app());
        };
        let mut last = self.last.lock().await;
        if let Some(app) = self.held() {
            return Ok(app);
        }
        if let Some((at, kind)) = last.miss
            && at.elapsed() < MISS_KEPT
        {
            return Err(match kind {
                Miss::NoApp => no_app(),
                Miss::Unavailable => unavailable(),
            });
        }
        self.learn(lookup, &mut last).await
    }

    /// The App sandbox access holds now, learned again. Whatever shows the App
    /// or hands its slug, client ID or callback to a person or a browser uses
    /// this, so a change of App made through any Studio replica is never shown
    /// or handed out stale. Callers that wait on one lookup share its answer.
    /// While sandbox access cannot answer, and for [`MISS_KEPT`] after, it is
    /// the App already known. Tokens use that App ([`Self::app`]) and need
    /// nothing more: sandbox access mints them with the App it holds. In key
    /// mode, the App.
    pub(crate) async fn current(&self) -> AppResult<Arc<GitHubApp>> {
        let Some(lookup) = &self.lookup else {
            return self.app().await;
        };
        let arrived = Instant::now();
        let mut last = self.last.lock().await;
        let shared = last.started.is_some_and(|started| started >= arrived);
        let unanswered =
            matches!(last.miss, Some((at, Miss::Unavailable)) if at.elapsed() < MISS_KEPT);
        if !shared && !unanswered {
            match self.learn(lookup, &mut last).await {
                Err(AppError::Unavailable(_)) => {}
                learned => return learned,
            }
        }
        self.held().ok_or_else(|| match last.miss {
            Some((_, Miss::NoApp)) => no_app(),
            _ => unavailable(),
        })
    }

    /// The App sandbox access holds now, by its own answer and nothing else:
    /// no App already known stands in for it. A change of App is decided on
    /// this. In key mode, the App.
    pub(crate) async fn ask(&self) -> AppResult<Arc<GitHubApp>> {
        let Some(lookup) = &self.lookup else {
            return self.app().await;
        };
        let mut last = self.last.lock().await;
        self.learn(lookup, &mut last).await
    }

    /// The App sandbox access answered a change of App with, which it holds
    /// from then on. Kept as a lookup's answer is, with no second ask that
    /// could fail after the change was made.
    pub(crate) async fn adopt(
        &self,
        answered: authority::wire::AppIdentity,
    ) -> AppResult<Arc<GitHubApp>> {
        let Some(lookup) = &self.lookup else {
            return self.app().await;
        };
        let mut last = self.last.lock().await;
        last.started = Some(Instant::now());
        self.keep(lookup, &mut last, Ok(answered))
    }

    /// One lookup.
    async fn learn(&self, lookup: &Lookup, last: &mut Last) -> AppResult<Arc<GitHubApp>> {
        last.started = Some(Instant::now());
        let answer = lookup.identity().await;
        self.keep(lookup, last, answer)
    }

    /// Keep what sandbox access answered. The App already known is kept when
    /// it answers with the same one: nothing is built or logged again.
    fn keep(
        &self,
        lookup: &Lookup,
        last: &mut Last,
        answer: AppResult<authority::wire::AppIdentity>,
    ) -> AppResult<Arc<GitHubApp>> {
        let learned = match answer {
            Ok(answered) => match self.held() {
                Some(app) if app.answered.as_deref() == Some(&answered) => Ok(app),
                _ => lookup.build(answered, &self.origin).map(Arc::new),
            },
            Err(error) => Err(error),
        };
        let mut held = self
            .app
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match learned {
            Ok(app) => {
                *held = Some(app.clone());
                last.miss = None;
                Ok(app)
            }
            Err(error) => {
                let kind = match error {
                    AppError::NotConfigured(_) => {
                        *held = None;
                        Miss::NoApp
                    }
                    _ => Miss::Unavailable,
                };
                last.miss = Some((Instant::now(), kind));
                Err(error)
            }
        }
    }
}

impl Lookup {
    /// One ask of sandbox access for the App it holds.
    async fn identity(&self) -> AppResult<authority::wire::AppIdentity> {
        let Ok(answer) = tokio::time::timeout(LOOKUP_TIMEOUT, self.client.identity()).await else {
            tracing::warn!("sandbox access did not say which GitHub App it holds in time");
            return Err(unavailable());
        };
        match answer {
            Ok(held) => Ok(held),
            Err(error @ (AppError::NotConfigured(_) | AppError::Unavailable(_))) => Err(error),
            // An answer outside the contract, already logged where it was met.
            Err(AppError::Internal(_)) => Err(unavailable()),
            // A refusal that has no meaning for this lookup.
            Err(error) => {
                tracing::error!(%error, "sandbox access refused the GitHub App lookup");
                Err(unavailable())
            }
        }
    }

    /// The App sandbox access answered it holds, for this Studio at `origin`.
    fn build(&self, held: authority::wire::AppIdentity, origin: &str) -> AppResult<GitHubApp> {
        let app = GitHubApp::from_access(held, self.client.clone(), &self.api, &self.web, origin)
            .map_err(|error| {
            tracing::error!(%error, "sandbox access holds a GitHub App this Studio cannot use");
            unavailable()
        })?;
        tracing::info!(slug = %app.slug, "learned the GitHub App sandbox access holds");
        Ok(app)
    }
}

fn var(name: &str) -> Option<String> {
    studio_core::env::var(name).ok()
}

impl GitHubApp {
    /// Where the App comes from, for this Studio at `origin`; an error when its
    /// own settings are only partly set.
    pub(crate) fn source(origin: &str) -> anyhow::Result<Source> {
        Self::source_from(var, SandboxAccess::from_env, origin)
    }

    /// [`GitHubApp::source`] over any source of settings.
    fn source_from(
        lookup: impl Fn(&str) -> Option<String>,
        sandbox_access: impl FnOnce() -> Option<SandboxAccess>,
        origin: &str,
    ) -> anyhow::Result<Source> {
        let var = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        // A secret given inline (`NAME`) or as a private file (`NAME_FILE`).
        let secret = |name: &str| -> anyhow::Result<Option<String>> {
            if let Some(path) = var(&format!("{name}_FILE")) {
                let value = std::fs::read_to_string(&path)
                    .map_err(|_| anyhow::anyhow!("{name}_FILE is not readable"))?;
                return Ok(Some(value.trim().to_owned()));
            }
            Ok(var(name))
        };
        let api = var("STUDIO_GITHUB_API_URL")
            .unwrap_or_else(|| authority::DEFAULT_API.into())
            .trim_end_matches('/')
            .to_owned();
        let web = var("STUDIO_GITHUB_WEB_URL")
            .unwrap_or_else(|| authority::DEFAULT_WEB.into())
            .trim_end_matches('/')
            .to_owned();
        let (app_id, slug, client_id, client_secret, private_key) = match (
            var("STUDIO_GITHUB_APP_ID"),
            var("STUDIO_GITHUB_APP_SLUG"),
            var("STUDIO_GITHUB_CLIENT_ID"),
            secret("STUDIO_GITHUB_CLIENT_SECRET")?,
            secret("STUDIO_GITHUB_PRIVATE_KEY")?,
        ) {
            (None, None, None, None, None) => {
                return Ok(match sandbox_access() {
                    Some(access) => Source::Access { access, api, web },
                    None => Source::None,
                });
            }
            (Some(app_id), Some(slug), Some(client_id), Some(client_secret), Some(private_key)) => {
                (app_id, slug, client_id, client_secret, private_key)
            }
            _ => anyhow::bail!(
                "STUDIO_GITHUB_APP_ID, STUDIO_GITHUB_APP_SLUG, STUDIO_GITHUB_CLIENT_ID, STUDIO_GITHUB_CLIENT_SECRET and STUDIO_GITHUB_PRIVATE_KEY(_FILE) must be set together"
            ),
        };
        anyhow::ensure!(
            authority::valid_slug(&slug),
            "STUDIO_GITHUB_APP_SLUG must be the App's URL name"
        );
        let app_id = app_id
            .parse()
            .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_APP_ID must be a number"))?;
        let callback = callback_url(var(KEY_CALLBACK), KEY_CALLBACK)?;
        let authority = Authority::Key(Arc::new(
            authority::App::new(authority::Config {
                app_id,
                client_id: client_id.clone(),
                slug: slug.clone(),
                callback_url: callback.clone(),
                client_secret,
                private_key_pem: private_key,
                api: api.clone(),
                web: web.clone(),
                user_agent: USER_AGENT.into(),
            })
            .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_PRIVATE_KEY is not an RSA PEM key"))?,
        ));
        Ok(Source::Key(Self::new(
            slug,
            client_id,
            authority,
            api,
            web,
            route(callback.as_deref(), KEY_CALLBACK, origin),
        )?))
    }

    /// The App sandbox access answered it holds, reached through it.
    fn from_access(
        held: authority::wire::AppIdentity,
        client: Client,
        api: &str,
        web: &str,
        origin: &str,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            authority::valid_slug(&held.slug),
            "the App's slug is not a URL name"
        );
        let callback = callback_url(held.callback_url.clone(), LEARNED_CALLBACK)?;
        Ok(Self {
            answered: Some(Box::new(held.clone())),
            ..Self::new(
                held.slug,
                held.client_id,
                Authority::Access(client),
                api.to_owned(),
                web.to_owned(),
                route(callback.as_deref(), LEARNED_CALLBACK, origin),
            )?
        })
    }

    /// A shared callback that can never return here is logged once, as the App
    /// is built; settings and readiness show it from then on.
    fn new(
        slug: String,
        client_id: String,
        authority: Authority,
        api: String,
        web: String,
        route: Result<Route, String>,
    ) -> anyhow::Result<Self> {
        if let Err(problem) = &route {
            tracing::error!("{problem}");
        }
        Ok(Self {
            slug,
            client_id,
            answered: None,
            authority,
            api,
            web,
            route,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent(USER_AGENT)
                .build()?,
        })
    }

    /// An App against a fake GitHub at `api`, holding its own key.
    #[cfg(test)]
    pub(crate) fn fixture(api: &str) -> Self {
        Self::with_authority(
            api,
            Authority::Key(Arc::new(authority::App::fixture(1, api))),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_authority(api: &str, authority: Authority) -> Self {
        Self {
            slug: "fixture".into(),
            client_id: authority::fake::CLIENT_ID.into(),
            answered: None,
            authority,
            api: api.trim_end_matches('/').to_owned(),
            web: authority::DEFAULT_WEB.into(),
            route: route(None, KEY_CALLBACK, "http://localhost"),
            http: reqwest::Client::new(),
        }
    }

    /// Whether sandbox access holds this App as the tenant's own; none in key
    /// mode, or from a sandbox access that cannot hold a tenant's own App.
    pub(crate) fn own(&self) -> Option<bool> {
        self.answered.as_ref().and_then(|answered| answered.own)
    }

    /// The App this Studio was set up with ([`GitHub::app`]).
    pub async fn configured() -> AppResult<Arc<Self>> {
        #[cfg(test)]
        if let Some(app) = TEST_APP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Ok(app);
        }
        GitHub::get()?.app().await
    }

    /// The configured GitHub web host (e.g. `https://github.com`).
    pub(crate) fn web(&self) -> &str {
        &self.web
    }

    /// The configured GitHub API host (e.g. `https://api.github.com`).
    pub(crate) fn api(&self) -> &str {
        &self.api
    }

    /// Open a pull request on GitHub as the member via sandbox access (`POST /v1/github/pulls`).
    pub(crate) async fn open_pull_request(
        &self,
        request: &authority::wire::OpenPullRequest,
    ) -> AppResult<super::access::OpenPullOutcome> {
        self.authority.open_pull_request(request).await
    }

    /// Scope key isolating cache entries per GitHub API endpoint and App slug.
    pub(crate) fn cache_scope(&self) -> (String, String) {
        (self.api.clone(), self.slug.clone())
    }

    /// The App this Studio was set up with, learned again ([`GitHub::current`]).
    pub async fn current() -> AppResult<Arc<Self>> {
        #[cfg(test)]
        if let Some(app) = TEST_APP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Ok(app);
        }
        GitHub::get()?.current().await
    }

    /// Where an organization manager installs the App on GitHub. Without a flow
    /// state, installing does not return to a particular Studio; connecting then
    /// happens through `authorize_url`.
    pub fn install_url(&self) -> String {
        format!("{}/apps/{}/installations/new", self.web, self.slug)
    }

    /// GitHub's install page with a flow `state` attached, so an App configured
    /// to request user authorization on install returns to this Studio in one
    /// round trip.
    pub fn install_connect_url(&self, state: &str) -> String {
        format!("{}?state={}", self.install_url(), urlencode(state))
    }

    /// GitHub's new-repository page with `owner` chosen and the repository private.
    /// GitHub creates it empty; choosing it in Supabuild adds its first commit.
    pub fn new_repository_url(&self, owner: &str) -> String {
        format!(
            "{}/new?owner={}&visibility=private",
            self.web,
            urlencode(owner)
        )
    }

    pub fn authorize_url(&self, state: &str, redirect: &str) -> String {
        format!(
            "{}/login/oauth/authorize?client_id={}&state={}&redirect_uri={}",
            self.web,
            urlencode(&self.client_id),
            urlencode(state),
            urlencode(redirect)
        )
    }

    /// The `redirect_uri` for both authorization and the code exchange: the
    /// shared callback when configured, else this Studio's own.
    pub fn redirect_uri(&self) -> AppResult<&str> {
        self.route().map(|route| route.redirect.as_str())
    }

    /// A flow's `state`. With a shared callback it starts with this Studio's
    /// host label, which is how the callback finds its way back here; a Studio
    /// that is not `<label>.<callback host>` cannot be reached that way.
    pub fn flow_state(&self, random: &str) -> AppResult<String> {
        Ok(match &self.route()?.label {
            Some(label) => format!("{label}.{random}"),
            None => random.to_owned(),
        })
    }

    /// Why the shared callback can never bring a member back to this Studio, in
    /// words an operator can act on, or none.
    pub fn callback_problem(&self) -> Option<&str> {
        self.route.as_ref().err().map(String::as_str)
    }

    fn route(&self) -> AppResult<&Route> {
        self.route
            .as_ref()
            .map_err(|problem| AppError::NotConfigured(problem.clone()))
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> AppResult<Value> {
        let response = request
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(error = %error.without_url(), "GitHub request failed");
                unavailable()
            })?;
        let status = response.status();
        if let Err(error) = authority::classify(status, response.headers()) {
            if !matches!(error, authority::Error::NotFound) {
                tracing::warn!(%status, "GitHub rejected a request");
            }
            return Err(super::access::from_refusal(authority::wire::Refusal::of(
                &error,
            )));
        }
        response.json().await.map_err(|_| unavailable())
    }

    /// A one-hour token for a one-repository `grant`, standing on its binder, with
    /// the given permissions or, without them, all the installation granted. A
    /// binder who cannot push gets no token (`Forbidden`); one not linked where
    /// the key is held must reconnect first. A read never unbinds anything.
    pub(crate) async fn token_for(
        &self,
        grant: &Grant,
        permissions: Option<&Permissions>,
    ) -> AppResult<InstallationToken> {
        let decided = self.authority.mint(grant, permissions).await?;
        match decided.token {
            Some(token) => Ok(token),
            None if decided
                .outcomes
                .iter()
                .all(|o| *o == authority::Outcome::NotLinked) =>
            {
                Err(AppError::BinderWaiting(crate::error::BinderWait::MustLink))
            }
            None => Err(AppError::Forbidden),
        }
    }

    /// Mint read-only repository access for the release source reader.
    pub(crate) async fn source_token(&self, grant: &Grant) -> AppResult<InstallationToken> {
        let permissions = permissions(&[("contents", "read"), ("pull_requests", "read")]);
        self.token_for(grant, Some(&permissions)).await
    }

    /// Read-only contents access to a grant's repositories.
    pub(crate) async fn contents_token(&self, grant: &Grant) -> AppResult<InstallationToken> {
        self.token_for(grant, Some(&permissions(&[("contents", "read")])))
            .await
    }

    /// The commit a branch points at, read with a token narrowed to that repository.
    pub(crate) async fn branch_head(
        &self,
        grant: &Grant,
        full_name: &str,
        branch: &str,
    ) -> AppResult<String> {
        let token = self.token_for(grant, None).await?;
        let value = self
            .send(
                self.http
                    .get(format!(
                        "{}/repos/{full_name}/commits/{}",
                        self.api,
                        urlencode(branch)
                    ))
                    .bearer_auth(&token.token),
            )
            .await?;
        value["sha"]
            .as_str()
            .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_owned)
            .ok_or_else(unavailable)
    }

    /// Subjects of the recent commits on one branch. Messages are untrusted.
    pub(crate) async fn commit_subjects(
        &self,
        grant: &Grant,
        full_name: &str,
        branch: &str,
    ) -> AppResult<HashMap<String, (String, String)>> {
        let valid = authority::valid_full_name(full_name)
            && !branch.is_empty()
            && branch.len() <= 128
            && branch
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
            && !branch.contains("..");
        if !valid {
            return Err(AppError::Invalid(
                "Studio cannot use this branch name. Enter a different branch.".into(),
            ));
        }
        let token = self.contents_token(grant).await?;
        let value = self
            .send(
                self.http
                    .get(format!(
                        "{}/repos/{full_name}/commits?sha={}&per_page=80",
                        self.api,
                        urlencode(branch)
                    ))
                    .bearer_auth(&token.token),
            )
            .await?;
        let mut subjects = HashMap::new();
        for commit in value.as_array().into_iter().flatten() {
            let Some(sha) = commit["sha"]
                .as_str()
                .filter(|sha| sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()))
            else {
                continue;
            };
            let Some(message) = commit["commit"]["message"].as_str() else {
                continue;
            };
            subjects.insert(sha.to_owned(), (message.to_owned(), commit_author(commit)));
        }
        Ok(subjects)
    }

    /// Message and changed paths for one commit. Both are untrusted.
    pub(crate) async fn commit_change(
        &self,
        grant: &Grant,
        full_name: &str,
        sha: &str,
    ) -> AppResult<(String, Vec<String>, String)> {
        if !authority::valid_full_name(full_name)
            || sha.len() != 40
            || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(AppError::Invalid(
                "Studio cannot find this GitHub commit. Refresh the change.".into(),
            ));
        }
        let token = self.contents_token(grant).await?;
        let value = self
            .send(
                self.http
                    .get(format!("{}/repos/{full_name}/commits/{sha}", self.api))
                    .bearer_auth(&token.token),
            )
            .await?;
        let files = value["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file["filename"].as_str().map(str::to_owned))
            .take(300)
            .collect();
        Ok((
            value["commit"]["message"].as_str().unwrap_or("").to_owned(),
            files,
            commit_author(&value),
        ))
    }

    /// One commit's gzipped tarball, bounded so a huge repository cannot exhaust
    /// memory. Callers treat its content as untrusted data.
    pub(crate) async fn tarball(
        &self,
        grant: &Grant,
        full_name: &str,
        commit: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, TarballError> {
        let token = self
            .token_for(grant, None)
            .await
            .map_err(TarballError::Other)?;
        let mut response = self
            .http
            .get(format!("{}/repos/{full_name}/tarball/{commit}", self.api))
            .bearer_auth(&token.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|_| TarballError::Other(unavailable()))?;
        let status = response.status();
        if let Err(error) = authority::classify(status, response.headers()) {
            if !matches!(error, authority::Error::NotFound) {
                tracing::warn!(%status, "GitHub archive request failed");
            }
            return Err(TarballError::Other(super::access::from_refusal(
                authority::wire::Refusal::of(&error),
            )));
        }
        if response
            .content_length()
            .is_some_and(|n| n > max_bytes as u64)
        {
            return Err(TarballError::TooLarge { max_bytes });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| TarballError::Other(unavailable()))?
        {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(TarballError::TooLarge { max_bytes });
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Branches of one repository (up to 100), sorted with `default_branch` first
    /// then alphabetical. An empty repository (0 branches, 404, or 409) returns
    /// an empty list with `empty: true`.
    pub(crate) async fn list_branches(
        &self,
        grant: &Grant,
        repository: &Repository,
    ) -> AppResult<RepositoryBranches> {
        if !authority::valid_full_name(&repository.full_name) {
            return Err(AppError::Invalid("Invalid GitHub repository name.".into()));
        }
        let token = self.contents_token(grant).await?;
        let response = self
            .http
            .get(format!(
                "{}/repos/{}/branches?per_page=100",
                self.api, repository.full_name
            ))
            .bearer_auth(&token.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|error| {
                tracing::warn!(error = %error.without_url(), "GitHub request failed");
                unavailable()
            })?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::CONFLICT {
            return Ok(RepositoryBranches {
                branches: Vec::new(),
                default_branch: repository.default_branch.clone(),
                empty: true,
            });
        }
        if let Err(error) = authority::classify(status, response.headers()) {
            tracing::warn!(%status, "GitHub rejected a branches request");
            return Err(super::access::from_refusal(authority::wire::Refusal::of(
                &error,
            )));
        }
        let value: Value = response.json().await.map_err(|_| unavailable())?;
        let mut branches: Vec<String> = value
            .as_array()
            .ok_or_else(unavailable)?
            .iter()
            .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        sort_branches(&mut branches, &repository.default_branch);
        let empty = branches.is_empty();
        Ok(RepositoryBranches {
            branches,
            default_branch: repository.default_branch.clone(),
            empty,
        })
    }

    /// Confirm a selected base branch using a token restricted to its repository.
    pub(crate) async fn branch_exists(
        &self,
        grant: &Grant,
        repository: &Repository,
        branch: &str,
    ) -> AppResult<bool> {
        let token = self.token_for(grant, None).await?;
        let value = self
            .send(
                self.http
                    .get(format!(
                        "{}/repos/{}/branches/{}",
                        self.api,
                        repository.full_name,
                        urlencode(branch)
                    ))
                    .bearer_auth(&token.token),
            )
            .await;
        match value {
            Ok(value) => Ok(value.get("name").and_then(Value::as_str) == Some(branch)),
            Err(AppError::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// A new, empty repository has no default branch, so a thread cannot check it out
    /// or open a pull request against it. Write a README to create that branch. A
    /// repository that has commits stays as it is. Returns whether it wrote the README.
    pub(crate) async fn ensure_first_commit(
        &self,
        grant: &Grant,
        repository: &Repository,
    ) -> AppResult<bool> {
        if self
            .branch_exists(grant, repository, &repository.default_branch)
            .await?
        {
            return Ok(false);
        }
        use base64::Engine as _;
        let name = repository
            .full_name
            .rsplit('/')
            .next()
            .unwrap_or(&repository.full_name);
        let token = self
            .token_for(grant, Some(&permissions(&[("contents", "write")])))
            .await?;
        let body = serde_json::json!({
            "message": "Initial commit",
            "content": base64::engine::general_purpose::STANDARD.encode(format!("# {name}\n")),
        });
        let written = self
            .send(
                self.http
                    .put(format!(
                        "{}/repos/{}/contents/README.md",
                        self.api, repository.full_name
                    ))
                    .bearer_auth(&token.token)
                    .json(&body),
            )
            .await;
        match written {
            Ok(_) => Ok(true),
            // Another save can write it first; the branch then exists.
            Err(error) => {
                if self
                    .branch_exists(grant, repository, &repository.default_branch)
                    .await?
                {
                    Ok(false)
                } else {
                    Err(error)
                }
            }
        }
    }
}

/// Installation permissions from (name, level) pairs.
pub fn permissions(pairs: &[(&str, &str)]) -> Permissions {
    pairs
        .iter()
        .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
        .collect()
}

/// GitHub login when the commit is tied to an account, otherwise the git author name.
fn commit_author(commit: &serde_json::Value) -> String {
    commit["author"]["login"]
        .as_str()
        .filter(|login| !login.is_empty())
        .or_else(|| commit["commit"]["author"]["name"].as_str())
        .unwrap_or("")
        .to_owned()
}

pub(crate) const UNAVAILABLE: &str = "GitHub is unavailable. Try again.";

/// Why a member cannot connect GitHub from this Studio, for settings and
/// readiness: a shared callback that cannot return here, or a sandbox access
/// that can't answer yet. None when connecting works or there is no App at all.
pub(crate) fn unusable(app: &AppResult<Arc<GitHubApp>>) -> Option<String> {
    match app {
        Ok(app) => app.callback_problem().map(str::to_owned),
        Err(AppError::NotConfigured(_)) => None,
        Err(_) => Some(UNAVAILABLE.into()),
    }
}

fn no_app() -> AppError {
    AppError::NotConfigured("This installation has no GitHub App configured.".into())
}

pub(crate) fn unavailable() -> AppError {
    AppError::Unavailable(UNAVAILABLE.into())
}

pub fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// Where a key-mode Studio's shared callback comes from.
const KEY_CALLBACK: &str = "STUDIO_GITHUB_CALLBACK_URL";
/// Where a learned App's shared callback comes from.
const LEARNED_CALLBACK: &str = "the callback_url in sandbox access's github_app";

/// A shared callback, checked by [`authority::check_shared_callback`]; errors
/// name `setting`, where the value came from.
fn callback_url(value: Option<String>, setting: &str) -> anyhow::Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    authority::check_shared_callback(&value).map_err(|why| anyhow::anyhow!("{setting} {why}"))?;
    Ok(Some(value))
}

/// How GitHub's redirect comes back to this Studio.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Route {
    /// The `redirect_uri`: the shared callback, or this Studio's own.
    redirect: String,
    /// With a shared callback, this Studio's host label, which starts each flow's
    /// `state`; the redirector accepts only `<label>.<64 lowercase hex>`.
    label: Option<String>,
}

/// How GitHub's redirect returns to this Studio at `public_origin`, or why the
/// shared callback never can: it redirects to `https://<label>.<callback host>`,
/// so this Studio must sit exactly there, and a port in its address is lost on
/// the way back.
fn route(callback: Option<&str>, setting: &str, public_origin: &str) -> Result<Route, String> {
    let public_origin = public_origin.trim_end_matches('/');
    let Some(callback) = callback else {
        return Ok(Route {
            redirect: format!("{public_origin}/api/v1/github/callback"),
            label: None,
        });
    };
    let host = |url: &str| {
        url::Url::parse(url)
            .ok()
            .and_then(|url| Some((url.host_str()?.to_ascii_lowercase(), url.port())))
    };
    let here = host(public_origin).and_then(|(host, port)| port.is_none().then_some(host));
    let domain = host(callback).map(|(domain, _)| domain);
    let label = here.zip(domain).and_then(|(host, domain)| {
        host.strip_suffix(&format!(".{domain}"))
            .filter(|label| !label.is_empty() && !label.contains('.'))
            .map(str::to_owned)
    });
    match label {
        Some(label) => Ok(Route {
            redirect: callback.to_owned(),
            label: Some(label),
        }),
        None => Err(format!(
            "GitHub cannot be connected: the shared GitHub callback ({callback}, from {setting}) can only return to a Studio at <label>.<its host> without a port, and this Studio is at {public_origin}. An operator fixes {setting} or this Studio's address, then restarts this Studio."
        )),
    }
}

#[cfg(test)]
mod callback_tests {
    use super::*;

    const SHARED: &str = "https://tryhamster.dev/api/v1/github/callback";

    #[test]
    fn without_a_shared_callback_studio_keeps_its_own_redirect_and_plain_state() {
        assert_eq!(
            route(None, KEY_CALLBACK, "https://acme.tryhamster.dev/"),
            Ok(Route {
                redirect: "https://acme.tryhamster.dev/api/v1/github/callback".into(),
                label: None,
            })
        );
    }

    #[test]
    fn a_shared_callback_is_the_redirect_and_the_state_names_this_studio() {
        assert_eq!(
            route(Some(SHARED), KEY_CALLBACK, "https://Acme.tryhamster.dev"),
            Ok(Route {
                redirect: SHARED.into(),
                label: Some("acme".into()),
            })
        );
    }

    #[test]
    fn a_studio_the_shared_callback_cannot_route_back_to_gets_no_state() {
        for origin in [
            "https://tryhamster.dev",
            "https://a.b.tryhamster.dev",
            "https://acme.example.dev",
            "https://acmetryhamster.dev",
            "http://localhost:8080",
            "not a url",
        ] {
            assert!(
                route(Some(SHARED), KEY_CALLBACK, origin).is_err(),
                "{origin}"
            );
        }
    }

    #[test]
    fn the_shared_callback_must_be_an_exact_https_url() {
        assert_eq!(callback_url(None, KEY_CALLBACK).unwrap(), None);
        assert_eq!(
            callback_url(Some(SHARED.into()), "STUDIO_GITHUB_CALLBACK_URL")
                .unwrap()
                .as_deref(),
            Some(SHARED)
        );
        assert!(
            callback_url(
                Some("http://127.0.0.1:8080/api/v1/github/callback".into()),
                "STUDIO_GITHUB_CALLBACK_URL"
            )
            .is_ok()
        );
        for invalid in [
            "tryhamster.dev/api/v1/github/callback",
            "http://tryhamster.dev/api/v1/github/callback",
            "https://tryhamster.dev/api/v1/github/other",
            "https://tryhamster.dev/api/v1/github/callback?next=x",
            "https://tryhamster.dev/api/v1/github/callback#x",
            "https://user@tryhamster.dev/api/v1/github/callback",
        ] {
            let error =
                callback_url(Some(invalid.into()), "STUDIO_GITHUB_CALLBACK_URL").unwrap_err();
            assert!(
                error
                    .to_string()
                    .starts_with("STUDIO_GITHUB_CALLBACK_URL must be"),
                "{invalid}: {error}"
            );
        }
    }

    /// oss-dashboard's shared-callback redirector (`cmd/dashboard/src/github_callback.rs`)
    /// forwards only a state of `<tenant label>.<64 lowercase hex>` and answers 404
    /// to anything else, after the member has already consented on GitHub.
    #[test]
    fn the_state_a_shared_callback_carries_is_label_dot_64_lowercase_hex() {
        let mut app = GitHubApp::fixture("http://127.0.0.1:9");
        app.route = route(Some(SHARED), KEY_CALLBACK, "https://acme.tryhamster.dev");
        let random = crate::github::flows::random_state().expect("random");
        let state = app.flow_state(&random).expect("tenant host");
        let connect_url = app.install_connect_url(&state);
        assert_eq!(connect_url, format!("{}?state={state}", app.install_url()));
        let (label, rest) = state.split_once('.').expect("label");
        assert_eq!(label, "acme");
        assert_eq!(rest.len(), 64, "{state}");
        assert!(
            rest.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{state}"
        );
        // A Studio the callback cannot return to starts no flow, and says why.
        app.route = route(Some(SHARED), KEY_CALLBACK, "https://acme.example.dev");
        assert!(matches!(
            app.flow_state(&random),
            Err(AppError::NotConfigured(_))
        ));
        assert!(app.callback_problem().is_some());
    }

    #[test]
    fn a_studio_the_shared_callback_cannot_return_to_is_named_at_startup() {
        assert!(route(None, KEY_CALLBACK, "http://localhost:8765").is_ok());
        assert!(route(Some(SHARED), KEY_CALLBACK, "https://acme.tryhamster.dev/").is_ok());
        for origin in [
            "https://acme.tryhamster.dev:8443",
            "https://acme.example.dev",
            "http://localhost:8765",
        ] {
            for setting in [KEY_CALLBACK, LEARNED_CALLBACK] {
                let problem = route(Some(SHARED), setting, origin).expect_err(origin);
                assert!(
                    problem.contains(SHARED)
                        && problem.contains(origin)
                        && problem.contains(&format!("An operator fixes {setting}"))
                        && problem.ends_with("then restarts this Studio."),
                    "{problem}"
                );
            }
        }
    }
}
