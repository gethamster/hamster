//! Private Studio operations for the System agent. Studio owns identity, live policy, and all workspace operations.
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone)]
pub struct StudioAccess {
    base: url::Url,
    credential: Credential,
    client: reqwest::Client,
}

#[derive(Clone)]
enum Credential {
    Service(system_identity::ServiceClient),
    Bound,
}

impl StudioAccess {
    fn new(base: &str, credential: Credential, local: bool) -> anyhow::Result<Self> {
        let base = url::Url::parse(base)?;
        let private = base.scheme() == "http"
            && base.host_str().is_some_and(|host| {
                matches!(host, "localhost" | "127.0.0.1" | "[::1]")
                    || host.ends_with(".svc.cluster.local")
                    || (local && host == "host.docker.internal")
            });
        anyhow::ensure!(
            (base.scheme() == "https" || private)
                && base.username().is_empty()
                && base.password().is_none()
                && base.path() == "/"
                && base.query().is_none()
                && base.fragment().is_none(),
            "Invalid Studio access transport"
        );
        Ok(Self {
            base,
            credential,
            client: crate::minion::http_client(
                reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(40)),
            )?
            .build()?,
        })
    }

    #[allow(clippy::disallowed_methods)] // Configuration is resolved outside durable workflow bodies.
    pub fn configured() -> anyhow::Result<Self> {
        // Thread minions have no private owner authority; a team workspace
        // presents its binding and derived key, scoped by System to its project.
        anyhow::ensure!(
            !crate::minion::thread_minion(),
            "Private Studio operations are unavailable in a delivery sandbox"
        );
        Self::new(
            &crate::integration_config::var("ADAM_STUDIO_TOOLS_URL")?,
            if crate::minion::active() {
                Credential::Bound
            } else {
                let path = std::env::var_os("SYSTEM_SERVICE_IDENTITY_FILE")
                    .ok_or_else(|| anyhow::anyhow!("SYSTEM_SERVICE_IDENTITY_FILE is required"))?;
                Credential::Service(crate::integration_config::load_service_identity(
                    std::path::Path::new(&path),
                )?)
            },
            std::env::var("ADAM_LOCAL_MODE").ok().as_deref() == Some("loopback-compose"),
        )
    }

    async fn post(&self, path: &str, body: Value) -> anyhow::Result<(u16, Value)> {
        let mut request = self.client.post(self.base.join(path)?);
        if let Credential::Service(identity) = &self.credential {
            request = request.bearer_auth(identity.bearer().await?);
        }
        if let Some(binding) = crate::minion::binding()? {
            request = request.header(
                crate::minion::BINDING_HEADER,
                binding.binding_id.to_string(),
            );
        }
        let response = request.json(&body).send().await.map_err(|_| {
            anyhow::anyhow!(
                "Studio unavailable; reconcile with the original operationId before retrying"
            )
        })?;
        let status = response.status().as_u16();
        // Do not surface infrastructure errors or an intermediary HTML page to an agent.
        if status >= 500 || (300..400).contains(&status) {
            return Ok((
                status,
                json!({"error":"Studio unavailable; reconcile with the original operationId before retrying"}),
            ));
        }
        let body = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("Invalid Studio response"))?;
        Ok((status, body))
    }

    /// Private authored adapters only; never exposed through the model tool schema.
    pub(crate) async fn private_operation(
        &self,
        path: &str,
        body: Value,
    ) -> anyhow::Result<(u16, Value)> {
        anyhow::ensure!(
            matches!(
                path,
                "internal/agent/external-native/admit"
                    | "internal/agent/external-native/owner"
                    | "internal/agent/external-native/lifecycle"
            ),
            "Unknown private admission operation"
        );
        self.post(path, body).await
    }
}
