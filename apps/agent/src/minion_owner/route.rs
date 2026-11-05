//! The owner's private ingress: Studio reaches each thread minion or team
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
pub struct Routes(Arc<RwLock<HashMap<String, Route>>>);
impl Routes {
    pub fn set(&self, name: &str, route: Route) {
        if let Ok(mut routes) = self.0.write() {
            routes.insert(name.to_owned(), route);
        }
    }
    pub fn remove(&self, name: &str) {
        if let Ok(mut routes) = self.0.write() {
            routes.remove(name);
        }
    }
    fn get(&self, name: &str) -> Option<Route> {
        self.0.read().ok()?.get(name).cloned()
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
    let Some((name, forwarded)) = split(request.uri().path()) else {
        return refuse(StatusCode::NOT_FOUND);
    };
    let Some(route) = routes.get(name) else {
        return not_ready();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let authorized = request
        .headers()
        .get("x-studio-assertion")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|token| {
            system_identity::proof::verify::<serde_json::Value>(
                token,
                &route.verify_key,
                &route.principal,
                audience,
                now,
            )
            .is_ok()
        });
    if !authorized {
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
