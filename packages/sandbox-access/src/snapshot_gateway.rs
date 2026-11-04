//! Local mTLS wire fixture exposing read RPCs only.
use super::*;
use crate::proto::openshell::datamodel::v1::{ObjectMeta, WorkspaceStatus};
use axum::{
    Router,
    body::Body,
    extract::{Path, State},
    http::{Request, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use prost::Message;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(super) struct Data {
    pub workspace: Option<Workspace>,
    pub members: ListWorkspaceMembersResponse,
    pub template: Option<SandboxWorkloadTemplate>,
    pub owners: std::collections::HashMap<String, SandboxWorkloadTemplate>,
    pub fail: Option<(&'static str, i32)>,
    pub drift: bool,
    pub member_drift: bool,
    pub template_drift: bool,
    pub calls: Vec<String>,
}
pub(super) struct Gateway {
    pub fixture: crate::test_fixture::Fixture,
    pub app: App,
    pub data: Arc<Mutex<Data>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Gateway {
    pub async fn new() -> Self {
        let fixture = crate::test_fixture::fixture().await;
        let binding = fixture
            .app
            .store
            .binding("tenant-a")
            .expect("isolated test fixture")
            .expect("isolated test fixture");
        let metadata = ObjectMeta {
            id: "stable-workspace-object".into(),
            name: binding.workspace_id.clone(),
            resource_version: 7,
            labels: std::collections::HashMap::from([
                ("platform.tenant-id".into(), binding.tenant_id.clone()),
                ("platform.managed-by".into(), "sandbox-access".into()),
            ]),
            ..Default::default()
        };
        let template = SandboxWorkloadTemplate {
            metadata: Some(ObjectMeta {
                id: "stable-template-object".into(),
                name: templates::NAME.into(),
                workspace: binding.workspace_id.clone(),
                resource_version: 9,
                labels: metadata.labels.clone(),
                ..Default::default()
            }),
            spec: Some(SandboxWorkloadTemplateSpec {
                workload: Some(SandboxWorkloadConfig {
                    image: fixture.app.config.sandbox_image.clone(),
                    environment: Default::default(),
                    resources: Some(SandboxResources {
                        cpu: "2".into(),
                        memory: "4Gi".into(),
                        gpu: None,
                    }),
                }),
                ..Default::default()
            }),
        };
        let owners = fixture
            .app
            .config
            .owner_placements
            .iter()
            .enumerate()
            .map(|(index, owner)| {
                let mut value = template.clone();
                let metadata = value.metadata.as_mut().expect("fixture metadata");
                metadata.name = owner.template.clone();
                metadata.id = format!("owner-template-{index}");
                metadata.resource_version = 17 + index as u64;
                let workload = value
                    .spec
                    .as_mut()
                    .expect("fixture spec")
                    .workload
                    .as_mut()
                    .expect("fixture workload");
                workload.image = owner.image.clone();
                workload.resources = Some(owner.resources.resources());
                (owner.template.clone(), value)
            })
            .collect();
        let data = Arc::new(Mutex::new(Data {
            workspace: Some(Workspace {
                metadata: Some(metadata),
                status: Some(WorkspaceStatus {
                    phase: WorkspacePhase::Active as i32,
                }),
            }),
            members: ListWorkspaceMembersResponse {
                // The runtime user and the always-enrolled policy broker admin.
                members: crate::provision::expected_members(
                    &binding,
                    true,
                    crate::config::DeploymentProfile::Hosted,
                )
                .expect("isolated test fixture"),
                next_page_token: String::new(),
            },
            template: Some(template),
            owners,
            fail: None,
            drift: false,
            member_drift: false,
            template_drift: false,
            calls: vec![],
        }));
        let routes = Router::new()
            .route("/openshell.v1.OpenShell/{method}", post(rpc))
            .with_state(data.clone());
        let cert =
            std::fs::read(&fixture.app.config.private_ca_file).expect("isolated test fixture");
        let key =
            std::fs::read(fixture._dir.path().join("server.key")).expect("isolated test fixture");
        let mut roots = rustls::RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(
            &std::fs::read(&fixture.app.config.admin_client_cert_file)
                .expect("isolated test fixture"),
        ) {
            roots
                .add(cert.expect("isolated test fixture"))
                .expect("isolated test fixture");
        }
        let verifier = rustls::server::WebPkiClientVerifier::builder(Arc::new(roots))
            .build()
            .expect("isolated test fixture");
        let mut tls = rustls::ServerConfig::builder()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                CertificateDer::pem_slice_iter(&cert)
                    .collect::<Result<Vec<_>, _>>()
                    .expect("isolated test fixture"),
                PrivateKeyDer::from_pem_slice(&key).expect("isolated test fixture"),
            )
            .expect("isolated test fixture");
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("isolated test fixture");
        let port = listener.local_addr().expect("isolated test fixture").port();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.expect("isolated test fixture");
                let acceptor = acceptor.clone();
                let routes = routes.clone();
                tokio::spawn(async move {
                    if let Ok(socket) = acceptor.accept(socket).await {
                        let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                            .serve_connection(
                                TokioIo::new(socket),
                                TowerToHyperService::new(routes),
                            )
                            .await;
                    }
                });
            }
        });
        let mut config = (*fixture.app.config).clone();
        config.gateway_endpoint = format!("https://localhost:{port}");
        let app = App {
            config: Arc::new(config),
            ..fixture.app.clone()
        };
        Self {
            fixture,
            app,
            data,
            task,
        }
    }
    pub async fn token(&self) -> String {
        let path = self.fixture._dir.path().join("server.key");
        let output = std::process::Command::new("openssl")
            .args([
                "rsa",
                "-in",
                path.to_str().expect("isolated test fixture"),
                "-modulus",
                "-noout",
            ])
            .output()
            .expect("isolated test fixture");
        assert!(output.status.success());
        let modulus = hex::decode(
            String::from_utf8(output.stdout)
                .expect("isolated test fixture")
                .trim()
                .strip_prefix("Modulus=")
                .expect("isolated test fixture"),
        )
        .expect("isolated test fixture");
        self.app.identity.seed_google_keys(serde_json::from_value(json!({"keys":[{"kty":"RSA","n":URL_SAFE_NO_PAD.encode(modulus),"e":"AQAB","kid":"test-google","alg":"RS256","use":"sig"}]})).expect("isolated test fixture")).await;
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("isolated test fixture")
            .as_secs()
            + 300;
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some("test-google".into());
        jsonwebtoken::encode(&header,&json!({"iss":"https://accounts.google.com","aud":self.app.config.google_audience,"sub":"fixture-service-account","email":"manager@example.iam.gserviceaccount.com","email_verified":true,"exp":exp}),&jsonwebtoken::EncodingKey::from_rsa_pem(&std::fs::read(path).expect("isolated test fixture")).expect("isolated test fixture")).expect("isolated test fixture")
    }
    pub fn stop(&self) {
        self.task.abort();
    }
}
fn framed(message: impl Message) -> Response<Body> {
    let bytes = message.encode_to_vec();
    let mut body = vec![0];
    body.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    body.extend(bytes);
    Response::builder()
        .header("content-type", "application/grpc")
        .header("grpc-status", "0")
        .body(Body::from(body))
        .expect("isolated test fixture")
}
async fn rpc(
    State(data): State<Arc<Mutex<Data>>>,
    Path(method): Path<String>,
    request: Request<Body>,
) -> Response<Body> {
    assert!(
        request.headers().get("authorization").is_none(),
        "only mTLS operator authority is used"
    );
    let template_name = if method == "GetSandboxTemplate" {
        let bytes = axum::body::to_bytes(request.into_body(), 65536)
            .await
            .expect("request body");
        Some(
            GetSandboxTemplateRequest::decode(&bytes[5..])
                .expect("template request")
                .name,
        )
    } else {
        None
    };
    let mut data = data.lock().expect("isolated test fixture");
    data.calls.push(method.clone());
    if let Some((name, code)) = data.fail
        && name == method
    {
        return Response::builder()
            .header("content-type", "application/grpc")
            .header("grpc-status", code.to_string())
            .body(Body::empty())
            .expect("isolated test fixture");
    }
    match method.as_str() {
        "GetWorkspace" => {
            let mut workspace = data.workspace.clone();
            if data.drift
                && data
                    .calls
                    .iter()
                    .filter(|method| *method == "GetWorkspace")
                    .count()
                    > 1
            {
                workspace
                    .as_mut()
                    .expect("isolated test fixture")
                    .metadata
                    .as_mut()
                    .expect("isolated test fixture")
                    .resource_version += 1;
            }
            framed(GetWorkspaceResponse { workspace })
        }
        "ListWorkspaceMembers" => {
            let mut members = data.members.clone();
            if data.member_drift
                && data
                    .calls
                    .iter()
                    .filter(|m| *m == "ListWorkspaceMembers")
                    .count()
                    > 1
            {
                members.members[0].metadata = Some(ObjectMeta {
                    id: "replacement-member".into(),
                    resource_version: 8,
                    workspace: "tenant-a".into(),
                    ..Default::default()
                });
            }
            framed(members)
        }
        "GetSandboxTemplate" => {
            let mut template = if template_name.as_deref() == Some(templates::NAME) {
                data.template.clone()
            } else {
                template_name
                    .as_ref()
                    .and_then(|name| data.owners.get(name).cloned())
            };
            if data.template_drift
                && data
                    .calls
                    .iter()
                    .filter(|m| *m == "GetSandboxTemplate")
                    .count()
                    > 1
            {
                template
                    .as_mut()
                    .expect("template fixture")
                    .metadata
                    .as_mut()
                    .expect("template metadata")
                    .resource_version += 1;
            }
            framed(SandboxTemplateResponse { template })
        }
        _ => panic!("snapshot attempted mutation or unsupported RPC: {method}"),
    }
}
