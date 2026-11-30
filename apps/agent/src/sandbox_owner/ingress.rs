//! Host-side dispatch for callbacks received through the OpenShell gateway.
//! OAuth vault credentials remain on the host; System authorizes every operation.
use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Response, StatusCode, header};
use std::{sync::Arc, time::Duration};
const LIMIT: usize = 2 * 1024 * 1024;
/// How long the owner waits for Studio to answer a forwarded callback.
pub(super) const STUDIO_WAIT: Duration = Duration::from_secs(30);
const BINDING: &str = "x-system-minion-binding";
const VAULT_PATH: &str = "/internal/agent/oauth/vault";
const AUTHORIZE_PATH: &str = "/internal/agent/oauth/authorize";

fn reply(status: StatusCode, content_type: &str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    if let Ok(value) = content_type.parse() {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

fn refuse(status: StatusCode) -> Response<Full<Bytes>> {
    reply(status, "application/json", Bytes::new())
}

/// One scope's token vault and pending authorizations.
type ScopeStores = (Arc<adam_oauth::TokenVault>, Arc<adam_oauth::PendingStore>);

/// Per-scope OAuth vaults on host storage, sealed with a key that never leaves the host.
struct Vaults {
    dir: std::path::PathBuf,
    key: String,
    open: tokio::sync::Mutex<std::collections::HashMap<String, ScopeStores>>,
}

impl Vaults {
    fn new(dir: std::path::PathBuf) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        let key_file = dir.join("vault.key");
        let key = match std::fs::read_to_string(&key_file) {
            Ok(key) => key,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = format!(
                    "{}{}",
                    uuid::Uuid::new_v4().simple(),
                    uuid::Uuid::new_v4().simple()
                );
                let mut file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&key_file)?;
                std::io::Write::write_all(&mut file, key.as_bytes())?;
                key
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            dir,
            key,
            open: Default::default(),
        })
    }

    /// The stores for one authorized scope (`workspace:<id>` or `thread:<id>`).
    async fn stores(&self, scope: &str) -> Result<ScopeStores> {
        let (kind, id) = scope.split_once(':').context("vault scope")?;
        anyhow::ensure!(matches!(kind, "workspace" | "thread"), "vault scope kind");
        let id: uuid::Uuid = id.parse().context("vault scope id")?;
        let mut open = self.open.lock().await;
        if let Some(stores) = open.get(scope) {
            return Ok(stores.clone());
        }
        let path = self.dir.join(format!("{kind}-{id}.db"));
        let pool = adam_oauth::open_database(&path.to_string_lossy()).await?;
        // Sealed credentials: owner-only, like the key beside them.
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        let stores = (
            Arc::new(adam_oauth::TokenVault::new(
                pool.clone(),
                adam_oauth::VaultKey::derive(&format!("{}:{scope}", self.key)),
            )),
            Arc::new(adam_oauth::PendingStore::new(pool)),
        );
        open.insert(scope.to_owned(), stores.clone());
        Ok(stores)
    }
}

pub(super) struct Ingress {
    upstream: String,
    http: reqwest::Client,
    vaults: Arc<Vaults>,
}

impl Ingress {
    pub(super) fn new(upstream: String, vault_dir: std::path::PathBuf) -> Result<Self> {
        Self::waiting(upstream, vault_dir, STUDIO_WAIT)
    }

    /// The same ingress with a shorter wait for Studio, so a test of a Studio that does
    /// not answer in time does not take 30 seconds.
    #[cfg(test)]
    pub(super) fn with_wait(
        upstream: String,
        vault_dir: std::path::PathBuf,
        wait: Duration,
    ) -> Result<Self> {
        Self::waiting(upstream, vault_dir, wait)
    }

    fn waiting(upstream: String, vault_dir: std::path::PathBuf, wait: Duration) -> Result<Self> {
        Ok(Self {
            upstream: upstream.trim_end_matches('/').into(),
            vaults: Arc::new(Vaults::new(vault_dir)?),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(wait)
                .build()?,
        })
    }

    /// The host supplies authority after receiving a request over the gateway.
    ///
    /// A callback the host will not forward is answered here with a final 4xx, the guest
    /// relay's own status for the same refusal, and a reply it cannot carry back with
    /// [`answered`]. An error means no answer: the caller sees a 503 and may wait
    /// (`relay::Callbacks::dispatch`).
    pub(super) async fn dispatch(
        &self,
        request: crate::system_relay::Request,
        binding: &str,
        token: &str,
    ) -> Result<crate::system_relay::Reply> {
        let refused = |status: StatusCode, message: &str| crate::system_relay::Reply {
            status: status.as_u16(),
            body: serde_json::json!({ "error": message }).to_string(),
        };
        anyhow::ensure!(
            crate::system_relay::allowed_path(&request.path),
            "unsupported callback"
        );
        if request.body.len() > LIMIT {
            return Ok(refused(StatusCode::PAYLOAD_TOO_LARGE, "Callback too large"));
        }
        if request.assertion.as_ref().is_some_and(|a| a.len() > 16384) {
            return Ok(refused(StatusCode::BAD_REQUEST, "Assertion too large"));
        }
        let mut headers = hyper::HeaderMap::new();
        headers.insert(BINDING, binding.parse()?);
        headers.insert(header::AUTHORIZATION, format!("Bearer {token}").parse()?);
        let response = if request.path == VAULT_PATH {
            self.vault(&headers, Bytes::from(request.body)).await
        } else {
            let mut upstream = self
                .http
                .post(format!("{}{}", self.upstream, request.path))
                .headers(headers)
                .header(header::CONTENT_TYPE, "application/json")
                .body(request.body);
            if let Some(assertion) = request.assertion {
                upstream = upstream.header("x-adam-tool-assertion", assertion);
            }
            self.relay(upstream).await?
        };
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok(match String::from_utf8(bytes.to_vec()) {
            Ok(body) => crate::system_relay::Reply {
                status: status.as_u16(),
                body,
            },
            Err(_) => refused(answered(status), "Studio's reply is not UTF-8"),
        })
    }

    /// System authorizes the binding and names its scope; the operation then runs on the host
    /// vault for that scope. Credentials never travel to System.
    async fn vault(&self, headers: &hyper::HeaderMap, body: Bytes) -> Response<Full<Bytes>> {
        let mut authorize = self.http.post(format!("{}{AUTHORIZE_PATH}", self.upstream));
        for name in [BINDING, "authorization"] {
            if let Some(value) = headers.get(name) {
                authorize = authorize.header(name, value.clone());
            }
        }
        let scope = match authorize.send().await {
            Ok(response) if response.status().is_success() => {
                match response.json::<serde_json::Value>().await {
                    Ok(value) => value["scope"].as_str().map(str::to_owned),
                    Err(_) => None,
                }
            }
            Ok(response) => {
                let status = StatusCode::from_u16(response.status().as_u16())
                    .unwrap_or(StatusCode::FORBIDDEN);
                return refuse(status);
            }
            Err(_) => return refuse(StatusCode::BAD_GATEWAY),
        };
        let Some(scope) = scope else {
            return refuse(StatusCode::BAD_GATEWAY);
        };
        let Ok(operation) = serde_json::from_slice::<adam_oauth::remote::Operation>(&body) else {
            return refuse(StatusCode::BAD_REQUEST);
        };
        let (vault, pending) = match self.vaults.stores(&scope).await {
            Ok(stores) => stores,
            Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR),
        };
        let reply_body = adam_oauth::remote::serve(&vault, &pending, operation).await;
        reply(
            StatusCode::OK,
            "application/json",
            Bytes::from(reply_body.to_string()),
        )
    }

    async fn relay(&self, upstream: reqwest::RequestBuilder) -> Result<Response<Full<Bytes>>> {
        let response = upstream.send().await?;
        let status = StatusCode::from_u16(response.status().as_u16())?;
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_owned();
        let Ok(body) = crate::system_relay::read_body(response, LIMIT).await else {
            return Ok(reply(
                answered(status),
                "application/json",
                Bytes::from(r#"{"error":"Studio's reply could not be read"}"#),
            ));
        };
        Ok(reply(status, &content_type, Bytes::from(body)))
    }
}

/// The status for a reply Studio gave that the host cannot carry back: not UTF-8, over the
/// limit, or broken off after its status. Studio answered, so its status stands: a refusal
/// stays final and an outage is still waited out. A success the caller cannot read is a
/// final failure, as it is on the direct transport, so the caller reconciles its operation
/// ID instead of sending it again (a second reservation or charge).
fn answered(status: StatusCode) -> StatusCode {
    if status.is_success() {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        status
    }
}

#[cfg(test)]
mod vault_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn headers(binding: &str, bearer: &str) -> hyper::HeaderMap {
        let mut headers = hyper::HeaderMap::new();
        headers.insert(BINDING, binding.parse().unwrap());
        headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
        headers
    }

    #[tokio::test]
    async fn authorized_bindings_use_a_host_vault_and_others_are_refused() {
        let system = MockServer::start().await;
        let scope = format!("workspace:{}", uuid::Uuid::new_v4());
        Mock::given(method("POST"))
            .and(path(AUTHORIZE_PATH))
            .and(header("authorization", "Bearer good-key"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"scope": scope})),
            )
            .mount(&system)
            .await;
        Mock::given(method("POST"))
            .and(path(AUTHORIZE_PATH))
            .respond_with(ResponseTemplate::new(401))
            .mount(&system)
            .await;
        let host = tempfile::tempdir().unwrap();
        let ingress = Ingress {
            upstream: system.uri(),
            http: reqwest::Client::new(),
            vaults: Arc::new(Vaults::new(host.path().join("vault")).unwrap()),
        };
        let binding = uuid::Uuid::new_v4().to_string();
        let put = serde_json::json!({"op":"vault.put","args":{"scope":"github","principal":"alice","now":1,
            "token":{"accessToken":"short-lived","refreshToken":"host-only"}}});
        let response = ingress
            .vault(&headers(&binding, "good-key"), Bytes::from(put.to_string()))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let stored = response.into_body().collect().await.unwrap().to_bytes();
        let stored: serde_json::Value = serde_json::from_slice(&stored).unwrap();
        assert!(stored.get("error").is_none(), "{stored}");
        let get =
            serde_json::json!({"op":"vault.get","args":{"scope":"github","principal":"alice"}});
        let response = ingress
            .vault(&headers(&binding, "good-key"), Bytes::from(get.to_string()))
            .await;
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["ok"]["accessToken"], "short-lived");

        let key = host.path().join("vault/vault.key");
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let (kind, id) = scope.split_once(':').unwrap();
        let db = host.path().join(format!("vault/{kind}-{id}.db"));
        assert_eq!(
            std::fs::metadata(&db).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let refused = ingress
            .vault(&headers(&binding, "stolen"), Bytes::from(get.to_string()))
            .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    }
}
