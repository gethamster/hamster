//! Non-secret, operator-enrolled trust metadata consumed by OpenShell.
use crate::{ApiError, App};
use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) async fn registry(State(app): State<App>) -> Result<impl IntoResponse, ApiError> {
    let _guard = app.store.mutation.lock().await;
    let registrations = app.store.principals().map_err(|_| unavailable())?;
    let mut issuers: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    let mut active = false;
    for (tenant, registration) in registrations {
        if app
            .store
            .caller(&registration.principal)
            .map_err(|_| unavailable())?
            .is_none()
        {
            continue;
        }
        if app
            .store
            .binding(&tenant)
            .map_err(|_| unavailable())?
            .is_none()
        {
            continue;
        }
        let (audience, subjects) = issuers
            .entry(registration.principal.issuer().to_owned())
            .or_insert_with(|| (registration.audience.clone(), BTreeSet::new()));
        if audience != &registration.audience {
            return Err(unavailable());
        }
        subjects.insert(registration.principal.subject().to_owned());
        if let Some(owner) = registration.owner_subject {
            subjects.insert(owner);
        }
        active = true;
    }
    if active && app.config.policy_broker() {
        let principal = app.identity.policy_principal();
        let (audience, subjects) = issuers
            .entry(principal.issuer().to_owned())
            .or_insert_with(|| (app.config.audience.clone(), BTreeSet::new()));
        if audience != &app.config.audience {
            return Err(unavailable());
        }
        subjects.insert(principal.subject().to_owned());
    }
    let values: Vec<_> = issuers.into_iter().map(|(issuer,(audience,subjects))| json!({"issuer":issuer,"audience":audience,"subjects":subjects})).collect();
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"version":1,"issuers":values})),
    ))
}
fn unavailable() -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, "federation_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn registry_publishes_only_enrolled_runtime_and_owner_subjects() {
        let fixture = crate::test_fixture::fixture().await;
        let principal =
            system_identity::Principal::new(&fixture.app.config.issuer, "other-runtime")
                .expect("valid test fixture");
        let registration = crate::store::Registration {
            principal: principal.clone(),
            audience: fixture.app.config.audience.clone(),
            owner_subject: Some("other-owner".into()),
            studio_subject: None,
            issuer_ca_pem: None,
        };
        fixture
            .app
            .store
            .register_identity("tenant-owner", &registration)
            .expect("valid test fixture");
        let mut binding = fixture
            .app
            .store
            .prepare("tenant-owner")
            .expect("valid test fixture");
        binding.tenant_principal = principal.gateway_subject();
        binding.owner_principal = registration
            .owner()
            .expect("valid test fixture")
            .map(|p| p.gateway_subject());
        fixture
            .app
            .store
            .publish(binding)
            .expect("valid test fixture");
        let response = crate::router(fixture.app.clone())
            .oneshot(
                Request::builder()
                    .uri("/v1/federation/issuers")
                    .body(Body::empty())
                    .expect("valid test fixture"),
            )
            .await
            .expect("valid test fixture");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 65536)
            .await
            .expect("valid test fixture");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("valid test fixture");
        assert_eq!(
            value["issuers"][0]["subjects"],
            json!([
                "other-owner",
                "other-runtime",
                "tenant:tenant-a",
                "tenant:tenant-a:network-policy"
            ])
        );
        assert!(
            !String::from_utf8(bytes.to_vec())
                .expect("valid test fixture")
                .contains("PRIVATE KEY")
        );
        fixture
            .app
            .store
            .remove("tenant-owner")
            .expect("valid test fixture");
        fixture
            .app
            .store
            .remove("tenant-a")
            .expect("valid test fixture");
        let response = crate::router(fixture.app.clone())
            .oneshot(
                Request::builder()
                    .uri("/v1/federation/issuers")
                    .body(Body::empty())
                    .expect("valid test fixture"),
            )
            .await
            .expect("valid test fixture");
        let value: serde_json::Value = serde_json::from_slice(
            &to_bytes(response.into_body(), 65536)
                .await
                .expect("valid test fixture"),
        )
        .expect("valid test fixture");
        assert_eq!(value["issuers"], json!([]));
    }
}
