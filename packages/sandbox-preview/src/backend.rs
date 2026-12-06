//! Current user/session checks and the existing tenant-scoped OpenShell transport.
use crate::proto::openshell::{
    datamodel::v1::{WorkspaceSelector, workspace_selector},
    v1::*,
};
use crate::{
    Error, Result,
    config::{Config, Tenant},
};
use async_trait::async_trait;
use axum::{
    body::Body,
    http::{Request, Response},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, Endpoint};
use uuid::Uuid;

#[cfg(test)]
#[path = "backend_tls_tests.rs"]
mod tls_tests;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Organization {
    pub id: Uuid,
    pub name: String,
}

#[derive(Clone)]
pub(crate) struct User {
    pub id: Uuid,
    pub name: String,
    pub csrf: String,
    pub organizations: Vec<Organization>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerBinding {
    pub binding_id: Uuid,
    pub generation: u64,
    pub sandbox_id: Uuid,
    pub workload_template: String,
    /// The project whose template placed a thread sandbox; it scopes the
    /// recorded snapshot images that sandbox may run.
    pub project_id: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Target {
    pub actor: Uuid,
    pub organization: Uuid,
    pub conversation: Uuid,
    pub sandbox: String,
    pub port: u16,
    /// Set for a thread's declared preview; Studio then checks `port` on every authorize.
    pub thread: Option<Uuid>,
    pub owner_binding: Option<OwnerBinding>,
}

/// Studio's answer for a thread preview the member may open.
pub(crate) struct Resolved {
    pub organization: Uuid,
    pub conversation: Uuid,
    pub sandbox: String,
    /// False while the thread's sandbox is waking.
    pub ready: bool,
}

#[async_trait]
pub(crate) trait Backend: Send + Sync {
    async fn session(&self, tenant: &Tenant, cookie: &str) -> Result<User>;
    async fn conversations(&self, tenant: &Tenant, cookie: &str, org: Uuid) -> Result<Value>;
    async fn conversation(&self, tenant: &Tenant, cookie: &str, conversation: Uuid)
    -> Result<Uuid>;
    /// Find a thread's declared preview for `actor`, asking Studio to wake a
    /// suspended sandbox.
    async fn resolve(
        &self,
        tenant: &Tenant,
        actor: Uuid,
        thread: Uuid,
        port: u16,
    ) -> Result<Resolved>;
    async fn authorize(&self, tenant: &Tenant, target: &Target) -> Result<Option<OwnerBinding>>;
    async fn inspect(&self, tenant: &Tenant, target: &Target) -> Result<Uuid>;
    async fn forward(
        &self,
        tenant: &Tenant,
        target: &Target,
        sandbox_id: Uuid,
        request: Request<Body>,
        cancel: CancellationToken,
    ) -> Result<Response<Body>>;
}

pub(crate) struct LiveBackend {
    pub access: String,
    pub ca: String,
}

impl LiveBackend {
    pub fn new(config: &Config) -> Self {
        Self {
            access: config.access_origin.clone(),
            ca: config.access_ca.clone(),
        }
    }

    pub(super) async fn channel(&self) -> Result<Channel> {
        let uri = self
            .access
            .parse::<http::Uri>()
            .map_err(|_| Error::unavailable())?;
        let url = url::Url::parse(&self.access).map_err(|_| Error::unavailable())?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
            return Err(Error::unavailable());
        }
        let host = url
            .host_str()
            .ok_or_else(Error::unavailable)?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned();
        let port = url.port_or_known_default().ok_or_else(Error::unavailable)?;
        let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|_| Error::unavailable())?;
        let mut tls = system_identity::private_tls::client_config(self.ca.as_bytes())
            .map_err(|_| Error::unavailable())?;
        tls.alpn_protocols = vec![b"h2".to_vec()];
        let connector = tokio_rustls::TlsConnector::from(Arc::new(tls));
        // Tonic must not add TLS around the already-encrypted connector stream.
        // The HTTP transport address is internal only; requests retain HTTPS origin.
        let transport = format!("http://{}", uri.authority().ok_or_else(Error::unavailable)?);
        Endpoint::from_shared(transport)
            .map_err(|_| Error::unavailable())?
            .origin(uri)
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .connect_with_connector(tower::service_fn(move |_: http::Uri| {
                let (connector, host, name) = (connector.clone(), host.clone(), name.clone());
                async move {
                    let socket = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
                    socket.set_nodelay(true)?;
                    let stream = connector.connect(name, socket).await?;
                    if stream.get_ref().1.alpn_protocol() != Some(b"h2") {
                        return Err(std::io::Error::other(
                            "private peer did not negotiate HTTP/2",
                        ));
                    }
                    Ok(hyper_util::rt::TokioIo::new(stream))
                }
            }))
            .await
            .map_err(|_| Error::unavailable())
    }
}

pub(super) async fn json_response(response: reqwest::Response, limit: usize) -> Result<Value> {
    // A Studio outage is not a denial: the open page sends a denied member to sign
    // in, which would loop while Studio is down. A timeout or rate limit (408,
    // 429) is an outage too.
    let status = response.status();
    if status.is_client_error()
        && status != reqwest::StatusCode::REQUEST_TIMEOUT
        && status != reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err(Error::denied());
    }
    if !response.status().is_success() {
        return Err(Error::unavailable());
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| Error::unavailable())?;
        if bytes.len() + chunk.len() > limit {
            return Err(Error::unavailable());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::unavailable())
}

fn uuid(value: &Value) -> Result<Uuid> {
    value
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|id| !id.is_nil())
        .ok_or_else(Error::denied)
}

async fn request<T>(
    tenant: &Tenant,
    target: &Target,
    value: T,
    id: Option<Uuid>,
) -> Result<tonic::Request<T>> {
    let mut request = tonic::Request::new(value);
    for (key, value) in [
        (
            "authorization",
            format!(
                "Bearer {}",
                tenant
                    .identity
                    .bearer()
                    .await
                    .map_err(|_| Error::unavailable())?
            ),
        ),
        ("x-studio-actor-id", target.actor.to_string()),
        ("x-studio-organization-id", target.organization.to_string()),
        ("x-studio-conversation-id", target.conversation.to_string()),
        ("x-studio-operation-id", Uuid::new_v4().to_string()),
    ] {
        let mut value = value
            .parse::<tonic::metadata::MetadataValue<_>>()
            .map_err(|_| Error::unavailable())?;
        value.set_sensitive(true);
        request.metadata_mut().insert(key, value);
    }
    if let Some(id) = id {
        request.metadata_mut().insert(
            "x-openshell-sandbox-id",
            id.to_string().parse().map_err(|_| Error::unavailable())?,
        );
    }
    Ok(request)
}

fn scope(tenant: &Tenant) -> Option<WorkspaceSelector> {
    Some(WorkspaceSelector {
        selection: Some(workspace_selector::Selection::Workspace(
            tenant.workspace.clone(),
        )),
    })
}

#[async_trait]
impl Backend for LiveBackend {
    async fn session(&self, tenant: &Tenant, cookie: &str) -> Result<User> {
        let response = tenant
            .http
            .get(format!("{}/auth/session", tenant.studio_origin))
            .header("cookie", cookie)
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        let value = json_response(response, 65_536).await?;
        let id = uuid(&value["user"]["id"])?;
        let csrf = value["csrfToken"]
            .as_str()
            .filter(|s| {
                s.len() == 43
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            })
            .ok_or_else(Error::denied)?
            .to_owned();
        let organizations: Vec<Organization> =
            serde_json::from_value(value["organizations"].clone()).map_err(|_| Error::denied())?;
        if organizations.len() > 200
            || organizations
                .iter()
                .any(|org| org.id.is_nil() || org.name.len() > 200)
        {
            return Err(Error::denied());
        }
        let name = value["user"]["name"]
            .as_str()
            .filter(|s| s.len() <= 200)
            .ok_or_else(Error::denied)?
            .into();
        Ok(User {
            id,
            name,
            csrf,
            organizations,
        })
    }
    async fn conversations(&self, tenant: &Tenant, cookie: &str, org: Uuid) -> Result<Value> {
        let response = tenant
            .http
            .get(format!("{}/api/v1/conversations", tenant.studio_origin))
            .header("cookie", cookie)
            .query(&[("orgId", org.to_string()), ("chief", "true".into())])
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        let value = json_response(response, 262_144).await?;
        let rows = value
            .as_array()
            .filter(|v| v.len() <= 100)
            .ok_or_else(Error::unavailable)?;
        let result = rows
            .iter()
            .map(|row| {
                if uuid(&row["orgId"])? != org {
                    return Err(Error::denied());
                }
                let id = uuid(&row["id"])?;
                let title = row["title"]
                    .as_str()
                    .filter(|s| s.len() <= 500)
                    .unwrap_or("Conversation");
                Ok(json!({"id":id,"name":title}))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(json!(result))
    }
    async fn conversation(&self, tenant: &Tenant, cookie: &str, id: Uuid) -> Result<Uuid> {
        let response = tenant
            .http
            .get(format!(
                "{}/api/v1/conversations/{id}/metadata",
                tenant.studio_origin
            ))
            .header("cookie", cookie)
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        let value = json_response(response, 1_048_576).await?;
        if uuid(&value["id"])? != id
            || value["applicationId"] != "system-agent"
            || value["agentSessionId"]
                .as_str()
                .is_none_or(|s| s.is_empty() || s.len() > 256)
        {
            return Err(Error::denied());
        }
        uuid(&value["orgId"])
    }
    async fn resolve(
        &self,
        tenant: &Tenant,
        actor: Uuid,
        thread: Uuid,
        port: u16,
    ) -> Result<Resolved> {
        let response = tenant
            .http
            .post(format!(
                "{}/internal/sandbox/preview/resolve",
                tenant.studio_origin
            ))
            .bearer_auth(
                tenant
                    .identity
                    .bearer()
                    .await
                    .map_err(|_| Error::unavailable())?,
            )
            .json(&json!({"tenant_id":tenant.id,"actor_id":actor,"thread_id":thread,"port":port}))
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        let value = json_response(response, 16_384).await?;
        let sandbox = value["sandbox_name"]
            .as_str()
            .filter(|name| crate::policy::sandbox_name(name))
            .ok_or_else(Error::denied)?
            .to_owned();
        Ok(Resolved {
            organization: uuid(&value["organization_id"])?,
            conversation: uuid(&value["conversation_id"])?,
            sandbox,
            ready: value["ready"].as_bool().ok_or_else(Error::denied)?,
        })
    }
    async fn authorize(&self, tenant: &Tenant, target: &Target) -> Result<Option<OwnerBinding>> {
        let mut body = json!({"tenant_id":tenant.id,"actor_id":target.actor,"organization_id":target.organization,
            "conversation_id":target.conversation,"operation_id":Uuid::new_v4(),"backend_project":null,
            "action":"execute","sandbox_ref":target.sandbox,"external_grant_id":null});
        if target.thread.is_some() {
            body["port"] = json!(target.port);
        }
        let response = tenant
            .http
            .post(format!(
                "{}/internal/sandbox/authorize",
                tenant.studio_origin
            ))
            .bearer_auth(
                tenant
                    .identity
                    .bearer()
                    .await
                    .map_err(|_| Error::unavailable())?,
            )
            .json(&body)
            .send()
            .await
            .map_err(|_| Error::unavailable())?;
        let value = json_response(response, 16_384).await?;
        if value["authorized"] != true || uuid(&value["resource_id"]).is_err() {
            return Err(Error::denied());
        }
        let owner = value
            .get("owner_binding")
            .filter(|value| !value.is_null())
            .map(|value| {
                serde_json::from_value::<OwnerBinding>(value.clone()).map_err(|_| Error::denied())
            })
            .transpose()?;
        if owner.as_ref().is_some_and(|owner| {
            owner.binding_id.is_nil()
                || owner.sandbox_id.is_nil()
                || owner.generation == 0
                || owner.project_id.is_some_and(|project| project.is_nil())
                || !matches!(
                    owner.workload_template.as_str(),
                    "thread-minion" | "team-workspace"
                )
        }) {
            return Err(Error::denied());
        }
        Ok(owner)
    }
    async fn inspect(&self, tenant: &Tenant, target: &Target) -> Result<Uuid> {
        let mut client = open_shell_client::OpenShellClient::new(self.channel().await?)
            .max_decoding_message_size(4 * 1024 * 1024);
        let value = client
            .get_sandbox(
                request(
                    tenant,
                    target,
                    GetSandboxRequest {
                        name: target.sandbox.clone(),
                        workspace_scope: scope(tenant),
                    },
                    target
                        .owner_binding
                        .as_ref()
                        .map(|binding| binding.sandbox_id),
                )
                .await?,
            )
            .await
            .map_err(|_| Error::denied())?
            .into_inner()
            .sandbox
            .ok_or_else(Error::denied)?;
        verify_sandbox(tenant, target, &value)
    }
    async fn forward(
        &self,
        tenant: &Tenant,
        target: &Target,
        sandbox_id: Uuid,
        request: Request<Body>,
        cancel: CancellationToken,
    ) -> Result<Response<Body>> {
        crate::transport::forward(
            self.channel().await?,
            tenant,
            target,
            sandbox_id,
            request,
            cancel,
        )
        .await
    }
}

pub(crate) fn verify_sandbox(tenant: &Tenant, target: &Target, sandbox: &Sandbox) -> Result<Uuid> {
    let meta = sandbox.metadata.as_ref().ok_or_else(Error::denied)?;
    let id = Uuid::parse_str(&meta.id)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(Error::denied)?;
    let image = sandbox
        .spec
        .as_ref()
        .and_then(|spec| spec.template.as_ref())
        .map(|template| template.image.as_str());
    let provenance = sandbox.created_from_workload_template.as_ref();
    let placed = match &target.owner_binding {
        // UUID equality pins the sandbox; provenance and the enrolled repository
        // of its owner template pin what it runs, at any build's digest.
        Some(owner) => {
            id == owner.sandbox_id
                && match provenance {
                    Some(provenance) if provenance.name == owner.workload_template => image
                        .is_some_and(|image| {
                            tenant.owner_image_matches(&owner.workload_template, image)
                        }),
                    // A thread sandbox placed from its project's template
                    // (`snap-<first 14 hex>`, Access's rule) carries that name and a
                    // per-project version instead.
                    Some(provenance) if owner.workload_template == "thread-minion" => {
                        image.zip(owner.project_id).is_some_and(|(image, project)| {
                            provenance.name
                                == format!("snap-{}", &project.simple().to_string()[..14])
                                && tenant.project_image_matches(image, project)
                        })
                    }
                    _ => false,
                }
        }
        // A generic sandbox has only its creator's conversation label, so it must
        // run one exact enrolled image/template/version tuple.
        None => {
            image.zip(provenance).is_some_and(|(image, provenance)| {
                tenant.workload_matches(image, &provenance.name, &provenance.resource_version)
            }) && meta.labels.get("system.horde.sh/conversation")
                == Some(&target.conversation.to_string())
        }
    };
    if meta.name != target.sandbox
        || meta.workspace != tenant.workspace
        || meta.deletion_time.is_some()
        || !placed
        || sandbox
            .status
            .as_ref()
            .is_none_or(|s| s.phase != SandboxPhase::Ready as i32)
    {
        return Err(Error::denied());
    }
    Ok(id)
}

pub(super) async fn forward_request<T>(
    tenant: &Tenant,
    target: &Target,
    value: T,
    id: Uuid,
) -> Result<tonic::Request<T>> {
    request(tenant, target, value, Some(id)).await
}

pub(crate) type SharedBackend = Arc<dyn Backend>;
