//! The owner's private ingress: Studio reaches each delivery sandbox or team
//! workspace at `<ingress>/sandboxes/<name>/`. A request is forwarded only when
//! it carries a Studio assertion valid for that environment's current
//! generation, the same per-binding proof the in-sandbox agent verifies again.
use anyhow::Result;
use bytes::Bytes;
use futures::TryStreamExt;
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::{Request, Response, StatusCode, body::Frame};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, RwLock},
    time::Duration,
};

/// Public verification material for one live generation; no secret is held here.
#[derive(Clone)]
pub struct Route {
    pub port: u16,
    pub verify_key: String,
    pub principal: system_identity::Principal,
}

#[derive(Clone, Default)]
pub struct Routes(Arc<RwLock<HashMap<String, Entry>>>);

struct Entry {
    binding: Option<String>,
    route: Option<Route>,
}

#[derive(Clone)]
pub(super) struct Reservation {
    routes: Routes,
    name: String,
    binding: String,
}

impl Reservation {
    pub fn activate(&self, route: Route) -> bool {
        let Ok(mut routes) = self.routes.0.write() else {
            return false;
        };
        let Some(entry) = routes.get_mut(&self.name) else {
            return false;
        };
        if entry.binding.as_deref() != Some(&self.binding) {
            return false;
        }
        entry.route = Some(route);
        true
    }

    pub fn current(&self) -> bool {
        self.routes.0.read().ok().is_some_and(|routes| {
            routes
                .get(&self.name)
                .is_some_and(|entry| entry.binding.as_deref() == Some(&self.binding))
        })
    }

    pub fn cancel(&self) {
        if let Ok(mut routes) = self.routes.0.write()
            && routes
                .get(&self.name)
                .is_some_and(|entry| entry.binding.as_deref() == Some(&self.binding))
        {
            routes.remove(&self.name);
        }
    }
}

impl Routes {
    pub fn set(&self, name: &str, route: Route) {
        if let Ok(mut routes) = self.0.write() {
            routes.insert(
                name.to_owned(),
                Entry {
                    binding: None,
                    route: Some(route),
                },
            );
        }
    }
    pub fn remove(&self, name: &str) {
        if let Ok(mut routes) = self.0.write() {
            routes.remove(name);
        }
    }
    fn get(&self, name: &str) -> Option<Route> {
        self.0.read().ok()?.get(name)?.route.clone()
    }

    pub(super) fn reserve(&self, name: &str, binding: &str) -> Reservation {
        if let Ok(mut routes) = self.0.write() {
            routes.insert(
                name.to_owned(),
                Entry {
                    binding: Some(binding.to_owned()),
                    route: None,
                },
            );
        }
        Reservation {
            routes: self.clone(),
            name: name.to_owned(),
            binding: binding.to_owned(),
        }
    }
}

/// The route URL Studio stores for an environment.
pub fn url(origin: &str, name: &str) -> String {
    format!("{}/sandboxes/{name}/", origin.trim_end_matches('/'))
}

type Body = BoxBody<Bytes, std::io::Error>;

fn refuse(status: StatusCode) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::new())
            .map_err(|never| match never {})
            .boxed(),
    );
    *response.status_mut() = status;
    response
}

/// This owner process: its component, source commit and instance.
fn version() -> Response<Body> {
    use system_service_lifecycle::version::Version;
    static VERSION: std::sync::OnceLock<Version> = std::sync::OnceLock::new();
    let version = VERSION.get_or_init(|| Version::of("thread-owner", option_env!("GIT_SHA")));
    let mut response = Response::new(
        Full::new(Bytes::from(serde_json::to_vec(version).unwrap_or_default()))
            .map_err(|never| match never {})
            .boxed(),
    );
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

/// No live route for this environment yet, e.g. just after the owner restarted.
/// Nothing was forwarded, so Studio may resend the same delivery.
fn not_ready() -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(
            br#"{"code":"environment_not_ready","error":"The environment is not serving yet."}"#,
        ))
        .map_err(|never| match never {})
        .boxed(),
    );
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

/// Splits `/sandboxes/<name>/<rest>` into the environment and forwarded path.
fn split(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/sandboxes/")?;
    let (name, forwarded) = rest.split_once('/').map_or((rest, ""), |(n, f)| (n, f));
    super::placement::valid_name(name).then_some((name, forwarded))
}

pub async fn serve(listen: SocketAddr, routes: Routes, audience: String) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .build()?;
    loop {
        let (socket, _) = listener.accept().await?;
        let (routes, http, audience) = (routes.clone(), http.clone(), audience.clone());
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                let (routes, http, audience) = (routes.clone(), http.clone(), audience.clone());
                async move {
                    Ok::<_, std::convert::Infallible>(
                        handle(request, &routes, &http, &audience).await,
                    )
                }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(hyper_util::rt::TokioIo::new(socket), service)
                .await;
        });
    }
}

async fn handle(
    request: Request<hyper::body::Incoming>,
    routes: &Routes,
    http: &reqwest::Client,
    audience: &str,
) -> Response<Body> {
    if request.method() == hyper::Method::GET {
        // The owner's own answers, for a platform's probe and for a release that tells
        // the owner it started from the one it replaces. They forward nothing.
        match request.uri().path() {
            "/healthz" => return refuse(StatusCode::NO_CONTENT),
            "/version" => return version(),
            _ => {}
        }
    }
    let Some((name, forwarded)) = split(request.uri().path()) else {
        return refuse(StatusCode::NOT_FOUND);
    };
    let Some(route) = routes.get(name) else {
        return not_ready();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let assertion = request
        .headers()
        .get("x-studio-assertion")
        .and_then(|value| value.to_str().ok());
    let verified = assertion.map(|token| {
        system_identity::proof::verify::<serde_json::Value>(
            token,
            &route.verify_key,
            &route.principal,
            audience,
            now,
        )
    });
    if !matches!(verified, Some(Ok(_))) {
        // The key is this generation's. Studio signs for the binding it resolved, so a
        // request it signed before this sandbox started its current generation in place
        // lands here too: Studio resolves the route again before treating it as refused.
        let reason = match verified {
            None => "no assertion",
            Some(_) => "the assertion does not verify for the serving generation",
        };
        eprintln!("sandbox owner: ingress refused a request for {name}: {reason}");
        return refuse(StatusCode::UNAUTHORIZED);
    }
    let mut target = format!("http://127.0.0.1:{}/{forwarded}", route.port);
    if let Some(query) = request.uri().query() {
        target.push('?');
        target.push_str(query);
    }
    let (parts, body) = request.into_parts();
    let mut upstream = http.request(parts.method, target);
    for (name, value) in &parts.headers {
        if !matches!(
            name.as_str(),
            "host"
                | "connection"
                | "keep-alive"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "trailer"
        ) {
            upstream = upstream.header(name, value);
        }
    }
    let body = reqwest::Body::wrap_stream(body.into_data_stream());
    let Ok(response) = upstream.body(body).send().await else {
        return refuse(StatusCode::BAD_GATEWAY);
    };
    let mut reply = Response::builder().status(response.status());
    for (name, value) in response.headers() {
        if !matches!(
            name.as_str(),
            "connection" | "keep-alive" | "transfer-encoding"
        ) {
            reply = reply.header(name, value);
        }
    }
    let stream = response
        .bytes_stream()
        .map_ok(Frame::data)
        .map_err(std::io::Error::other);
    reply
        .body(BodyExt::boxed(StreamBody::new(stream)))
        .unwrap_or_else(|_| refuse(StatusCode::BAD_GATEWAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_readiness_reservation_cannot_replace_the_current_route() {
        let routes = Routes::default();
        let first = routes.reserve("workspace", "first-binding");
        let second = routes.reserve("workspace", "second-binding");
        let value = Route {
            port: 12345,
            verify_key: "verify-key".into(),
            principal: serde_json::from_value(serde_json::json!({
                "issuer":"https://system.example", "subject":"studio"
            }))
            .unwrap(),
        };
        assert!(!first.activate(value.clone()));
        first.cancel();
        assert!(second.activate(value.clone()));
        assert_eq!(routes.get("workspace").unwrap().port, 12345);
        routes.set(
            "workspace",
            Route {
                port: 12346,
                ..value.clone()
            },
        );
        assert!(!second.activate(value));
        second.cancel();
        assert_eq!(routes.get("workspace").unwrap().port, 12346);
    }

    #[tokio::test]
    async fn an_unpublished_route_says_nothing_was_forwarded() {
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = probe.local_addr().unwrap();
        drop(probe);
        let server = tokio::spawn(serve(listen, Routes::default(), "adam-studio".into()));
        let url = format!("http://{listen}/sandboxes/tw-0123456789ab-1/eve/v1/session");
        let response = loop {
            match reqwest::Client::new().post(&url).send().await {
                Ok(response) => break response,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: serde_json::Value = response.json().await.unwrap();
        assert_eq!(body["code"], "environment_not_ready");
        server.abort();
    }

    #[test]
    fn routes_select_one_environment() {
        assert_eq!(
            split("/sandboxes/tm-0123456789ab/v1/sessions"),
            Some(("tm-0123456789ab", "v1/sessions"))
        );
        assert_eq!(split("/sandboxes/tw-1/"), Some(("tw-1", "")));
        for path in ["/", "/sandboxes/", "/sandboxes/Bad/x", "/other/tm-1/x"] {
            assert_eq!(split(path), None, "{path}");
        }
        assert_eq!(
            url("https://owner.example/", "tm-1"),
            "https://owner.example/sandboxes/tm-1/"
        );
    }
}
