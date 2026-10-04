use super::{config::Config, wire::*};
use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use prost::Message;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tonic::{
    Code, Request,
    client::Grpc,
    transport::{Channel, Endpoint},
};
use tonic_prost::ProstCodec;
#[derive(Clone)]
pub struct Ax {
    pub config: Config,
    pub name: String,
    pub token: String,
}
impl Ax {
    pub fn new(config: Config, key: &str) -> Self {
        let name = format!(
            "native-{}",
            &hex(&Sha256::digest(format!("{}/{key}", config.atespace)))[..32]
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(config.secret.as_bytes())
            .expect("HMAC accepts arbitrary key length");
        mac.update(format!("{}/{}", config.atespace, name).as_bytes());
        let token = hex(&mac.finalize().into_bytes());
        Self {
            config,
            name,
            token,
        }
    }
    fn meta(&self) -> Meta {
        Meta {
            name: self.name.clone(),
            atespace: self.config.atespace.clone(),
        }
    }
    pub fn reference(&self) -> Name {
        Name {
            atespace: self.config.atespace.clone(),
            name: self.name.clone(),
        }
    }
    pub fn task(&self) -> Task {
        let resources = ResourceList {
            cpu: "1".into(),
            memory: "1024Mi".into(),
        };
        Task {
            api_version: "ax.io/v1alpha1".into(),
            kind: "Task".into(),
            metadata: Some(self.meta()),
            status: None,
            spec: Some(TaskSpec {
                suspend: false,
                image: self.config.image.clone(),
                command: vec!["/usr/local/bin/system-ax-sandbox".into()],
                env: vec![Env {
                    name: "SYSTEM_AX_TOKEN_SHA256".into(),
                    value: hex(&Sha256::digest(self.token.as_bytes())),
                }],
                resources: Some(Resources {
                    requests: Some(resources.clone()),
                    limits: Some(resources),
                }),
                workspaces: vec![WorkspaceRef {
                    name: self.name.clone(),
                    path: "/workspace".into(),
                    goal: String::new(),
                }],
                gateway: Some(GatewayRef {
                    name: self.name.clone(),
                }),
                debug: false,
            }),
        }
    }
    fn gateway(&self) -> Gateway {
        Gateway {
            api_version: "ax.io/v1alpha1".into(),
            kind: "Gateway".into(),
            metadata: Some(self.meta()),
            spec: Some(GatewaySpec {
                listeners: vec![Listener {
                    name: "native-sandbox".into(),
                    port: 80,
                    protocol: "HTTP".into(),
                }],
                egress: Some(Egress {
                    allowlist: Some(Allowlist { hosts: vec![] }),
                }),
            }),
        }
    }
    fn workspace(&self) -> Workspace {
        Workspace {
            api_version: "ax.io/v1alpha1".into(),
            kind: "Workspace".into(),
            metadata: Some(self.meta()),
            spec: Some(WorkspaceSpec::default()),
        }
    }
    async fn rpc<B, T>(
        &self,
        method: &'static str,
        body: B,
    ) -> std::result::Result<T, tonic::Status>
    where
        B: Message + Default + Send + Sync + 'static,
        T: Message + Default + Send + Sync + 'static,
    {
        let endpoint = Endpoint::from_shared(self.config.api.clone())
            .map_err(|_| tonic::Status::invalid_argument("AX endpoint invalid"))?
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30));
        let endpoint = if self.config.api.starts_with("https://") {
            endpoint
                .tls_config(tonic::transport::ClientTlsConfig::new().with_webpki_roots())
                .map_err(|_| tonic::Status::invalid_argument("AX TLS configuration invalid"))?
        } else {
            endpoint
        };
        let channel: Channel = endpoint
            .connect()
            .await
            .map_err(|_| tonic::Status::unavailable("AX connection failed"))?;
        let mut client = Grpc::new(channel).max_decoding_message_size(4 * 1024 * 1024);
        client
            .ready()
            .await
            .map_err(|_| tonic::Status::unavailable("AX connection unavailable"))?;
        let mut request = Request::new(body);
        if let Some(token) = &self.config.api_token {
            request.metadata_mut().insert(
                "authorization",
                format!("Bearer {token}")
                    .parse()
                    .map_err(|_| tonic::Status::invalid_argument("AX credential invalid"))?,
            );
        }
        let path = http::uri::PathAndQuery::from_static(method);
        client
            .unary(request, path, ProstCodec::<B, T>::default())
            .await
            .map(|value| value.into_inner())
    }
    pub async fn owned_task(&self) -> Result<Option<Task>> {
        match self
            .rpc::<_, Task>("/ax.v1alpha1.AX/GetTask", self.reference())
            .await
        {
            Ok(mut task) => {
                let original = task.clone();
                task.status = None;
                if let Some(spec) = task.spec.as_mut() {
                    spec.suspend = false;
                }
                ensure!(
                    task == self.task(),
                    "AX sandbox ownership or immutable specification mismatch"
                );
                Ok(Some(original))
            }
            Err(error) if error.code() == Code::NotFound => Ok(None),
            Err(error) => Err(safe(error)),
        }
    }
    pub async fn ensure(&self) -> Result<bool> {
        let previous = self.owned_task().await?;
        let gateway = self.gateway();
        match self
            .rpc::<_, Gateway>("/ax.v1alpha1.AX/GetGateway", self.reference())
            .await
        {
            Ok(actual) => ensure!(
                actual == gateway,
                "AX sandbox gateway differs from deny-all specification"
            ),
            Err(error) if error.code() == Code::NotFound => {
                self.rpc::<_, Gateway>(
                    "/ax.v1alpha1.AX/UpdateGateway",
                    UpdateGateway {
                        gateway: Some(gateway),
                    },
                )
                .await
                .map_err(safe)?;
            }
            Err(error) => return Err(safe(error)),
        }
        let workspace = self.workspace();
        match self
            .rpc::<_, Workspace>("/ax.v1alpha1.AX/GetWorkspace", self.reference())
            .await
        {
            Ok(actual) => ensure!(
                actual == workspace,
                "AX sandbox workspace ownership mismatch"
            ),
            Err(error) if error.code() == Code::NotFound => {
                self.rpc::<_, Workspace>(
                    "/ax.v1alpha1.AX/UpdateWorkspace",
                    UpdateWorkspace {
                        workspace: Some(workspace),
                    },
                )
                .await
                .map_err(safe)?;
            }
            Err(error) => return Err(safe(error)),
        }
        let created = match previous {
            None => {
                self.rpc::<_, Task>(
                    "/ax.v1alpha1.AX/UpdateTask",
                    UpdateTask {
                        task: Some(self.task()),
                    },
                )
                .await
                .map_err(safe)?;
                true
            }
            Some(task) => {
                if task.spec.is_some_and(|spec| spec.suspend) {
                    self.rpc::<_, Task>("/ax.v1alpha1.AX/ResumeTask", self.reference())
                        .await
                        .map_err(safe)?;
                }
                false
            }
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        loop {
            if self
                .owned_task()
                .await?
                .and_then(|task| task.status)
                .is_some_and(|status| {
                    status.phase == "Running"
                        && status
                            .conditions
                            .iter()
                            .any(|c| c.kind == "Ready" && c.status == "True")
                })
            {
                return Ok(created);
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "AX sandbox did not become ready"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    pub async fn suspend(&self) -> Result<()> {
        if self.owned_task().await?.is_some() {
            self.rpc::<_, Task>("/ax.v1alpha1.AX/SuspendTask", self.reference())
                .await
                .map_err(safe)?;
        }
        Ok(())
    }
    pub async fn delete(&self) -> Result<()> {
        self.owned_task().await?;
        match self
            .rpc::<_, Gateway>("/ax.v1alpha1.AX/GetGateway", self.reference())
            .await
        {
            Ok(actual) => ensure!(
                actual == self.gateway(),
                "AX sandbox gateway ownership mismatch"
            ),
            Err(error) if error.code() == Code::NotFound => {}
            Err(error) => return Err(safe(error)),
        }
        match self
            .rpc::<_, Workspace>("/ax.v1alpha1.AX/GetWorkspace", self.reference())
            .await
        {
            Ok(actual) => ensure!(
                actual == self.workspace(),
                "AX sandbox workspace ownership mismatch"
            ),
            Err(error) if error.code() == Code::NotFound => {}
            Err(error) => return Err(safe(error)),
        }
        for method in [
            "/ax.v1alpha1.AX/DeleteTask",
            "/ax.v1alpha1.AX/DeleteGateway",
            "/ax.v1alpha1.AX/DeleteWorkspace",
        ] {
            match self.rpc::<_, Empty>(method, self.reference()).await {
                Ok(_) => {}
                Err(error) if error.code() == Code::NotFound => {}
                Err(error) => return Err(safe(error)),
            }
        }
        Ok(())
    }
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
fn safe(error: tonic::Status) -> anyhow::Error {
    anyhow::anyhow!("AX API returned {}", error.code())
}
