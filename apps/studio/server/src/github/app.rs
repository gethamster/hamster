//! The installation's GitHub App: its configuration and the GitHub API calls
//! Studio makes with installation tokens its authority minted (in-process in
//! key mode, by sandbox access in access mode). Tokens are returned to callers
//! and never logged.
use super::authority::{Authority, Grant};
use crate::error::{AppError, AppResult};
use serde_json::Value;
use std::{collections::HashMap, sync::OnceLock, time::Duration};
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

/// Who GitHub sees calling, for this Studio's own calls and its key's.
const USER_AGENT: &str = "hamster-system-studio";

/// Operator configuration. Every value comes from the App GitHub created.
pub struct GitHubApp {
    pub slug: String,
    pub client_id: String,
    pub(crate) authority: Authority,
    api: String,
    web: String,
    /// `STUDIO_GITHUB_CALLBACK_URL`: one exact callback shared by many Studios,
    /// which forwards GitHub's redirect to the Studio its `state` names.
    callback: Option<String>,
    http: reqwest::Client,
}

/// Who holds the App's secrets, as the settings name it.
enum Mode {
    Key {
        client_secret: String,
        private_key: String,
    },
    Access,
}

fn var(name: &str) -> Option<String> {
    studio_core::env::var(name).ok()
}

impl GitHubApp {
    /// `None` when the installation has no GitHub App; an error when it is half-configured.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        Self::from_lookup(var, crate::sandbox_access::SandboxAccess::from_env)
    }

    /// [`GitHubApp::from_env`] over any source of settings.
    fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        sandbox_access: impl FnOnce() -> Option<crate::sandbox_access::SandboxAccess>,
    ) -> anyhow::Result<Option<Self>> {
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
        let app_id = var("STUDIO_GITHUB_APP_ID");
        let slug = var("STUDIO_GITHUB_APP_SLUG");
        let client_id = var("STUDIO_GITHUB_CLIENT_ID");
        let mode = match var("STUDIO_GITHUB_AUTHORITY").as_deref() {
            None | Some("key") => {
                let client_secret = secret("STUDIO_GITHUB_CLIENT_SECRET")?;
                let private_key = secret("STUDIO_GITHUB_PRIVATE_KEY")?;
                match (&app_id, &slug, &client_id, client_secret, private_key) {
                    (None, None, None, None, None) => return Ok(None),
                    (Some(_), Some(_), Some(_), Some(client_secret), Some(private_key)) => {
                        Mode::Key {
                            client_secret,
                            private_key,
                        }
                    }
                    _ => anyhow::bail!(
                        "STUDIO_GITHUB_APP_ID, STUDIO_GITHUB_APP_SLUG, STUDIO_GITHUB_CLIENT_ID, STUDIO_GITHUB_CLIENT_SECRET and STUDIO_GITHUB_PRIVATE_KEY(_FILE) must be set together"
                    ),
                }
            }
            Some("access") => {
                anyhow::ensure!(
                    [
                        "STUDIO_GITHUB_CLIENT_SECRET",
                        "STUDIO_GITHUB_CLIENT_SECRET_FILE",
                        "STUDIO_GITHUB_PRIVATE_KEY",
                        "STUDIO_GITHUB_PRIVATE_KEY_FILE",
                    ]
                    .iter()
                    .all(|name| var(name).is_none()),
                    "STUDIO_GITHUB_AUTHORITY=access keeps the GitHub App's secrets out of Studio: unset STUDIO_GITHUB_CLIENT_SECRET(_FILE) and STUDIO_GITHUB_PRIVATE_KEY(_FILE)"
                );
                anyhow::ensure!(
                    app_id.is_some() && slug.is_some() && client_id.is_some(),
                    "STUDIO_GITHUB_AUTHORITY=access needs STUDIO_GITHUB_APP_ID, STUDIO_GITHUB_APP_SLUG and STUDIO_GITHUB_CLIENT_ID"
                );
                Mode::Access
            }
            Some(_) => anyhow::bail!("STUDIO_GITHUB_AUTHORITY must be key or access"),
        };
        let slug = slug.unwrap_or_default();
        anyhow::ensure!(
            slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "STUDIO_GITHUB_APP_SLUG must be the App's URL name"
        );
        let app_id = app_id
            .unwrap_or_default()
            .parse()
            .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_APP_ID must be a number"))?;
        let api = var("STUDIO_GITHUB_API_URL")
            .unwrap_or_else(|| authority::DEFAULT_API.into())
            .trim_end_matches('/')
            .to_owned();
        let web = var("STUDIO_GITHUB_WEB_URL")
            .unwrap_or_else(|| authority::DEFAULT_WEB.into())
            .trim_end_matches('/')
            .to_owned();
        let client_id = client_id.unwrap_or_default();
        let authority = match mode {
            Mode::Key {
                client_secret,
                private_key,
            } => Authority::Key(
                authority::App::new(authority::Config {
                    app_id,
                    client_id: client_id.clone(),
                    client_secret,
                    private_key_pem: private_key,
                    api: api.clone(),
                    web: web.clone(),
                    user_agent: USER_AGENT.into(),
                })
                .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_PRIVATE_KEY is not an RSA PEM key"))?,
            ),
            Mode::Access => {
                let access = sandbox_access().ok_or_else(|| {
                    anyhow::anyhow!(
                        "STUDIO_GITHUB_AUTHORITY=access needs sandbox access (STUDIO_SANDBOX_ACCESS_URL, STUDIO_SANDBOX_ACCESS_TENANT, SYSTEM_SERVICE_IDENTITY_FILE)"
                    )
                })?;
                Authority::access(
                    access,
                    authority::wire::AppIdentity {
                        app_id,
                        client_id: client_id.clone(),
                    },
                )
            }
        };
        Ok(Some(Self {
            slug,
            client_id,
            authority,
            api,
            web,
            callback: callback_url(var("STUDIO_GITHUB_CALLBACK_URL"))?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent(USER_AGENT)
                .build()?,
        }))
    }

    /// An App against a fake GitHub at `api`, holding its own key.
    #[cfg(test)]
    pub(crate) fn fixture(api: &str) -> Self {
        Self::with_authority(api, Authority::Key(authority::App::fixture(1, api)))
    }

    #[cfg(test)]
    pub(crate) fn with_authority(api: &str, authority: Authority) -> Self {
        Self {
            slug: "fixture".into(),
            client_id: authority::fake::CLIENT_ID.into(),
            authority,
            api: api.trim_end_matches('/').to_owned(),
            web: authority::DEFAULT_WEB.into(),
            callback: None,
            http: reqwest::Client::new(),
        }
    }

    /// The process-wide App, validated once at startup by `require`.
    pub fn get() -> Option<&'static Self> {
        static APP: OnceLock<Option<GitHubApp>> = OnceLock::new();
        APP.get_or_init(|| Self::from_env().ok().flatten()).as_ref()
    }

    pub fn configured() -> AppResult<&'static Self> {
        Self::get().ok_or_else(|| {
            AppError::NotConfigured("This installation has no GitHub App configured.".into())
        })
    }

    /// Where an organization manager installs the App on GitHub. One App may
    /// serve several Studios, so installing never returns to a particular one;
    /// connecting happens afterwards through `authorize_url`.
    pub fn install_url(&self) -> String {
        format!("{}/apps/{}/installations/new", self.web, self.slug)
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
    pub fn redirect_uri(&self, public_origin: &str) -> String {
        redirect_uri(self.callback.as_deref(), public_origin)
    }

    /// A flow's `state`. With a shared callback it starts with this Studio's
    /// host label, which is how the callback finds its way back here; a Studio
    /// that is not `<label>.<callback host>` cannot be reached that way.
    pub fn flow_state(&self, public_origin: &str, random: &str) -> AppResult<String> {
        if let Some(problem) = self.callback_problem(public_origin) {
            return Err(AppError::NotConfigured(problem));
        }
        flow_state(self.callback.as_deref(), public_origin, random).ok_or_else(|| {
            AppError::NotConfigured(
                "STUDIO_GITHUB_CALLBACK_URL does not serve this installation's host.".into(),
            )
        })
    }

    /// Why the shared callback can never bring a member back to this Studio, in
    /// words an operator can act on, or none. Both values are fixed at startup.
    pub fn callback_problem(&self, public_origin: &str) -> Option<String> {
        callback_problem(self.callback.as_deref(), public_origin)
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
    ) -> AppResult<Vec<u8>> {
        let token = self.token_for(grant, None).await?;
        let mut response = self
            .http
            .get(format!("{}/repos/{full_name}/tarball/{commit}", self.api))
            .bearer_auth(&token.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), "GitHub archive request failed");
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(AppError::Unavailable(
                    "The repository archive is larger than the inventory limit.".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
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

pub(crate) fn unavailable() -> AppError {
    AppError::Unavailable("GitHub is unavailable. Try again.".into())
}

pub fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

/// A shared callback is an exact HTTPS URL (loopback may use HTTP). GitHub
/// sends the authorization code to it, so it carries no query or fragment.
fn callback_url(value: Option<String>) -> anyhow::Result<Option<String>> {
    let Some(value) = value else { return Ok(None) };
    let url = url::Url::parse(&value)
        .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_CALLBACK_URL must be a URL"))?;
    anyhow::ensure!(
        (url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1"))))
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "STUDIO_GITHUB_CALLBACK_URL must be an exact HTTPS URL without query or fragment"
    );
    Ok(Some(value))
}

fn redirect_uri(callback: Option<&str>, public_origin: &str) -> String {
    match callback {
        Some(callback) => callback.to_owned(),
        None => format!(
            "{}/api/v1/github/callback",
            public_origin.trim_end_matches('/')
        ),
    }
}

/// This Studio's label when its public host is exactly `<label>.<callback host>`;
/// without a shared callback the state is the random value alone. The shared
/// callback's redirector accepts only `<label>.<64 lowercase hex>`.
fn flow_state(callback: Option<&str>, public_origin: &str, random: &str) -> Option<String> {
    let Some(callback) = callback else {
        return Some(random.to_owned());
    };
    let host = url::Url::parse(public_origin)
        .ok()?
        .host_str()?
        .to_ascii_lowercase();
    let domain = url::Url::parse(callback)
        .ok()?
        .host_str()?
        .to_ascii_lowercase();
    let label = host.strip_suffix(&format!(".{domain}"))?;
    (!label.is_empty() && !label.contains('.')).then(|| format!("{label}.{random}"))
}

/// The callback's redirect goes to `https://<label>.<callback host>`, so this
/// Studio must sit exactly there: a port in its address is lost on the way back.
fn callback_problem(callback: Option<&str>, public_origin: &str) -> Option<String> {
    let callback = callback?;
    let fits = flow_state(Some(callback), public_origin, "x").is_some()
        && url::Url::parse(public_origin).is_ok_and(|url| url.port().is_none());
    (!fits).then(|| {
        format!(
            "GitHub cannot be connected: STUDIO_GITHUB_CALLBACK_URL ({callback}) can only return to a Studio at <label>.<its host> without a port, and this Studio is at {}. An operator fixes either setting and restarts Studio.",
            public_origin.trim_end_matches('/')
        )
    })
}

#[cfg(test)]
mod callback_tests {
    use super::*;

    const SHARED: &str = "https://tryhamster.dev/api/v1/github/callback";

    #[test]
    fn without_a_shared_callback_studio_keeps_its_own_redirect_and_plain_state() {
        assert_eq!(
            redirect_uri(None, "https://acme.tryhamster.dev/"),
            "https://acme.tryhamster.dev/api/v1/github/callback"
        );
        assert_eq!(
            flow_state(None, "https://acme.tryhamster.dev", "ab12").as_deref(),
            Some("ab12")
        );
    }

    #[test]
    fn a_shared_callback_is_the_redirect_and_the_state_names_this_studio() {
        assert_eq!(
            redirect_uri(Some(SHARED), "https://acme.tryhamster.dev"),
            SHARED
        );
        let state =
            flow_state(Some(SHARED), "https://Acme.tryhamster.dev", "ab12").expect("tenant host");
        assert_eq!(state, "acme.ab12");
        assert_eq!(state.split_once('.'), Some(("acme", "ab12")));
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
            assert_eq!(flow_state(Some(SHARED), origin, "ab12"), None, "{origin}");
        }
    }

    #[test]
    fn the_shared_callback_must_be_an_exact_https_url() {
        assert_eq!(callback_url(None).unwrap(), None);
        assert_eq!(
            callback_url(Some(SHARED.into())).unwrap().as_deref(),
            Some(SHARED)
        );
        assert!(callback_url(Some("http://127.0.0.1:8080/api/v1/github/callback".into())).is_ok());
        for invalid in [
            "tryhamster.dev/api/v1/github/callback",
            "http://tryhamster.dev/api/v1/github/callback",
            "https://tryhamster.dev/api/v1/github/callback?next=x",
            "https://tryhamster.dev/api/v1/github/callback#x",
            "https://user@tryhamster.dev/api/v1/github/callback",
        ] {
            assert!(callback_url(Some(invalid.into())).is_err(), "{invalid}");
        }
    }

    /// oss-dashboard's shared-callback redirector (`cmd/dashboard/src/github_callback.rs`)
    /// forwards only a state of `<tenant label>.<64 lowercase hex>` and answers 404
    /// to anything else, after the member has already consented on GitHub.
    #[test]
    fn the_state_a_shared_callback_carries_is_label_dot_64_lowercase_hex() {
        let random = crate::github::flows::random_state().expect("random");
        let state =
            flow_state(Some(SHARED), "https://acme.tryhamster.dev", &random).expect("tenant host");
        let (label, rest) = state.split_once('.').expect("label");
        assert_eq!(label, "acme");
        assert_eq!(rest.len(), 64, "{state}");
        assert!(
            rest.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{state}"
        );
    }

    #[test]
    fn a_studio_the_shared_callback_cannot_return_to_is_named_at_startup() {
        assert_eq!(callback_problem(None, "http://localhost:8765"), None);
        assert_eq!(
            callback_problem(Some(SHARED), "https://acme.tryhamster.dev/"),
            None
        );
        for origin in [
            "https://acme.tryhamster.dev:8443",
            "https://acme.example.dev",
            "http://localhost:8765",
        ] {
            let problem = callback_problem(Some(SHARED), origin).expect(origin);
            assert!(
                problem.contains(SHARED) && problem.contains(origin),
                "{problem}"
            );
        }
    }
}
