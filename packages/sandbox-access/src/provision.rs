//! Privileged, idempotent workspace enrollment with deterministic tenant placement.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, WorkspaceSelector, workspace_selector},
        v1::*,
    },
    store::Binding,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use tonic::{
    Request,
    transport::{Certificate, Channel, ClientTlsConfig},
};

#[path = "provision_cleanup.rs"]
mod cleanup;
#[path = "provision_membership.rs"]
mod membership;
pub(crate) use membership::ensure_members;
#[cfg(test)]
pub(crate) use membership::network_policy_principal;
pub(crate) use membership::{expected_members, verify_members};

#[cfg(test)]
#[path = "provision_membership_tests.rs"]
mod membership_tests;

#[cfg(test)]
#[path = "provision_delete_tests.rs"]
mod delete_tests;

/// The body tenant-manager sends to `PUT /v1/tenants/{id}/workspace`. A renamed
/// field breaks enrollment while the two run different revisions; follow the
/// release order in the README's Enrollment section.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrollment {
    pub workspace_id: Option<String>,
    pub team_namespace: Option<String>,
    pub sandbox_namespace: Option<String>,
    pub identity: Option<crate::store::Registration>,
    pub studio_endpoint: Option<String>,
    pub studio_ca_pem: Option<String>,
    pub hosted_vertex_secret: Option<String>,
    pub hosted_vertex_host: Option<String>,
}
impl Enrollment {
    fn validate(&self, b: &Binding) -> Result<(), ApiError> {
        for (given, expected) in [
            (&self.workspace_id, &b.workspace_id),
            (&self.team_namespace, &b.team_namespace),
            (&self.sandbox_namespace, &b.sandbox_namespace),
        ] {
            if given.as_ref().is_some_and(|v| v != expected) {
                return Err(ApiError(StatusCode::CONFLICT, "placement_mismatch"));
            }
        }
        Ok(())
    }
}
pub(crate) fn scope(workspace: &str) -> Option<WorkspaceSelector> {
    Some(WorkspaceSelector {
        selection: Some(workspace_selector::Selection::Workspace(
            workspace.to_owned(),
        )),
    })
}
pub(crate) async fn client(
    app: &App,
) -> Result<open_shell_client::OpenShellClient<Channel>, ApiError> {
    Ok(open_shell_client::OpenShellClient::new(channel(app).await?))
}
/// Connect ordinary tenant calls with the same verified private gateway TLS.
pub(crate) async fn channel(app: &App) -> Result<Channel, ApiError> {
    channel_for(app, crate::runtime::Runtime::Docker).await
}
pub(crate) async fn channel_for(
    app: &App,
    runtime: crate::runtime::Runtime,
) -> Result<Channel, ApiError> {
    connect(app, runtime).await.map_err(|failed| failed.error)
}

/// `channel_for` for a caller's new call: the gateway is a single instance that a
/// release restarts, so a connection that could not be made is waited for, inside the
/// caller's own request timeout. Background work keeps `channel_for` and its own retry.
pub(crate) async fn channel_waiting_for(
    app: &App,
    runtime: crate::runtime::Runtime,
) -> Result<Channel, ApiError> {
    use system_service_lifecycle::wait::{Call, Wait, ride_through};
    ride_through(Wait::RELAY, Call::Plain, || connect(app, runtime)).await
}

async fn connect(
    app: &App,
    runtime: crate::runtime::Runtime,
) -> Result<Channel, system_service_lifecycle::wait::Failed<ApiError>> {
    use system_service_lifecycle::wait::{Failed, connect_failed};
    let unavailable = |code| Failed::answered(ApiError(StatusCode::SERVICE_UNAVAILABLE, code));
    let ca =
        std::fs::read(&app.config.private_ca_file).map_err(|_| unavailable("trust_unavailable"))?;
    Channel::from_shared(
        app.config
            .gateway_for(runtime)
            .map_err(|_| unavailable("runtime_unavailable"))?
            .to_owned(),
    )
    .map_err(|_| unavailable("configuration_invalid"))?
    .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca)))
    .map_err(|_| unavailable("trust_unavailable"))?
    .connect_timeout(std::time::Duration::from_secs(5))
    .timeout(std::time::Duration::from_secs(10))
    .connect()
    .await
    .map_err(|error| {
        let refused = ApiError(StatusCode::BAD_GATEWAY, "gateway_unavailable");
        // An untrusted certificate is a misconfiguration, not a restart.
        if connect_failed(&error) {
            Failed::unreached(refused)
        } else {
            Failed::answered(refused)
        }
    })
}
pub(crate) fn request<T>(_app: &App, value: T) -> Result<Request<T>, ApiError> {
    Ok(Request::new(value))
}
pub(crate) async fn admin_client(
    app: &App,
) -> Result<open_shell_client::OpenShellClient<Channel>, ApiError> {
    admin_client_for(app, crate::runtime::Runtime::Docker).await
}
pub(crate) async fn admin_client_for(
    app: &App,
    runtime: crate::runtime::Runtime,
) -> Result<open_shell_client::OpenShellClient<Channel>, ApiError> {
    let ca = std::fs::read(&app.config.private_ca_file)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "trust_unavailable"))?;
    let certificate = std::fs::read(&app.config.admin_client_cert_file).map_err(|_| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "admin_identity_unavailable",
        )
    })?;
    let key = std::fs::read(&app.config.admin_client_key_file).map_err(|_| {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "admin_identity_unavailable",
        )
    })?;
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca))
        .identity(tonic::transport::Identity::from_pem(certificate, key));
    let channel = Channel::from_shared(
        app.config
            .gateway_for(runtime)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?
            .to_owned(),
    )
    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "configuration_invalid"))?
    .tls_config(tls)
    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "trust_unavailable"))?
    .connect_timeout(std::time::Duration::from_secs(5))
    .timeout(std::time::Duration::from_secs(10))
    .connect()
    .await
    .map_err(|_| ApiError(StatusCode::BAD_GATEWAY, "gateway_unavailable"))?;
    Ok(open_shell_client::OpenShellClient::new(channel))
}

pub(crate) fn remote(error: tonic::Status) -> ApiError {
    match error.code() {
        tonic::Code::FailedPrecondition | tonic::Code::AlreadyExists => {
            ApiError(StatusCode::CONFLICT, "workspace_conflict")
        }
        _ => ApiError(StatusCode::BAD_GATEWAY, "gateway_operation_failed"),
    }
}

/// Enroll a registered tenant principal through the authenticated provisioner.
pub async fn enroll(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Enrollment>,
) -> Result<axum::response::Response, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    app.config
        .tenant_name(&tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    let app = app.for_tenant(&tenant)?;
    let _guard = app.store.mutation.lock().await;
    let mut binding = app
        .store
        .prepare(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    let registration = input.identity.as_ref().ok_or(ApiError(
        StatusCode::BAD_REQUEST,
        "tenant_identity_required",
    ))?;
    registration
        .validate()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant_identity"))?;
    // Every tenant has a lifecycle owner and a Studio; both are enrolled principals.
    if registration.owner_subject.is_none() || registration.studio_subject.is_none() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "owner_and_studio_subjects_required",
        ));
    }
    if registration.principal.issuer() == app.identity.policy_principal().issuer()
        && registration.audience != app.config.audience
    {
        return Err(ApiError(StatusCode::CONFLICT, "issuer_audience_mismatch"));
    }
    let principal = &registration.principal;
    let prior_owner = binding.owner_principal.clone();
    binding.tenant_principal = principal.gateway_subject();
    binding.owner_principal = registration
        .owner()
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant_identity"))?
        .map(|principal| principal.gateway_subject());
    binding.policy_principal = app.identity.policy_principal().gateway_subject();
    if binding.tenant_principal == binding.policy_principal
        || binding.owner_principal.as_ref() == Some(&binding.policy_principal)
    {
        return Err(ApiError(StatusCode::CONFLICT, "policy_identity_collision"));
    }
    input.validate(&binding)?;
    let _expected_members = expected_members(
        &binding,
        app.config.policy_broker(),
        app.config.deployment_profile,
    )?;
    let endpoint = crate::proxy::studio_endpoint(&app.config, &binding);
    if input
        .studio_endpoint
        .as_ref()
        .is_some_and(|given| given != &endpoint)
    {
        return Err(ApiError(StatusCode::CONFLICT, "studio_endpoint_mismatch"));
    }
    if let Some(certificate) = input.studio_ca_pem {
        if certificate.len() > 65536
            || certificate.contains("PRIVATE KEY")
            || reqwest::Certificate::from_pem(certificate.as_bytes()).is_err()
        {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "invalid_studio_certificate",
            ));
        }
        if binding
            .studio_ca_pem
            .as_ref()
            .is_some_and(|existing| existing != &certificate)
        {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "studio_certificate_mismatch",
            ));
        }
        binding.studio_ca_pem = Some(certificate);
    }
    // Only a local installation may authorize against loopback Studio without TLS.
    let plain_local = app.config.deployment_profile == crate::config::DeploymentProfile::Local
        && endpoint.starts_with("http://");
    if binding.studio_ca_pem.is_none() && !plain_local {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "studio_certificate_required",
        ));
    }

    app.store
        .register_identity(&tenant, registration)
        .map_err(|_| ApiError(StatusCode::CONFLICT, "tenant_principal_changed"))?;

    let replaced_owner =
        prior_owner.filter(|prior| binding.owner_principal.as_ref() != Some(prior));
    let (docker_version, docker_owners) =
        enroll_runtime(&app, &binding, &tenant, replaced_owner.as_deref()).await?;
    let default_app = app.for_runtime(app.config.default_runtime())?;
    let (template_version, mut owners) = if app.config.standard_runtime.is_some() {
        enroll_runtime(&default_app, &binding, &tenant, replaced_owner.as_deref()).await?
    } else {
        (docker_version.clone(), docker_owners.clone())
    };
    if let Some(secret) = input.hosted_vertex_secret.as_deref() {
        let host = input
            .hosted_vertex_host
            .as_deref()
            .unwrap_or(&binding.tenant_id);
        crate::hosted_vertex::ensure(&app, &binding, host, secret).await?;
        if app.config.standard_runtime.is_some() {
            crate::hosted_vertex::ensure(&default_app, &binding, host, secret).await?;
        }
    }
    app.store
        .publish(binding.clone())
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    use axum::response::IntoResponse;
    let mut response = json!({"tenant_id":binding.tenant_id,"workspace_id":binding.workspace_id,"team_namespace":binding.team_namespace,"sandbox_namespace":binding.sandbox_namespace,"principal":principal,"audience":registration.audience,"owner_subject":registration.owner_subject,"studio_subject":registration.studio_subject,"workload_template":crate::templates::NAME,"workload_template_version":template_version,"sandbox_image":default_app.config.sandbox_image});
    if app.config.standard_runtime.is_some() {
        for owner in docker_owners {
            if !owners.contains(&owner) {
                owners.push(owner);
            }
        }
        response["docker_workload_template"] = json!(crate::templates::NAME);
        response["docker_workload_template_version"] = json!(docker_version);
        response["docker_sandbox_image"] = json!(app.config.sandbox_image);
    }
    if !owners.is_empty() {
        response["owner_workloads"] = json!(owners);
    }
    Ok(([("cache-control", "no-store")], Json(response)).into_response())
}

async fn enroll_runtime(
    app: &App,
    binding: &Binding,
    tenant: &str,
    replaced_owner: Option<&str>,
) -> Result<(String, Vec<crate::templates::OwnerWorkload>), ApiError> {
    let mut client = admin_client(app).await?;
    let existing = client
        .get_workspace(request(
            app,
            GetWorkspaceRequest {
                name: binding.workspace_id.clone(),
            },
        )?)
        .await;
    let workspace = match existing {
        Ok(response) => response.into_inner().workspace,
        Err(error) if error.code() == tonic::Code::NotFound => {
            client
                .create_workspace(request(
                    app,
                    CreateWorkspaceRequest {
                        name: binding.workspace_id.clone(),
                        labels: HashMap::from([
                            ("platform.tenant-id".into(), tenant.to_owned()),
                            ("platform.managed-by".into(), "sandbox-access".into()),
                        ]),
                        request_id: String::new(),
                    },
                )?)
                .await
                .map_err(remote)?
                .into_inner()
                .workspace
        }
        Err(error) => return Err(remote(error)),
    };
    let metadata = workspace
        .and_then(|w| w.metadata)
        .ok_or(ApiError(StatusCode::BAD_GATEWAY, "invalid_workspace"))?;
    if metadata.labels.get("platform.tenant-id") != Some(&tenant.to_owned())
        || metadata
            .labels
            .get("platform.managed-by")
            .map(String::as_str)
            != Some("sandbox-access")
    {
        return Err(ApiError(StatusCode::CONFLICT, "workspace_not_owned"));
    }
    ensure_members(
        &mut client,
        binding,
        app.config.policy_broker(),
        app.config.deployment_profile,
        replaced_owner,
    )
    .await?;
    // Studio may write providers of these types but never import their profiles.
    crate::fixed_profiles::ensure(&mut client, binding).await?;
    let template_version =
        crate::templates::ensure_configured(&mut client, binding, &app.config).await?;
    // The owner places thread, project thread and team environments only from these templates.
    let mut owners = Vec::new();
    for placement in app.config.placements() {
        let version =
            crate::templates::converge_configured(&mut client, binding, &app.config, placement)
                .await?;
        if app
            .config
            .owner_placements
            .iter()
            .any(|owner| owner.template == placement.template)
        {
            owners.push(crate::templates::OwnerWorkload::new(placement, version));
        }
    }
    Ok((template_version, owners))
}

// Finish proof reads 3s before the 25s response budget, comfortably inside the
// caller's 30s timeout. Earlier RPCs consume this allowance; they are not wrapped
// in a new timeout. Proof pagination gets at most 12s and never renews its clock.
const CASCADE_RESPONSE_BUDGET: std::time::Duration = std::time::Duration::from_secs(25);
const CASCADE_RESPONSE_HEADROOM: std::time::Duration = std::time::Duration::from_secs(3);
const CASCADE_RECONCILIATION_BUDGET: std::time::Duration = std::time::Duration::from_secs(12);
const MIN_RECONCILIATION_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deletion {
    #[serde(default)]
    cascade: bool,
}

/// Remove an owned workspace after its sandboxes have finished deleting.
/// Explicit cascading revokes workload membership before queueing sandbox cleanup.
pub async fn remove(
    State(app): State<App>,
    Path(tenant): Path<String>,
    Query(input): Query<Deletion>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let request_started = tokio::time::Instant::now();
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    let _guard = app.store.mutation.lock().await;
    let Some(binding) = app
        .store
        .binding(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
    else {
        app.store
            .purge_deleted(&tenant)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
        return Ok(StatusCode::NO_CONTENT);
    };
    remove_runtime(&app, &binding, input.cascade, request_started).await?;
    if app.config.standard_runtime.is_some() {
        remove_runtime(
            &app.for_runtime(crate::runtime::Runtime::Standard)?,
            &binding,
            input.cascade,
            request_started,
        )
        .await?;
    }
    app.store
        .remove(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_runtime(
    app: &App,
    binding: &Binding,
    cascade: bool,
    request_started: tokio::time::Instant,
) -> Result<(), ApiError> {
    let mut client = admin_client(app).await?;
    if !membership::verify_removal(&mut client, binding, app.config.deployment_profile).await? {
        return Ok(());
    }
    if cascade {
        membership::remove_members(&mut client, binding, app.config.deployment_profile).await?;
    }
    let list = client
        .list_sandboxes(request(
            app,
            ListSandboxesRequest {
                workspace_scope: scope(&binding.workspace_id),
                page_size: 100,
                page_token: String::new(),
                label_selector: String::new(),
            },
        )?)
        .await;
    match list {
        Ok(response) => {
            let list = response.into_inner();
            if !workspace_is_empty(&list) {
                if !cascade {
                    return Err(ApiError(StatusCode::CONFLICT, "workspace_not_empty"));
                }
                let sandboxes = list
                    .sandboxes
                    .iter()
                    .map(|sandbox| cleanup_metadata(binding, sandbox))
                    .collect::<Result<Vec<_>, _>>()?;
                for sandbox in sandboxes {
                    let result = client
                        .delete_sandbox(request(
                            app,
                            DeleteSandboxRequest {
                                workspace_scope: scope(&binding.workspace_id),
                                name: sandbox.name.clone(),
                                allow_missing: true,
                                request_id: String::new(),
                            },
                        )?)
                        .await;
                    if let Err(error) = result {
                        let original = remote(error);
                        let now = tokio::time::Instant::now();
                        let response_deadline =
                            request_started + CASCADE_RESPONSE_BUDGET - CASCADE_RESPONSE_HEADROOM;
                        if response_deadline.saturating_duration_since(now)
                            < MIN_RECONCILIATION_BUDGET
                        {
                            return Err(original);
                        }
                        let deadline = response_deadline.min(now + CASCADE_RECONCILIATION_BUDGET);
                        if tokio::time::timeout_at(
                            deadline,
                            cleanup_pending_after_error(&mut client, binding, sandbox, deadline),
                        )
                        .await
                        .unwrap_or(false)
                        {
                            return Err(ApiError(
                                StatusCode::CONFLICT,
                                "workspace_cleanup_pending",
                            ));
                        }
                        return Err(original);
                    }
                }
                // The gateway owns asynchronous cleanup. A later retry must
                // observe an empty list before templates or workspace are removed.
                return Err(ApiError(StatusCode::CONFLICT, "workspace_cleanup_pending"));
            }
        }
        Err(error) if error.code() == tonic::Code::NotFound => (),
        Err(error) => return Err(remote(error)),
    }
    if cascade {
        cleanup::remove_providers(&mut client, binding).await?;
    }
    crate::templates::remove_named(&mut client, binding, crate::templates::NAME).await?;
    for placement in app.config.placements() {
        crate::templates::remove_named(&mut client, binding, placement.template).await?;
    }
    for sized in app.config.sized_templates() {
        crate::templates::remove_named(&mut client, binding, &sized).await?;
    }
    crate::templates::remove_retired_project_templates(&mut client, binding).await?;
    membership::remove_members(&mut client, binding, app.config.deployment_profile).await?;
    client
        .delete_workspace(request(
            app,
            DeleteWorkspaceRequest {
                name: binding.workspace_id.clone(),
                allow_missing: true,
                request_id: String::new(),
            },
        )?)
        .await
        .map_err(remote)?;
    match client
        .get_workspace(GetWorkspaceRequest {
            name: binding.workspace_id.clone(),
        })
        .await
    {
        Err(error) if error.code() == tonic::Code::NotFound => {}
        Err(error) => return Err(remote(error)),
        Ok(_) => return Err(ApiError(StatusCode::CONFLICT, "workspace_cleanup_pending")),
    }
    Ok(())
}

/// Verify both the durable binding and the gateway workspace have been removed.
pub async fn verify_removed(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    app.config
        .tenant_name(&tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    let _guard = app.store.mutation.lock().await;
    if app
        .store
        .binding(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .is_some()
    {
        return Err(ApiError(StatusCode::CONFLICT, "workspace_cleanup_pending"));
    }
    for runtime in app.config.runtimes() {
        let mut client = admin_client(&app.for_runtime(runtime)?).await?;
        match client
            .get_workspace(GetWorkspaceRequest {
                name: tenant.clone(),
            })
            .await
        {
            Err(error) if error.code() == tonic::Code::NotFound => {}
            Err(error) => return Err(remote(error)),
            Ok(_) => return Err(ApiError(StatusCode::CONFLICT, "workspace_cleanup_pending")),
        }
    }
    Ok(Json(json!({"tenant_id":tenant,"deleted":true})))
}

fn cleanup_metadata<'a>(
    binding: &Binding,
    sandbox: &'a Sandbox,
) -> Result<&'a ObjectMeta, ApiError> {
    let metadata = sandbox
        .metadata
        .as_ref()
        .ok_or(ApiError(StatusCode::CONFLICT, "sandbox_ownership_unknown"))?;
    if metadata.workspace != binding.workspace_id || metadata.name.is_empty() {
        return Err(ApiError(StatusCode::CONFLICT, "sandbox_ownership_mismatch"));
    }
    Ok(metadata)
}

/// A failed acknowledgement is pending only with independent, exact-target proof.
async fn cleanup_pending_after_error(
    client: &mut open_shell_client::OpenShellClient<Channel>,
    binding: &Binding,
    expected: &ObjectMeta,
    deadline: tokio::time::Instant,
) -> bool {
    if expected.id.is_empty() {
        return false;
    }
    let mut page_token = String::new();
    let mut pages = std::collections::BTreeSet::new();
    let mut found = false;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        let Ok(response) = client
            .list_sandboxes(ListSandboxesRequest {
                workspace_scope: scope(&binding.workspace_id),
                page_size: 100,
                page_token,
                label_selector: String::new(),
            })
            .await
        else {
            return false;
        };
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        let list = response.into_inner();
        for sandbox in &list.sandboxes {
            let Ok(metadata) = cleanup_metadata(binding, sandbox) else {
                return false;
            };
            if metadata.id == expected.id {
                if found
                    || metadata.name != expected.name
                    || sandbox.status.as_ref().map(|status| status.phase)
                        != Some(SandboxPhase::Deleting as i32)
                {
                    return false;
                }
                found = true;
            } else if metadata.name == expected.name {
                return false;
            }
        }
        page_token = list.next_page_token;
        if page_token.is_empty() {
            return tokio::time::Instant::now() < deadline;
        }
        if !pages.insert(page_token.clone()) {
            return false;
        }
    }
}

/// Check whether a preserved workspace has no sandboxes, without enrolling or deleting it.
pub async fn idle(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let result = idle_workspace(&app, &headers, &tenant).await.map(Json);
    let mut response = result.into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

async fn idle_workspace(
    app: &App,
    headers: &HeaderMap,
    tenant: &str,
) -> Result<serde_json::Value, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, headers)
        .await?;
    app.config
        .tenant_name(tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    let _guard = app.store.mutation.lock().await;
    let binding = app
        .store
        .binding(tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .ok_or(ApiError(
            StatusCode::NOT_FOUND,
            "workspace_binding_not_found",
        ))?;
    let mut empty = true;
    for runtime in app.config.runtimes() {
        let list = admin_client(&app.for_runtime(runtime)?)
            .await?
            .list_sandboxes(request(
                app,
                ListSandboxesRequest {
                    workspace_scope: scope(&binding.workspace_id),
                    page_size: 1,
                    page_token: String::new(),
                    label_selector: String::new(),
                },
            )?)
            .await
            .map_err(remote)?
            .into_inner();
        empty &= workspace_is_empty(&list);
    }
    Ok(json!({"tenant_id":tenant,"empty":empty}))
}

fn workspace_is_empty(list: &ListSandboxesResponse) -> bool {
    list.sandboxes.is_empty() && list.next_page_token.is_empty()
}

/// Readiness includes an actual gateway health RPC, without issuing workload authority.
pub async fn ready(State(app): State<App>) -> Result<StatusCode, ApiError> {
    for runtime in app.config.runtimes() {
        client(&app.for_runtime(runtime)?)
            .await?
            .health(HealthRequest {})
            .await
            .map_err(remote)?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
#[path = "provision_cleanup_tests.rs"]
mod cleanup_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn idle_requires_an_empty_complete_page() {
        let mut list = super::ListSandboxesResponse::default();
        assert!(super::workspace_is_empty(&list));
        list.next_page_token = "more".into();
        assert!(!super::workspace_is_empty(&list));
        list.next_page_token.clear();
        list.sandboxes.push(super::Sandbox::default());
        assert!(!super::workspace_is_empty(&list));
    }

    #[test]
    fn enrollment_callers_cannot_select_operator_resources() {
        assert!(
            serde_json::from_value::<super::Enrollment>(serde_json::json!({
                "sandbox_resource_profile":"local-1cpu-2gib"
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<super::Enrollment>(serde_json::json!({
                "resources":{"cpu":"32","memory":"128Gi"}
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn local_operator_template_is_exact_and_conflicting_hosted_profile_is_retained() {
        use crate::config::SandboxResourceProfile;
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("local-dogfood")
            .expect("private fixture binding");
        let mut client = super::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        let version = crate::templates::ensure(
            &mut client,
            &binding,
            &fixture.app.config.sandbox_image,
            SandboxResourceProfile::Local1Cpu2Gib,
        )
        .await
        .expect("local template creation");
        assert_eq!(version, "1");
        let key = "local-dogfood/system-agent";
        let original = fixture
            .state
            .templates
            .lock()
            .await
            .get(key)
            .expect("observed local template")
            .clone();
        let workload = original
            .spec
            .as_ref()
            .expect("template spec")
            .workload
            .as_ref()
            .expect("template workload");
        let resources = workload.resources.as_ref().expect("template capacities");
        assert_eq!(resources.cpu, "1");
        assert_eq!(resources.memory, "2Gi");
        assert!(
            crate::templates::ensure(
                &mut client,
                &binding,
                &fixture.app.config.sandbox_image,
                SandboxResourceProfile::Hosted2Cpu4Gib
            )
            .await
            .is_err()
        );
        assert_eq!(
            fixture.state.templates.lock().await.get(key),
            Some(&original)
        );
    }

    /// A workspace enrolled before a sandbox image or profile rollout stays deletable.
    #[tokio::test]
    async fn cascade_removal_deletes_an_owned_template_from_an_earlier_spec() {
        use crate::config::SandboxResourceProfile;
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("private fixture binding");
        let mut client = super::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        client
            .create_workspace(super::CreateWorkspaceRequest {
                name: binding.workspace_id.clone(),
                labels: [
                    ("platform.managed-by".into(), "sandbox-access".into()),
                    ("platform.tenant-id".into(), binding.tenant_id.clone()),
                ]
                .into(),
                request_id: String::new(),
            })
            .await
            .expect("owned workspace exists before its templates");
        let earlier = crate::config::Config {
            sandbox_image: "registry.example/old@sha256:0000".into(),
            sandbox_resource_profile: SandboxResourceProfile::Local1Cpu2Gib,
            ..fixture.app.config.as_ref().clone()
        };
        crate::templates::ensure_configured(&mut client, &binding, &earlier)
            .await
            .expect("template enrolled under the earlier spec");
        let key = "tenant-a/system-agent";
        assert!(fixture.state.templates.lock().await.contains_key(key));
        super::remove_runtime(&fixture.app, &binding, true, tokio::time::Instant::now())
            .await
            .expect("owned template removed after a spec change");
        assert!(!fixture.state.templates.lock().await.contains_key(key));
    }

    #[tokio::test]
    async fn cascade_removal_refuses_a_template_owned_by_another_tenant_or_workspace() {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .prepare("tenant-a")
            .expect("private fixture binding");
        let mut client = super::admin_client(&fixture.app)
            .await
            .expect("authenticated operator channel");
        client
            .create_workspace(super::CreateWorkspaceRequest {
                name: binding.workspace_id.clone(),
                labels: [
                    ("platform.managed-by".into(), "sandbox-access".into()),
                    ("platform.tenant-id".into(), binding.tenant_id.clone()),
                ]
                .into(),
                request_id: String::new(),
            })
            .await
            .expect("owned workspace exists before its templates");
        crate::templates::ensure_configured(&mut client, &binding, &fixture.app.config)
            .await
            .expect("current template");
        let key = "tenant-a/system-agent";
        let original = fixture.state.templates.lock().await[key].clone();
        let relabel = |key: &str, value: &str| {
            let mut foreign = original.clone();
            foreign
                .metadata
                .as_mut()
                .expect("metadata")
                .labels
                .insert(key.into(), value.into());
            foreign
        };
        let mut other_workspace = original.clone();
        other_workspace
            .metadata
            .as_mut()
            .expect("metadata")
            .workspace = "tenant-b".into();
        for foreign in [
            relabel("platform.tenant-id", "tenant-b"),
            relabel("platform.managed-by", "someone-else"),
            other_workspace,
        ] {
            fixture
                .state
                .templates
                .lock()
                .await
                .insert(key.into(), foreign.clone());
            let error =
                super::remove_runtime(&fixture.app, &binding, true, tokio::time::Instant::now())
                    .await
                    .expect_err("a foreign template is never deleted");
            assert_eq!(
                (error.0, error.1),
                (StatusCode::CONFLICT, "template_mismatch")
            );
            assert_eq!(fixture.state.templates.lock().await[key], foreign);
        }
    }

    use super::*;
    use axum::{body::Body, http::Request};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    /// A rename must update the documented body, where the release order lives.
    #[test]
    fn documented_enrollment_body_matches_the_wire_contract() {
        let body = include_str!("../README.md")
            .split_once("A PUT body is:\n\n```json\n")
            .and_then(|(_, rest)| rest.split_once("\n```"))
            .expect("README enrollment body")
            .0;
        let enrollment: Enrollment = serde_json::from_str(body).expect("documented body");
        assert!(enrollment.identity.is_some());
        assert!(enrollment.studio_endpoint.is_some() && enrollment.studio_ca_pem.is_some());
    }

    #[tokio::test]
    async fn authenticated_enrollment_is_durable_idempotent_and_scoped() {
        let fixture = crate::test_fixture::fixture().await;
        let key_path = fixture._dir.path().join("server.key");
        let output = std::process::Command::new("openssl")
            .args([
                "rsa",
                "-in",
                key_path.to_str().expect("test path"),
                "-modulus",
                "-noout",
            ])
            .output()
            .expect("public RSA modulus");
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).expect("public modulus");
        let modulus = hex::decode(
            text.trim()
                .strip_prefix("Modulus=")
                .expect("modulus output"),
        )
        .expect("public modulus");
        let key = json!({"kty":"RSA","n":URL_SAFE_NO_PAD.encode(modulus),"e":"AQAB","kid":"google-test","alg":"RS256","use":"sig"});
        fixture
            .app
            .identity
            .seed_google_keys(
                serde_json::from_value(json!({"keys":[key]})).expect("public test key"),
            )
            .await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let claims = json!({"iss":"https://accounts.google.com","aud":fixture.app.config.google_audience,"sub":"test-service-account","email":"manager@example.iam.gserviceaccount.com","email_verified":true,"exp":now+300});
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("google-test".into());
        let signer = jsonwebtoken::EncodingKey::from_rsa_pem(
            &std::fs::read(key_path).expect("test private key"),
        )
        .expect("test signing key");
        let token =
            jsonwebtoken::encode(&header, &claims, &signer).expect("test Google-shaped token");
        let mut wrong = claims.clone();
        wrong["aud"] = json!("wrong-audience");
        let wrong = jsonwebtoken::encode(&header, &wrong, &signer).expect("wrong audience token");
        let app = crate::router(fixture.app.clone());
        let cert = std::fs::read_to_string(&fixture.app.config.private_ca_file)
            .expect("public certificate");
        let body = json!({"studio_ca_pem":cert,"identity":{"principal":{"issuer":fixture.app.config.issuer,"subject":"tenant:tenant-c"},"audience":fixture.app.config.audience,"owner_subject":"tenant:tenant-c:owner","studio_subject":"tenant:tenant-c:studio","issuer_ca_pem":cert}});
        let call = |method: &str, credential: &str, body: &serde_json::Value| {
            Request::builder()
                .method(method)
                .uri("/v1/tenants/tenant-c/workspace")
                .header("authorization", format!("Bearer {credential}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request")
        };
        assert_eq!(
            app.clone()
                .oneshot(call("PUT", &wrong, &body))
                .await
                .expect("response")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let first = app
            .clone()
            .oneshot(call("PUT", &token, &body))
            .await
            .expect("response");
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()["cache-control"], "no-store");
        let first: serde_json::Value =
            serde_json::from_slice(&first.into_body().collect().await.expect("body").to_bytes())
                .expect("enrollment");
        assert_eq!(first["workspace_id"], "tenant-c");
        assert_eq!(first["principal"]["subject"], "tenant:tenant-c");
        let idle = |credential: &str| {
            Request::builder()
                .uri("/v1/tenants/tenant-c/workspace/idle")
                .header("authorization", format!("Bearer {credential}"))
                .body(Body::empty())
                .expect("idle request")
        };
        assert_eq!(
            app.clone()
                .oneshot(idle(&wrong))
                .await
                .expect("denial")
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let binding = fixture.app.store.binding("tenant-c").expect("binding");
        let response = app
            .clone()
            .oneshot(idle(&token))
            .await
            .expect("idle response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store");
        let value: serde_json::Value = serde_json::from_slice(
            &response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes(),
        )
        .expect("idle result");
        assert_eq!(value, json!({"tenant_id":"tenant-c","empty":true}));
        assert_eq!(
            binding,
            fixture
                .app
                .store
                .binding("tenant-c")
                .expect("unchanged binding")
        );

        assert_eq!(first["workload_template"], "system-agent");
        assert_eq!(first["workload_template_version"], "1");
        let owners = first["owner_workloads"]
            .as_array()
            .expect("owner workloads");
        assert_eq!(owners.len(), fixture.app.config.owner_placements.len());
        for owner in &fixture.app.config.owner_placements {
            let tuple = owners
                .iter()
                .find(|value| value["workload_template"] == owner.template)
                .expect("owner tuple");
            assert_eq!(tuple["sandbox_image"], owner.image);
            let actual = fixture.state.templates.lock().await
                [&format!("tenant-c/{}", owner.template)]
                .metadata
                .as_ref()
                .expect("template metadata")
                .resource_version;
            assert_eq!(tuple["workload_template_version"], actual.to_string());
        }
        assert_eq!(
            first["sandbox_image"],
            format!("registry.example/guest@sha256:{}", "a".repeat(64))
        );
        let retry = app
            .clone()
            .oneshot(call("PUT", &token, &body))
            .await
            .expect("response");
        assert_eq!(retry.status(), StatusCode::OK);
        // The workspace got the fixed provider profiles once; the retry found them.
        assert_eq!(
            *fixture
                .state
                .profile_imports
                .lock()
                .expect("fixture profile imports"),
            [
                "docker/tenant-c/github-user",
                "docker/tenant-c/github-installation"
            ]
        );
        let retry: serde_json::Value =
            serde_json::from_slice(&retry.into_body().collect().await.expect("body").to_bytes())
                .expect("retry");
        assert_eq!(first["principal"], retry["principal"]);
        assert!(first.get("service_token").is_none());
        assert_eq!(
            first["workload_template_version"],
            retry["workload_template_version"]
        );
        // The same authenticated enrollment replaces role subjects in place and
        // retires the replaced owner's workspace membership.
        let mut reowned = body.clone();
        reowned["identity"]["owner_subject"] = json!("tenant:tenant-c:owner-2");
        reowned["identity"]["studio_subject"] = json!("tenant:tenant-c:studio-2");
        let updated = app
            .clone()
            .oneshot(call("PUT", &token, &reowned))
            .await
            .expect("response");
        assert_eq!(updated.status(), StatusCode::OK);
        let owner_gateway = |subject: &str| {
            system_identity::Principal::new(&fixture.app.config.issuer, subject)
                .expect("owner principal")
                .gateway_subject()
        };
        let members: Vec<_> = fixture.state.members.lock().await["tenant-c"]
            .iter()
            .map(|member| member.principal_subject.clone())
            .collect();
        assert!(members.contains(&owner_gateway("tenant:tenant-c:owner-2")));
        assert!(!members.contains(&owner_gateway("tenant:tenant-c:owner")));
        assert_eq!(
            fixture
                .app
                .store
                .registration("tenant-c")
                .expect("registration")
                .and_then(|registration| registration.studio_subject),
            Some("tenant:tenant-c:studio-2".into())
        );
        let mut runtime = body.clone();
        runtime["identity"]["principal"]["subject"] = json!("tenant:tenant-c:other");
        let changed = app
            .clone()
            .oneshot(call("PUT", &token, &runtime))
            .await
            .expect("response");
        assert_eq!(changed.status(), StatusCode::CONFLICT);
        let restored = app
            .clone()
            .oneshot(call("PUT", &token, &body))
            .await
            .expect("response");
        assert_eq!(restored.status(), StatusCode::OK);
        let template_key = "tenant-c/system-agent";
        let original = fixture
            .state
            .templates
            .lock()
            .await
            .get(template_key)
            .expect("owned template")
            .clone();
        let workload = original
            .spec
            .as_ref()
            .expect("template spec")
            .workload
            .as_ref()
            .expect("workload");
        assert_eq!(workload.resources.as_ref().expect("resources").cpu, "2");
        assert_eq!(
            workload.resources.as_ref().expect("resources").memory,
            "4Gi"
        );
        for field in [
            "image",
            "cpu",
            "memory",
            "environment",
            "owner",
            "workspace",
            "version",
            "driver",
        ] {
            let mut changed = original.clone();
            let metadata = changed.metadata.as_mut().expect("metadata");
            let spec = changed.spec.as_mut().expect("spec");
            let workload = spec.workload.as_mut().expect("workload");
            match field {
                "image" => {
                    workload.image = format!("registry.example/other@sha256:{}", "b".repeat(64))
                }
                "cpu" => workload.resources.as_mut().expect("resources").cpu = "3".into(),
                "memory" => workload.resources.as_mut().expect("resources").memory = "8Gi".into(),
                "environment" => {
                    workload.environment.insert("UNTRUSTED".into(), "1".into());
                }
                "owner" => {
                    metadata
                        .labels
                        .insert("platform.tenant-id".into(), "other".into());
                }
                "workspace" => metadata.workspace = "other".into(),
                "version" => metadata.resource_version = 0,
                "driver" => spec.driver_config = Some(Default::default()),
                _ => unreachable!("known test field"),
            }
            fixture
                .state
                .templates
                .lock()
                .await
                .insert(template_key.into(), changed.clone());
            let status = app
                .clone()
                .oneshot(call("PUT", &token, &body))
                .await
                .expect("changed template response")
                .status();
            let stored = fixture
                .state
                .templates
                .lock()
                .await
                .get(template_key)
                .cloned();
            if matches!(field, "owner" | "workspace" | "version") {
                // A template this access service does not own is never replaced.
                assert_eq!(
                    status,
                    StatusCode::CONFLICT,
                    "changed {field} must not be adopted"
                );
                assert_eq!(
                    stored,
                    Some(changed),
                    "enrollment must not overwrite {field}"
                );
                fixture
                    .state
                    .templates
                    .lock()
                    .await
                    .insert(template_key.into(), original.clone());
            } else {
                // An owned template with another spec (for example an earlier release's
                // image) is replaced by the operator-pinned one, never adopted.
                assert_eq!(status, StatusCode::OK, "changed {field} converges");
                assert_eq!(
                    stored.as_ref().and_then(|template| template.spec.as_ref()),
                    original.spec.as_ref(),
                    "enrollment restores the pinned {field}"
                );
            }
        }
        let untrusted =
            json!({"studio_ca_pem":body["studio_ca_pem"],"sandbox_image":"caller-controlled"});
        assert_eq!(
            app.clone()
                .oneshot(call("PUT", &token, &untrusted))
                .await
                .expect("invalid enrollment")
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        // Removal refuses while the workspace holds a template it does not own.
        let mut foreign = original.clone();
        foreign
            .metadata
            .as_mut()
            .expect("metadata")
            .labels
            .insert("platform.tenant-id".into(), "other".into());
        fixture
            .state
            .templates
            .lock()
            .await
            .insert(template_key.into(), foreign);
        assert_eq!(
            app.clone()
                .oneshot(call("DELETE", &token, &json!({})))
                .await
                .expect("conflicting delete")
                .status(),
            StatusCode::CONFLICT
        );
        fixture
            .state
            .templates
            .lock()
            .await
            .insert(template_key.into(), original);
        let bad = json!({"studio_ca_pem":body["studio_ca_pem"],"identity":body["identity"],"workspace_id":"another-tenant"});
        assert_eq!(
            app.clone()
                .oneshot(call("PUT", &token, &bad))
                .await
                .expect("response")
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/ready")
                        .body(Body::empty())
                        .expect("request")
                )
                .await
                .expect("health")
                .status(),
            StatusCode::NO_CONTENT
        );
        let owned = super::Sandbox {
            metadata: Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
                name: "job".into(),
                workspace: "tenant-c".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-c".into(), vec![owned.clone()]);
        assert_eq!(
            app.clone()
                .oneshot(call("DELETE", &token, &json!({})))
                .await
                .expect("nonempty")
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(fixture.state.sandboxes.lock().await["tenant-c"].len(), 1);
        let cascade = || {
            Request::builder()
                .method("DELETE")
                .uri("/v1/tenants/tenant-c/workspace?cascade=true")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .expect("cascade request")
        };
        let mut foreign = owned.clone();
        foreign.metadata.as_mut().expect("metadata").workspace = "other".into();
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-c".into(), vec![owned.clone(), foreign]);
        assert_eq!(
            app.clone()
                .oneshot(cascade())
                .await
                .expect("foreign refusal")
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            fixture.state.sandboxes.lock().await["tenant-c"].len(),
            2,
            "validate the entire page before deleting"
        );
        fixture
            .state
            .sandboxes
            .lock()
            .await
            .insert("tenant-c".into(), vec![owned]);
        assert_eq!(
            app.clone()
                .oneshot(cascade())
                .await
                .expect("queued cleanup")
                .status(),
            StatusCode::CONFLICT
        );
        assert!(fixture.state.sandboxes.lock().await["tenant-c"].is_empty());
        assert!(
            fixture
                .app
                .store
                .binding("tenant-c")
                .expect("binding")
                .is_some()
        );
        assert!(fixture.state.members.lock().await["tenant-c"].is_empty());
        let bindings = fixture.app.config.state_dir.join("bindings.json");
        let stranded = std::fs::read(&bindings).expect("bindings before removal");
        assert_eq!(
            app.clone()
                .oneshot(cascade())
                .await
                .expect("completed cleanup")
                .status(),
            StatusCode::NO_CONTENT
        );
        let verification = Request::builder()
            .uri("/v1/tenants/tenant-c/workspace/deletion")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .expect("verify request");
        assert_eq!(
            app.clone()
                .oneshot(verification)
                .await
                .expect("verified")
                .status(),
            StatusCode::OK
        );
        assert!(
            fixture
                .app
                .store
                .binding("tenant-c")
                .expect("lookup")
                .is_none()
        );
        assert!(
            !fixture
                .state
                .templates
                .lock()
                .await
                .contains_key(template_key),
            "owned template must be removed before workspace"
        );
        // Tombstone landed but the bindings rewrite was lost; the retry must purge it.
        std::fs::write(&bindings, &stranded).expect("stranded binding");
        assert_eq!(
            app.oneshot(call("DELETE", &token, &json!({})))
                .await
                .expect("retry")
                .status(),
            StatusCode::NO_CONTENT
        );
        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&bindings).expect("bindings after retry"))
                .expect("stored bindings");
        assert!(stored.get("tenant-c").is_none());
    }
}

#[cfg(test)]
pub(crate) mod local_provisioner_tests {
    use super::*;
    use crate::identity::Identity;
    use axum::{body::Body, http::Request};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use tower::ServiceExt;

    const LOCAL_TOKEN: &str = "local-provisioner-token-0123456789abcdef";
    const HOSTED_TOKEN: &str = "hosted-provisioner-token-0123456789abcdef";

    #[tokio::test]
    async fn hosted_provisioner_token_is_scoped_to_control_operations() {
        let mut fixture = crate::test_fixture::fixture().await;
        let google = google_token(&fixture).await;
        let path = token_file(
            fixture._dir.path(),
            "hosted-provisioner",
            HOSTED_TOKEN,
            0o600,
        );
        let mut config = fixture.app.config.as_ref().clone();
        config.provisioner_token_file = Some(path);
        config.google_audience.clear();
        config.provisioner_emails.clear();
        config.validate().expect("hosted token configuration");
        fixture.app.identity = Identity::load(&config).expect("hosted token loads");
        fixture.app.config = std::sync::Arc::new(config);
        let router = crate::router(fixture.app.clone());
        assert_eq!(
            enroll_status(&fixture.app, &router, HOSTED_TOKEN).await,
            StatusCode::OK
        );
        for token in [
            "incorrect-hosted-provisioner-token-0123456789",
            google.as_str(),
        ] {
            assert_eq!(
                enroll_status(&fixture.app, &router, token).await,
                StatusCode::UNAUTHORIZED
            );
        }
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {HOSTED_TOKEN}").parse().expect("header"),
        );
        assert!(
            fixture
                .app
                .identity
                .authenticate(&fixture.app.store, &headers, "test")
                .await
                .is_err(),
            "a provisioner credential must never become a tenant identity"
        );
        headers.append(
            "authorization",
            format!("Bearer {HOSTED_TOKEN}").parse().expect("header"),
        );
        assert!(
            fixture
                .app
                .identity
                .provisioner(&fixture.app.config, &fixture.app.http, &headers)
                .await
                .is_err(),
            "duplicate authorization headers are refused"
        );
        assert!(
            fixture
                .app
                .identity
                .provisioner(
                    &fixture.app.config,
                    &fixture.app.http,
                    &axum::http::HeaderMap::new()
                )
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn hosted_provisioner_token_cannot_mix_authentication_modes() {
        let fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        config.provisioner_token_file = Some(fixture._dir.path().join("hosted-token"));
        assert!(
            config.validate().is_err(),
            "Google identity and hosted token cannot both be enabled"
        );
        config.google_audience.clear();
        config.provisioner_emails.clear();
        config
            .validate()
            .expect("one explicit hosted authentication mode");
        config.local_provisioner_token_file = Some(fixture._dir.path().join("local-token"));
        assert!(
            config.validate().is_err(),
            "local and hosted tokens cannot both be enabled"
        );
        config.local_provisioner_token_file = None;
        config.provisioner_token_file = Some("relative-token".into());
        assert!(
            config.validate().is_err(),
            "hosted token path must be absolute"
        );
        config.provisioner_token_file = Some(config.service_identity_file.clone());
        assert!(
            config.validate().is_err(),
            "hosted token cannot reuse another identity file"
        );
    }

    #[tokio::test]
    async fn hosted_provisioner_token_file_must_be_private_regular_and_bounded() {
        let fixture = crate::test_fixture::fixture().await;
        let load = |path: PathBuf| {
            let mut config = fixture.app.config.as_ref().clone();
            config.provisioner_token_file = Some(path);
            config.google_audience.clear();
            config.provisioner_emails.clear();
            config.validate()?;
            Identity::load(&config).map(|_| ())
        };
        let dir = fixture._dir.path();
        let good = token_file(dir, "hosted-good", HOSTED_TOKEN, 0o400);
        load(good.clone()).expect("private read-only token");
        assert!(load(token_file(dir, "hosted-shared", HOSTED_TOKEN, 0o640)).is_err());
        assert!(load(token_file(dir, "hosted-long", &"a".repeat(4097), 0o600)).is_err());
        assert!(load(token_file(dir, "hosted-short", &"a".repeat(31), 0o600)).is_err());
        let link = dir.join("hosted-link");
        std::os::unix::fs::symlink(good, &link).expect("test symlink");
        assert!(
            load(link).is_err(),
            "projected secrets must be copied to a private regular file"
        );
    }

    /// A Google-shaped token that the Google path accepts for this fixture.
    pub(crate) async fn google_token(fixture: &crate::test_fixture::Fixture) -> String {
        let key_path = fixture._dir.path().join("server.key");
        let output = std::process::Command::new("openssl")
            .args([
                "rsa",
                "-in",
                key_path.to_str().expect("test path"),
                "-modulus",
                "-noout",
            ])
            .output()
            .expect("public RSA modulus");
        let text = String::from_utf8(output.stdout).expect("public modulus");
        let modulus = hex::decode(
            text.trim()
                .strip_prefix("Modulus=")
                .expect("modulus output"),
        )
        .expect("public modulus");
        let key = json!({"kty":"RSA","n":URL_SAFE_NO_PAD.encode(modulus),"e":"AQAB","kid":"google-test","alg":"RS256","use":"sig"});
        fixture
            .app
            .identity
            .seed_google_keys(serde_json::from_value(json!({"keys":[key]})).expect("public key"))
            .await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let claims = json!({"iss":"https://accounts.google.com","aud":fixture.app.config.google_audience,"sub":"test-service-account","email":"manager@example.iam.gserviceaccount.com","email_verified":true,"exp":now+300});
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("google-test".into());
        jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_rsa_pem(&std::fs::read(key_path).expect("key"))
                .expect("signing key"),
        )
        .expect("Google-shaped token")
    }

    fn token_file(dir: &std::path::Path, name: &str, contents: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).expect("token file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("mode");
        path
    }

    async fn enroll_status(
        app: &crate::App,
        router: &axum::Router,
        credential: &str,
    ) -> StatusCode {
        let cert =
            std::fs::read_to_string(&app.config.private_ca_file).expect("public certificate");
        let body = json!({"studio_ca_pem":cert,"identity":{"principal":{"issuer":app.config.issuer,"subject":"tenant:tenant-c"},"audience":app.config.audience,"owner_subject":"tenant:tenant-c:owner","studio_subject":"tenant:tenant-c:studio","issuer_ca_pem":cert}});
        router
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/v1/tenants/tenant-c/workspace")
                    .header("authorization", format!("Bearer {credential}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .expect("request"),
            )
            .await
            .expect("response")
            .status()
    }

    #[tokio::test]
    async fn local_token_is_the_only_provisioner_credential() {
        let mut fixture = crate::test_fixture::fixture().await;
        let google = google_token(&fixture).await;
        let router = crate::router(fixture.app.clone());
        assert_eq!(
            enroll_status(&fixture.app, &router, &google).await,
            StatusCode::OK,
            "the Google path accepts the fixture token while local mode is off"
        );

        let path = token_file(
            fixture._dir.path(),
            "local-provisioner-token",
            &format!("{LOCAL_TOKEN}\n"),
            0o600,
        );
        let mut config = fixture.app.config.as_ref().clone();
        config.local_provisioner_token_file = Some(path);
        fixture.app.identity = Identity::load(&config).expect("local token loads");
        fixture.app.config = std::sync::Arc::new(config);
        let router = crate::router(fixture.app.clone());
        for _ in 0..2 {
            assert_eq!(
                enroll_status(&fixture.app, &router, LOCAL_TOKEN).await,
                StatusCode::OK,
                "the trimmed file contents enroll the tenant, idempotently"
            );
        }
        for wrong in [
            "local-provisioner-token-0123456789abcdeX".to_owned(),
            format!("{LOCAL_TOKEN}x"),
            "short".to_owned(),
            google,
        ] {
            assert_eq!(
                enroll_status(&fixture.app, &router, &wrong).await,
                StatusCode::UNAUTHORIZED,
                "only the local token is accepted when local mode is on"
            );
        }
    }

    #[tokio::test]
    async fn local_token_file_is_validated_at_startup() {
        let fixture = crate::test_fixture::fixture().await;
        let dir = fixture._dir.path();
        let load = |path: PathBuf| {
            let mut config = fixture.app.config.as_ref().clone();
            config.local_provisioner_token_file = Some(path);
            Identity::load(&config).map(|_| ())
        };
        load(token_file(dir, "good", LOCAL_TOKEN, 0o600)).expect("owner-only file");
        load(token_file(dir, "read-only", LOCAL_TOKEN, 0o400)).expect("owner read-only file");
        for (name, mode) in [("group", 0o640), ("other", 0o604), ("world", 0o644)] {
            assert!(
                load(token_file(dir, name, LOCAL_TOKEN, mode)).is_err(),
                "{name}-accessible token file is refused"
            );
        }
        assert!(load(token_file(dir, "short", &"a".repeat(31), 0o600)).is_err());
        assert!(load(token_file(dir, "blank", "  \n", 0o600)).is_err());
        assert!(
            load(token_file(
                dir,
                "spaced",
                &format!("{LOCAL_TOKEN} x"),
                0o600
            ))
            .is_err()
        );
        assert!(load(dir.join("missing")).is_err());
        assert!(load(dir.to_owned()).is_err());
    }

    /// Studio saves `github-user` and `github-installation` providers to both gateways
    /// in dual runtime, so enrollment imports their profiles into each, once.
    #[tokio::test]
    async fn enrollment_imports_the_fixed_profiles_on_every_gateway_once() {
        let mut fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        fixture.app.config = std::sync::Arc::new(config);
        let google = google_token(&fixture).await;
        let router = crate::router(fixture.app.clone());
        for _ in 0..2 {
            assert_eq!(
                enroll_status(&fixture.app, &router, &google).await,
                StatusCode::OK
            );
        }
        let mut imports = fixture
            .state
            .profile_imports
            .lock()
            .expect("fixture profile imports")
            .clone();
        imports.sort();
        assert_eq!(
            imports,
            [
                "docker/tenant-c/github-installation",
                "docker/tenant-c/github-user",
                "standard/tenant-c/github-installation",
                "standard/tenant-c/github-user",
            ]
        );
    }
}
