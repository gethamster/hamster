//! One-use endpoint grants: Studio authorizes; the broker alone redeems the key.
use crate::proto::openshell::v1::{
    GetProviderCredentialsRequest, GetProviderProfileRequest, GetProviderRequest,
};
use crate::{
    ApiError, App,
    provision::{admin_client_for, scope},
    runtime::Runtime,
    store::{Binding, Caller},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use prost::Message;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Grants {
    pending: Mutex<HashMap<String, Grant>>,
    gateway: tokio::sync::OnceCell<
        crate::proto::openshell::v1::open_shell_client::OpenShellClient<tonic::transport::Channel>,
    >,
}
struct Grant {
    binding: Binding,
    registration: crate::store::Registration,
    provider: String,
    expires: Instant,
}
fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn current(app: &App, grant: &Grant) -> Result<(), ApiError> {
    if app
        .store
        .binding(&grant.binding.tenant_id)
        .map_err(|_| UNAVAILABLE)?
        .as_ref()
        != Some(&grant.binding)
        || app
            .store
            .registration(&grant.binding.tenant_id)
            .map_err(|_| UNAVAILABLE)?
            .as_ref()
            != Some(&grant.registration)
    {
        return Err(REFUSED);
    }
    Ok(())
}

pub(crate) fn router() -> axum::Router<App> {
    axum::Router::new()
        .route(
            "/v1/model-credentials/capabilities",
            axum::routing::get(capabilities),
        )
        .route("/v1/model-credentials", axum::routing::post(issue))
        .route("/v1/model-credentials/redeem", axum::routing::post(redeem))
        .layer(axum::extract::DefaultBodyLimit::max(16384))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
}

const REFUSED: ApiError = ApiError(StatusCode::FORBIDDEN, "endpoint_credential_refused");
const UNAVAILABLE: ApiError = ApiError(StatusCode::BAD_GATEWAY, "endpoint_credential_unavailable");

async fn studio(app: &App, headers: &HeaderMap) -> Result<Binding, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, headers, "model_credentials")
        .await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| UNAVAILABLE)?
        .ok_or(REFUSED)?;
    if caller != Caller::Studio {
        return Err(REFUSED);
    }
    Ok(binding)
}

pub(crate) async fn capabilities(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    studio(&app, &headers).await?;
    Ok(Json(json!({"openaiCompatible":true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Export {
    provider: String,
}

pub(crate) async fn issue(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Export>,
) -> Result<impl IntoResponse, ApiError> {
    let binding = studio(&app, &headers).await?;
    let id = system_provider_library::connection_id(&input.provider).ok_or(REFUSED)?;
    let (window, limit) = crate::limits::model_credentials_budget(&binding.tenant_id);
    let _permit = app.limits.admit(&window, limit).await?;
    let registration = app
        .store
        .registration(&binding.tenant_id)
        .map_err(|_| UNAVAILABLE)?
        .ok_or(REFUSED)?;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let now = Instant::now();
    let mut grants = app
        .model_credentials
        .pending
        .lock()
        .map_err(|_| UNAVAILABLE)?;
    grants.retain(|_, grant| grant.expires > now);
    if grants.len() >= 4096
        || grants
            .values()
            .filter(|grant| grant.binding.tenant_id == binding.tenant_id)
            .count()
            >= 64
    {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "endpoint_grants_full",
        ));
    }
    tracing::info!(tenant = %binding.tenant_id, profile = %system_provider_library::profile_name(id), outcome = "issued", "endpoint_credential_grant");
    grants.insert(
        digest(&token),
        Grant {
            binding,
            registration,
            provider: input.provider,
            expires: now + Duration::from_secs(30),
        },
    );
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"grant":token,"expiresIn":30})),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Redemption {
    grant: String,
}

pub(crate) async fn redeem(
    State(app): State<App>,
    Json(input): Json<Redemption>,
) -> Result<impl IntoResponse, ApiError> {
    if input.grant.len() != 64 {
        return Err(REFUSED);
    }
    // Consume first: concurrent redeemers, a failed export and retries cannot reuse authority.
    let grant = app
        .model_credentials
        .pending
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .remove(&digest(&input.grant))
        .ok_or(REFUSED)?;
    if grant.expires <= Instant::now() {
        return Err(REFUSED);
    }
    current(&app, &grant)?;
    let binding = &grant.binding;
    let id = system_provider_library::connection_id(&grant.provider).ok_or(REFUSED)?;
    let (window, limit) = crate::limits::model_credentials_budget(&binding.tenant_id);
    let _permit = app.limits.admit(&window, limit).await?;
    let app = app.for_tenant(&binding.tenant_id)?;
    let result = async {
        // The primary gateway owns the credential. A standard secondary has only references.
        let mut gateway = app
            .model_credentials
            .gateway
            .get_or_try_init(|| admin_client_for(&app, Runtime::Docker))
            .await?
            .clone();
        let workspace = scope(&binding.workspace_id);
        let mut profile = gateway
            .get_provider_profile(GetProviderProfileRequest {
                id: system_provider_library::profile_name(id),
                workspace_scope: workspace.clone(),
            })
            .await
            .map_err(|_| UNAVAILABLE)?
            .into_inner()
            .profile
            .ok_or(REFUSED)?;
        if profile
            .annotations
            .get("system.library")
            .map(String::as_str)
            != Some("openai-compatible")
        {
            return Err(REFUSED);
        }
        profile.resource_version = 0;
        profile.source.clear();
        profile.scope.clear();
        system_provider_library::wire::validate_profile_for_scope(
            &profile.encode_to_vec(),
            app.config.provider_execution_scope,
        )
        .map_err(|_| REFUSED)?;
        let provider = gateway
            .get_provider(GetProviderRequest {
                name: grant.provider.clone(),
                workspace_scope: workspace.clone(),
            })
            .await
            .map_err(|_| UNAVAILABLE)?
            .into_inner()
            .provider
            .ok_or(REFUSED)?;
        if provider.r#type != system_provider_library::profile_name(id)
            || provider.profile_workspace != binding.workspace_id
        {
            return Err(REFUSED);
        }
        let mut values = gateway
            .get_provider_credentials(GetProviderCredentialsRequest {
                name: grant.provider.clone(),
                workspace_scope: workspace,
                credential_keys: vec!["OPENAI_API_KEY".into()],
                minimum_remaining_lifetime: Some(prost_types::Duration {
                    seconds: 300,
                    nanos: 0,
                }),
            })
            .await
            .map_err(|_| UNAVAILABLE)?
            .into_inner()
            .credentials;
        let value = values.remove("OPENAI_API_KEY").ok_or(UNAVAILABLE)?;
        if value.value.is_empty() || value.value.len() > 8192 {
            return Err(UNAVAILABLE);
        }
        // Enrollment may have been revoked during the gateway call.
        current(&app, &grant)?;
        Ok(Json(json!({"apiKey":value.value})))
    };
    let result = tokio::time::timeout(Duration::from_secs(5), result)
        .await
        .map_err(|_| UNAVAILABLE)
        .and_then(|value| value);
    tracing::info!(tenant = %binding.tenant_id, profile = %system_provider_library::profile_name(id), outcome = if result.is_ok() { "exported" } else { "refused" }, "endpoint_credential_export");
    Ok(([(header::CACHE_CONTROL, "no-store")], result?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::openshell::{datamodel::v1::Provider, v1::ProviderProfile};
    use crate::test_fixture::{fixture, mint, register};
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn endpoint_export_is_studio_only_tenant_scoped_and_profile_bound() {
        let fixture = fixture().await;
        register(&fixture, "tenant-a");
        register(&fixture, "tenant-b");
        let id = "0123456789abcdef0123456789abcdef";
        let name = system_provider_library::connection_name(id);
        let profile_name = system_provider_library::profile_name(id);
        let resolved = system_provider_library::resolve_for_scope(
            "openai-compatible",
            "api-key",
            id,
            &[("endpoint".into(), "https://models.example/v1".into())].into(),
            fixture.app.config.provider_execution_scope,
        )
        .expect("valid credential fixture");
        let profile = ProviderProfile::decode(
            system_provider_library::wire::encode("ProviderProfile", &resolved.profile)
                .expect("valid credential fixture")
                .as_slice(),
        )
        .expect("valid credential fixture");
        fixture
            .state
            .profiles
            .lock()
            .await
            .insert(format!("docker/tenant-a/{profile_name}"), profile);
        fixture.state.providers.lock().await.insert(
            format!("docker/tenant-a/{name}"),
            Provider {
                r#type: profile_name.clone(),
                profile_workspace: "tenant-a".into(),
                credentials: [("OPENAI_API_KEY".into(), "endpoint-export-fixture".into())].into(),
                ..Default::default()
            },
        );
        let app = crate::router(fixture.app.clone());
        // Studio caches its identity token; keep token minting outside measured calls.
        let tokens: HashMap<_, _> = ["studio:tenant-a", "studio:tenant-b", "tenant:tenant-a"]
            .into_iter()
            .map(|subject| (subject, mint(&fixture.state, subject)))
            .collect();
        let call = async |subject: &str, body: Value| {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/v1/model-credentials")
                        .header("authorization", format!("Bearer {}", tokens[subject]))
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .expect("valid credential fixture"),
                )
                .await
                .expect("valid credential fixture");
            let status = response.status();
            let cache = response.headers().get(header::CACHE_CONTROL).cloned();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("valid credential fixture")
                .to_bytes();
            (
                status,
                cache,
                String::from_utf8(bytes.to_vec()).expect("valid credential fixture"),
            )
        };
        let redeem = async |grant: &str| {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/v1/model-credentials/redeem")
                        .header("content-type", "application/json")
                        .body(Body::from(json!({"grant":grant}).to_string()))
                        .expect("valid credential fixture"),
                )
                .await
                .expect("valid credential fixture");
            let status = response.status();
            let cache = response.headers().get(header::CACHE_CONTROL).cloned();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("valid credential fixture")
                .to_bytes();
            (
                status,
                cache,
                serde_json::from_slice::<Value>(&bytes).expect("valid credential fixture"),
            )
        };
        let issued = async |tenant: &str| {
            let (status, cache, body) =
                call(&format!("studio:{tenant}"), json!({"provider":name})).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(cache.expect("valid credential fixture"), "no-store");
            assert!(!body.contains("endpoint-export-fixture"));
            serde_json::from_str::<Value>(&body).expect("valid credential fixture")["grant"]
                .as_str()
                .expect("valid credential fixture")
                .to_owned()
        };
        let grant = issued("tenant-a").await;
        let (status, cache, body) = redeem(&grant).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(cache.expect("valid credential fixture"), "no-store");
        assert_eq!(body["apiKey"], "endpoint-export-fixture");
        let replay = redeem(&grant).await;
        assert_eq!(replay.0, StatusCode::FORBIDDEN);
        assert_eq!(replay.1.expect("no-store error response"), "no-store");
        for (subject, input) in [
            ("tenant:tenant-a", json!({"provider":name})),
            (
                "studio:tenant-a",
                json!({"provider":name,"workspace":"tenant-b"}),
            ),
            (
                "studio:tenant-a",
                json!({"provider":name,"key":"OTHER_SECRET"}),
            ),
            ("studio:tenant-a", json!({"provider":"hosted-vertex"})),
        ] {
            let (status, _, body) = call(subject, input).await;
            assert_ne!(status, StatusCode::OK);
            assert!(!body.contains("endpoint-export-fixture"));
        }
        let grant = issued("tenant-b").await;
        assert_ne!(redeem(&grant).await.0, StatusCode::OK);
        let grant = issued("tenant-a").await;
        fixture
            .app
            .model_credentials
            .pending
            .lock()
            .expect("valid credential fixture")
            .get_mut(&digest(&grant))
            .expect("valid credential fixture")
            .expires = Instant::now();
        assert_eq!(redeem(&grant).await.0, StatusCode::FORBIDDEN);
        let grant = issued("tenant-a").await;
        fixture
            .state
            .providers
            .lock()
            .await
            .get_mut(&format!("docker/tenant-a/{name}"))
            .expect("valid credential fixture")
            .credentials
            .insert("OPENAI_API_KEY".into(), "rotated-fixture".into());
        assert_eq!(redeem(&grant).await.2["apiKey"], "rotated-fixture");
        let grant = issued("tenant-a").await;
        fixture
            .state
            .providers
            .lock()
            .await
            .remove(&format!("docker/tenant-a/{name}"));
        assert_ne!(redeem(&grant).await.0, StatusCode::OK);
        let grant = issued("tenant-a").await;
        fixture.app.store.remove("tenant-a").expect("revoke tenant");
        assert_eq!(redeem(&grant).await.0, StatusCode::FORBIDDEN);
    }
}
