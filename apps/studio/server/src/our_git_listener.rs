//! A second listener that serves only `/git/`, on the address of this machine that thread
//! sandboxes reach: the container runtime's bridge, named by `STUDIO_GIT_LISTEN`. A local
//! installation's Studio listens on loopback, which a sandbox cannot reach, and Our Git's
//! delivery credential may only go to a private address. Every request here passes the same
//! Git checks as `/git/` on Studio's own listener; every other path answers 404.
//!
//! Only an RFC 1918 or unique-local address is accepted: never a wildcard, loopback or
//! link-local one, so the listener cannot open Studio to every network of the machine.
use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use std::net::{IpAddr, SocketAddr};

const SETTING: &str = "STUDIO_GIT_LISTEN";

/// The configured listen address, or `None` when the setting is unset. An address Studio
/// may not use is logged and ignored, so Studio still starts without the listener.
pub fn address() -> Option<SocketAddr> {
    let value = studio_core::env::var(SETTING)
        .ok()
        .filter(|value| !value.is_empty())?;
    match parse(&value) {
        Ok(address) => Some(address),
        Err(reason) => {
            tracing::warn!(setting = SETTING, value = %value, "{reason}");
            None
        }
    }
}

/// `ip:port` on a private address of this machine.
pub fn parse(value: &str) -> Result<SocketAddr, &'static str> {
    let address: SocketAddr = value
        .parse()
        .map_err(|_| "The Git listener needs an address and port, such as 192.168.139.3:17411.")?;
    let private = match address.ip() {
        IpAddr::V4(ip) => ip.is_private(),
        IpAddr::V6(ip) => ip.is_unique_local(),
    };
    if !private || address.port() == 0 {
        return Err(
            "The Git listener needs a private address of this machine with a port; Studio does not open Git on a wildcard, loopback, link-local or public address.",
        );
    }
    Ok(address)
}

/// Start serving `app`'s `/git/` routes on the configured address, until `stop` resolves.
/// Without the setting, or when the address cannot be bound, Studio runs without it.
pub fn start(
    app: Router,
    stop: impl std::future::Future<Output = ()> + Send + 'static,
) -> Option<tokio::task::JoinHandle<()>> {
    let address = address()?;
    // A replacement Studio binds the same address before this one stops.
    let listener = match system_service_lifecycle::listener::bind_shared(address) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::warn!(%address, %error, "Studio cannot open the Git listener; thread sandboxes cannot reach Our Git until it can");
            return None;
        }
    };
    tracing::info!(%address, "Studio serves Our Git to thread sandboxes");
    let app = app.layer(middleware::from_fn(only_git));
    Some(tokio::spawn(async move {
        let served = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(stop)
        .await;
        if let Err(error) = served {
            tracing::warn!(%address, %error, "The Git listener stopped");
        }
    }))
}

async fn only_git(request: Request, next: Next) -> Response {
    if git_path(request.uri().path()) {
        next.run(request).await
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

fn git_path(path: &str) -> bool {
    path == "/git" || path.starts_with("/git/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_private_address_with_a_port_is_accepted() {
        for good in [
            "192.168.139.3:17411",
            "172.17.0.1:17411",
            "10.0.0.2:1",
            "[fd00::1]:17411",
        ] {
            assert!(parse(good).is_ok(), "{good}");
        }
        for bad in [
            "0.0.0.0:17411",
            "127.0.0.1:17411",
            "169.254.1.1:17411",
            "8.8.8.8:17411",
            "100.64.0.1:17411",
            "[::]:17411",
            "[::1]:17411",
            "[fe80::1]:17411",
            "192.168.139.3:0",
            "192.168.139.3",
            "bridge100:17411",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_git_paths_pass() {
        for path in ["/git", "/git/", "/git/team/app.git/info/refs"] {
            assert!(git_path(path), "{path}");
        }
        for path in [
            "/",
            "/api/v1/projects",
            "/mcp",
            "/gitx",
            "/internal/git",
            "/oauth/token",
        ] {
            assert!(!git_path(path), "{path}");
        }
    }

    #[tokio::test]
    async fn every_other_path_answers_not_found() {
        use axum::{body::Body, routing::get};
        use tower::ServiceExt;
        let app = Router::new()
            .route("/git/{*rest}", get(|| async { "git" }))
            .route("/api/v1/projects", get(|| async { "projects" }))
            .layer(middleware::from_fn(only_git));
        let status = |path: &'static str| {
            let app = app.clone();
            async move {
                app.oneshot(Request::get(path).body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        assert_eq!(status("/git/team/app.git/info/refs").await, StatusCode::OK);
        assert_eq!(status("/api/v1/projects").await, StatusCode::NOT_FOUND);
    }
}
