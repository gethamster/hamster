use crate::{App, proto::openshell::v1::*, store::Binding};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, time::Duration};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Identity};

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
    crate::provision::ensure_members(
        &mut client,
        binding,
        config.network_profile.is_some(),
        config.deployment_profile,
        None,
    )
    .await
    .map_err(|error| anyhow::anyhow!("fixture membership enrollment rejected: {}", error.1))?;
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
