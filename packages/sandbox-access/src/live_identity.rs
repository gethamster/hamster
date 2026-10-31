//! Opt-in interoperability probe against an isolated Zitadel and OpenShell gateway.
use crate::proto::openshell::v1::{ListWorkspacesRequest, open_shell_client::OpenShellClient};
use tonic::transport::{Certificate, Channel, ClientTlsConfig};

#[tokio::test]
#[ignore = "requires isolated live issuer and gateway configuration"]
async fn gateway_accepts_the_unchanged_zitadel_principal_and_refuses_a_forged_token()
-> anyhow::Result<()> {
    let identity = system_identity::ServiceClient::load(std::path::Path::new(&std::env::var(
        "SYSTEM_IDENTITY_TEST_CONFIG",
    )?))?;
    let token = identity.bearer().await?;
    let ca = std::fs::read(std::env::var("SYSTEM_GATEWAY_TEST_CA")?)?;
    let channel = Channel::from_shared(std::env::var("SYSTEM_GATEWAY_TEST_ENDPOINT")?)?
        .tls_config(ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca)))?
        .connect()
        .await?;
    let mut client = OpenShellClient::new(channel);
    let mut request = tonic::Request::new(ListWorkspacesRequest::default());
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse()?);
    client.list_workspaces(request).await?;
    let mut forged = token.into_bytes();
    let last = forged.len() - 10;
    forged[last] = if forged[last] == b'a' { b'b' } else { b'a' };
    let mut request = tonic::Request::new(ListWorkspacesRequest::default());
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {}", String::from_utf8(forged)?).parse()?,
    );
    assert_eq!(
        client
            .list_workspaces(request)
            .await
            .expect_err("request denied")
            .code(),
        tonic::Code::Unauthenticated
    );
    Ok(())
}
