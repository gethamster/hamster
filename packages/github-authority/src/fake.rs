//! A fake GitHub for every test of the App's rules, in this crate, Studio and
//! sandbox access. It answers as GitHub does where the rules depend on it:
//! a token covers only the repositories it was minted for, and a permission is
//! answered per (repository, login).
//!
//! - The OAuth exchange turns code `C` into user token `ghu_C` for login `C`,
//!   and requires [`CLIENT_SECRET`].
//! - Installations 7, 8 and 9 grant repositories 2 `acme/two` and 3
//!   `acme/three`; 9 belongs to another App (id 2). For a user token, GitHub
//!   lists in 7 and 9 each repository with the user's own permission, so
//!   `two-only` reaches only `acme/two`; in 8 everyone only reads.
//! - Each minted token is distinct (`ghs_<n>`), lists the repositories it
//!   covers, and gets 404 for any other repository. A branch's head commit is
//!   the repository id padded to 40 digits. A mint naming a repository
//!   the installation does not grant is refused whole (422), as GitHub does;
//!   [`GitHub::leave`] takes a repository out of the installations.
//!   Installation 4 refuses every mint, and the App is out of rate limit for
//!   mints in 6 (403 with `x-ratelimit-remaining: 0`), 3 (429) and 10 (403
//!   with `retry-after`), each as GitHub answers it.
//!   [`GitHub::fail_listing`] makes one installation's per-user listing 502.
//!   [`GitHub::crowd`] pads every installation listing with other repositories
//!   to a total, paged as GitHub pages it, with its `total_count`. [`GitHub::archive`] lists a repository as
//!   archived; it stays granted.
//!   Installation 404 is gone: GitHub answers 404 for it.
//! - Users, by login (each with its own id, [`user_id`]): `writer` and `admin`
//!   push everywhere, `reader` reads, `stranger` is no collaborator, `two-only`
//!   pushes to `acme/two` only, `imposter` is answered with another account's
//!   id, `flaky` (502), `limited` (429), `forbidden` (403). Any other login is
//!   no GitHub user (404). [`GitHub::answer`] overrides one login everywhere,
//!   and [`GitHub::rename`] gives an account a new login.
//! - An App's own endpoints (`/app`, `/app/installations/...`) answer only a
//!   JWT whose signature the fake checks: a fixture App's against the fixture
//!   secret, the tenant's App's against its registered public key. The App a
//!   fixture App signs as answers `GET /app` with its ID and [`CLIENT_ID`].
//!   [`GitHub::tenant_app`] registers a tenant's own App, ID [`TENANT_APP_ID`],
//!   with an RSA key, and registering another key retires the one before.
//!   GitHub creates that App from any manifest code but [`SPENT_CODE`], and
//!   its own client secret exchanges codes. Installation 9 is its installation.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

pub const CLIENT_ID: &str = "Iv1.fixture";
pub const CLIENT_SECRET: &str = "fixture-secret";
/// A tenant's own App, as [`GitHub::tenant_app`] registers it.
pub const TENANT_APP_ID: u64 = 2;
pub const TENANT_SLUG: &str = "tenant-app";
pub const TENANT_CLIENT_ID: &str = "Iv1.tenant";
pub const TENANT_CLIENT_SECRET: &str = "tenant-secret";
/// A manifest code GitHub already exchanged.
pub const SPENT_CODE: &str = "spent";
/// `writer`'s GitHub id.
pub const USER_ID: u64 = 10;

const USERS: [&str; 10] = [
    "writer",
    "admin",
    "reader",
    "stranger",
    "two-only",
    "imposter",
    "flaky",
    "limited",
    "forbidden",
    "nobody",
];
const REPOSITORIES: [(u64, &str); 2] = [(2, "acme/two"), (3, "acme/three")];

/// The fake's GitHub id for a login: `writer` is [`USER_ID`], the others follow.
pub fn user_id(login: &str) -> u64 {
    USERS
        .iter()
        .position(|user| *user == login)
        .map_or(99, |index| USER_ID + index as u64)
}

/// One request the fake saw.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub body: Value,
}

#[derive(Default)]
struct Fake {
    answers: HashMap<String, String>,
    /// Current login by GitHub id, where it differs from the original.
    renamed: HashMap<u64, String>,
    /// The repositories each minted token covers.
    tokens: HashMap<String, Vec<u64>>,
    /// Repositories no longer granted to any installation.
    gone: Vec<u64>,
    /// Installations whose per-user repository listing answers 502.
    failing: Vec<u64>,
    /// Installation listings padded with other repositories to this total.
    crowded: Option<usize>,
    /// Repositories GitHub lists as archived.
    archived: Vec<u64>,
    /// How long every request waits before it is answered.
    latency: Option<std::time::Duration>,
    calls: Vec<Call>,
    /// The tenant App's private key, which a manifest conversion hands out,
    /// and the public key its signatures are checked against, once
    /// [`GitHub::tenant_app`] registered it.
    tenant_key: Option<(String, Vec<u8>)>,
    /// Optional override for `POST /repos/{owner}/{repo}/pulls`:
    /// `(status_code, optional_header, json_body)`.
    pull_override: Option<(StatusCode, Option<(String, String)>, Value)>,
    /// Next pull request number returned by the fake.
    next_pull_number: u64,
}

#[derive(Clone, Default)]
pub struct GitHub {
    fake: Arc<Mutex<Fake>>,
}

impl GitHub {
    /// Serve a fake GitHub on a loopback port; answers its base URL.
    pub async fn serve() -> std::io::Result<(Self, String)> {
        let github = Self::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let router = Router::new()
            .route("/{*path}", any(reply))
            .with_state(github.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Ok((github, url))
    }

    /// Answer `login`'s permission checks everywhere with a permission or a status code.
    pub fn answer(&self, login: &str, permission: &str) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.answers.insert(login.into(), permission.into());
        }
    }

    /// The account first known as `old` is now `new`; `old` no longer exists.
    pub fn rename(&self, old: &str, new: &str) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.renamed.insert(user_id(old), new.into());
        }
    }

    /// Take a repository out of every installation.
    pub fn leave(&self, repository: u64) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.gone.push(repository);
        }
    }

    /// List a repository as archived.
    pub fn archive(&self, repository: u64) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.archived.push(repository);
        }
    }

    /// Make `installation`'s listing for a user token answer 502.
    pub fn fail_listing(&self, installation: u64) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.failing.push(installation);
        }
    }

    /// Answer every request only after `latency`, as a slow GitHub does.
    pub fn slow(&self, latency: std::time::Duration) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.latency = Some(latency);
        }
    }

    /// Pad every installation listing with other repositories to `total`.
    pub fn crowd(&self, total: usize) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.crowded = Some(total);
        }
    }

    /// Register the tenant's own App with this RSA private key, in place of
    /// any key registered before.
    pub fn tenant_app(&self, pem: &str) {
        let public = public_key(pem);
        if let Ok(mut fake) = self.fake.lock() {
            fake.tenant_key = Some((pem.to_owned(), public));
        }
    }

    /// Override `POST /repos/{owner}/{repo}/pulls` with a fixed status,
    /// optional header, and JSON body. Pass `None` to restore normal 201 creation.
    pub fn answer_pulls(
        &self,
        override_reply: Option<(StatusCode, Option<(String, String)>, Value)>,
    ) {
        if let Ok(mut fake) = self.fake.lock() {
            fake.pull_override = override_reply;
        }
    }

    /// Requests with this method whose path ends with `suffix`.
    pub fn calls(&self, method: &str, suffix: &str) -> Vec<Call> {
        self.fake
            .lock()
            .map(|fake| {
                fake.calls
                    .iter()
                    .filter(|call| call.method == method && call.path.ends_with(suffix))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The repositories each `access_tokens` request named, in order: tokens
    /// handed out, tokens minted only to check, and refused requests alike.
    pub fn minted(&self) -> Vec<Vec<u64>> {
        self.calls("POST", "/access_tokens")
            .into_iter()
            .map(|call| {
                call.body["repository_ids"]
                    .as_array()
                    .map(|ids| ids.iter().filter_map(Value::as_u64).collect())
                    .unwrap_or_default()
            })
            .collect()
    }
}

/// A new 2048-bit RSA private key PEM, as GitHub issues an App, from `openssl`.
pub fn rsa_key() -> String {
    let output = std::process::Command::new("openssl")
        .args(["genrsa", "2048"])
        .output()
        .expect("openssl generates an RSA key");
    assert!(output.status.success(), "openssl genrsa failed");
    String::from_utf8(output.stdout).expect("a PEM is text")
}

/// The public key PEM of an RSA private key, from `openssl`.
fn public_key(pem: &str) -> Vec<u8> {
    use std::{io::Write, process::Stdio};
    let mut openssl = std::process::Command::new("openssl")
        .args(["rsa", "-pubout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("openssl reads an RSA key");
    let mut input = openssl.stdin.take().expect("openssl takes the key");
    input.write_all(pem.as_bytes()).expect("the key is written");
    drop(input);
    let output = openssl.wait_with_output().expect("openssl answers");
    assert!(output.status.success(), "openssl rsa -pubout failed");
    output.stdout
}

/// The algorithm and App ID (`iss`) of an App's JWT whose signature is that
/// App's: the fixture secret for a fixture App, the registered public key for
/// the tenant's App. None for any other signature.
fn signed_by(fake: &Fake, bearer: &str) -> Option<(jsonwebtoken::Algorithm, u64)> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation};
    #[derive(serde::Deserialize)]
    struct Claims {
        iss: String,
    }
    let algorithm = jsonwebtoken::decode_header(bearer).ok()?.alg;
    let key = match algorithm {
        Algorithm::HS256 => DecodingKey::from_secret(b"fixture"),
        Algorithm::RS256 => DecodingKey::from_rsa_pem(&fake.tenant_key.as_ref()?.1).ok()?,
        _ => return None,
    };
    let claims = jsonwebtoken::decode::<Claims>(bearer, &key, &Validation::new(algorithm))
        .ok()?
        .claims;
    let app_id = claims.iss.parse().ok()?;
    // The tenant's key signs only as the tenant's App.
    (algorithm == Algorithm::HS256 || app_id == TENANT_APP_ID).then_some((algorithm, app_id))
}

fn installation(id: u64) -> Response {
    let app_id = if id == 9 { 2 } else { 1 };
    Json(json!({
        "id": id, "app_id": app_id,
        "account": {"login": format!("owner-{id}"), "type": "Organization"},
        "permissions": {"contents": "write", "metadata": "read", "pull_requests": "write", "checks": "read"}
    }))
    .into_response()
}

fn repository(id: u64, name: &str) -> Value {
    json!({"id": id, "full_name": name, "default_branch": "main", "private": true})
}

/// The login an account has now, and its id; None if no such user.
fn account(fake: &Fake, login: &str) -> Option<(String, u64)> {
    if let Some((id, current)) = fake.renamed.iter().find(|(_, current)| *current == login) {
        return Some((current.clone(), *id));
    }
    let id = user_id(login);
    (id != 99 && !fake.renamed.contains_key(&id) && login != "nobody")
        .then(|| (login.to_owned(), id))
}

/// The original login's permission on a repository, or a status code.
fn permission(fake: &Fake, original: &str, repository: &str) -> String {
    if let Some(answer) = fake.answers.get(original) {
        return answer.clone();
    }
    match original {
        "writer" | "imposter" => "write",
        "admin" => "admin",
        "reader" => "read",
        "two-only" if repository == "acme/two" => "write",
        "flaky" => "502",
        "limited" => "429",
        "forbidden" => "403",
        _ => "none",
    }
    .into()
}

async fn reply(
    State(github): State<GitHub>,
    method: Method,
    Path(path): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let json_body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let bearer = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or_default()
        .to_owned();
    let latency = github.fake.lock().ok().and_then(|fake| fake.latency);
    if let Some(latency) = latency {
        tokio::time::sleep(latency).await;
    }
    let Ok(mut fake) = github.fake.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    fake.calls.push(Call {
        method: method.to_string(),
        path: path.clone(),
        body: json_body.clone(),
    });
    let granted: Vec<(u64, &str)> = REPOSITORIES
        .iter()
        .copied()
        .filter(|(id, _)| !fake.gone.contains(id))
        .collect();
    let covers = |fake: &Fake, id: u64| {
        fake.tokens
            .get(&bearer)
            .is_some_and(|covered| covered.contains(&id))
    };
    // An App's own endpoints answer only a JWT that App's key signed.
    let signer = signed_by(&fake, &bearer);
    if (path == "app" || path.starts_with("app/")) && signer.is_none() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match (method.as_str(), path.as_str()) {
        // The device code names the member who approves it; `pending` is not approved yet.
        ("POST", "login/device/code") => match form.get("client_id").map(String::as_str) {
            Some(CLIENT_ID) => Json(json!({"device_code": "writer", "user_code": "WDJB-MJHT", "verification_uri": "https://github.com/login/device", "expires_in": 900, "interval": 5})).into_response(),
            _ => Json(json!({"error": "device_flow_disabled"})).into_response(),
        },
        ("POST", "login/oauth/access_token")
            if form.get("grant_type").map(String::as_str)
                == Some("urn:ietf:params:oauth:grant-type:device_code") =>
        {
            match form.get("device_code").map(String::as_str) {
                Some("pending") => Json(json!({"error": "authorization_pending"})).into_response(),
                Some("expired") => Json(json!({"error": "expired_token"})).into_response(),
                Some(code) if form.get("client_id").map(String::as_str) == Some(CLIENT_ID) && !form.contains_key("client_secret") => {
                    Json(json!({"access_token": format!("ghu_{code}"), "refresh_token": "ghr_fixture", "expires_in": 28800})).into_response()
                }
                _ => Json(json!({"error": "incorrect_device_code"})).into_response(),
            }
        }
        ("POST", "login/oauth/access_token") => {
            let secret = match form.get("client_id").map(String::as_str) {
                Some(CLIENT_ID) => CLIENT_SECRET,
                Some(TENANT_CLIENT_ID) if fake.tenant_key.is_some() => TENANT_CLIENT_SECRET,
                _ => return Json(json!({"error": "incorrect_client_credentials"})).into_response(),
            };
            if form.get("client_secret").map(String::as_str) != Some(secret) {
                return Json(json!({"error": "incorrect_client_credentials"})).into_response();
            }
            let code = form.get("code").cloned().unwrap_or_default();
            if code.is_empty() {
                return Json(json!({"error": "bad_verification_code"})).into_response();
            }
            Json(json!({"access_token": format!("ghu_{code}"), "refresh_token": "ghr_fixture", "expires_in": 28800}))
                .into_response()
        }
        ("GET", "app") => match signer {
            Some((jsonwebtoken::Algorithm::HS256, id)) => {
                Json(json!({"id": id, "slug": "fixture", "client_id": CLIENT_ID})).into_response()
            }
            _ => Json(
                json!({"id": TENANT_APP_ID, "slug": TENANT_SLUG, "client_id": TENANT_CLIENT_ID}),
            )
            .into_response(),
        },
        ("POST", p) if p.starts_with("app-manifests/") && p.ends_with("/conversions") => {
            let code = p
                .trim_start_matches("app-manifests/")
                .trim_end_matches("/conversions");
            match &fake.tenant_key {
                Some((pem, _)) if code != SPENT_CODE => (
                    StatusCode::CREATED,
                    Json(json!({
                        "id": TENANT_APP_ID, "slug": TENANT_SLUG, "client_id": TENANT_CLIENT_ID,
                        "client_secret": TENANT_CLIENT_SECRET, "pem": pem, "webhook_secret": null
                    })),
                )
                    .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        ("GET", "user") => {
            let login = bearer.strip_prefix("ghu_").unwrap_or_default();
            Json(json!({"id": user_id(login), "login": login})).into_response()
        }
        ("GET", p) if p.starts_with("user/") && !p.starts_with("user/installations") => {
            let id: u64 = p.trim_start_matches("user/").parse().unwrap_or(0);
            let original = USERS.iter().find(|user| user_id(user) == id);
            match original {
                Some(original) if *original != "nobody" => {
                    let login = fake.renamed.get(&id).cloned().unwrap_or((*original).into());
                    Json(json!({"id": id, "login": login})).into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        ("GET", "user/installations") => {
            Json(json!({"installations": [{"id": 7}, {"id": 8}, {"id": 9}]})).into_response()
        }
        ("GET", p) if p.starts_with("user/installations/") => {
            let id = p.split('/').nth(2).unwrap_or_default();
            if !matches!(id, "7" | "8" | "9") {
                return StatusCode::NOT_FOUND.into_response();
            }
            let login = bearer.strip_prefix("ghu_").unwrap_or_default();
            if id.parse::<u64>().is_ok_and(|id| fake.failing.contains(&id)) {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            let listed: Vec<Value> = granted
                .iter()
                .filter_map(|(repository, name)| {
                    let permission = permission(&fake, login, name);
                    let push = id != "8" && matches!(permission.as_str(), "write" | "admin");
                    let pull = push || permission == "read" || id == "8";
                    pull.then(|| json!({"id": repository, "full_name": name, "permissions": {"pull": true, "push": push}}))
                })
                .collect();
            Json(json!({"repositories": listed})).into_response()
        }
        ("GET", p) if p.starts_with("app/installations/") => p
            .trim_start_matches("app/installations/")
            .parse()
            .ok()
            .filter(|id| *id != 404)
            .map_or_else(|| StatusCode::NOT_FOUND.into_response(), installation),
        // Installation 4 refuses every mint; 6, 3 and 10 are out of rate limit,
        // each as GitHub can say it.
        ("POST", "app/installations/4/access_tokens") => StatusCode::FORBIDDEN.into_response(),
        ("POST", "app/installations/404/access_tokens") => StatusCode::NOT_FOUND.into_response(),
        ("POST", "app/installations/6/access_tokens") => (
            StatusCode::FORBIDDEN,
            [("x-ratelimit-remaining", "0")],
            Json(json!({"message": "API rate limit exceeded"})),
        )
            .into_response(),
        ("POST", "app/installations/3/access_tokens") => {
            StatusCode::TOO_MANY_REQUESTS.into_response()
        }
        ("POST", "app/installations/10/access_tokens") => (
            StatusCode::FORBIDDEN,
            [("retry-after", "60")],
            Json(json!({"message": "You have exceeded a secondary rate limit."})),
        )
            .into_response(),
        ("POST", p) if p.ends_with("/access_tokens") => {
            let requested: Option<Vec<u64>> = json_body["repository_ids"]
                .as_array()
                .map(|ids| ids.iter().filter_map(Value::as_u64).collect());
            let covered: Vec<u64> = match &requested {
                Some(ids) => {
                    if ids
                        .iter()
                        .any(|id| !granted.iter().any(|(known, _)| known == id))
                    {
                        return (
                            StatusCode::UNPROCESSABLE_ENTITY,
                            Json(json!({"message": "There is at least one repository that does not exist or is not accessible to the parent installation.", "status": "422"})),
                        )
                            .into_response();
                    }
                    ids.clone()
                }
                None => granted.iter().map(|(id, _)| *id).collect(),
            };
            let token = format!("ghs_{}", fake.tokens.len() + 1);
            fake.tokens.insert(token.clone(), covered.clone());
            let mut answer = json!({"token": token, "expires_at": "2099-01-01T00:00:00Z"});
            if requested.is_some() {
                answer["repositories"] = REPOSITORIES
                    .iter()
                    .filter(|(id, _)| covered.contains(id))
                    .map(|(id, name)| repository(*id, name))
                    .collect();
            }
            (StatusCode::CREATED, Json(answer)).into_response()
        }
        ("DELETE", "installation/token") => {
            fake.tokens.remove(&bearer);
            StatusCode::NO_CONTENT.into_response()
        }
        ("GET", "installation/repositories") => {
            let mut listed: Vec<Value> = granted
                .iter()
                .filter(|(id, _)| covers(&fake, *id))
                .map(|(id, name)| {
                    let mut listed = repository(*id, name);
                    listed["archived"] = json!(fake.archived.contains(id));
                    listed
                })
                .collect();
            if let Some(total) = fake.crowded {
                let fillers = (1000..).map(|id| repository(id, &format!("acme/filler-{id}")));
                listed.extend(fillers.take(total.saturating_sub(listed.len())));
            }
            let number = |name: &str, default: usize| {
                query
                    .get(name)
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(default)
            };
            let (page, per_page) = (number("page", 1).max(1), number("per_page", 30));
            let total_count = listed.len();
            let page: Vec<Value> = listed
                .into_iter()
                .skip((page - 1) * per_page)
                .take(per_page)
                .collect();
            Json(json!({"total_count": total_count, "repositories": page})).into_response()
        }
        // Known branches exist only for a token that covers the repository.
        ("GET", p) if p.starts_with("repos/") && p.contains("/branches/") => {
            let (full_name, branch) = p
                .trim_start_matches("repos/")
                .split_once("/branches/")
                .unwrap_or_default();
            match granted.iter().find(|(_, name)| *name == full_name) {
                Some((id, _)) if covers(&fake, *id) && matches!(branch, "main" | "develop") => {
                    Json(json!({"name": branch, "commit": {"sha": format!("{id:0>40}")}}))
                        .into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        // A branch's head commit, for a token that covers the repository.
        ("GET", p) if p.starts_with("repos/") && p.contains("/commits/") => {
            let full_name = p
                .trim_start_matches("repos/")
                .split("/commits/")
                .next()
                .unwrap_or_default();
            match granted.iter().find(|(_, name)| *name == full_name) {
                Some((id, _)) if covers(&fake, *id) => {
                    Json(json!({"sha": format!("{id:0>40}")})).into_response()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        // Open a pull request with the member's own user token (`ghu_<login>`).
        ("POST", p) if p.starts_with("repos/") && p.ends_with("/pulls") => {
            if let Some((status, header, body)) = fake.pull_override.clone() {
                let mut builder = Response::builder().status(status);
                if let Some((name, value)) = header {
                    builder = builder.header(name, value);
                }
                return builder
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
            }
            let Some(login) = bearer.strip_prefix("ghu_") else {
                return (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({"message": "Bad credentials"})),
                )
                    .into_response();
            };
            let full_name = p
                .trim_start_matches("repos/")
                .trim_end_matches("/pulls");
            let Some((repo_id, _)) = REPOSITORIES.iter().find(|(_, name)| *name == full_name)
            else {
                return StatusCode::NOT_FOUND.into_response();
            };
            fake.next_pull_number += 1;
            let number = fake.next_pull_number;
            let author = user_id(login);
            (
                StatusCode::CREATED,
                Json(json!({
                    "number": number,
                    "html_url": format!("https://github.com/{full_name}/pull/{number}"),
                    "user": {"id": author, "login": login},
                    "base": {"ref": json_body["base"], "repo": {"id": repo_id}},
                    "head": {"ref": json_body["head"], "repo": {"id": repo_id}},
                })),
            )
                .into_response()
        }
        ("GET", p) if p.ends_with("/permission") => {
            let mut parts = p.trim_start_matches("repos/").split('/');
            let full_name = format!(
                "{}/{}",
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default()
            );
            let login = parts.nth(1).unwrap_or_default().to_owned();
            let Some((id, _)) = REPOSITORIES.iter().find(|(_, name)| *name == full_name) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if !covers(&fake, *id) {
                return StatusCode::NOT_FOUND.into_response();
            }
            let Some((current, user)) = account(&fake, &login) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let original = USERS
                .iter()
                .find(|known| user_id(known) == user)
                .copied()
                .unwrap_or_default();
            let answer = permission(&fake, original, &full_name);
            let reported = if original == "imposter" { 99 } else { user };
            match answer.parse::<u16>() {
                Ok(status) => StatusCode::from_u16(status)
                    .unwrap_or(StatusCode::BAD_GATEWAY)
                    .into_response(),
                Err(_) => {
                    Json(json!({"permission": answer, "user": {"id": reported, "login": current}}))
                        .into_response()
                }
            }
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
