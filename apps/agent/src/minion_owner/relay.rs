//! The host polls a single sandbox through its authenticated OpenShell forward.
use super::{ingress::Ingress, state::Record};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Credential {
    pub(super) access_token: String,
    expires_at: u64,
    principal: system_identity::Principal,
    binding_id: uuid::Uuid,
    generation: i64,
}

pub(super) async fn credential(
    http: &reqwest::Client,
    system_url: &str,
    identity: &system_identity::ServiceClient,
    binding: uuid::Uuid,
    generation: i64,
) -> Result<Credential> {
    let response = http
        .post(format!(
            "{}/internal/agent-principals/token",
            system_url.trim_end_matches('/')
        ))
        .bearer_auth(identity.bearer().await?)
        .json(&serde_json::json!({"bindingId": binding}))
        .send()
        .await?
        .error_for_status()?;
    let value: Credential =
        serde_json::from_slice(&crate::system_relay::read_body(response, 65536).await?)?;
    ensure!(
        value.binding_id == binding && value.generation == generation,
        "stale sandbox binding"
    );
    let verified = identity.verify_peer(&value.access_token).await?;
    ensure!(
        verified.principal == value.principal && verified.expires_at == value.expires_at,
        "agent principal mismatch"
    );
    Ok(value)
}

pub(super) fn start(
    record: &Record,
    system_url: String,
    identity: system_identity::ServiceClient,
    ingress: Arc<Ingress>,
) -> Result<tokio::task::JoinHandle<()>> {
    let binding: uuid::Uuid = record
        .binding_id
        .as_deref()
        .context("missing binding")?
        .parse()?;
    let generation = record.generation.context("missing generation")?;
    let port = record.relay_port.context("missing relay port")?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(1)
        .build()?;
    let broker = crate::model_broker::owner_config()?;
    Ok(tokio::spawn(async move {
        let base = format!("http://127.0.0.1:{port}");
        let callbacks = async {
            let mut cached: Option<Credential> = None;
            // Each failed poll opens a new tunnel connection, a rate-limited access
            // operation (120/min per tenant): back off while the sandbox is down.
            let mut pause = Duration::from_secs(1);
            loop {
                let request = match http.get(format!("{base}/_relay/next")).send().await {
                    Ok(response) if response.status() == reqwest::StatusCode::NO_CONTENT => {
                        pause = Duration::from_secs(1);
                        continue;
                    }
                    Ok(response) if response.status().is_success() => {
                        let decoded = async {
                            let bytes =
                                crate::system_relay::read_body(response, 4 * 1024 * 1024).await?;
                            Ok::<_, anyhow::Error>(serde_json::from_slice::<
                                crate::system_relay::Request,
                            >(&bytes)?)
                        }
                        .await;
                        match decoded {
                            Ok(request) => {
                                pause = Duration::from_secs(1);
                                request
                            }
                            Err(_) => {
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                continue;
                            }
                        }
                    }
                    _ => {
                        tokio::time::sleep(pause).await;
                        pause = (pause * 2).min(Duration::from_secs(30));
                        continue;
                    }
                };
                let id = request.id;
                let outcome = async {
                    // Never let a guest pick the upstream, binding, principal or credential.
                    ensure!(
                        crate::system_relay::allowed_path(&request.path),
                        "unsupported callback"
                    );
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .as_secs();
                    if cached
                        .as_ref()
                        .is_none_or(|c| c.expires_at <= now.saturating_add(15))
                    {
                        cached = Some(
                            credential(&http, &system_url, &identity, binding, generation).await?,
                        );
                    }
                    let token = &cached.as_ref().context("missing credential")?.access_token;
                    ingress.dispatch(request, &binding.to_string(), token).await
                }
                .await;
                let response = outcome.unwrap_or_else(|_| {
                    cached = None;
                    crate::system_relay::Reply {
                        status: 503,
                        body: "{\"error\":\"System authorization unavailable\"}".into(),
                    }
                });
                if response.status == 401 {
                    // Revocation can invalidate an otherwise unexpired token. Renew on
                    // the next operation without replaying this operation's effects.
                    cached = None;
                }
                // Do not replay an ambiguous mutation. The caller reconciles its operation ID.
                let _ = http
                    .post(format!("{base}/_relay/reply/{id}"))
                    .json(&response)
                    .send()
                    .await;
            }
        };
        if let Some(broker) = broker {
            tokio::join!(
                callbacks,
                super::model_relay::run(&base, broker, &system_url, &identity, binding, generation)
            );
        } else {
            callbacks.await;
        }
    }))
}
