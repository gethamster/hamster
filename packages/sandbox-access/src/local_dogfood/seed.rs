use crate::{
    App,
    proto::openshell::{
        datamodel::v1::{WorkspaceSelector, workspace_selector},
        v1::*,
    },
    store::Binding,
};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, time::Duration};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

fn scope(workspace: &str) -> Option<WorkspaceSelector> {
    Some(WorkspaceSelector {
        selection: Some(workspace_selector::Selection::Workspace(workspace.into())),
    })
}
pub(super) async fn seed(app: &App, binding: &Binding) -> Result<String> {
    let config = &app.config;
    let channel = Channel::from_shared(config.gateway_endpoint.clone())?
        .tls_config(
            ClientTlsConfig::new()
                .ca_certificate(Certificate::from_pem(std::fs::read(
                    &config.private_ca_file,
                )?))
                .identity(Identity::from_pem(
                    std::fs::read(&config.admin_client_cert_file)?,
                    std::fs::read(&config.admin_client_key_file)?,
                )),
        )?
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .connect()
        .await?;
    let mut client = open_shell_client::OpenShellClient::new(channel);
    let workspace = match client
        .get_workspace(GetWorkspaceRequest {
            name: binding.workspace_id.clone(),
        })
        .await
    {
        Ok(value) => value.into_inner().workspace,
        Err(status) if status.code() == tonic::Code::NotFound => {
            client
                .create_workspace(CreateWorkspaceRequest {
                    name: binding.workspace_id.clone(),
                    labels: HashMap::from([
                        ("platform.tenant-id".into(), binding.tenant_id.clone()),
                        ("platform.managed-by".into(), "sandbox-access".into()),
                    ]),
                    request_id: String::new(),
                })
                .await?
                .into_inner()
                .workspace
        }
        Err(status) => return Err(status.into()),
    };
    let metadata = workspace
        .and_then(|workspace| workspace.metadata)
        .context("gateway workspace metadata missing")?;
    ensure!(
        metadata.name == binding.workspace_id
            && metadata.labels.get("platform.tenant-id") == Some(&binding.tenant_id)
            && metadata
                .labels
                .get("platform.managed-by")
                .map(String::as_str)
                == Some("sandbox-access"),
        "refusing foreign workspace"
    );
    match client
        .add_workspace_member(AddWorkspaceMemberRequest {
            workspace_scope: scope(&binding.workspace_id),
            principal_subject: binding.tenant_principal.clone(),
            role: WorkspaceRole::User as i32,
            request_id: String::new(),
        })
        .await
    {
        Ok(_) => {}
        Err(status) if status.code() == tonic::Code::AlreadyExists => {
            let members = client
                .list_workspace_members(ListWorkspaceMembersRequest {
                    workspace_scope: scope(&binding.workspace_id),
                    page_size: 1000,
                    page_token: String::new(),
                })
                .await?
                .into_inner();
            ensure!(
                members.next_page_token.is_empty()
                    && members.members.iter().any(|member| member.principal_subject
                        == binding.tenant_principal
                        && member.role == WorkspaceRole::User as i32),
                "workspace membership differs from fixture enrollment"
            );
        }
        Err(status) => return Err(status.into()),
    }
    let version = crate::templates::ensure(
        &mut client,
        binding,
        &config.sandbox_image,
        config.sandbox_resource_profile,
    )
    .await
    .map_err(|error| anyhow::anyhow!("fixture template enrollment rejected: {}", error.1))?;
    app.store.publish(binding.clone())?;
    Ok(version)
}
