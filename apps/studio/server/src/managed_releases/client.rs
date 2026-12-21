use crate::error::{AppError, AppResult};
use reqwest::Url;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock, time::Duration};
use studio_core::credentials::Credentials;
use uuid::Uuid;

// The transport carries no credentials; clones share DNS and keep-alive pools.
static HTTP: LazyLock<Result<reqwest::Client, reqwest::Error>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
});

pub(crate) struct Client {
    http: reqwest::Client,
    endpoint: Url,
    token: String,
    pub(crate) tenant: String,
    pub(crate) project: String,
    pub(crate) configuration_editable: bool,
}

fn unavailable() -> AppError {
    AppError::Unavailable("Managed Releases is unavailable. Try again later.".into())
}

impl Client {
    pub(crate) fn configured(org: Uuid, tenant: &str, project: &str) -> AppResult<Option<Self>> {
        let Ok(endpoint) = studio_core::env::var("STUDIO_MANAGED_RELEASES_URL") else {
            return Ok(None);
        };
        let Some(token) = token_for(org, tenant, project)? else {
            return Ok(None);
        };
        let grants = backend_credentials()?;
        if let Some(scope) = grants
            .get(project)
            .and_then(|grant| grant.releases_scope.as_ref())
        {
            let mut client = Self::new(&endpoint, &scope.tenant_id, &scope.project_id, &token)?;
            client.configuration_editable = false;
            return Ok(Some(client));
        }
        Self::new(&endpoint, tenant, project, &token).map(Some)
    }

    pub(crate) fn preparation_scope(
        org: Uuid,
        tenant: &str,
        project: &str,
    ) -> AppResult<Option<Self>> {
        let Some(endpoint) = preparation_base() else {
            return Ok(None);
        };
        let token = match preparation_token() {
            Some(token) => token,
            None => match token_for(org, tenant, project)? {
                Some(token) => token,
                None => return Ok(None),
            },
        };
        Self::new(&endpoint, tenant, project, &token).map(Some)
    }

    fn new(base: &str, tenant: &str, project: &str, token: &str) -> AppResult<Self> {
        if [tenant, project].iter().any(|value| {
            value.is_empty() || value.len() > 256 || value.chars().any(char::is_control)
        }) {
            return Err(unavailable());
        }
        let mut endpoint = Url::parse(base).map_err(|_| unavailable())?;
        if !matches!(endpoint.scheme(), "https" | "http")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(unavailable());
        }
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .pop_if_empty()
            .extend(["v1", "managed", tenant, project]);
        let http = HTTP.as_ref().map_err(|_| unavailable())?.clone();
        Ok(Self {
            http,
            endpoint,
            token: token.into(),
            tenant: tenant.into(),
            project: project.into(),
            configuration_editable: true,
        })
    }

    pub(crate) async fn get(&self, resource: &str) -> AppResult<Value> {
        self.get_segments(&[resource]).await
    }

    pub(crate) async fn get_segments(&self, segments: &[&str]) -> AppResult<Value> {
        self.get_query(segments, &[]).await
    }

    pub(crate) async fn get_query(
        &self,
        segments: &[&str],
        query: &[(&str, &str)],
    ) -> AppResult<Value> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .extend(segments);
        let mut response = self
            .http
            .get(endpoint)
            .bearer_auth(&self.token)
            .query(query)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if body.len().saturating_add(chunk.len()) > 8 * 1024 * 1024 {
                return Err(unavailable());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| unavailable())
    }
}

/// Releases did not take a preparation request, with the HTTP status when it answered.
/// The status does not say whether the same request can succeed later: Releases
/// answers 502 for a preparation it will never take and 400 when its store is busy.
/// A 502 from a newer Releases names why it could not verify the source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct NotTaken {
    pub(crate) status: Option<u16>,
    /// The `reason` of a `source_unverified` refusal, when Releases sent one.
    pub(crate) reason: Option<String>,
}

/// The reason Releases gives when the branch tip moved after Studio read it.
const MOVED_TIP: &str = "no longer the selected branch tip";

impl NotTaken {
    #[cfg(test)]
    pub(crate) fn answered(status: u16) -> Self {
        Self {
            status: Some(status),
            reason: None,
        }
    }

    /// Whether Releases refused because the branch tip moved after Studio read it.
    /// `None` when it cannot say: a 502 from an older Releases that names no reason.
    pub(crate) fn tip_moved(&self) -> Option<bool> {
        match (self.status, &self.reason) {
            (Some(502), Some(reason)) => Some(reason.contains(MOVED_TIP)),
            (Some(502), None) => None,
            _ => Some(false),
        }
    }
}

impl std::fmt::Display for NotTaken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.status, &self.reason) {
            (Some(status), Some(reason)) => write!(
                formatter,
                "Releases did not take the request ({status}: {reason})"
            ),
            (Some(status), None) => {
                write!(formatter, "Releases did not take the request ({status})")
            }
            (None, _) => formatter.write_str("Releases did not answer the request"),
        }
    }
}

/// The reason in a refusal body `{error:"source_unverified",reason}`. Releases bounds
/// it and never puts a credential or a URL query in it.
async fn refusal_reason(mut response: reqwest::Response) -> Option<String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > 4096 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let refusal: Value = serde_json::from_slice(&body).ok()?;
    if refusal["error"] != "source_unverified" {
        return None;
    }
    refusal["reason"].as_str().map(str::to_owned)
}

fn preparation_base() -> Option<String> {
    studio_core::env::var("STUDIO_DEPENDENCY_PREPARATION_URL")
        .or_else(|_| studio_core::env::var("STUDIO_MANAGED_RELEASES_URL"))
        .ok()
}

impl Client {
    /// Submit a preparation without changing application release settings.
    pub(crate) async fn prepare(&self, request: &Value) -> Result<Value, NotTaken> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| NotTaken::default())?
            .push("preparations");
        let response = self
            .http
            .post(endpoint)
            .bearer_auth(&self.token)
            .json(request)
            .send()
            .await
            .map_err(|_| NotTaken::default())?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            return Err(NotTaken {
                status: Some(status),
                reason: refusal_reason(response).await,
            });
        }
        response.json().await.map_err(|_| NotTaken::default())
    }

    /// Retire one slot, or every slot of one repository when `slot` is `None`.
    pub(crate) async fn retire_preparation(
        &self,
        repository: &str,
        slot: Option<(&str, &str, &str)>,
    ) -> AppResult<()> {
        let mut query = vec![("repository_id", repository)];
        if let Some((workspace, ecosystem, platform)) = slot {
            query.extend([
                ("workspace", workspace),
                ("ecosystem", ecosystem),
                ("platform", platform),
            ]);
        }
        self.remove_preparations(&query).await
    }

    /// Retire every slot of this project.
    pub(crate) async fn retire_preparations(&self) -> AppResult<()> {
        self.remove_preparations(&[]).await
    }

    async fn remove_preparations(&self, query: &[(&str, &str)]) -> AppResult<()> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .push("preparations");
        if !query.is_empty() {
            endpoint.query_pairs_mut().extend_pairs(query);
        }
        let response = self
            .http
            .delete(endpoint)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(unavailable())
        }
    }

    /// The installation's preparation service identity for one scope. `None` when this
    /// installation has no preparation service token: project tokens name their own scope.
    pub(crate) fn preparation_service(tenant: &str, project: &str) -> AppResult<Option<Self>> {
        let (Some(base), Some(token)) = (preparation_base(), preparation_token()) else {
            return Ok(None);
        };
        Self::new(&base, tenant, project, &token).map(Some)
    }

    /// Every scope (tenant, project) that holds a preparation slot in this installation's
    /// preparation service. `None` when there is no preparation service token.
    pub(crate) async fn preparation_scopes() -> AppResult<Option<Vec<(String, String)>>> {
        // The scope only builds a client; the listing is not scoped.
        let Some(client) = Self::preparation_service("installation", "preparations")? else {
            return Ok(None);
        };
        let mut endpoint = client.endpoint.clone();
        {
            let mut segments = endpoint.path_segments_mut().map_err(|_| unavailable())?;
            segments.pop().pop().push("projects");
        }
        let response = client
            .http
            .get(endpoint)
            .bearer_auth(&client.token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(unavailable());
        }
        let scopes: Vec<Value> = response.json().await.map_err(|_| unavailable())?;
        scopes
            .iter()
            .map(|scope| {
                Some((
                    scope["tenant_id"].as_str()?.to_owned(),
                    scope["project_id"].as_str()?.to_owned(),
                ))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(unavailable)
            .map(Some)
    }

    pub(crate) async fn configure(&self, configuration: &Value) -> AppResult<()> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .push("configuration");
        let response = self
            .http
            .put(endpoint)
            .bearer_auth(&self.token)
            .json(configuration)
            .send()
            .await
            .map_err(|_| unavailable())?;
        match response.status() {
            reqwest::StatusCode::NO_CONTENT => Ok(()),
            reqwest::StatusCode::CONFLICT => Err(AppError::Conflict(
                "Release settings changed. Reload before saving.".into(),
            )),
            _ => Err(unavailable()),
        }
    }
}

pub(super) fn digest_header(digest: &str) -> AppResult<&'static str> {
    match digest.len() {
        96 => Ok("x-content-sha384"),
        64 => Ok("x-content-sha256"),
        _ => Err(AppError::NotFound),
    }
}

impl Client {
    pub(crate) async fn artifact(
        &self,
        build: &str,
        digest: &str,
    ) -> AppResult<(reqwest::Response, u64)> {
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| unavailable())?
            .extend(["builds", build, "artifacts", digest]);
        let response = self
            .http
            .get(endpoint)
            .timeout(Duration::from_secs(300))
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(AppError::NotFound);
        }
        if response.status() != reqwest::StatusCode::OK
            || response
                .headers()
                .get(digest_header(digest)?)
                .and_then(|value| value.to_str().ok())
                != Some(digest)
        {
            return Err(unavailable());
        }
        let size = response
            .content_length()
            .filter(|size| *size <= 2 * 1024 * 1024 * 1024)
            .ok_or_else(unavailable)?;
        Ok((response, size))
    }
}

/// Trusted installation service secret, never forwarded to coding threads.
pub(crate) fn preparation_token() -> Option<String> {
    studio_core::env::var("STUDIO_DEPENDENCY_PREPARATION_TOKEN")
        .ok()
        .filter(|token| token.len() >= 32)
}

/// Installation enrollment remains limited to explicitly configured organizations.
pub(crate) fn token_for(org: Uuid, tenant: &str, project: &str) -> AppResult<Option<String>> {
    let grants = backend_credentials()?;
    if let Some(grant) = grants.get(project) {
        if grant.organization_id != org || grant.tenant_id != tenant {
            return Err(AppError::Forbidden);
        }
        return Ok(grant
            .releases_token
            .clone()
            .filter(|token| !token.is_empty()));
    }
    if tenant != org.to_string() || Uuid::parse_str(project).is_err() {
        return Ok(None);
    }
    let organizations: Vec<Uuid> = serde_json::from_str(
        &studio_core::env::var("STUDIO_MANAGED_RELEASES_ORGANIZATIONS")
            .unwrap_or_else(|_| "[]".into()),
    )
    .map_err(|_| unavailable())?;
    if !organizations.contains(&org) {
        return Ok(None);
    }
    Ok(studio_core::env::var("STUDIO_MANAGED_RELEASES_TOKEN")
        .ok()
        .filter(|token| token.len() >= 32))
}

fn backend_credentials() -> AppResult<HashMap<String, Credentials>> {
    serde_json::from_str(
        &studio_core::env::var("STUDIO_BACKEND_CREDENTIALS_JSON").unwrap_or_else(|_| "{}".into()),
    )
    .map_err(|_| unavailable())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_artifact_returns_headers_and_chunks_without_buffering() {
        use axum::{Router, body::Body, response::Response, routing::get};
        use futures::StreamExt;

        let digest = "a".repeat(96);
        let size = 257 * 1024 * 1024;
        let expected_digest = digest.clone();
        let app = Router::new().route(
            "/v1/managed/tenant/project/builds/build/artifacts/{digest}",
            get(move || async move {
                let chunks =
                    futures::stream::once(async { Ok::<_, std::io::Error>(vec![1_u8; 65_536]) })
                        .chain(futures::stream::pending());
                Response::builder()
                    .header("content-length", size)
                    .header("x-content-sha384", expected_digest)
                    .body(Body::from_stream(chunks))
                    .unwrap()
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new(&endpoint, "tenant", "project", "fixture").unwrap();
        let (mut response, reported_size) =
            tokio::time::timeout(Duration::from_secs(5), client.artifact("build", &digest))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(reported_size, size);
        let first = response.chunk().await.unwrap().unwrap();
        assert!(!first.is_empty() && first.len() <= 65_536);
        server.abort();
    }

    #[tokio::test]
    async fn a_preparation_releases_did_not_take_reports_its_status() {
        use axum::{
            Json, Router,
            extract::RawQuery,
            http::StatusCode,
            routing::{get, post},
        };
        use serde_json::json;

        let app = Router::new()
            .route(
                "/v1/managed/tenant/too-large/preparations",
                post(|| async { StatusCode::BAD_REQUEST }),
            )
            .route(
                "/v1/managed/tenant/tip-moved/preparations",
                post(|| async {
                    (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({"error":"source_unverified","message":"later",
                            "reason":"preparation source is no longer the selected branch tip","broker_status":null})),
                    )
                }),
            )
            .route(
                "/v1/managed/tenant/unreachable/preparations",
                post(|| async {
                    (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({"error":"source_unverified","message":"later",
                            "reason":"source credential broker denied this source (HTTP 404 from /scope)","broker_status":404})),
                    )
                }),
            )
            .route(
                "/v1/managed/tenant/older/preparations",
                post(|| async { StatusCode::BAD_GATEWAY }),
            )
            .route(
                "/v1/managed/tenant/project/preparations",
                post(|| async { Json(json!({"id":"build"})) }).delete(
                    |RawQuery(query): RawQuery| async move {
                        // The whole project is retired with no selector at all.
                        if query.is_none() {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::BAD_REQUEST
                        }
                    },
                ),
            )
            .route(
                "/v1/managed/projects",
                get(|| async { Json(json!([{"tenant_id":"tenant","project_id":"project"}])) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = |project| Client::new(&endpoint, "tenant", project, "fixture").unwrap();
        let request = json!({});
        let too_large = client("too-large").prepare(&request).await.unwrap_err();
        assert_eq!(too_large, NotTaken::answered(400));
        assert_eq!(too_large.tip_moved(), Some(false));
        let moved = client("tip-moved").prepare(&request).await.unwrap_err();
        assert_eq!(moved.status, Some(502));
        assert_eq!(moved.tip_moved(), Some(true));
        let unreachable = client("unreachable").prepare(&request).await.unwrap_err();
        assert_eq!(unreachable.tip_moved(), Some(false));
        assert!(unreachable.to_string().contains("broker denied"));
        // An older Releases names no reason: whether the tip moved is not known.
        let older = client("older").prepare(&request).await.unwrap_err();
        assert_eq!(older, NotTaken::answered(502));
        assert_eq!(older.tip_moved(), None);
        // No Releases at this address at all.
        let nowhere = Client::new("http://127.0.0.1:9", "tenant", "project", "fixture").unwrap();
        assert_eq!(
            nowhere.prepare(&request).await.unwrap_err(),
            NotTaken::default()
        );
        assert_eq!(
            client("project").prepare(&request).await.unwrap()["id"],
            "build"
        );
        client("project").retire_preparations().await.unwrap();
        server.abort();
    }

    #[test]
    fn managed_endpoint_keeps_scope_in_encoded_path_segments() {
        let client = Client::new(
            "https://example.test/private/",
            "tenant/one",
            "project",
            "fixture",
        )
        .unwrap();
        assert_eq!(
            client.endpoint.as_str(),
            "https://example.test/private/v1/managed/tenant%2Fone/project"
        );
        assert!(Client::new("https://token@example.test", "tenant", "project", "fixture").is_err());
        assert!(Client::new("https://example.test", "", "project", "fixture").is_err());
        assert!(Client::new("https://example.test", "tenant", "", "fixture").is_err());
        assert!(
            Client::new(
                "https://example.test?token=secret",
                "tenant",
                "project",
                "fixture"
            )
            .is_err()
        );
    }
}
