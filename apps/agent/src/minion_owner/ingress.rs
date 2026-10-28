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
}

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
        || (authorized && route != Route::Admission)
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

struct Ingress {
    upstream: String,
    http: reqwest::Client,
}

impl Ingress {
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

async fn serve(certificate: &str, key: &str, bind: SocketAddr, upstream: String) -> Result<()> {
    let acceptor = tls(certificate, key)?;
    let ingress = Arc::new(Ingress {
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

/// `system-agent minion-ingress --certificate PEM --key PEM --port N --system-url URL`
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
        tokio::runtime::Runtime::new()?.block_on(serve(
            &certificate,
            &key,
            SocketAddr::from(([127, 0, 0, 1], port)),
            upstream,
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
