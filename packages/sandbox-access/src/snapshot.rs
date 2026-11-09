//! Read-only evidence for adopting an already provisioned tenant workspace.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{Workspace, WorkspacePhase},
        v1::*,
    },
    provision,
    store::Binding,
    templates,
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(tenant): Path<String>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut response = authorized_snapshot(&app, &headers, &tenant)
        .await
        .map(Json)
        .into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}
async fn authorized_snapshot(
    app: &App,
    headers: &HeaderMap,
    tenant: &str,
) -> Result<Value, ApiError> {
    let _admission = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, headers)
        .await?;
    app.config
        .tenant_name(tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    snapshot(app, tenant).await
}

async fn snapshot(app: &App, tenant: &str) -> Result<Value, ApiError> {
    let app = &app.for_tenant(tenant)?;
    let _guard = app.store.mutation.lock().await;
    let mut docker = snapshot_runtime(app, tenant).await?;
    let mut result = if app.config.standard_runtime.is_some() {
        let normal_app = app.for_runtime(crate::runtime::Runtime::Standard)?;
        let mut normal = snapshot_runtime(&normal_app, tenant).await?;
        normal["docker_workload_template"] = docker["workload_template"].take();
        normal["docker_workload_template_version"] = docker["workload_template_version"].take();
        normal["docker_sandbox_image"] = docker["sandbox_image"].take();
        normal["docker_gateway_endpoint"] = docker["gateway_endpoint"].take();
        normal["docker_workspace"] = docker["workspace"].take();
        normal["docker_template_sha256"] = docker["template_sha256"].take();
        let mut owners = normal["owner_workloads"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for owner in docker["owner_workloads"].as_array().into_iter().flatten() {
            if !owners.contains(owner) {
                owners.push(owner.clone());
            }
        }
        if !owners.is_empty() {
            normal["owner_workloads"] = json!(owners);
        }
        normal
    } else {
        docker
    };
    result["snapshot_sha256"] = json!(fingerprint(&result)?);
    Ok(result)
}

async fn snapshot_runtime(app: &App, tenant: &str) -> Result<Value, ApiError> {
    let binding = verified_binding(app, tenant)?;
    let studio_ca = binding
        .studio_ca_pem
        .as_deref()
        .ok_or(unavailable("studio_trust_unavailable"))?;
    validate_ca(studio_ca.as_bytes())?;
    let gateway_ca =
        std::fs::read(&app.config.private_ca_file).map_err(|_| unavailable("trust_unavailable"))?;
    validate_ca(&gateway_ca)?;
    let mut client = provision::admin_client(app).await?;
    let workspace = workspace(&mut client, &binding).await?;
    let network_enabled = app.config.policy_broker();
    let members = members(
        &mut client,
        &binding,
        network_enabled,
        app.config.deployment_profile,
    )
    .await?;
    let (template, version) = templates::inspect(&mut client, &binding, &app.config).await?;
    let owners = templates::inspect_owners(&mut client, &binding, &app.config).await?;
    // Workspace revisions do not establish member/template stability. Compare a
    // second complete collection before hashing; this is optimistic, not a lock.
    let confirmed_workspace = self::workspace(&mut client, &binding).await?;
    let confirmed_members = self::members(
        &mut client,
        &binding,
        network_enabled,
        app.config.deployment_profile,
    )
    .await?;
    let (confirmed_template, confirmed_version) =
        templates::inspect(&mut client, &binding, &app.config).await?;
    let confirmed_owners = templates::inspect_owners(&mut client, &binding, &app.config).await?;
    if confirmed_workspace != workspace
        || confirmed_members != members
        || confirmed_template != template
        || confirmed_version != version
        || confirmed_owners != owners
    {
        return Err(ApiError(StatusCode::CONFLICT, "workspace_changed"));
    }
    let mut result = evidence(
        app,
        &binding,
        &workspace,
        &members,
        &template,
        &version,
        &gateway_ca,
    )?;
    if !owners.is_empty() {
        result["owner_workloads"] = json!(owners);
    }
    Ok(result)
}
fn verified_binding(app: &App, tenant: &str) -> Result<Binding, ApiError> {
    let binding = app
        .store
        .binding(tenant)
        .map_err(|_| unavailable("store_unavailable"))?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "workspace_binding_not_found",
        ))?;
    let expected = Binding::for_profile(tenant, app.config.deployment_profile)
        .map_err(|_| unavailable("binding_invalid"))?;
    if binding.tenant_id != expected.tenant_id
        || binding.workspace_id != expected.workspace_id
        || binding.team_namespace != expected.team_namespace
        || binding.sandbox_namespace != expected.sandbox_namespace
        || app
            .store
            .registration(tenant)
            .map_err(|_| unavailable("binding_invalid"))?
            .is_none_or(|r| {
                r.principal.gateway_subject() != binding.tenant_principal
                    || r.owner().ok().flatten().map(|p| p.gateway_subject())
                        != binding.owner_principal
            })
        || binding.policy_principal != app.identity.policy_principal().gateway_subject()
    {
        return Err(unavailable("binding_invalid"));
    }
    Ok(binding)
}
async fn members(
    client: &mut open_shell_client::OpenShellClient<tonic::transport::Channel>,
    binding: &Binding,
    network_enabled: bool,
    deployment_profile: crate::config::DeploymentProfile,
) -> Result<Vec<WorkspaceMember>, ApiError> {
    let members = client
        .list_workspace_members(ListWorkspaceMembersRequest {
            workspace_scope: provision::scope(&binding.workspace_id),
            page_size: 1000,
            page_token: String::new(),
        })
        .await
        .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "membership_lookup_failed"))?
        .into_inner();
    provision::verify_members(binding, network_enabled, members, deployment_profile)
}
fn evidence(
    app: &App,
    binding: &Binding,
    workspace: &Workspace,
    members: &[WorkspaceMember],
    template: &SandboxWorkloadTemplate,
    version: &str,
    gateway_ca: &[u8],
) -> Result<Value, ApiError> {
    let studio_ca = binding
        .studio_ca_pem
        .as_deref()
        .ok_or(unavailable("studio_trust_unavailable"))?;
    let metadata = workspace
        .metadata
        .as_ref()
        .ok_or(ApiError(StatusCode::BAD_GATEWAY, "invalid_workspace"))?;
    let members = members
        .iter()
        .map(|member| {
            let role = match WorkspaceRole::try_from(member.role) {
                Ok(WorkspaceRole::User) => "user",
                Ok(WorkspaceRole::Admin) => "admin",
                _ => return Err(ApiError(StatusCode::CONFLICT, "membership_mismatch")),
            };
            Ok(json!({"principal_subject":member.principal_subject,"role":role}))
        })
        .collect::<Result<Vec<_>, ApiError>>()?;
    let registration = app
        .store
        .registration(&binding.tenant_id)
        .map_err(|_| unavailable("binding_invalid"))?
        .ok_or_else(|| unavailable("binding_invalid"))?;
    let result = json!({
        "schema_version":2,"tenant_id":binding.tenant_id,"workspace_id":binding.workspace_id,
        "team_namespace":binding.team_namespace,"sandbox_namespace":binding.sandbox_namespace,
        "tenant_principal":binding.tenant_principal,"studio_endpoint":crate::proxy::studio_endpoint(&app.config,binding),
        "studio_ca_sha256":hash(studio_ca.as_bytes()),"principal":registration.principal,"owner_principal":binding.owner_principal,"policy_principal":binding.policy_principal,
        "workload_template":templates::NAME,"workload_template_version":version,"sandbox_image":app.config.sandbox_image,
        "gateway_endpoint":app.config.gateway_endpoint,"gateway_ca_sha256":hash(gateway_ca),
        "gateway_issuer":registration.principal.issuer(),"gateway_audience":registration.audience,
        "workspace":{"id":metadata.id,"name":metadata.name,"resource_version":metadata.resource_version.to_string(),
            "labels":metadata.labels,"members":members},
        "template_sha256":fingerprint(&template_value(template))?
    });
    Ok(result)
}
fn unavailable(code: &'static str) -> ApiError {
    ApiError(StatusCode::SERVICE_UNAVAILABLE, code)
}
fn validate_ca(bytes: &[u8]) -> Result<(), ApiError> {
    if bytes.len() > 131_072
        || reqwest::Certificate::from_pem_bundle(bytes)
            .map_or(true, |certificates| certificates.is_empty())
    {
        return Err(unavailable("trust_invalid"));
    }
    Ok(())
}
async fn workspace(
    client: &mut open_shell_client::OpenShellClient<tonic::transport::Channel>,
    binding: &Binding,
) -> Result<Workspace, ApiError> {
    let workspace = client
        .get_workspace(GetWorkspaceRequest {
            name: binding.workspace_id.clone(),
        })
        .await
        .map_err(|error| {
            if error.code() == tonic::Code::NotFound {
                ApiError(StatusCode::CONFLICT, "workspace_missing")
            } else {
                ApiError(StatusCode::BAD_GATEWAY, "workspace_lookup_failed")
            }
        })?
        .into_inner()
        .workspace
        .ok_or(ApiError(StatusCode::BAD_GATEWAY, "invalid_workspace"))?;
    let metadata = workspace
        .metadata
        .as_ref()
        .ok_or(ApiError(StatusCode::BAD_GATEWAY, "invalid_workspace"))?;
    if metadata.id.is_empty()
        || metadata.id.len() > 256
        || metadata.name != binding.workspace_id
        || metadata.resource_version == 0
        || metadata.deletion_time.is_some()
        || workspace.status.as_ref().map(|status| status.phase)
            != Some(WorkspacePhase::Active as i32)
        || metadata.labels.get("platform.tenant-id") != Some(&binding.tenant_id)
        || metadata
            .labels
            .get("platform.managed-by")
            .map(String::as_str)
            != Some("sandbox-access")
    {
        return Err(ApiError(StatusCode::CONFLICT, "workspace_mismatch"));
    }
    Ok(workspace)
}
fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
/// JSON evidence uses recursive key ordering and compact UTF-8 without ASCII escaping.
fn fingerprint(value: &Value) -> Result<String, ApiError> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(values) => Value::Object(
                values
                    .iter()
                    .map(|(key, value)| (key.clone(), sorted(value)))
                    .collect::<BTreeMap<_, _>>()
                    .into_iter()
                    .collect(),
            ),
            Value::Array(values) => Value::Array(values.iter().map(sorted).collect()),
            value => value.clone(),
        }
    }
    serde_json::to_vec(&sorted(value))
        .map(|bytes| hash(&bytes))
        .map_err(|_| unavailable("snapshot_invalid"))
}
fn template_value(template: &SandboxWorkloadTemplate) -> Value {
    let metadata = template.metadata.as_ref();
    let workload = template
        .spec
        .as_ref()
        .and_then(|spec| spec.workload.as_ref());
    let resources = workload.and_then(|workload| workload.resources.as_ref());
    // inspect verifies the complete spec, including absent driver/service-level extensions.
    json!({"metadata":metadata.map(|m|json!({"id":m.id,"name":m.name,"workspace":m.workspace,
        "resource_version":m.resource_version.to_string(),"labels":m.labels,"annotations":m.annotations,
        "created_time":m.created_time.as_ref().map(|t|json!({"seconds":t.seconds.to_string(),"nanos":t.nanos}))})),
        "spec":{"workload":{"image":workload.map(|w|&w.image),"environment":workload.map(|w|&w.environment),
            "resources":resources.map(|r|json!({"cpu":r.cpu,"memory":r.memory,"gpu":null}))},
            "driver_config":null,"desired_service_level":null}})
}

#[cfg(test)]
#[path = "snapshot_unit_tests.rs"]
mod tests;
