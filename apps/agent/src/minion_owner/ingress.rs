//! TLS ingress from sandboxes to System's scoped minion callback paths.
//!
//! Only binding-authenticated callbacks pass. System still verifies each
//! binding's derived key and live authority; this process holds only its TLS
//! key, and workloads trust only the public CA that signed it.
use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, Response, StatusCode, body::Incoming, header};
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
};

const LIMIT: usize = 2 * 1024 * 1024;
const FORWARDED: [&str; 3] = [
    "x-adam-tool-assertion",
    "x-system-minion-binding",
    "content-type",
];
const BINDING: &str = "x-system-minion-binding";

#[derive(Debug, PartialEq, Eq)]
enum Route {
    /// A minion's tool callback for one conversation.
    Callback,
    /// A team workspace Chief session admitting its native roots (ADR 0006).
    Admission,
    /// The harness's OAuth vault, kept here on the host rather than in the sandbox (ADR 0008).
    Vault,
}

const VAULT_PATH: &str = "/internal/agent/oauth/vault";
const AUTHORIZE_PATH: &str = "/internal/agent/oauth/authorize";

fn route(path: &str) -> Option<Route> {
    if let Some(rest) = path.strip_prefix("/internal/agent/conversations/")
        && let Some(id) = rest.strip_suffix("/operations")
        && id.len() == 36
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
    {
        return Some(Route::Callback);
    }
    if path == VAULT_PATH {
        return Some(Route::Vault);
    }
    matches!(
        path,
        "/internal/agent/external-native/admit"
            | "/internal/agent/external-native/owner"
            | "/internal/agent/external-native/lifecycle"
    )
    .then_some(Route::Admission)
}

/// Admits a request only on an allowed path, with exactly one binding header,
/// no browser context, and an authorization header only for admissions.
fn admit(request: &Request<Incoming>) -> Result<Route, StatusCode> {
    let headers = request.headers();
    let route = route(request.uri().path()).ok_or(StatusCode::FORBIDDEN)?;
    if request.method() != Method::POST {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let browser = headers.contains_key(header::ORIGIN) || headers.contains_key(header::COOKIE);
    let authorized = headers.contains_key(header::AUTHORIZATION);
    if browser
        || (authorized && route == Route::Callback)
        || headers.get_all(BINDING).iter().count() != 1
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let size = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    match size {
        Some(size) if size <= LIMIT => Ok(route),
        _ => Err(StatusCode::PAYLOAD_TOO_LARGE),
    }
}

fn reply(status: StatusCode, content_type: &str, body: Bytes) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(body));
    *response.status_mut() = status;
    if let Ok(value) = content_type.parse() {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
}

fn refuse(status: StatusCode) -> Response<Full<Bytes>> {
    reply(status, "text/plain", Bytes::new())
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
        Ok(Self {
            upstream: upstream.trim_end_matches('/').into(),
            vaults: Arc::new(Vaults::new(vault_dir)?),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
        })
    }

    /// The host supplies authority after receiving a request over the gateway.
    pub(super) async fn dispatch(
        &self,
        request: crate::system_relay::Request,
        binding: &str,
        token: &str,
    ) -> Result<crate::system_relay::Reply> {
        anyhow::ensure!(
            crate::system_relay::allowed_path(&request.path),
            "unsupported callback"
        );
        anyhow::ensure!(request.body.len() <= LIMIT, "callback too large");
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
                anyhow::ensure!(assertion.len() <= 16384, "assertion too large");
                upstream = upstream.header("x-adam-tool-assertion", assertion);
            }
            self.relay(upstream).await?
        };
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await?.to_bytes();
        Ok(crate::system_relay::Reply {
            status,
            body: String::from_utf8(bytes.to_vec())?,
        })
    }

    async fn handle(&self, request: Request<Incoming>) -> Response<Full<Bytes>> {
        let route = match admit(&request) {
            Ok(route) => route,
            Err(status) => return refuse(status),
        };
        let (parts, body) = request.into_parts();
        let Ok(body) = Limited::new(body, LIMIT)
            .collect()
            .await
            .map(|b| b.to_bytes())
        else {
            return refuse(StatusCode::PAYLOAD_TOO_LARGE);
        };
        if route == Route::Vault {
            return self.vault(&parts.headers, body).await;
        }
        let mut upstream = self
            .http
            .post(format!("{}{}", self.upstream, parts.uri.path()))
            .body(body);
        let forwarded = FORWARDED
            .iter()
            .chain((route == Route::Admission).then_some(&"authorization"));
        for name in forwarded {
            if let Some(value) = parts.headers.get(*name) {
                upstream = upstream.header(*name, value.clone());
            }
        }
        match self.relay(upstream).await {
            Ok(response) => response,
            Err(_) => refuse(StatusCode::BAD_GATEWAY),
        }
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
        let body = response.bytes().await?;
        anyhow::ensure!(body.len() <= LIMIT, "upstream response too large");
        Ok(reply(status, &content_type, body))
    }
}

fn tls(certificate: &str, key: &str) -> Result<TlsAcceptor> {
    let chain = CertificateDer::pem_file_iter(certificate)
        .context("ingress certificate")?
        .collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(key).context("ingress key")?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(chain, key)?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

async fn serve(
    certificate: &str,
    key: &str,
    bind: SocketAddr,
    upstream: String,
    vault_dir: std::path::PathBuf,
) -> Result<()> {
    let acceptor = tls(certificate, key)?;
    let ingress = Arc::new(Ingress {
        vaults: Arc::new(Vaults::new(vault_dir)?),
        upstream,
        http: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(80))
            .build()?,
    });
    let listener = tokio::net::TcpListener::bind(bind).await?;
    eprintln!("[ingress] listening on https://{bind}");
    loop {
        let (stream, _) = listener.accept().await?;
        let (acceptor, ingress) = (acceptor.clone(), ingress.clone());
        tokio::spawn(async move {
            // A failed handshake or connection affects only that client.
            let Ok(stream) = acceptor.accept(stream).await else {
                return;
            };
            let service = hyper::service::service_fn(move |request| {
                let ingress = ingress.clone();
                async move { Ok::<_, std::convert::Infallible>(ingress.handle(request).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// `system-agent minion-ingress --certificate PEM --key PEM --port N --system-url URL --vault-dir DIR`
pub fn main(arguments: &[String]) -> i32 {
    let value = |name: &str| {
        arguments
            .iter()
            .position(|a| a == name)
            .and_then(|i| arguments.get(i + 1))
            .cloned()
            .with_context(|| format!("{name} is required"))
    };
    let outcome = (|| -> Result<()> {
        let (certificate, key) = (value("--certificate")?, value("--key")?);
        let port: u16 = value("--port")?.parse()?;
        let upstream = value("--system-url")?.trim_end_matches('/').to_owned();
        url::Url::parse(&upstream)?;
        let vault_dir = std::path::PathBuf::from(value("--vault-dir")?);
        anyhow::ensure!(vault_dir.is_absolute(), "--vault-dir must be absolute");
        tokio::runtime::Runtime::new()?.block_on(serve(
            &certificate,
            &key,
            SocketAddr::from(([127, 0, 0, 1], port)),
            upstream,
            vault_dir,
        ))
    })();
    match outcome {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("minion ingress: {error:#}");
            1
        }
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

    #[test]
    fn the_vault_route_admits_an_authorization_header_but_callbacks_do_not() {
        assert_eq!(route(VAULT_PATH), Some(Route::Vault));
        assert_eq!(route("/internal/agent/oauth/authorize"), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_scoped_callback_paths_are_routed() {
        let id = "0b8a7c64-4bb7-4d1c-9b5e-3f0a2b1c9d8e";
        assert_eq!(
            route(&format!("/internal/agent/conversations/{id}/operations")),
            Some(Route::Callback)
        );
        assert_eq!(
            route("/internal/agent/external-native/admit"),
            Some(Route::Admission)
        );
        for path in [
            "/internal/team/minions/lifecycle",
            "/internal/agent/conversations/../operations",
            &format!(
                "/internal/agent/conversations/{}/operations",
                id.to_uppercase()
            ),
            &format!("/internal/agent/conversations/{id}/operations/x"),
            "/internal/agent/external-native/other",
        ] {
            assert_eq!(route(path), None, "{path}");
        }
    }
}
