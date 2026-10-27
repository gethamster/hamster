//! Explicit unenrolled service mode. No application execution is admitted here.
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    http::{StatusCode, header},
    routing::get,
};
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;

pub(crate) fn selected(value: Option<&str>) -> Result<bool> {
    match value {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(_) => anyhow::bail!("SYSTEM_SETUP_ONLY must be 0 or 1"),
    }
}

fn address(args: &[String]) -> Result<SocketAddr> {
    ensure!(
        args.first().map(String::as_str) == Some("serve"),
        "Unconfigured mode only admits foreground serve"
    );
    let mut host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut port = 8080;
    let mut arguments = args[1..].iter();
    while let Some(argument) = arguments.next() {
        let value = arguments
            .next()
            .context("Setup service argument requires a value")?;
        match argument.as_str() {
            "--host" => host = value.parse().context("Invalid setup service host")?,
            "--port" => port = value.parse().context("Invalid setup service port")?,
            "--app-root" => ensure!(
                Path::new(value).is_absolute(),
                "Application root must be absolute"
            ),
            _ => anyhow::bail!("Unsupported argument in unconfigured mode"),
        }
    }
    ensure!(
        host.is_loopback(),
        "Unconfigured Agent must bind to loopback"
    );
    ensure!(
        port >= 1024,
        "Unconfigured Agent requires an unprivileged port"
    );
    Ok(SocketAddr::new(host, port))
}

fn router() -> Router {
    Router::new()
        .route("/", get(health))
        .route("/healthz", get(health))
        .route("/health", get(health))
        .fallback(|| async {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({"error": "setup_required", "execution_enabled": false})),
            )
        })
}

async fn health() -> (
    [(header::HeaderName, &'static str); 1],
    Json<serde_json::Value>,
) {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"status": "setup_required", "configured": false, "execution_enabled": false})),
    )
}

#[cfg(unix)]
fn shutdown() -> Result<impl Future<Output = ()> + Send + 'static> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
    })
}

#[cfg(not(unix))]
fn shutdown() -> Result<impl Future<Output = ()> + Send + 'static> {
    Ok(async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "setup shutdown signal unavailable");
        }
    })
}

pub(crate) fn run(args: &[String]) -> Result<()> {
    let address = address(args)?;
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?
        .block_on(async {
            let shutdown = shutdown()?;
            let listener = tokio::net::TcpListener::bind(address).await?;
            axum::serve(listener, router())
                .with_graceful_shutdown(shutdown)
                .await?;
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[test]
    fn setup_is_explicit_and_rejects_ambiguous_values() {
        assert!(!selected(None).expect("default"));
        assert!(!selected(Some("0")).expect("off"));
        assert!(selected(Some("1")).expect("on"));
        for value in ["", "true", " 1", "1\n"] {
            assert!(selected(Some(value)).is_err());
        }
    }

    #[test]
    fn only_foreground_loopback_service_arguments_are_admitted() {
        let args = [
            "serve",
            "--host",
            "127.0.0.1",
            "--port",
            "17416",
            "--app-root",
            "/private/app",
        ]
        .map(String::from);
        assert_eq!(
            address(&args).expect("private setup"),
            "127.0.0.1:17416".parse().expect("address")
        );
        for args in [
            vec!["invoke"],
            vec!["worker"],
            vec!["serve", "--host", "0.0.0.0"],
            vec!["serve", "--port", "80"],
            vec!["serve", "--app-root", "relative"],
            vec!["serve", "--unknown", "value"],
        ] {
            assert!(address(&args.into_iter().map(String::from).collect::<Vec<_>>()).is_err());
        }
    }

    #[tokio::test]
    async fn health_identifies_unconfigured_state_and_execution_stays_unavailable() {
        for path in ["/", "/healthz", "/health"] {
            let response = router()
                .oneshot(
                    Request::builder()
                        .uri(path)
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::OK);
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.expect("body"))
                    .expect("json");
            assert_eq!(body["status"], "setup_required");
            assert_eq!(body["execution_enabled"], false);
        }
        for path in ["/api/invoke", "/rpc", "/auth/configure"] {
            let response = router()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(path)
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("response");
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}
