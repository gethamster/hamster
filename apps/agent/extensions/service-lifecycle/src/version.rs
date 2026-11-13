//! `GET /version`: which component, built from which source, in which process.
use serde::Serialize;
use std::sync::OnceLock;
use uuid::Uuid;

/// What a service says about itself. An updater compares `instance` to tell the next
/// process from the one it replaces; release assembly compares `source_commit`.
#[derive(Clone, Debug, Serialize)]
pub struct Version {
    pub component: &'static str,
    /// The source commit this process was built from, when the build recorded one.
    pub source_commit: Option<String>,
    /// New for every process start.
    pub instance: Uuid,
    /// The interface levels this build serves and speaks, keyed by interface name.
    /// Filled from `contracts/interfaces.json`; empty until that declaration exists.
    pub interfaces: serde_json::Map<String, serde_json::Value>,
}

static INSTANCE: OnceLock<Uuid> = OnceLock::new();

/// This process's instance ID. Every header and body that names the instance uses it.
pub fn instance() -> Uuid {
    *INSTANCE.get_or_init(Uuid::new_v4)
}

/// The source commit of the running executable: the `<executable>.revision` file a
/// release build writes beside it, else `compiled` (a build that stamps the commit at
/// compile time), else the `SYSTEM_SOURCE_COMMIT` environment variable.
///
/// Read it once at startup: an executable replaced in place while this process runs
/// must not make it report its successor's commit.
pub fn source_commit(compiled: Option<&str>) -> Option<String> {
    let sidecar = std::env::current_exe().ok().and_then(|executable| {
        let mut path = executable.into_os_string();
        path.push(".revision");
        std::fs::read_to_string(path).ok()
    });
    let environment = std::env::var("SYSTEM_SOURCE_COMMIT").ok();
    resolve([sidecar.as_deref(), compiled, environment.as_deref()])
}

fn resolve<const N: usize>(candidates: [Option<&str>; N]) -> Option<String> {
    candidates
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| {
            !value.is_empty()
                && value.len() <= 128
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
        .map(str::to_owned)
}

impl Version {
    /// This process's identity, with the commit resolved by [`source_commit`].
    pub fn of(component: &'static str, compiled: Option<&str>) -> Self {
        Self {
            component,
            source_commit: source_commit(compiled),
            instance: instance(),
            interfaces: serde_json::Map::new(),
        }
    }
}

/// A router that answers `GET /version` with `version`. It takes no authentication:
/// the answer names nothing a caller of the service's other routes cannot already see.
pub fn route<S: Clone + Send + Sync + 'static>(version: Version) -> axum::Router<S> {
    let version = std::sync::Arc::new(version);
    axum::Router::new().route(
        "/version",
        axum::routing::get(move || {
            let version = version.clone();
            async move { axum::Json((*version).clone()) }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn version_names_the_component_commit_and_process() {
        let version = Version {
            source_commit: Some("0123abc".into()),
            ..Version::of("example", None)
        };
        let response = route::<()>(version)
            .oneshot(
                axum::http::Request::get("/version")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["component"], "example");
        assert_eq!(body["source_commit"], "0123abc");
        assert_eq!(body["instance"], instance().to_string());
        assert_eq!(body["interfaces"], serde_json::json!({}));
    }

    #[test]
    fn the_first_usable_commit_wins_and_junk_is_ignored() {
        assert_eq!(
            resolve([Some(" abc123\n"), Some("def456")]).as_deref(),
            Some("abc123")
        );
        assert_eq!(
            resolve([Some(""), Some("def456")]).as_deref(),
            Some("def456")
        );
        assert_eq!(resolve([Some("not a commit; rm -rf"), None]), None);
        assert_eq!(resolve([None, None]), None);
    }
}
