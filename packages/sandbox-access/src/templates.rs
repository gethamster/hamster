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

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub(crate) struct OwnerWorkload {
    pub sandbox_image: String,
    pub workload_template: String,
    pub workload_template_version: String,
}
impl OwnerWorkload {
    pub(crate) fn new(placement: crate::config::Placement<'_>, version: String) -> Self {
        Self {
            sandbox_image: placement.image.into(),
            workload_template: placement.template.into(),
            workload_template_version: version,
        }
    }
}

pub(crate) async fn inspect_owners(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    config: &crate::config::Config,
) -> Result<Vec<OwnerWorkload>, ApiError> {
    let mut owners = Vec::new();
    for placement in config.placements().filter(|p| {
        config
            .owner_placements
            .iter()
            .any(|owner| owner.template == p.template)
    }) {
        let template = get_named(client, binding, placement.template)
            .await?
            .ok_or(ApiError(StatusCode::CONFLICT, "template_missing"))?;
        let target = configured_target(
            config,
            binding,
            placement.template,
            placement.image,
            placement.resources,
        );
        owners.push(OwnerWorkload::new(
            placement,
            verify_target(&template, binding, &target)?,
        ));
    }
    Ok(owners)
}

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

#[cfg(test)]
fn verify(
    template: &SandboxWorkloadTemplate,
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    verify_named(template, binding, NAME, image, profile)
}

#[cfg(test)]
fn verify_named(
    template: &SandboxWorkloadTemplate,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    let target = expected_named(binding, name, image, profile);
    let metadata = owned(template, binding, name)?;
    if template.spec != target.spec {
        return Err(ApiError(StatusCode::CONFLICT, "template_mismatch"));
    }
    Ok(metadata.resource_version.to_string())
}

/// A live template this access service created for the tenant, whatever its spec.
fn owned<'a>(
    template: &'a SandboxWorkloadTemplate,
    binding: &Binding,
    name: &str,
) -> Result<&'a ObjectMeta, ApiError> {
    let metadata = template
        .metadata
        .as_ref()
        .ok_or(ApiError(StatusCode::CONFLICT, "template_metadata_missing"))?;
    let target = expected_named(binding, name, "", Default::default());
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
    {
        return Err(ApiError(StatusCode::CONFLICT, "template_mismatch"));
    }
    Ok(metadata)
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

fn configured_target(
    config: &crate::config::Config,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> SandboxWorkloadTemplate {
    let mut target = expected_named(binding, name, image, profile);
    if config.selected_runtime == crate::runtime::Runtime::Standard
        && config.deployment_profile == crate::config::DeploymentProfile::Hosted
    {
        use prost_types::{Struct, Value, value::Kind};
        let object = |fields| Value {
            kind: Some(Kind::StructValue(Struct { fields })),
        };
        let selector = object(
            [(
                "pool".into(),
                Value {
                    kind: Some(Kind::StringValue("standard-workers".into())),
                },
            )]
            .into(),
        );
        let pod = object([("node_selector".into(), selector)].into());
        let kubernetes = object([("pod".into(), pod)].into());
        target
            .spec
            .as_mut()
            .expect("operator template")
            .driver_config = Some(Struct {
            fields: [("kubernetes".into(), kubernetes)].into(),
        });
    }
    target
}

fn verify_target(
    template: &SandboxWorkloadTemplate,
    binding: &Binding,
    target: &SandboxWorkloadTemplate,
) -> Result<String, ApiError> {
    let name = &target.metadata.as_ref().expect("operator metadata").name;
    let metadata = owned(template, binding, name)?;
    if template.spec != target.spec {
        return Err(ApiError(StatusCode::CONFLICT, "template_mismatch"));
    }
    Ok(metadata.resource_version.to_string())
}

pub(crate) async fn ensure_configured(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    config: &crate::config::Config,
) -> Result<String, ApiError> {
    let target = configured_target(
        config,
        binding,
        NAME,
        &config.sandbox_image,
        config.sandbox_resource_profile,
    );
    // A release that changes the sandbox image re-enrolls the workspace; replace the
    // earlier release's template rather than refusing the enrollment.
    converge_target(client, binding, target).await
}

pub(crate) async fn converge_configured(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    config: &crate::config::Config,
    placement: crate::config::Placement<'_>,
) -> Result<String, ApiError> {
    let target = configured_target(
        config,
        binding,
        placement.template,
        placement.image,
        placement.resources,
    );
    converge_target(client, binding, target).await
}

/// Keeps a matching template, replaces one this access service owns with another spec,
/// and never touches a foreign template. Existing sandboxes keep running.
async fn converge_target(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    target: SandboxWorkloadTemplate,
) -> Result<String, ApiError> {
    let name = target
        .metadata
        .as_ref()
        .expect("operator metadata")
        .name
        .clone();
    if let Some(template) = get_named(client, binding, &name).await? {
        if let Ok(version) = verify_target(&template, binding, &target) {
            return Ok(version);
        }
        owned(&template, binding, &name)?;
        delete_named(client, binding, &name).await?;
    }
    ensure_target(client, binding, target).await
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
    let target = configured_target(
        config,
        binding,
        NAME,
        &config.sandbox_image,
        config.sandbox_resource_profile,
    );
    let version = verify_target(&template, binding, &target)?;
    Ok((template, version))
}

#[cfg(test)]
pub(crate) async fn ensure(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    ensure_named(client, binding, NAME, image, profile).await
}

/// Creates or verifies one operator-pinned immutable template by name.
#[cfg(test)]
pub(crate) async fn ensure_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
    image: &str,
    profile: SandboxResourceProfile,
) -> Result<String, ApiError> {
    ensure_target(
        client,
        binding,
        expected_named(binding, name, image, profile),
    )
    .await
}

async fn ensure_target(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    target: SandboxWorkloadTemplate,
) -> Result<String, ApiError> {
    let name = target
        .metadata
        .as_ref()
        .expect("operator metadata")
        .name
        .clone();
    let template = if let Some(template) = get_named(client, binding, &name).await? {
        template
    } else {
        match client
            .create_sandbox_template(CreateSandboxTemplateRequest {
                workspace_scope: crate::provision::scope(&binding.workspace_id),
                template: Some(target.clone()),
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
                get_named(client, binding, &name)
                    .await?
                    .ok_or(ApiError(StatusCode::CONFLICT, "template_missing"))?
            }
            Err(_) => return Err(ApiError(StatusCode::BAD_GATEWAY, "template_create_failed")),
        }
    };
    verify_target(&template, binding, &target)
}

/// Converges the named owner or project placement before the owner creates a sandbox from it.
/// Serialized with enrollment so concurrent placements never delete a fresh template.
/// A project template takes `snapshot` (Studio's record) only when the runtime
/// configuration accepts it; a changed image replaces the template, never a sandbox.
pub(crate) async fn converge_owner_placement(
    app: &crate::App,
    binding: &Binding,
    template: &str,
    snapshot: Option<&crate::project_snapshot::StudioSnapshot>,
) -> Result<(), ApiError> {
    let guard = app.store.mutation.lock().await;
    converge_owner_placement_locked(app, binding, template, snapshot, &guard).await
}

/// Converges a placement for a caller that already holds the store mutation lock,
/// such as a `CreateSandbox` admission. The lock is not reentrant.
pub(crate) async fn converge_owner_placement_locked(
    app: &crate::App,
    binding: &Binding,
    template: &str,
    snapshot: Option<&crate::project_snapshot::StudioSnapshot>,
    _mutation: &tokio::sync::MutexGuard<'_, ()>,
) -> Result<(), ApiError> {
    let placement = app
        .config
        .placement_with(template, &binding.tenant_id, snapshot)
        .ok_or(ApiError(StatusCode::FORBIDDEN, "template_denied"))?;
    let mut client = crate::provision::admin_client(app).await?;
    converge_configured(&mut client, binding, &app.config, placement)
        .await
        .map(|_| ())
}

async fn delete_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
) -> Result<(), ApiError> {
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

pub(crate) async fn remove_configured(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    config: &crate::config::Config,
) -> Result<(), ApiError> {
    let Some(template) = get(client, binding).await? else {
        return Ok(());
    };
    let target = configured_target(
        config,
        binding,
        NAME,
        &config.sandbox_image,
        config.sandbox_resource_profile,
    );
    verify_target(&template, binding, &target)?;
    delete_named(client, binding, NAME).await
}

/// Removes an owner-placement template this service owns, even one left with
/// an earlier image or resources.
pub(crate) async fn remove_named(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    name: &str,
) -> Result<(), ApiError> {
    let Some(template) = get_named(client, binding, name).await? else {
        return Ok(());
    };
    owned(&template, binding, name)?;
    delete_named(client, binding, name).await
}

/// Removes every project template (`snap-…`) this service created in the tenant's
/// workspace, whether or not it is still configured: a project without a snapshot
/// gets one on its first thread.
pub(crate) async fn remove_project_templates(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
) -> Result<(), ApiError> {
    let labels = expected_named(binding, NAME, "", Default::default())
        .metadata
        .expect("expected metadata")
        .labels;
    let mut selector: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
    selector.sort_unstable();
    let (mut names, mut page_token) = (Vec::new(), String::new());
    loop {
        let page = client
            .list_sandbox_templates(ListSandboxTemplatesRequest {
                workspace_scope: crate::provision::scope(&binding.workspace_id),
                page_size: 1000,
                page_token,
                label_selector: selector.join(","),
            })
            .await
            .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "template_list_failed"))?
            .into_inner();
        names.extend(
            page.templates
                .into_iter()
                .filter_map(|template| template.metadata.map(|metadata| metadata.name))
                .filter(|name| crate::config::is_snapshot_template(name)),
        );
        if page.next_page_token.is_empty() {
            break;
        }
        page_token = page.next_page_token;
    }
    for name in names {
        remove_named(client, binding, &name).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::SandboxResourceProfile;

    #[tokio::test]
    async fn normal_hosted_templates_pin_only_standard_workers() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("valid runtime test fixture");
        let mut config = (*fixture.app.config).clone();
        let docker = configured_target(
            &config,
            &binding,
            NAME,
            &config.sandbox_image,
            config.sandbox_resource_profile,
        );
        assert!(
            docker
                .spec
                .expect("valid runtime test fixture")
                .driver_config
                .is_none()
        );
        config.selected_runtime = crate::runtime::Runtime::Standard;
        let target = configured_target(
            &config,
            &binding,
            NAME,
            &config.sandbox_image,
            config.sandbox_resource_profile,
        );
        let envelope = target
            .spec
            .expect("valid runtime test fixture")
            .driver_config
            .expect("valid runtime test fixture");
        assert_eq!(envelope.fields.len(), 1);
        assert!(envelope.fields.contains_key("kubernetes"));
        config.deployment_profile = crate::config::DeploymentProfile::Standalone;
        let local = configured_target(
            &config,
            &binding,
            NAME,
            &config.sandbox_image,
            config.sandbox_resource_profile,
        );
        assert!(
            local
                .spec
                .expect("valid runtime test fixture")
                .driver_config
                .is_none()
        );
    }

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

    #[tokio::test]
    async fn the_workspace_template_converges_to_a_new_release_image() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("private fixture binding");
        let mut client = crate::provision::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        let config = fixture.app.config.as_ref().clone();
        // The workspace template an earlier release enrolled with another guest image.
        ensure(
            &mut client,
            &binding,
            "registry.example/old@sha256:0000",
            config.sandbox_resource_profile,
        )
        .await
        .expect("earlier template");
        ensure_configured(&mut client, &binding, &config)
            .await
            .expect("re-enrollment converges");
        let (template, _) = inspect(&mut client, &binding, &config)
            .await
            .expect("current release template");
        assert_eq!(
            template
                .spec
                .as_ref()
                .and_then(|spec| spec.workload.as_ref())
                .map(|workload| workload.image.as_str()),
            Some(config.sandbox_image.as_str())
        );
        let converged = fixture.state.templates.lock().await.clone();
        ensure_configured(&mut client, &binding, &config)
            .await
            .expect("idempotent");
        assert_eq!(*fixture.state.templates.lock().await, converged);
    }

    #[tokio::test]
    async fn owner_placements_converge_to_a_new_operator_image_without_touching_sandboxes() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("private fixture binding");
        let placement = fixture.app.config.owner_placements[0].clone();
        let key = format!("tenant-a/{}", placement.template);
        let existing = crate::proto::openshell::v1::Sandbox {
            metadata: Some(ObjectMeta {
                name: "tw-existing".into(),
                workspace: "tenant-a".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-a".into(), vec![existing.clone()]);
        let mut client = crate::provision::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        // A template left by an earlier release with another image.
        ensure_named(
            &mut client,
            &binding,
            &placement.template,
            "registry.example/old@sha256:0000",
            placement.resources,
        )
        .await
        .expect("earlier template");
        converge_owner_placement(&fixture.app, &binding, &placement.template, None)
            .await
            .expect("converged at placement");
        let converged = fixture.state.templates.lock().await[&key].clone();
        assert_eq!(
            converged
                .spec
                .as_ref()
                .and_then(|spec| spec.workload.as_ref())
                .map(|workload| workload.image.as_str()),
            Some(placement.image.as_str())
        );
        // Converged templates are left alone; existing sandboxes are untouched.
        converge_owner_placement(&fixture.app, &binding, &placement.template, None)
            .await
            .expect("idempotent");
        assert_eq!(fixture.state.templates.lock().await[&key], converged);
        // CreateSandbox admission converges while it already holds the store lock.
        let admission = fixture.app.store.mutation.lock().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            converge_owner_placement_locked(
                &fixture.app,
                &binding,
                &placement.template,
                None,
                &admission,
            ),
        )
        .await
        .expect("converging under the admission lock does not deadlock")
        .expect("converged under the admission lock");
        drop(admission);
        assert_eq!(
            fixture.state.sandboxes.lock().await["tenant-a"],
            vec![existing]
        );
        assert_eq!(
            converge_owner_placement(&fixture.app, &binding, "system-agent", None)
                .await
                .expect_err("only owner placements")
                .0,
            StatusCode::FORBIDDEN
        );
        // A foreign template is never replaced.
        let mut foreign = converged.clone();
        foreign
            .metadata
            .as_mut()
            .expect("metadata")
            .labels
            .insert("platform.managed-by".into(), "someone-else".into());
        foreign
            .spec
            .as_mut()
            .expect("spec")
            .workload
            .as_mut()
            .expect("workload")
            .image = "registry.example/foreign".into();
        fixture
            .state
            .templates
            .lock()
            .await
            .insert(key.clone(), foreign.clone());
        assert!(
            converge_owner_placement(&fixture.app, &binding, &placement.template, None)
                .await
                .is_err()
        );
        assert_eq!(fixture.state.templates.lock().await[&key], foreign);
        // Removal accepts an owned template with an earlier image.
        let mut stale = converged;
        stale
            .spec
            .as_mut()
            .expect("spec")
            .workload
            .as_mut()
            .expect("workload")
            .image = "registry.example/old@sha256:0000".into();
        fixture
            .state
            .templates
            .lock()
            .await
            .insert(key.clone(), stale);
        remove_named(&mut client, &binding, &placement.template)
            .await
            .expect("owned stale template removed");
        assert!(!fixture.state.templates.lock().await.contains_key(&key));
    }

    #[tokio::test]
    async fn project_placements_converge_with_their_image_and_thread_resources() {
        let mut fixture = crate::test_fixture::fixture().await;
        let project = crate::config::test_project_placement(uuid::Uuid::new_v4());
        let config = fixture
            .app
            .config
            .as_ref()
            .clone()
            .with_project_placements(vec![project.clone()]);
        let thread = config.owner_placements[0].clone();
        fixture.app.config = std::sync::Arc::new(config);
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("private fixture binding");
        converge_owner_placement(&fixture.app, &binding, &project.template, None)
            .await
            .expect("project template converged at placement");
        let key = format!("tenant-a/{}", project.template);
        let template = fixture.state.templates.lock().await[&key].clone();
        let workload = template
            .spec
            .as_ref()
            .and_then(|spec| spec.workload.as_ref())
            .expect("workload");
        assert_eq!(workload.image, project.image);
        assert_eq!(workload.resources, Some(thread.resources.resources()));
        // A project without a configured snapshot gets the thread-minion image and
        // resources under its own template name.
        let other = crate::config::ProjectPlacement::template_for(uuid::Uuid::new_v4());
        converge_owner_placement(&fixture.app, &binding, &other, None)
            .await
            .expect("unconfigured project template converged as thread-minion");
        let template = fixture.state.templates.lock().await[&format!("tenant-a/{other}")].clone();
        let workload = template
            .spec
            .as_ref()
            .and_then(|spec| spec.workload.as_ref())
            .expect("workload");
        assert_eq!(workload.image, thread.image);
        assert_eq!(workload.resources, Some(thread.resources.resources()));
        assert_eq!(
            converge_owner_placement(&fixture.app, &binding, "project-x", None)
                .await
                .expect_err("not a project template")
                .0,
            StatusCode::FORBIDDEN
        );
        // Tenant removal deletes both project templates, configured or not.
        let mut client = crate::provision::admin_client(&fixture.app)
            .await
            .expect("fixture admin client");
        remove_project_templates(&mut client, &binding)
            .await
            .expect("project templates removed");
        let left = fixture.state.templates.lock().await;
        assert!(!left.contains_key(&key) && !left.contains_key(&format!("tenant-a/{other}")));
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
