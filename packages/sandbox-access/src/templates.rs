//! Operator-owned, immutable workload templates for newly enrolled tenants.
use crate::{
    ApiError,
    config::SandboxResourceProfile,
    proto::openshell::{datamodel::v1::ObjectMeta, v1::*},
    store::Binding,
};
use axum::http::StatusCode;
use std::collections::HashMap;
use tonic::transport::Channel;

pub(crate) const NAME: &str = "system-agent";

#[cfg(test)]
fn expected(
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> SandboxWorkloadTemplate {
    expected_named(binding, NAME, image, profile)
}

fn expected_named(
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> SandboxWorkloadTemplate {
    SandboxWorkloadTemplate {
        metadata: Some(ObjectMeta {
            name: name.into(),
            workspace: binding.workspace_id.clone(),
            labels: HashMap::from([
                ("platform.tenant-id".into(), binding.tenant_id.clone()),
                ("platform.managed-by".into(), "sandbox-access".into()),
            ]),
            ..Default::default()
        }),
        spec: Some(SandboxWorkloadTemplateSpec {
            workload: Some(SandboxWorkloadConfig {
                image: image.into(),
                environment: HashMap::new(),
                resources: Some(profile.resources()),
            }),
            ..Default::default()
        }),
    }
}

fn verify(
    template: &SandboxWorkloadTemplate,
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    verify_named(template, binding, NAME, image, profile)
}

fn verify_named(
    template: &SandboxWorkloadTemplate,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    let target = expected_named(binding, name, image, profile);
    let metadata = template
        .metadata
        .as_ref()
        .ok_or(ApiError(StatusCode::CONFLICT, "template_metadata_missing"))?;
    let labels = target.metadata.as_ref().expect("expected metadata");
    if metadata.name != name
        || metadata.workspace != binding.workspace_id
        || metadata.id.is_empty()
        || metadata.resource_version == 0
        || metadata.deletion_time.is_some()
        || !labels
            .labels
            .iter()
            .all(|(key, value)| metadata.labels.get(key) == Some(value))
        || template.spec != target.spec
    {
        return Err(ApiError(StatusCode::CONFLICT, "template_mismatch"));
    }
    Ok(metadata.resource_version.to_string())
}

async fn get(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
) -> Result<Option<SandboxWorkloadTemplate>, ApiError> {
    get_named(client, binding, NAME).await
}

async fn get_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
) -> Result<Option<SandboxWorkloadTemplate>, ApiError> {
    match client
        .get_sandbox_template(GetSandboxTemplateRequest {
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            name: name.into(),
        })
        .await
    {
        Ok(response) => response.into_inner().template.map(Some).ok_or(ApiError(
            StatusCode::BAD_GATEWAY,
            "invalid_template_response",
        )),
        Err(error) if error.code() == tonic::Code::NotFound => Ok(None),
        Err(_) => Err(ApiError(StatusCode::BAD_GATEWAY, "template_lookup_failed")),
    }
}

/// Inspect and verify an existing immutable template without preparing or changing it.
pub(crate) async fn inspect(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    config: &crate::config::Config,
) -> Result<(SandboxWorkloadTemplate, String), ApiError> {
    let template = get(client, binding)
        .await?
        .ok_or(ApiError(StatusCode::CONFLICT, "template_missing"))?;
    let version = verify(
        &template,
        binding,
        &config.sandbox_image,
        config.sandbox_resource_profile,
    )?;
    Ok((template, version))
}

pub(crate) async fn ensure(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    ensure_named(client, binding, NAME, image, profile).await
}

/// Creates or verifies one operator-pinned immutable template by name.
pub(crate) async fn ensure_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    let template = if let Some(template) = get_named(client, binding, name).await? {
        template
    } else {
        match client
            .create_sandbox_template(CreateSandboxTemplateRequest {
                workspace_scope: crate::provision::scope(&binding.workspace_id),
                template: Some(expected_named(binding, name, image, profile)),
                request_id: String::new(),
            })
            .await
        {
            Ok(response) => response.into_inner().template.ok_or(ApiError(
                StatusCode::BAD_GATEWAY,
                "invalid_template_response",
            ))?,
            // A competing or previously unacknowledged create is safe only after verifying its actual value.
            Err(error) if error.code() == tonic::Code::AlreadyExists => {
                get_named(client, binding, name)
                    .await?
                    .ok_or(ApiError(StatusCode::CONFLICT, "template_missing"))?
            }
            Err(_) => return Err(ApiError(StatusCode::BAD_GATEWAY, "template_create_failed")),
        }
    };
    verify_named(&template, binding, name, image, profile)
}

pub(crate) async fn remove(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<(), ApiError> {
    remove_named(client, binding, NAME, image, profile).await
}

pub(crate) async fn remove_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<(), ApiError> {
    let Some(template) = get_named(client, binding, name).await? else {
        return Ok(());
    };
    verify_named(&template, binding, name, image, profile)?;
    let result = client
        .delete_sandbox_template(DeleteSandboxTemplateRequest {
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            name: name.into(),
            allow_missing: true,
            request_id: String::new(),
        })
        .await
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "template_delete_failed"))?
        .into_inner();
    if ![
        DeletionOutcome::Completed as i32,
        DeletionOutcome::AlreadyAbsent as i32,
    ]
    .contains(&result.outcome)
        || get_named(client, binding, name).await?.is_some()
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "template_deletion_incomplete",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SandboxResourceProfile;

    #[tokio::test]
    async fn read_only_inspection_uses_the_operator_profile_without_changing_templates() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("local-dogfood")
            .expect("private fixture binding");
        let mut client = crate::provision::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        let config = crate::config::Config {
            sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
            ..fixture.app.config.as_ref().clone()
        };
        ensure(
            &mut client,
            &binding,
            &config.sandbox_image,
            config.sandbox_resource_profile,
        )
        .await
        .expect("operator template creation");
        let before = fixture.state.templates.lock().await.clone();
        let (template, version) = inspect(&mut client, &binding, &config)
            .await
            .expect("matching operator profile");
        assert_eq!(version, "1");
        assert_eq!(before.get("local-dogfood/system-agent"), Some(&template));
        let error = inspect(&mut client, &binding, &fixture.app.config)
            .await
            .expect_err("hosted profile must reject a local template");
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert_eq!(*fixture.state.templates.lock().await, before);
    }

    #[test]
    fn operator_profiles_pin_exact_resources_and_cannot_adopt_other_shapes() {
        let binding = Binding::for_tenant("local-dogfood").expect("valid test fixture");
        for (profile, cpu, memory) in [
            (SandboxResourceProfile::Hosted2Cpu4Gib, "2", "4Gi"),
            (SandboxResourceProfile::Local1Cpu2Gib, "1", "2Gi"),
            (SandboxResourceProfile::Standalone32Cpu128Gib, "32", "128Gi"),
            (SandboxResourceProfile::Owner4Cpu8Gib, "4", "8Gi"),
        ] {
            let template = expected(&binding, "registry.example/guest", profile);
            let resources = template
                .spec
                .as_ref()
                .expect("valid test fixture")
                .workload
                .as_ref()
                .expect("valid test fixture")
                .resources
                .as_ref()
                .expect("valid test fixture");
            assert_eq!(resources.cpu, cpu);
            assert_eq!(resources.memory, memory);
            let mut observed = template.clone();
            let metadata = observed.metadata.as_mut().expect("valid test fixture");
            metadata.id = "observed-id".into();
            metadata.resource_version = 7;
            assert_eq!(
                verify(&observed, &binding, "registry.example/guest", profile)
                    .expect("valid test fixture"),
                "7"
            );
            let other = match profile {
                SandboxResourceProfile::Hosted2Cpu4Gib => SandboxResourceProfile::Local1Cpu2Gib,
                SandboxResourceProfile::Local1Cpu2Gib
                | SandboxResourceProfile::Standalone32Cpu128Gib
                | SandboxResourceProfile::Owner4Cpu8Gib => SandboxResourceProfile::Hosted2Cpu4Gib,
            };
            assert!(verify(&observed, &binding, "registry.example/guest", other).is_err());
            assert!(verify(&observed, &binding, "registry.example/other", profile).is_err());
        }
    }
}
