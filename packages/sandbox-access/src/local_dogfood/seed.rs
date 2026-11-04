use crate::{App, proto::openshell::v1::*, store::Binding};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, time::Duration};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

async fn client(
    app: &App,
    runtime: crate::runtime::Runtime,
) -> Result<open_shell_client::OpenShellClient<Channel>> {
    let config = app.config.for_runtime(runtime)?;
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
    Ok(open_shell_client::OpenShellClient::new(channel))
}

pub(super) async fn sandbox_id(app: &App, name: &str) -> Result<String> {
    let binding = app
        .store
        .binding("local-dogfood")?
        .context("fixture binding missing")?;
    let value = client(app, crate::runtime::Runtime::Standard).await?.get_sandbox(GetSandboxRequest {
        name: name.into(), workspace_scope: Some(crate::proto::openshell::datamodel::v1::WorkspaceSelector {
            selection: Some(crate::proto::openshell::datamodel::v1::workspace_selector::Selection::Workspace(binding.workspace_id.clone()))
        })
    }).await?.into_inner().sandbox.and_then(|s| s.metadata).context("source metadata missing")?;
    ensure!(
        value.name == name
            && value.workspace == binding.workspace_id
            && uuid::Uuid::parse_str(&value.id).is_ok(),
        "source identity differs"
    );
    Ok(value.id)
}

pub(super) async fn seed(
    app: &App,
    binding: &Binding,
    runtime: crate::runtime::Runtime,
) -> Result<String> {
    let config = app.config.for_runtime(runtime)?;
    let mut client = client(app, runtime).await?;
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
    crate::provision::ensure_members(
        &mut client,
        binding,
        config.network_profile.is_some(),
        config.deployment_profile,
        None,
    )
    .await
    .map_err(|error| anyhow::anyhow!("fixture membership enrollment rejected: {}", error.1))?;
    let sandboxes = client
        .list_sandboxes(ListSandboxesRequest {
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            page_size: 1,
            ..Default::default()
        })
        .await?
        .into_inner();
    ensure!(
        sandboxes.sandboxes.is_empty() && sandboxes.next_page_token.is_empty(),
        "fixture workspace still has sandboxes; reconcile them before replacing its template"
    );
    let version = crate::templates::converge_configured(
        &mut client,
        binding,
        &config,
        crate::config::Placement {
            template: crate::templates::NAME,
            image: &config.sandbox_image,
            resources: config.sandbox_resource_profile,
        },
    )
    .await
    .map_err(|error| anyhow::anyhow!("fixture template enrollment rejected: {}", error.1))?;
    app.store.publish(binding.clone())?;
    Ok(version)
}
