//! Static dashboard routes for the private Rust web service.
use anyhow::{Context, Result, bail};
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use percent_encoding::percent_decode_str;
use regex::Regex;
use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tower_http::{compression::CompressionLayer, services::ServeDir};

#[derive(Debug, PartialEq)]
pub struct Config {
    pub bind: SocketAddr,
    pub assets: PathBuf,
}

impl Config {
    pub fn parse(args: &[String]) -> Result<Self> {
        let (pairs, remainder) = args.as_chunks::<2>();
        if !remainder.is_empty() {
            bail!("each option requires one value");
        }
        for pair in pairs {
            if !matches!(pair[0].as_str(), "--bind" | "--assets") || pair[1].is_empty() {
                bail!("unknown option or empty value");
            }
            if pairs.iter().filter(|other| other[0] == pair[0]).count() > 1 {
                bail!("each option may appear only once");
            }
        }
        let value = |name| {
            pairs
                .iter()
                .find(|pair| pair[0] == name)
                .map(|pair| pair[1].as_str())
        };
        Ok(Self {
            bind: value("--bind")
                .unwrap_or("127.0.0.1:8765")
                .parse()
                .context("--bind requires an IP:port")?,
            assets: PathBuf::from(value("--assets").unwrap_or("dashboard/dist")),
        })
    }
}

/// Merge these routes with backend API routes when those handlers are available.
/// Missing API endpoints deliberately remain 404, never the dashboard HTML.
pub fn router(assets: &Path) -> Result<Router> {
    let root = assets
        .canonicalize()
        .context("cannot open frontend assets directory (expected index.html)")?;
    let index = root
        .join("index.html")
        .canonicalize()
        .context("frontend build requires index.html")?;
    if !root.is_dir() || !index.is_file() || !index.starts_with(&root) {
        bail!("frontend build requires an index.html file inside the assets directory");
    }
    Ok(Router::new()
        .fallback_service(ServeDir::new(&root))
        .layer(middleware::from_fn_with_state(root, asset_policy))
        .layer(CompressionLayer::new())
        .route("/healthz", get(|| async { StatusCode::NO_CONTENT })))
}

fn allowed_file(path: &str) -> bool {
    if matches!(path, "/" | "/index.html") {
        return true;
    }
    if !path.starts_with("/assets/")
        || path.contains(['\\', '%', '\0'])
        || path[1..]
            .split('/')
            .any(|segment| segment.is_empty() || segment.starts_with('.'))
    {
        return false;
    }
    matches!(
        Path::new(path).extension().and_then(|ext| ext.to_str()),
        Some(
            "js" | "css"
                | "woff"
                | "woff2"
                | "ttf"
                | "otf"
                | "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "svg"
                | "webp"
                | "avif"
                | "ico"
        )
    )
}

async fn asset_policy(State(root): State<PathBuf>, request: Request, next: Next) -> Response {
    let Ok(path) = percent_decode_str(request.uri().path()).decode_utf8() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !allowed_file(&path) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let relative = if path == "/" {
        "index.html"
    } else {
        &path[1..]
    };
    let Ok(file) = tokio::fs::canonicalize(root.join(relative)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !file.starts_with(&root) {
        return StatusCode::NOT_FOUND.into_response();
    }
    static FINGERPRINT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"-[A-Za-z0-9_-]{8,}\.[^.]+$").expect("literal regex"));
    let cache = if path.starts_with("/assets/") && FINGERPRINT.is_match(&path) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    let mut response = next.run(request).await;
    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    }
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_and_explicit_container_bind() {
        assert_eq!(
            Config::parse(&[]).unwrap(),
            Config {
                bind: "127.0.0.1:8765".parse().unwrap(),
                assets: PathBuf::from("dashboard/dist"),
            }
        );
        let args = ["--assets", "/app/assets", "--bind", "0.0.0.0:8080"].map(str::to_owned);
        assert_eq!(
            Config::parse(&args).unwrap(),
            Config {
                bind: "0.0.0.0:8080".parse().unwrap(),
                assets: PathBuf::from("/app/assets"),
            }
        );
        assert!(Config::parse(&["--assets".into(), "".into()]).is_err());
    }

    #[tokio::test]
    async fn static_routes_compose_with_backend_handlers() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("index.html"), "dashboard").unwrap();
        let app = router(root.path())
            .unwrap()
            .merge(Router::new().route("/api/test", get(|| async { "backend" })));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/api/test", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let response = reqwest::Client::new().get(endpoint).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().await.unwrap(), "backend");
        server.abort();
    }

    #[test]
    fn invalid_index_and_directory_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        assert!(router(&root.path().join("missing")).is_err());
        std::fs::create_dir(root.path().join("index.html")).unwrap();
        assert!(router(root.path()).is_err());
    }
}
