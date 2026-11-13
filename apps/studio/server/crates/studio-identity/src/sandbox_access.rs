//! Studio's own calls to the tenant's private sandbox-access proxy.
//!
//! Studio holds no gateway address or gateway credential. It uses its tenant
//! Zitadel principal (`SYSTEM_SERVICE_IDENTITY_FILE`) and the Studio context
//! headers like every other tenant caller; access asks Studio to authorize the
//! operation and then performs it in the tenant's workspace.
use prost::Message;
use std::{path::PathBuf, time::Duration};
use system_service_lifecycle::wait::{self, Call, Failed, Wait};
use tonic::{
    Request,
    client::Grpc,
    transport::{Certificate, Channel, ClientTlsConfig, Endpoint},
};
use tonic_prost::ProstCodec;
use uuid::Uuid;
mod providers;

#[derive(Clone, PartialEq, Message)]
struct WorkspaceSelector {
    #[prost(string, tag = "1")]
    workspace: String,
}
#[derive(Clone, PartialEq, Message)]
struct ObjectMeta {
    #[prost(string, tag = "2")]
    name: String,
}
#[derive(Clone, PartialEq, Message)]
struct Provider {
    #[prost(message, optional, tag = "1")]
    metadata: Option<ObjectMeta>,
    #[prost(string, tag = "2")]
    r#type: String,
    #[prost(btree_map = "string, string", tag = "3")]
    credentials: std::collections::BTreeMap<String, String>,
    /// The tenant workspace holding the provider's type profile.
    #[prost(string, tag = "6")]
    profile_workspace: String,
}
#[derive(Clone, PartialEq, Message)]
struct CreateProvider {
    #[prost(message, optional, tag = "1")]
    provider: Option<Provider>,
    #[prost(message, optional, tag = "2")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(string, tag = "3")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct UpdateProvider {
    #[prost(message, optional, tag = "1")]
    provider: Option<Provider>,
    #[prost(message, optional, tag = "3")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(string, tag = "4")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct DeleteProvider {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(message, optional, tag = "3")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(bool, tag = "4")]
    allow_missing: bool,
    #[prost(string, tag = "5")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct Timestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}
/// Hands a provider credential's refresh to the gateway (OAuth2 refresh token).
#[derive(Clone, PartialEq, Message)]
struct ConfigureProviderRefresh {
    #[prost(string, tag = "1")]
    provider: String,
    #[prost(string, tag = "2")]
    credential_key: String,
    #[prost(int32, tag = "3")]
    strategy: i32,
    #[prost(btree_map = "string, string", tag = "4")]
    material: std::collections::BTreeMap<String, String>,
    #[prost(string, repeated, tag = "5")]
    secret_material_keys: Vec<String>,
    #[prost(message, optional, tag = "7")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(string, tag = "8")]
    request_id: String,
    #[prost(message, optional, tag = "106")]
    expiration_time: Option<Timestamp>,
}
/// `PROVIDER_CREDENTIAL_REFRESH_STRATEGY_OAUTH2_REFRESH_TOKEN`.
const OAUTH2_REFRESH_TOKEN: i32 = 3;

/// OAuth refresh material the gateway keeps to renew a member's token itself.
pub struct OAuthRefresh<'a> {
    /// The strategy's material, exactly as the gateway stores it.
    pub material: std::collections::BTreeMap<String, String>,
    /// Which material names the gateway keeps secret.
    pub secret_keys: &'a [&'a str],
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// Responses carry nothing Studio needs; unknown fields are discarded.
#[derive(Clone, PartialEq, Message)]
struct Ignored {}

/// google.protobuf.Duration wire shape (seconds + nanos).
#[derive(Clone, PartialEq, Message)]
struct ProtoDuration {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

#[derive(Clone, PartialEq, Message)]
struct GetProviderCredentialsRequest {
    #[prost(message, optional, tag = "1")]
    workspace_scope: Option<WorkspaceSelector>,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, repeated, tag = "3")]
    credential_keys: Vec<String>,
    #[prost(message, optional, tag = "4")]
    minimum_remaining_lifetime: Option<ProtoDuration>,
}

#[derive(Clone, PartialEq, Message)]
struct ProviderCredentialValue {
    #[prost(string, tag = "1")]
    value: String,
}

#[derive(Clone, PartialEq, Message)]
struct GetProviderCredentialsResponse {
    #[prost(btree_map = "string, message", tag = "1")]
    credentials: std::collections::BTreeMap<String, ProviderCredentialValue>,
}

/// The member subscription provider type and its single credential.
const CLAUDE_TYPE: &str = "claude-subscription";
const CLAUDE_CREDENTIAL: &str = "CLAUDE_CODE_OAUTH_TOKEN";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("provider execution scope differs from this installation")]
    ExecutionScopeMismatch,
    #[error("sandbox access is not configured")]
    NotConfigured,
    #[error("sandbox access is unavailable")]
    Unavailable,
    /// The gateway answered but refused the provider's profile; its diagnostics
    /// are logged where the refusal is seen.
    #[error("the sandbox gateway refused the provider profile")]
    ProfileRefused,
    #[error("sandbox access returned {0}")]
    Status(tonic::Code),
    /// A refusal, with the fixed code its body names, if any.
    #[error("sandbox access answered HTTP {status}")]
    Http {
        status: u16,
        code: Option<String>,
        device_state: Option<String>,
        interval: Option<u64>,
    },
    /// An answer this client cannot read: the two sides disagree on the contract.
    #[error("sandbox access answered a body this Studio cannot read")]
    Decode,
}

/// The installation's sandbox access: its private origin and the tenant workspace.
#[derive(Clone)]
pub struct SandboxAccess {
    endpoint: String,
    workspace: String,
    ca_file: Option<PathBuf>,
    identity_file: PathBuf,
    runtime: Option<&'static str>,
    dual: bool,
}

/// Studio's required sandbox configuration: every installation places thread and team
/// environments through its sandbox access and lifecycle owner. Checked at startup.
pub fn require() -> anyhow::Result<()> {
    provider_execution_scope()?;
    anyhow::ensure!(
        matches!(
            studio_core::env::var("SYSTEM_SANDBOX_RUNTIME_MODE")
                .ok()
                .as_deref(),
            None | Some("single" | "dual")
        ),
        "invalid sandbox runtime mode"
    );
    let var = |name: &str| {
        studio_core::env::var(name)
            .ok()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("{name} is required"))
    };
    let endpoint = url::Url::parse(&var("STUDIO_SANDBOX_ACCESS_URL")?)
        .map_err(|_| anyhow::anyhow!("STUDIO_SANDBOX_ACCESS_URL must be a URL"))?;
    let loopback = matches!(
        endpoint.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    );
    anyhow::ensure!(
        endpoint.scheme() == "https" || (endpoint.scheme() == "http" && loopback),
        "STUDIO_SANDBOX_ACCESS_URL must use TLS outside loopback"
    );
    if endpoint.scheme() == "https" {
        var("STUDIO_SANDBOX_ACCESS_CA_FILE")?;
    }
    for name in [
        "STUDIO_SANDBOX_ACCESS_TENANT",
        "SYSTEM_SERVICE_IDENTITY_FILE",
        "SYSTEM_OWNER_SUBJECT",
        "SYSTEM_AGENT_SERVICE_SUBJECT",
    ] {
        var(name)?;
    }
    anyhow::ensure!(
        var("STUDIO_HARNESS_SERVICE_SECRET")?.len() >= 32,
        "STUDIO_HARNESS_SERVICE_SECRET must be at least 32 characters"
    );
    Ok(())
}

/// Trusted backend capability, never taken from a provider connection request.
pub fn provider_execution_scope() -> anyhow::Result<system_provider_library::ExecutionScope> {
    studio_core::env::var("SYSTEM_PROVIDER_EXECUTION_SCOPE")
        .unwrap_or_else(|_| "process".into())
        .parse()
        .map_err(anyhow::Error::msg)
}

impl SandboxAccess {
    /// The installation's sandbox access; `require` guarantees it at startup.
    pub fn from_env() -> Option<Self> {
        let var = |name| studio_core::env::var(name).ok().filter(|v| !v.is_empty());
        Some(Self {
            endpoint: var("STUDIO_SANDBOX_ACCESS_URL")?,
            workspace: var("STUDIO_SANDBOX_ACCESS_TENANT")?,
            ca_file: var("STUDIO_SANDBOX_ACCESS_CA_FILE").map(PathBuf::from),
            identity_file: var("SYSTEM_SERVICE_IDENTITY_FILE")?.into(),
            runtime: None,
            dual: studio_core::env::var("SYSTEM_SANDBOX_RUNTIME_MODE")
                .ok()
                .as_deref()
                == Some("dual"),
        })
    }

    /// Sandbox access at `endpoint` as the identity in `identity_file`, on one gateway.
    #[cfg(any(test, feature = "test-util"))]
    pub fn new(
        endpoint: String,
        workspace: String,
        ca_file: Option<PathBuf>,
        identity_file: PathBuf,
    ) -> Self {
        Self {
            endpoint,
            workspace,
            ca_file,
            identity_file,
            runtime: None,
            dual: false,
        }
    }

    /// One request to sandbox access's GitHub authority, as this Studio. Any
    /// status but 2xx is `Error::Http`; an empty success reads as JSON null. The
    /// answer may carry an installation token; callers never log it.
    pub async fn github<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Req>,
    ) -> Result<Res, Error> {
        let identity = system_identity::ServiceClient::load(&self.identity_file)
            .map_err(|_| Error::NotConfigured)?;
        let bearer = identity.bearer().await.map_err(|_| Error::Unavailable)?;
        let mut client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none());
        if self.endpoint.starts_with("https://")
            && let Some(path) = &self.ca_file
        {
            let pem = tokio::fs::read(path)
                .await
                .map_err(|_| Error::NotConfigured)?;
            client = client.add_root_certificate(
                reqwest::Certificate::from_pem(&pem).map_err(|_| Error::NotConfigured)?,
            );
        }
        let client = client.build().map_err(|_| Error::NotConfigured)?;
        let mut request = client
            .request(
                method,
                format!("{}{path}", self.endpoint.trim_end_matches('/')),
            )
            .bearer_auth(bearer);
        if let Some(body) = body {
            request = request.json(body);
        }
        // Sandbox access restarts in a release. A request that found no connection did
        // nothing, so it waits for access and is sent again; any other failure is final.
        let response = wait::ride_through(Wait::CALLER, Call::Plain, || async {
            let attempt = request
                .try_clone()
                .ok_or(Failed::answered(Error::Unavailable))?;
            attempt.send().await.map_err(|error| Failed {
                reach: wait::reach_of(&error),
                error: Error::Unavailable,
            })
        })
        .await?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(|_| Error::Unavailable)?;
        if !status.is_success() {
            let body = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
            let error = body.as_ref().map(|body| &body["error"]);
            let code = error
                .and_then(|error| error["code"].as_str())
                .map(str::to_owned);
            let device_state = error
                .and_then(|error| error["deviceState"].as_str())
                .map(str::to_owned);
            let interval = error.and_then(|error| error["interval"].as_u64());
            return Err(Error::Http {
                status: status.as_u16(),
                code,
                device_state,
                interval,
            });
        }
        serde_json::from_slice(if bytes.is_empty() { b"null" } else { &bytes })
            .map_err(|_| Error::Decode)
    }

    fn for_runtime(&self, runtime: &'static str) -> Self {
        Self {
            runtime: Some(runtime),
            ..self.clone()
        }
    }

    /// One attempt to connect. Only a connection that was never made is worth waiting
    /// out; a certificate that is not trusted is a misconfiguration.
    async fn channel(&self) -> Result<Channel, Failed<Error>> {
        let not_configured = |_| Failed::answered(Error::NotConfigured);
        let mut endpoint = Endpoint::from_shared(self.endpoint.clone())
            .map_err(not_configured)?
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30));
        if self.endpoint.starts_with("https://") {
            let mut tls = ClientTlsConfig::new().with_webpki_roots();
            if let Some(path) = &self.ca_file {
                let pem = tokio::fs::read(path)
                    .await
                    .map_err(|_| Failed::answered(Error::NotConfigured))?;
                tls = tls.ca_certificate(Certificate::from_pem(pem));
            }
            endpoint = endpoint.tls_config(tls).map_err(not_configured)?;
        }
        endpoint.connect().await.map_err(|error| {
            if wait::connect_failed(&error) {
                Failed::unreached(Error::Unavailable)
            } else {
                Failed::answered(Error::Unavailable)
            }
        })
    }

    /// A client connected to sandbox access. Only the connection is waited for: sandbox
    /// access restarts in a release, and a call that found no connection did nothing.
    /// The call itself is then sent once.
    async fn connected(&self) -> Result<Grpc<Channel>, Error> {
        wait::ride_through(Wait::CALLER, Call::Plain, || async {
            let mut client = Grpc::new(self.channel().await?);
            client
                .ready()
                .await
                .map_err(|_| Failed::unreached(Error::Unavailable))?;
            Ok(client)
        })
        .await
    }

    async fn call<B: Message + Default + Clone + 'static>(
        &self,
        method: &'static str,
        body: B,
        operation: Uuid,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let identity = system_identity::ServiceClient::load(&self.identity_file)
            .map_err(|_| Error::NotConfigured)?;
        let mut request = Request::new(body);
        // A member credential is scoped to the member within their organization.
        for (name, value) in [
            (
                "authorization",
                format!(
                    "Bearer {}",
                    identity.bearer().await.map_err(|_| Error::Unavailable)?
                ),
            ),
            ("x-studio-actor-id", member.to_string()),
            ("x-studio-organization-id", organization.to_string()),
            ("x-studio-conversation-id", organization.to_string()),
            ("x-studio-operation-id", operation.to_string()),
        ] {
            let mut value: tonic::metadata::MetadataValue<_> =
                value.parse().map_err(|_| Error::Unavailable)?;
            value.set_sensitive(true);
            request.metadata_mut().insert(name, value);
        }
        if let Some(runtime) = self.runtime {
            request.metadata_mut().insert(
                "x-openshell-runtime",
                runtime.parse().map_err(|_| Error::NotConfigured)?,
            );
        }
        let mut client = self.connected().await?;
        client
            .unary(
                request,
                http::uri::PathAndQuery::from_static(method),
                ProstCodec::<B, Ignored>::default(),
            )
            .await
            .map(|_| ())
            .map_err(|status| Error::Status(status.code()))
    }

    fn scope(&self) -> Option<WorkspaceSelector> {
        Some(WorkspaceSelector {
            workspace: self.workspace.clone(),
        })
    }

    /// Creates or replaces the member's Claude subscription provider in place,
    /// so environments that already attach it keep working.
    pub async fn save_claude(
        &self,
        provider: &str,
        token: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        self.save(
            provider,
            CLAUDE_TYPE,
            CLAUDE_CREDENTIAL,
            token,
            member,
            organization,
        )
        .await
    }

    /// Store a fixed-profile credential in OpenShell; Studio retains no secret.
    pub async fn save(
        &self,
        provider: &str,
        profile: &str,
        credential: &str,
        token: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.dual && self.runtime.is_none() {
            let primary = self
                .for_runtime("docker")
                .save_one(provider, profile, credential, token, member, organization)
                .await;
            // A credential the primary already refreshes refuses an overwrite; the normal
            // gateway still needs its reference. Callers see the primary's own result.
            if matches!(
                primary,
                Ok(()) | Err(Error::Status(tonic::Code::FailedPrecondition))
            ) {
                self.mirror_shared(provider, profile, credential, member, organization)
                    .await?;
            }
            return primary;
        }
        self.save_one(provider, profile, credential, token, member, organization)
            .await
    }

    /// Give the normal gateway a fixed-profile provider that resolves through the
    /// credential relay from the primary gateway, which alone holds the secret. The
    /// operator imports the fixed profiles into both gateways; sandbox-access lets
    /// Studio read or import only connection-owned profiles.
    pub async fn mirror_shared(
        &self,
        provider: &str,
        profile: &str,
        credential: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if !self.dual {
            return Ok(());
        }
        self.for_runtime("standard")
            .save_one(
                provider,
                profile,
                credential,
                "openshell:shared-credential",
                member,
                organization,
            )
            .await
    }

    /// A member's Claude subscription provider from before the unified registry.
    pub async fn mirror_claude(
        &self,
        provider: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        self.mirror_shared(
            provider,
            CLAUDE_TYPE,
            CLAUDE_CREDENTIAL,
            member,
            organization,
        )
        .await
    }

    async fn save_one(
        &self,
        provider: &str,
        profile: &str,
        credential: &str,
        token: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let value = Provider {
            metadata: Some(ObjectMeta {
                name: provider.into(),
            }),
            r#type: profile.into(),
            credentials: [(credential.to_owned(), token.to_owned())].into(),
            profile_workspace: self.workspace.clone(),
        };
        let update = |value: Provider| {
            let operation = Uuid::new_v4();
            self.call(
                "/openshell.v1.OpenShell/UpdateProvider",
                UpdateProvider {
                    provider: Some(Provider {
                        r#type: String::new(),
                        ..value
                    }),
                    workspace_scope: self.scope(),
                    request_id: operation.to_string(),
                },
                operation,
                member,
                organization,
            )
        };
        // Rotations and startup reconciliation usually replace an existing provider.
        // A duplicate create occupies one of the gateway caller's unresolved admissions.
        match update(value.clone()).await {
            Err(Error::Status(tonic::Code::NotFound)) => {}
            result => return result,
        }
        let operation = Uuid::new_v4();
        let created = self
            .call(
                "/openshell.v1.OpenShell/CreateProvider",
                CreateProvider {
                    provider: Some(value.clone()),
                    workspace_scope: self.scope(),
                    request_id: operation.to_string(),
                },
                operation,
                member,
                organization,
            )
            .await;
        match created {
            // Another caller created the provider after the first update.
            Err(Error::Status(tonic::Code::AlreadyExists)) => update(value).await,
            other => other,
        }
    }

    /// Let the gateway renew `credential` of `provider` with an OAuth refresh token,
    /// so the rotating refresh token never leaves the gateway after this call.
    pub async fn configure_refresh(
        &self,
        provider: &str,
        credential: &str,
        refresh: OAuthRefresh<'_>,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.runtime == Some("standard") {
            return Err(Error::NotConfigured);
        }
        let operation = Uuid::new_v4();
        self.call(
            "/openshell.v1.OpenShell/ConfigureProviderRefresh",
            ConfigureProviderRefresh {
                provider: provider.into(),
                credential_key: credential.into(),
                strategy: OAUTH2_REFRESH_TOKEN,
                material: refresh.material,
                secret_material_keys: refresh
                    .secret_keys
                    .iter()
                    .map(|key| (*key).to_owned())
                    .collect(),
                workspace_scope: self.scope(),
                request_id: operation.to_string(),
                expiration_time: Some(Timestamp {
                    seconds: refresh.expires_at.timestamp(),
                    nanos: 0,
                }),
            },
            operation,
            member,
            organization,
        )
        .await
    }

    /// Export one authorized library API key. Dual installations read the
    /// primary (docker) gateway, which alone holds the secret.
    pub async fn provider_credential(
        &self,
        provider: &str,
        credential_key: &str,
        lifetime_seconds: u64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<String, Error> {
        let access = if self.dual && self.runtime.is_none() {
            self.for_runtime("docker")
        } else {
            self.clone()
        };
        access
            .provider_credential_one(
                provider,
                credential_key,
                lifetime_seconds,
                member,
                organization,
            )
            .await
    }

    async fn provider_credential_one(
        &self,
        provider: &str,
        credential_key: &str,
        lifetime_seconds: u64,
        member: Uuid,
        organization: Uuid,
    ) -> Result<String, Error> {
        let identity = system_identity::ServiceClient::load(&self.identity_file)
            .map_err(|_| Error::NotConfigured)?;
        let operation = Uuid::new_v4();
        let mut request = Request::new(GetProviderCredentialsRequest {
            workspace_scope: self.scope(),
            name: provider.into(),
            credential_keys: vec![credential_key.into()],
            minimum_remaining_lifetime: Some(ProtoDuration {
                seconds: i64::try_from(lifetime_seconds).map_err(|_| Error::Unavailable)?,
                nanos: 0,
            }),
        });
        for (name, value) in [
            (
                "authorization",
                format!(
                    "Bearer {}",
                    identity.bearer().await.map_err(|_| Error::Unavailable)?
                ),
            ),
            ("x-studio-actor-id", member.to_string()),
            ("x-studio-organization-id", organization.to_string()),
            ("x-studio-conversation-id", organization.to_string()),
            ("x-studio-operation-id", operation.to_string()),
        ] {
            let mut value: tonic::metadata::MetadataValue<_> =
                value.parse().map_err(|_| Error::Unavailable)?;
            value.set_sensitive(true);
            request.metadata_mut().insert(name, value);
        }
        if let Some(runtime) = self.runtime {
            request.metadata_mut().insert(
                "x-openshell-runtime",
                runtime.parse().map_err(|_| Error::NotConfigured)?,
            );
        }
        let mut client = self.connected().await?;
        let response = client
            .unary(
                request,
                http::uri::PathAndQuery::from_static(
                    "/openshell.v1.OpenShell/GetProviderCredentials",
                ),
                ProstCodec::<GetProviderCredentialsRequest, GetProviderCredentialsResponse>::default(
                ),
            )
            .await
            .map_err(|status| Error::Status(status.code()))?
            .into_inner();
        let value = response
            .credentials
            .get(credential_key)
            .map(|entry| entry.value.clone())
            .filter(|value| !value.is_empty())
            .ok_or(Error::Unavailable)?;
        Ok(value)
    }

    pub async fn delete(
        &self,
        provider: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        if self.dual && self.runtime.is_none() {
            // The normal gateway holds only a reference. Remove that before the
            // primary secret so a retry can recreate the reference if the
            // primary delete is still refused.
            self.for_runtime("standard")
                .delete_one(provider, member, organization)
                .await?;
            return self
                .for_runtime("docker")
                .delete_one(provider, member, organization)
                .await;
        }
        self.delete_one(provider, member, organization).await
    }

    async fn delete_one(
        &self,
        provider: &str,
        member: Uuid,
        organization: Uuid,
    ) -> Result<(), Error> {
        let operation = Uuid::new_v4();
        self.call(
            "/openshell.v1.OpenShell/DeleteProvider",
            DeleteProvider {
                name: provider.into(),
                workspace_scope: self.scope(),
                allow_missing: true,
                request_id: operation.to_string(),
            },
            operation,
            member,
            organization,
        )
        .await
    }
}
