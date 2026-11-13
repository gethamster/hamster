//! Provision the tenant's installation provider using OpenShell's ordinary refresh lifecycle.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, Provider},
        v1::*,
    },
    store::Binding,
};
use axum::http::StatusCode;

pub(crate) async fn ensure(
    app: &App,
    binding: &Binding,
    host: &str,
    secret: &str,
) -> Result<(), ApiError> {
    if secret.len() < 32 || secret.len() > 256 || !secret.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_model_credential",
        ));
    }
    if host.is_empty()
        || host.len() > 63
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_model_host"));
    }
    let mut gateway = crate::provision::admin_client(app).await?;
    let workspace = crate::provision::scope(&binding.workspace_id);
    let mut profile = crate::fixed_profiles::parse(
        &include_str!(
            "../../../apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml"
        )
        .replace("HOSTED_TENANT", host),
    )
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "invalid_vertex_profile"))?;
    if app.config.provider_execution_scope == system_provider_library::ExecutionScope::Sandbox {
        profile.binaries =
            vec![crate::proto::openshell::sandbox::v1::NetworkBinary { path: "/**".into() }];
        profile
            .annotations
            .insert("system.provider-execution-scope".into(), "sandbox".into());
    }
    let failure =
        |_: tonic::Status| ApiError(StatusCode::BAD_GATEWAY, "vertex_provider_setup_failed");
    match gateway
        .get_provider_profile(GetProviderProfileRequest {
            workspace_scope: workspace.clone(),
            id: profile.id.clone(),
        })
        .await
    {
        Ok(existing) => {
            let existing = existing
                .into_inner()
                .profile
                .ok_or_else(|| failure(tonic::Status::internal("missing profile")))?;
            if existing
                .credentials
                .first()
                .and_then(|c| c.refresh.as_ref())
                .map(|r| &r.token_url)
                != profile
                    .credentials
                    .first()
                    .and_then(|c| c.refresh.as_ref())
                    .map(|r| &r.token_url)
            {
                let updated = gateway
                    .update_provider_profiles(UpdateProviderProfilesRequest {
                        workspace_scope: workspace.clone(),
                        id: profile.id.clone(),
                        expected_resource_version: existing.resource_version,
                        profile: Some(ProviderProfileImportItem {
                            profile: Some(profile),
                            source: "system-sandbox-access".into(),
                        }),
                        request_id: String::new(),
                    })
                    .await
                    .map_err(failure)?
                    .into_inner();
                if !updated.updated {
                    return Err(failure(tonic::Status::internal("profile update refused")));
                }
            }
        }
        Err(error) if error.code() == tonic::Code::NotFound => {
            let imported = gateway
                .import_provider_profiles(ImportProviderProfilesRequest {
                    workspace_scope: workspace.clone(),
                    profiles: vec![ProviderProfileImportItem {
                        profile: Some(profile),
                        source: "system-sandbox-access".into(),
                    }],
                    request_id: String::new(),
                })
                .await
                .map_err(failure)?
                .into_inner();
            if !imported.imported {
                return Err(failure(tonic::Status::internal("profile import refused")));
            }
        }
        Err(error) => return Err(failure(error)),
    }
    match gateway
        .create_provider(CreateProviderRequest {
            provider: Some(Provider {
                metadata: Some(ObjectMeta {
                    name: "hosted-vertex".into(),
                    ..Default::default()
                }),
                r#type: "hosted-vertex".into(),
                profile_workspace: binding.workspace_id.clone(),
                credentials: [(
                    "GOOGLE_VERTEX_AI_TOKEN".into(),
                    if app.config.selected_runtime == crate::runtime::Runtime::Standard {
                        "openshell:shared-credential"
                    } else {
                        "pending-credential-refresh"
                    }
                    .into(),
                )]
                .into(),
                ..Default::default()
            }),
            workspace_scope: workspace.clone(),
            request_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
    {
        Ok(_) => {}
        Err(error) if error.code() == tonic::Code::AlreadyExists => {}
        Err(error) => return Err(failure(error)),
    }
    // The standard gateway resolves the primary gateway's refreshed credential.
    if app.config.selected_runtime == crate::runtime::Runtime::Standard {
        return Ok(());
    }
    gateway
        .configure_provider_refresh(ConfigureProviderRefreshRequest {
            provider: "hosted-vertex".into(),
            credential_key: "GOOGLE_VERTEX_AI_TOKEN".into(),
            strategy: ProviderCredentialRefreshStrategy::Oauth2ClientCredentials as i32,
            material: [
                ("client_id".into(), binding.tenant_id.clone()),
                ("client_secret".into(), secret.into()),
            ]
            .into(),
            secret_material_keys: vec!["client_secret".into()],
            expiration_time: Some(prost_types::Timestamp {
                seconds: 1,
                nanos: 0,
            }),
            workspace_scope: workspace,
            request_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .map_err(failure)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn standard_provider_references_the_primary_refresh_authority() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture.app.store.prepare("tenant-a").unwrap();
        let mut app = fixture.app.clone();
        let mut config = (*app.config).clone();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        app.config = std::sync::Arc::new(config);
        let secret = "a".repeat(64);
        super::ensure(&app, &binding, "tenant-a", &secret)
            .await
            .unwrap();
        let standard = app.for_runtime(crate::runtime::Runtime::Standard).unwrap();
        super::ensure(&standard, &binding, "tenant-a", &secret)
            .await
            .unwrap();
        let providers = fixture.state.providers.lock().await;
        let primary = &providers[&format!("docker/{}/hosted-vertex", binding.workspace_id)];
        let secondary = &providers[&format!("standard/{}/hosted-vertex", binding.workspace_id)];
        assert_eq!(
            primary.credentials["GOOGLE_VERTEX_AI_TOKEN"],
            "pending-credential-refresh"
        );
        assert_eq!(
            secondary.credentials["GOOGLE_VERTEX_AI_TOKEN"],
            "openshell:shared-credential"
        );
        let writes = fixture.state.provider_writes.lock().unwrap();
        assert_eq!(
            writes
                .iter()
                .map(|write| write.0.as_str())
                .collect::<Vec<_>>(),
            [
                "CreateProvider",
                "ConfigureProviderRefresh",
                "CreateProvider"
            ]
        );
        assert_eq!(writes[1].2["client_secret"], secret);
    }

    #[test]
    fn profile_uses_gateway_refresh_and_only_vertex() {
        let profile = crate::fixed_profiles::parse(
            &include_str!(
                "../../../apps/studio/server/examples/thread-minion/hosted-vertex.profile.yaml"
            )
            .replace("HOSTED_TENANT", "example"),
        )
        .unwrap();
        assert!(profile.inference_capable);
        assert_eq!(profile.endpoints.len(), 1);
        assert_eq!(profile.endpoints[0].host, "aiplatform.googleapis.com");
        let refresh = profile.credentials[0].refresh.as_ref().unwrap();
        assert_eq!(
            refresh.strategy,
            crate::proto::openshell::v1::ProviderCredentialRefreshStrategy::Oauth2ClientCredentials
                as i32
        );
        assert_eq!(
            refresh.token_url,
            "https://example.tryhamster.dev/api/models/vertex-token"
        );
    }
}
