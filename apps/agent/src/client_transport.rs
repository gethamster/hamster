//! Process-local connection pools. Identity and authorization stay on each request.
use std::{sync::OnceLock, time::Duration};

fn shared(
    pool: &'static OnceLock<Result<reqwest::Client, String>>,
    timeout: Duration,
    connect: Option<Duration>,
) -> anyhow::Result<reqwest::Client> {
    pool.get_or_init(|| {
        let started = std::time::Instant::now();
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(timeout);
        if let Some(connect) = connect {
            builder = builder.connect_timeout(connect);
        }
        let result = builder
            .build()
            .map_err(|_| "Studio HTTP transport could not be initialized".to_owned());
        tracing::info!(target: "system_timing", phase="transport_created",
            timeout_ms=timeout.as_millis() as u64, success=result.is_ok(),
            elapsed_ms=started.elapsed().as_secs_f64()*1000.0);
        result
    })
    .clone()
    .map_err(anyhow::Error::msg)
}

pub(crate) fn scoped() -> anyhow::Result<reqwest::Client> {
    static POOL: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    shared(&POOL, Duration::from_secs(75), Some(Duration::from_secs(5)))
}

pub(crate) fn broker() -> anyhow::Result<reqwest::Client> {
    static POOL: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    shared(&POOL, Duration::from_secs(30), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::{ConnectInfo, State},
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::get,
    };
    use std::{
        net::SocketAddr,
        sync::{Arc, Mutex},
    };

    #[tokio::test]
    async fn reuses_connections_without_reusing_request_identity_or_following_redirects() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        type SeenRequests = Arc<Mutex<Vec<(SocketAddr, String)>>>;
        async fn receive(
            State(seen): State<SeenRequests>,
            ConnectInfo(peer): ConnectInfo<SocketAddr>,
            headers: HeaderMap,
        ) -> &'static str {
            seen.lock()
                .unwrap()
                .push((peer, headers["authorization"].to_str().unwrap().to_owned()));
            "ok"
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/", get(receive))
            .route(
                "/redirect",
                get(|| async { (StatusCode::FOUND, [("location", "/")]).into_response() }),
            )
            .with_state(seen.clone());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        for identity in ["synthetic-one", "synthetic-two"] {
            scoped()
                .unwrap()
                .get(format!("http://{address}/"))
                .bearer_auth(identity)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
        }
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0].0, calls[1].0,
            "new clients share the same TCP connection"
        );
        assert_ne!(calls[0].1, calls[1].1, "identity belongs to the request");
        assert_eq!(
            scoped()
                .unwrap()
                .get(format!("http://{address}/redirect"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FOUND
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "redirects cannot forward identity"
        );
        server.abort();
    }
}
