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

#[tokio::test]
#[ignore = "requires two isolated real Zitadel issuers and a federated gateway"]
async fn gateway_keeps_equal_subjects_from_different_issuers_in_separate_workspaces()
-> anyhow::Result<()> {
    use crate::proto::openshell::v1::{
        AddWorkspaceMemberRequest, CreateWorkspaceRequest, DeleteWorkspaceRequest,
        GetWorkspaceRequest, WorkspaceRole,
    };
    let load = |name: &str| -> anyhow::Result<system_identity::ServiceClient> {
        Ok(system_identity::ServiceClient::load(std::path::Path::new(
            &std::env::var(name)?,
        ))?)
    };
    let left = load("SYSTEM_IDENTITY_TEST_CONFIG")?;
    let right = load("SYSTEM_IDENTITY_SECOND_CONFIG")?;
    anyhow::ensure!(
        left.principal().subject() == right.principal().subject(),
        "fixture subjects must match"
    );
    anyhow::ensure!(
        left.principal().issuer() != right.principal().issuer(),
        "independent issuers required"
    );
    let ca = std::fs::read(std::env::var("SYSTEM_GATEWAY_TEST_CA")?)?;
    let tls = ClientTlsConfig::new().ca_certificate(Certificate::from_pem(ca));
    let endpoint = std::env::var("SYSTEM_GATEWAY_TEST_ENDPOINT")?;
    let user_channel = Channel::from_shared(endpoint.clone())?
        .tls_config(tls.clone())?
        .connect()
        .await?;
    let operator_channel = Channel::from_shared(endpoint)?
        .tls_config(tls.identity(tonic::transport::Identity::from_pem(
            std::fs::read(std::env::var("SYSTEM_GATEWAY_OPERATOR_CERT")?)?,
            std::fs::read(std::env::var("SYSTEM_GATEWAY_OPERATOR_KEY")?)?,
        )))?
        .connect()
        .await?;
    let mut operator = OpenShellClient::new(operator_channel);
    let mut caller = OpenShellClient::new(user_channel);
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let names = [
        format!("identity-a-{}", &suffix[..12]),
        format!("identity-b-{}", &suffix[..12]),
    ];
    let result: anyhow::Result<()> = async {
        for (name, identity) in names.iter().zip([&left, &right]) {
            operator
                .create_workspace(CreateWorkspaceRequest {
                    name: name.clone(),
                    labels: Default::default(),
                    request_id: String::new(),
                })
                .await?;
            operator
                .add_workspace_member(AddWorkspaceMemberRequest {
                    workspace_scope: crate::provision::scope(name),
                    principal_subject: identity.principal().gateway_subject(),
                    role: WorkspaceRole::User as i32,
                    request_id: String::new(),
                })
                .await?;
        }
        for (index, identity) in [&left, &right].into_iter().enumerate() {
            let bearer = identity.bearer().await?;
            let authorized = |name: &str| -> anyhow::Result<tonic::Request<GetWorkspaceRequest>> {
                let mut request = tonic::Request::new(GetWorkspaceRequest { name: name.into() });
                request
                    .metadata_mut()
                    .insert("authorization", format!("Bearer {bearer}").parse()?);
                Ok(request)
            };
            caller.get_workspace(authorized(&names[index])?).await?;
            let denied = caller
                .get_workspace(authorized(&names[1 - index])?)
                .await
                .expect_err("foreign issuer workspace denied");
            anyhow::ensure!(
                matches!(
                    denied.code(),
                    tonic::Code::PermissionDenied | tonic::Code::NotFound
                ),
                "foreign workspace must not be accessible"
            );
        }
        Ok(())
    }
    .await;
    for name in names {
        operator
            .delete_workspace(DeleteWorkspaceRequest {
                name,
                allow_missing: true,
                request_id: String::new(),
            })
            .await?;
    }
    result
}
