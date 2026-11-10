//! The installation's GitHub App: its configuration and the GitHub API calls
//! Studio makes as the App, as an installation, or with a member's
//! just-issued user token. Tokens are returned to callers and never logged.
use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock, time::Duration};

#[path = "source.rs"]
mod source;
pub use source::MergedCommit;
#[path = "pull_request.rs"]
mod pull_request;
pub use pull_request::PullRequest;
#[path = "reviews.rs"]
mod reviews;

/// Operator configuration. Every value comes from the App GitHub created.
pub struct GitHubApp {
    pub app_id: u64,
    pub slug: String,
    pub client_id: String,
    client_secret: String,
    private_key: jsonwebtoken::EncodingKey,
    api: String,
    web: String,
    /// `STUDIO_GITHUB_CALLBACK_URL`: one exact callback shared by many Studios,
    /// which forwards GitHub's redirect to the Studio its `state` names.
    callback: Option<String>,
    http: reqwest::Client,
}

fn var(name: &str) -> Option<String> {
    studio_core::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// A secret given inline (`NAME`) or as a private file (`NAME_FILE`).
fn secret(name: &str) -> anyhow::Result<Option<String>> {
    if let Some(path) = var(&format!("{name}_FILE")) {
        let value = std::fs::read_to_string(&path)
            .map_err(|_| anyhow::anyhow!("{name}_FILE is not readable"))?;
        return Ok(Some(value.trim().to_owned()));
    }
    Ok(var(name))
}

impl GitHubApp {
    /// `None` when the installation has no GitHub App; an error when it is half-configured.
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let app_id = var("STUDIO_GITHUB_APP_ID");
        let slug = var("STUDIO_GITHUB_APP_SLUG");
        let client_id = var("STUDIO_GITHUB_CLIENT_ID");
        let client_secret = secret("STUDIO_GITHUB_CLIENT_SECRET")?;
        let private_key = secret("STUDIO_GITHUB_PRIVATE_KEY")?;
        let set = [
            app_id.is_some(),
            slug.is_some(),
            client_id.is_some(),
            client_secret.is_some(),
            private_key.is_some(),
        ];
        if set.iter().all(|set| !set) {
            return Ok(None);
        }
        anyhow::ensure!(
            set.iter().all(|set| *set),
            "STUDIO_GITHUB_APP_ID, STUDIO_GITHUB_APP_SLUG, STUDIO_GITHUB_CLIENT_ID, STUDIO_GITHUB_CLIENT_SECRET and STUDIO_GITHUB_PRIVATE_KEY(_FILE) must be set together"
        );
        let slug = slug.unwrap_or_default();
        anyhow::ensure!(
            slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "STUDIO_GITHUB_APP_SLUG must be the App's URL name"
        );
        let private_key = private_key.unwrap_or_default();
        Ok(Some(Self {
            app_id: app_id
                .unwrap_or_default()
                .parse()
                .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_APP_ID must be a number"))?,
            slug,
            client_id: client_id.unwrap_or_default(),
            client_secret: client_secret.unwrap_or_default(),
            private_key: jsonwebtoken::EncodingKey::from_rsa_pem(private_key.as_bytes())
                .map_err(|_| anyhow::anyhow!("STUDIO_GITHUB_PRIVATE_KEY is not an RSA PEM key"))?,
            api: var("STUDIO_GITHUB_API_URL")
                .unwrap_or_else(|| "https://api.github.com".into())
                .trim_end_matches('/')
                .to_owned(),
            web: var("STUDIO_GITHUB_WEB_URL")
                .unwrap_or_else(|| "https://github.com".into())
                .trim_end_matches('/')
                .to_owned(),
            callback: callback_url(var("STUDIO_GITHUB_CALLBACK_URL"))?,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent("hamster-system-studio")
                .build()?,
        }))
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

    pub fn client_secret(&self) -> &str {
        &self.client_secret
    }

    /// The token endpoint the gateway refreshes member tokens against.
    pub fn token_url(&self) -> String {
        format!("{}/login/oauth/access_token", self.web)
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
        flow_state(self.callback.as_deref(), public_origin, random).ok_or_else(|| {
            AppError::NotConfigured(
                "STUDIO_GITHUB_CALLBACK_URL does not serve this installation's host.".into(),
            )
        })
    }

    fn jwt(&self) -> AppResult<String> {
        #[derive(Serialize)]
        struct Claims {
            iat: i64,
            exp: i64,
            iss: String,
        }
        let now = chrono::Utc::now().timestamp();
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
            // Backdated for clock drift; GitHub allows at most ten minutes.
            &Claims {
                iat: now - 60,
                exp: now + 540,
                iss: self.app_id.to_string(),
            },
            &self.private_key,
        )
        .map_err(|_| AppError::Internal(anyhow::anyhow!("signing the GitHub App token failed")))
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
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound);
        }
        if !status.is_success() {
            tracing::warn!(%status, "GitHub rejected a request");
            return Err(if status.is_client_error() {
                AppError::Forbidden
            } else {
                unavailable()
            });
        }
        response.json().await.map_err(|_| unavailable())
    }

    /// The App's view of one installation.
    pub async fn installation(&self, id: u64) -> AppResult<Installation> {
        let value = self
            .send(
                self.http
                    .get(format!("{}/app/installations/{id}", self.api))
                    .bearer_auth(self.jwt()?),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// A one-hour installation token, optionally narrowed to some repositories.
    pub async fn installation_token(
        &self,
        id: u64,
        repositories: Option<&[u64]>,
    ) -> AppResult<InstallationToken> {
        let body = match repositories {
            Some(ids) => json!({"repository_ids": ids}),
            None => json!({}),
        };
        let value = self
            .send(
                self.http
                    .post(format!("{}/app/installations/{id}/access_tokens", self.api))
                    .bearer_auth(self.jwt()?)
                    .json(&body),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// Mint read-only repository access for the release source reader.
    pub async fn source_token(
        &self,
        installation: u64,
        repository: u64,
    ) -> AppResult<InstallationToken> {
        let value=self.send(self.http.post(format!("{}/app/installations/{installation}/access_tokens",self.api))
            .bearer_auth(self.jwt()?).json(&json!({"repository_ids":[repository],"permissions":{"contents":"read","pull_requests":"read"}}))).await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// Read-only contents access to some repositories of an installation.
    pub async fn contents_token(
        &self,
        installation: u64,
        repositories: &[u64],
    ) -> AppResult<InstallationToken> {
        let value = self
            .send(
                self.http
                    .post(format!(
                        "{}/app/installations/{installation}/access_tokens",
                        self.api
                    ))
                    .bearer_auth(self.jwt()?)
                    .json(&json!({"repository_ids": repositories, "permissions": {"contents": "read"}})),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// The commit a branch points at, read with a token narrowed to that repository.
    pub async fn branch_head(
        &self,
        installation: u64,
        repository: u64,
        full_name: &str,
        branch: &str,
    ) -> AppResult<String> {
        let token = self
            .installation_token(installation, Some(&[repository]))
            .await?;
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
    pub async fn commit_subjects(
        &self,
        installation: u64,
        repository: u64,
        full_name: &str,
        branch: &str,
    ) -> AppResult<HashMap<String, (String, String)>> {
        let valid = github_repo(full_name)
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
        let token = self.contents_token(installation, &[repository]).await?;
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
    pub async fn commit_change(
        &self,
        installation: u64,
        repository: u64,
        full_name: &str,
        sha: &str,
    ) -> AppResult<(String, Vec<String>, String)> {
        if !github_repo(full_name)
            || sha.len() != 40
            || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(AppError::Invalid(
                "Studio cannot find this GitHub commit. Refresh the change.".into(),
            ));
        }
        let token = self.contents_token(installation, &[repository]).await?;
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
    pub async fn tarball(
        &self,
        installation: u64,
        repository: u64,
        full_name: &str,
        commit: &str,
        max_bytes: usize,
    ) -> AppResult<Vec<u8>> {
        let token = self
            .installation_token(installation, Some(&[repository]))
            .await?;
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

    /// Every repository an installation grants, paged.
    pub async fn repositories(&self, installation: u64) -> AppResult<Vec<Repository>> {
        let token = self.installation_token(installation, None).await?;
        let mut all = Vec::new();
        for page in 1..=20 {
            let value = self
                .send(
                    self.http
                        .get(format!(
                            "{}/installation/repositories?per_page=100&page={page}",
                            self.api
                        ))
                        .bearer_auth(&token.token),
                )
                .await?;
            let batch: Vec<Repository> =
                serde_json::from_value(value["repositories"].clone()).map_err(|_| unavailable())?;
            let done = batch.len() < 100;
            all.extend(batch);
            if done {
                break;
            }
        }
        Ok(all)
    }

    /// Confirm a selected base branch using a token restricted to its repository.
    pub async fn branch_exists(
        &self,
        installation: u64,
        repository: &Repository,
        branch: &str,
    ) -> AppResult<bool> {
        let token = self
            .installation_token(installation, Some(&[repository.id]))
            .await?;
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

    /// Whether `path` is a file in the repository at commit `commit`.
    pub async fn file_exists(
        &self,
        installation: u64,
        repository: u64,
        full_name: &str,
        path: &str,
        commit: &str,
    ) -> AppResult<bool> {
        let token = self
            .installation_token(installation, Some(&[repository]))
            .await?;
        let value = self
            .send(
                self.http
                    .get(format!(
                        "{}/repos/{full_name}/contents/{path}?ref={}",
                        self.api,
                        urlencode(commit)
                    ))
                    .bearer_auth(&token.token),
            )
            .await;
        match value {
            Ok(value) => Ok(value.get("type").and_then(Value::as_str) == Some("file")),
            Err(AppError::NotFound) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Exchange an authorization code for the member's user token.
    pub async fn exchange(&self, code: &str, redirect: &str) -> AppResult<UserToken> {
        let response = self
            .http
            .post(self.token_url())
            .header("accept", "application/json")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code", code),
                ("redirect_uri", redirect),
            ])
            .send()
            .await
            .map_err(|_| unavailable())?;
        let value: Value = response.json().await.map_err(|_| unavailable())?;
        if value.get("error").is_some() {
            tracing::warn!(error = %value["error"], "GitHub refused an authorization code");
            return Err(AppError::ReauthenticationRequired);
        }
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    pub async fn user(&self, token: &str) -> AppResult<User> {
        let value = self
            .send(
                self.http
                    .get(format!("{}/user", self.api))
                    .bearer_auth(token),
            )
            .await?;
        serde_json::from_value(value).map_err(|_| unavailable())
    }

    /// The App installations the member's GitHub account can access.
    pub async fn user_installations(&self, token: &str) -> AppResult<Vec<u64>> {
        let mut all = Vec::new();
        for page in 1..=10 {
            let value = self
                .send(
                    self.http
                        .get(format!(
                            "{}/user/installations?per_page=100&page={page}",
                            self.api
                        ))
                        .bearer_auth(token),
                )
                .await?;
            let ids: Vec<u64> = value["installations"]
                .as_array()
                .map(|list| list.iter().filter_map(|i| i["id"].as_u64()).collect())
                .unwrap_or_default();
            let done = ids.len() < 100;
            all.extend(ids);
            if done {
                break;
            }
        }
        Ok(all)
    }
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

fn github_repo(full_name: &str) -> bool {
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

fn unavailable() -> AppError {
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
/// without a shared callback the state is the random value alone.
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
}

#[derive(Deserialize)]
pub struct Account {
    pub login: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Deserialize)]
pub struct Installation {
    pub id: u64,
    pub account: Account,
    pub app_id: u64,
}

#[derive(Deserialize)]
pub struct InstallationToken {
    pub token: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Deserialize, Serialize, Clone)]
pub struct Repository {
    pub id: u64,
    pub full_name: String,
    pub default_branch: String,
    pub private: bool,
}

#[derive(Deserialize)]
pub struct UserToken {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_in: Option<i64>,
}

#[derive(Deserialize)]
pub struct User {
    pub id: u64,
    pub login: String,
}
