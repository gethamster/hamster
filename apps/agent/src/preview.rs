//! Thread previews: a Delivery agent declares one HTTP port that its app serves on
//! this sandbox's loopback, and Studio shows a Preview link on the thread.
//!
//! A thread minion runs inside its own sandbox, so the app shares its loopback.
//! Studio relays a member's request over the thread's existing route (Studio ->
//! owner ingress -> this agent), signed for that member and this binding generation.
//! This module never opens a listener and never reaches another host: it serves only
//! `GET http://127.0.0.1:<declared port><path>`.
//!
//! Wire contract (capability `team.preview`):
//! ```json
//! {"operationId":"…","port":3000,"name":"web"}
//! → {"preview":{"port":3000,"name":"web","path":"/api/v1/threads/<id>/previews/3000/", …}}
//! ```
use crate::client::StudioClient;
use adam::channel::{
    compiled_channel::Channel,
    define_channel::{ChannelDefinition, define_channel},
    http::{ChannelRequest, ChannelResponse},
    routes::{RouteHandlerArgs, get},
};
use anyhow::ensure;
use bytes::Bytes;
use futures::StreamExt;
use http::{HeaderMap, StatusCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};

pub const CAPABILITY: &str = "team.preview";
/// The in-sandbox route Studio relays a member's preview request to.
pub const ROUTE: &str = "/system/v1/preview/:port";
/// Every preview relay path starts with this; Studio's proof is accepted nowhere else.
pub const ROUTE_PREFIX: &str = "/system/v1/preview/";
/// The app path (and query) Studio asks for; the route path names only the port.
pub const TARGET_HEADER: &str = "x-system-preview-target";
/// Ports this agent itself serves inside the sandbox (agent and System relay).
const RESERVED: [u16; 2] = [18785, 18786];
const MAX_PORTS: usize = 4;
const MAX_TARGET: usize = 4096;
const MAX_BODY: usize = 32 * 1024 * 1024;

/// Request headers the app receives. Studio cookies, assertions and other
/// credentials never reach the app.
const REQUEST_HEADERS: [&str; 7] = [
    "accept",
    "accept-language",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "range",
    "user-agent",
];
/// Response headers Studio may receive from the app. No cookies, CORS or
/// security-policy headers: Studio sets those for the preview.
pub const RESPONSE_HEADERS: [&str; 10] = [
    "accept-ranges",
    "cache-control",
    "content-language",
    "content-length",
    "content-range",
    "content-type",
    "etag",
    "last-modified",
    "location",
    "vary",
];

/// Show the app this thread runs as a Preview link in the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Open {
    /// Stable ID; a retry with the same ID returns the same preview.
    pub operation_id: String,
    /// The TCP port the app listens on inside this sandbox (1024-65535).
    pub port: u16,
    /// A short label, lowercase letters, digits and hyphens, such as `web`.
    pub name: String,
}

impl Open {
    /// Argument checks that need no sandbox.
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.operation_id.is_empty()
                && self.operation_id.len() <= 128
                && self
                    .operation_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')),
            "operationId must be 1-128 letters, digits, '-', '_', '.' or ':'"
        );
        ensure!(
            valid_port(self.port),
            "port must be between 1024 and 65535 and not one of System's own ports {RESERVED:?}"
        );
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 32
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "name must be 1-32 lowercase letters, digits or hyphens"
        );
        Ok(())
    }
}

fn valid_port(port: u16) -> bool {
    port >= 1024 && !RESERVED.contains(&port)
}

fn declared() -> &'static Mutex<BTreeSet<u16>> {
    static PORTS: OnceLock<Mutex<BTreeSet<u16>>> = OnceLock::new();
    PORTS.get_or_init(Default::default)
}

fn is_declared(port: u16) -> bool {
    declared().lock().is_ok_and(|ports| ports.contains(&port))
}

fn declare(port: u16) -> anyhow::Result<()> {
    let mut ports = declared()
        .lock()
        .map_err(|_| anyhow::anyhow!("Preview state is unavailable"))?;
    ensure!(
        ports.contains(&port) || ports.len() < MAX_PORTS,
        "This thread already has {MAX_PORTS} previews"
    );
    ports.insert(port);
    Ok(())
}

/// `preview_open`: requires a running app, then records the preview in Studio.
pub async fn open(client: StudioClient, input: Open) -> anyhow::Result<Value> {
    input.validate()?;
    let listening = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect(("127.0.0.1", input.port)),
    )
    .await
    .is_ok_and(|connected| connected.is_ok());
    ensure!(
        listening,
        "Nothing listens on 127.0.0.1:{port} in this sandbox. Nothing was recorded. Start the app \
         in the background on port {port} (bound to 127.0.0.1 or 0.0.0.0), wait until it answers, \
         then call preview_open again.",
        port = input.port
    );
    declare(input.port)?;
    let result = client
        .execute(
            CAPABILITY,
            json!({"operationId":input.operation_id,"port":input.port,"name":input.name}),
        )
        .await?;
    Ok(json!({
        "preview": result.get("preview").cloned().unwrap_or(Value::Null),
        "note": "Members open the thread's Preview link. Root-relative asset URLs resolve \
                 against Studio, so serve assets with relative URLs or set the app's asset \
                 prefix to the preview path (Next.js: assetPrefix).",
    }))
}

/// A path and optional query, never a scheme, authority or backslash.
pub fn target(value: Option<&str>) -> Option<&str> {
    let value = value.unwrap_or("/");
    (value.starts_with('/')
        && !value.starts_with("//")
        && value.len() <= MAX_TARGET
        && !value.contains('\\')
        && !value.contains('#')
        && value.bytes().all(|b| b.is_ascii_graphic()))
    .then_some(value)
}

fn forwarded(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in REQUEST_HEADERS {
        if let Some(value) = headers.get(name) {
            out.insert(name, value.clone());
        }
    }
    out
}

fn returned(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in RESPONSE_HEADERS {
        for value in headers.get_all(name) {
            out.append(name, value.clone());
        }
    }
    out
}

fn refuse(status: StatusCode) -> ChannelResponse {
    ChannelResponse::new(status).with_header("cache-control", "no-store")
}

fn http() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("static preview client configuration is valid")
    })
}

async fn relay(request: ChannelRequest, args: RouteHandlerArgs) -> ChannelResponse {
    if crate::conversation_auth::authenticate_preview(&request).is_err() {
        return refuse(StatusCode::UNAUTHORIZED);
    }
    if !crate::minion::thread_minion() {
        return refuse(StatusCode::NOT_FOUND);
    }
    let Some(port) = args
        .params
        .get("port")
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| valid_port(*port) && is_declared(*port))
    else {
        return refuse(StatusCode::NOT_FOUND);
    };
    let Some(path) = target(
        request
            .headers
            .get(TARGET_HEADER)
            .and_then(|value| value.to_str().ok()),
    ) else {
        return refuse(StatusCode::BAD_REQUEST);
    };
    let upstream = http()
        .get(format!("http://127.0.0.1:{port}{path}"))
        .headers(forwarded(&request.headers))
        .send()
        .await;
    let Ok(response) = upstream else {
        return refuse(StatusCode::BAD_GATEWAY);
    };
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY as u64)
    {
        return refuse(StatusCode::BAD_GATEWAY);
    }
    let status = response.status();
    let headers = returned(response.headers());
    let mut sent = 0usize;
    let body = response.bytes_stream().map(move |chunk| {
        let chunk: Bytes = chunk.map_err(adam::BoxError::from)?;
        sent += chunk.len();
        if sent > MAX_BODY {
            return Err(adam::BoxError::from("preview response is too large"));
        }
        Ok(chunk)
    });
    let mut reply = ChannelResponse::stream(status, body.boxed());
    reply.headers = headers;
    reply
}

/// The in-sandbox preview route. It admits only Studio's signed relay for this binding.
pub fn channel() -> Channel {
    static CHANNEL: OnceLock<Channel> = OnceLock::new();
    CHANNEL
        .get_or_init(|| {
            define_channel(ChannelDefinition::<()>::new(vec![get(
                ROUTE,
                |request, args| async move { Ok(relay(request, args).await) },
            )]))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(value: Value) -> anyhow::Result<Open> {
        let input: Open = serde_json::from_value(value)?;
        input.validate()?;
        Ok(input)
    }

    #[test]
    fn tool_contract_accepts_one_named_app_port() {
        let input = open(json!({"operationId":"preview-1","port":3000,"name":"web"})).unwrap();
        assert_eq!(input.port, 3000);
        for bad in [
            json!({"operationId":"p","port":3000,"name":"web","host":"10.0.0.1"}),
            json!({"operationId":"p","port":80,"name":"web"}),
            json!({"operationId":"p","port":0,"name":"web"}),
            json!({"operationId":"p","port":70000,"name":"web"}),
            json!({"operationId":"p","port":18785,"name":"web"}),
            json!({"operationId":"p","port":18786,"name":"web"}),
            json!({"operationId":"p","port":3000,"name":"Web App"}),
            json!({"operationId":"p","port":3000,"name":""}),
            json!({"operationId":"","port":3000,"name":"web"}),
            json!({"operationId":"p q","port":3000,"name":"web"}),
            json!({"port":3000,"name":"web"}),
        ] {
            assert!(open(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn target_is_only_a_local_path() {
        assert_eq!(target(None), Some("/"));
        assert_eq!(target(Some("/a/b?c=1")), Some("/a/b?c=1"));
        for bad in [
            "",
            "a",
            "//evil.example/",
            "http://evil.example/",
            "/a\\b",
            "/a b",
            "/a#b",
            "/\r\nx",
        ] {
            assert_eq!(target(Some(bad)), None, "{bad:?}");
        }
        assert_eq!(target(Some(&format!("/{}", "a".repeat(MAX_TARGET)))), None);
    }

    #[test]
    fn credentials_never_cross_the_relay() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("cookie", "studio=1"),
            ("authorization", "Bearer x"),
            ("x-studio-assertion", "signed"),
            ("accept", "text/html"),
        ] {
            headers.insert(name, value.parse().unwrap());
        }
        let sent = forwarded(&headers);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent["accept"], "text/html");
        let mut reply = HeaderMap::new();
        for (name, value) in [
            ("set-cookie", "a=1"),
            ("access-control-allow-origin", "*"),
            ("content-security-policy", "default-src *"),
            ("content-type", "text/html"),
        ] {
            reply.insert(name, value.parse().unwrap());
        }
        let back = returned(&reply);
        assert_eq!(back.len(), 1);
        assert_eq!(back["content-type"], "text/html");
    }

    #[test]
    fn only_declared_ports_are_served() {
        assert!(!is_declared(4999));
        declare(4999).unwrap();
        assert!(is_declared(4999));
        assert!(!is_declared(5000));
    }
}
