//! The host polls a single sandbox through its authenticated OpenShell forward.
use super::{drain::Drain, ingress::Ingress, placement::Placement, state::Record};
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

/// Whether Studio or the identity service did not answer while the owner acted for the
/// binding, so waiting may help:
/// - Studio: no connection, a 5xx (its proxy while its single replica restarts, or its
///   own 500), a timeout, or a reply cut off mid-body.
/// - The identity service: `system_identity::Error::Unavailable` (no connection, no reply
///   in time, a 502-504) or `Failed` (another non-4xx error status, an oversized body, a
///   body that is not the expected JSON, a request or reply broken off).
///
/// A retry is safe: issuing the binding's credential only records an expiring token and
/// reconciles its principal once, and the model relay's authorize step only reads the
/// permit. Unlike the broker's claim, neither commits anything a retry would duplicate or
/// strand.
///
/// Anything answered is final, because waiting would not change it: Studio's 4xx (a
/// revoked or retired binding, a refused permit), a complete Studio reply the owner
/// cannot read, a credential that fails its own checks (stale), the identity service's
/// 4xx (`Rejected`, such as a 401 for misconfigured client credentials, or `NotServed`,
/// a 404 for its discovery document), and a failed
/// TLS handshake with either (`InvalidTrust` from the identity client): an untrusted
/// certificate is a misconfiguration, not an outage.
pub(super) fn authority_unanswered(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<system_identity::Error>(),
            Some(system_identity::Error::Unavailable | system_identity::Error::Failed)
        ) || cause.downcast_ref::<reqwest::Error>().is_some_and(|error| {
            !error
                .status()
                .is_some_and(|status| status.is_client_error())
                && !system_identity::tls_handshake_failed(error)
        })
    })
}

/// Studio answered, but its reply could not reach the sandbox. A refusal keeps its status;
/// a success the caller cannot read is a final failure, so a mutation is reconciled by its
/// operation ID instead of being sent again.
fn undeliverable_status(status: u16) -> u16 {
    if (200..300).contains(&status) {
        500
    } else {
        status
    }
}

/// The reply for a callback Studio received but did not answer. Studio may have acted,
/// so the reply has no `code`: the agent's client does not send it again by itself.
/// The binding's credential was already issued, so this is not an authorization failure.
fn unanswered_reply(timed_out: bool) -> crate::system_relay::Reply {
    let what = if timed_out {
        format!(
            "Studio did not answer this call in {} seconds.",
            super::ingress::STUDIO_WAIT.as_secs()
        )
    } else {
        "Studio did not answer this call.".to_owned()
    };
    crate::system_relay::Reply {
        status: 503,
        body: serde_json::json!({
            "error": format!(
                "{what} The call may have taken effect, so check its result before you send it again."
            ),
        })
        .to_string(),
    }
}

/// The capability a callback names, for the owner's log only. A guest writes the body, so
/// the name is cut short and logged quoted.
fn capability_of(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        capability: Option<String>,
    }
    let name = serde_json::from_str::<Named>(body).ok()?.capability?;
    Some(name.chars().take(64).collect())
}

/// Callbacks the host dispatches at once for one sandbox. The guest relay answers
/// each queued callback 504 after 40 seconds, so one slow System operation must not
/// hold the others: the agent sends tool calls, budget checks and usage receipts in
/// parallel. These connections share the sandbox's bounded OpenShell relay slots
/// with the model relay, transcript streams and ordinary agent requests.
const CALLBACK_WORKERS: usize = 4;

/// The binding's System credential, shared by the callback workers.
type CachedCredential = tokio::sync::Mutex<Option<Credential>>;

struct Callbacks {
    http: reqwest::Client,
    base: String,
    system_url: String,
    identity: system_identity::ServiceClient,
    ingress: Arc<Ingress>,
    binding: uuid::Uuid,
    generation: i64,
    cached: CachedCredential,
    /// When the agent last called through this relay (`super::agent_activity`).
    activity: Arc<super::agent_activity::Activity>,
}

impl Callbacks {
    async fn next(&self, pause: &mut Duration) -> Option<crate::system_relay::Request> {
        match self
            .http
            .get(format!("{}/_relay/next", self.base))
            .send()
            .await
        {
            Ok(response) if response.status() == reqwest::StatusCode::NO_CONTENT => {
                *pause = Duration::from_secs(1);
                None
            }
            Ok(response) if response.status().is_success() => {
                let decoded = async {
                    let bytes = crate::system_relay::read_body(response, 4 * 1024 * 1024).await?;
                    Ok::<_, anyhow::Error>(serde_json::from_slice::<crate::system_relay::Request>(
                        &bytes,
                    )?)
                }
                .await;
                match decoded {
                    Ok(request) => {
                        *pause = Duration::from_secs(1);
                        Some(request)
                    }
                    Err(_) => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        None
                    }
                }
            }
            _ => {
                // Each failed poll opens a new tunnel connection, a rate-limited access
                // operation (600/min for the owner's forwards): back off while the sandbox is down.
                tokio::time::sleep(*pause).await;
                *pause = (*pause * 2).min(Duration::from_secs(30));
                None
            }
        }
    }

    async fn token(&self) -> Result<String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        let mut cached = self.cached.lock().await;
        if cached
            .as_ref()
            .is_none_or(|c| c.expires_at <= now.saturating_add(15))
        {
            *cached = Some(
                credential(
                    &self.http,
                    &self.system_url,
                    &self.identity,
                    self.binding,
                    self.generation,
                )
                .await?,
            );
        }
        Ok(cached
            .as_ref()
            .context("missing credential")?
            .access_token
            .clone())
    }

    async fn dispatch(&self, request: crate::system_relay::Request) -> crate::system_relay::Reply {
        let refused = |message: &str| crate::system_relay::Reply {
            status: 403,
            body: serde_json::json!({ "error": message }).to_string(),
        };
        // Never let a guest pick the upstream, binding, principal or credential.
        if !crate::system_relay::allowed_path(&request.path) {
            return refused("Unsupported callback");
        }
        let started = std::time::Instant::now();
        let path = request.path.clone();
        let capability = capability_of(&request.body);
        // Set when Studio cannot have received the callback: its credential was not
        // issued, or no connection to Studio was made.
        let mut unreached = false;
        // Set when Studio received the callback but did not answer in `STUDIO_WAIT`.
        let mut timed_out = false;
        let outcome = match self.token().await {
            Ok(token) => {
                let credential_ms = started.elapsed().as_millis();
                match self
                    .ingress
                    .dispatch(request, &self.binding.to_string(), &token)
                    .await
                {
                    Ok(response) => Some(response),
                    Err(error) => {
                        let caused_by = |test: fn(&reqwest::Error) -> bool| {
                            error.chain().any(|cause| {
                                cause.downcast_ref::<reqwest::Error>().is_some_and(test)
                            })
                        };
                        unreached = caused_by(reqwest::Error::is_connect);
                        timed_out = caused_by(reqwest::Error::is_timeout);
                        // The caller only learns that nothing answered. This names the
                        // step and its time, so a stall can be told from an outage.
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            path,
                            ?capability,
                            credential_ms,
                            elapsed_ms = started.elapsed().as_millis(),
                            "forwarded sandbox callback got no answer"
                        );
                        None
                    }
                }
            }
            // A revoked or stale binding stays refused: the caller fails now instead of
            // waiting for a Studio that is already up. A credential Studio did not issue
            // in an answer (no connection, its own 500, a timeout) is waited out below.
            Err(error) if !authority_unanswered(&error) => {
                tracing::warn!(error = %format!("{error:#}"), "sandbox callback credential refused");
                *self.cached.lock().await = None;
                return refused("System refused this sandbox binding");
            }
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    path,
                    elapsed_ms = started.elapsed().as_millis(),
                    "sandbox callback credential got no answer"
                );
                unreached = true;
                None
            }
        };
        // Studio's own answers, a refusal included, pass through as they are, as do the
        // vault callback's own 502 when System's authorize step fails, the ingress's 4xx
        // for a callback it will not forward and its `answered` status for a reply it
        // cannot carry back. A forwarded callback that got no answer (no connection, no
        // status in time) is a 503 even when Studio may have acted, unlike the model
        // relay, which says whether the broker may have the call.
        // A callback is a Studio operation, not a paid provider send, and this cannot tell
        // a restarting Studio from a lost reply, so it lets the caller wait and retry. The
        // known cost: a relayed reservation Studio took but did not answer leaves an
        // unclaimed permit (see `model_broker::studio_unavailable`).
        // The 503 for a callback Studio cannot have received says so, and the agent's
        // client then waits and sends any callback again. This relay does not wait: the
        // guest answers its caller after 40 seconds whatever happens here.
        let response = match outcome {
            Some(response) => response,
            None => {
                *self.cached.lock().await = None;
                if unreached {
                    crate::system_relay::unreached_reply()
                } else {
                    unanswered_reply(timed_out)
                }
            }
        };
        if response.status == 401 {
            // Revocation can invalidate an otherwise unexpired token. Renew on
            // the next operation without replaying this operation's effects.
            *self.cached.lock().await = None;
        }
        response
    }

    /// Carries a reply back to the guest. The forward to the sandbox closes while sandbox
    /// access restarts, so a reply that found no connection is sent again: the guest
    /// matches it to its callback by ID and its caller is still waiting. A reply that
    /// is lost anyway leaves that caller with the guest's 504.
    async fn reply(&self, id: uuid::Uuid, response: &crate::system_relay::Reply) {
        use system_service_lifecycle::wait::{Call, Failed, Wait, reach_of, ride_through};
        let sent = ride_through(Wait::RELAY, Call::Identified, || async {
            self.http
                .post(format!("{}/_relay/reply/{id}", self.base))
                .json(response)
                .send()
                .await
                .map_err(|error| Failed {
                    reach: reach_of(&error),
                    error,
                })
        })
        .await;
        match sent {
            Err(error) => tracing::warn!(%error, "sandbox callback reply was not delivered"),
            // The guest refused a reply larger than it accepts. Its caller would wait for
            // the guest's 504 and learn nothing: send a short failure in its place.
            Ok(refused) if refused.status() == reqwest::StatusCode::PAYLOAD_TOO_LARGE => {
                tracing::warn!(
                    status = refused.status().as_u16(),
                    bytes = response.body.len(),
                    "sandbox refused a callback reply; sending a failure in its place"
                );
                let failure = crate::system_relay::Reply {
                    status: undeliverable_status(response.status),
                    body: serde_json::json!({
                        "error": "Studio's reply was too large to carry to the sandbox"
                    })
                    .to_string(),
                };
                let resent = self
                    .http
                    .post(format!("{}/_relay/reply/{id}", self.base))
                    .json(&failure)
                    .send()
                    .await;
                if let Err(error) = resent {
                    tracing::warn!(%error, "sandbox callback failure was not delivered");
                }
            }
            Ok(_) => {}
        }
    }

    async fn worker(&self) {
        let mut pause = Duration::from_secs(1);
        loop {
            let Some(request) = self.next(&mut pause).await else {
                continue;
            };
            let id = request.id;
            let call = self.activity.call();
            let response = self.dispatch(request).await;
            // Do not replay an ambiguous mutation. The caller reconciles its operation ID.
            self.reply(id, &response).await;
            drop(call);
        }
    }
}

pub(super) fn start(
    record: &Record,
    system_url: String,
    identity: system_identity::ServiceClient,
    ingress: Arc<Ingress>,
    placement: Arc<dyn Placement>,
    drain: Drain,
    activity: Arc<super::agent_activity::Activity>,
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
        .pool_max_idle_per_host(CALLBACK_WORKERS)
        .build()?;
    let broker = crate::model_broker::owner_config()?;
    Ok(tokio::spawn(async move {
        let base = format!("http://127.0.0.1:{port}");
        let callbacks = Callbacks {
            http,
            base: base.clone(),
            system_url: system_url.clone(),
            identity: identity.clone(),
            ingress,
            binding,
            generation,
            cached: CachedCredential::default(),
            activity: activity.clone(),
        };
        let workers = futures::future::join_all((0..CALLBACK_WORKERS).map(|_| callbacks.worker()));
        if let Some(broker) = broker {
            let models = super::model_relay::run(super::model_relay::Relay {
                base: &base,
                broker,
                system_url: &system_url,
                identity: &identity,
                binding,
                generation,
                access: &placement,
                drain: &drain,
                activity: &activity,
            });
            tokio::join!(workers, models);
        } else {
            workers.await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const CONVERSATION: &str = "4fb616de-87fb-47ea-896f-cd85d6c02c46";

    async fn call(guest: &str, capability: &str) -> (u16, std::time::Duration) {
        let started = std::time::Instant::now();
        let status = reqwest::Client::new()
            .post(format!(
                "{guest}/internal/agent/conversations/{CONVERSATION}/operations"
            ))
            .json(&serde_json::json!({"capability":capability,"arguments":{}}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16();
        (status, started.elapsed())
    }

    #[tokio::test]
    async fn a_slow_callback_does_not_hold_the_others_past_the_guest_timeout() {
        let system = MockServer::start().await;
        let operations = format!("/internal/agent/conversations/{CONVERSATION}/operations");
        Mock::given(method("POST"))
            .and(path(&operations))
            .and(body_partial_json(
                serde_json::json!({"capability":"budget.policy"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({}))
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&system)
            .await;
        Mock::given(method("POST"))
            .and(path(&operations))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
            .mount(&system)
            .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let guest = format!("http://{}", listener.local_addr().unwrap());
        let serve = tokio::spawn(async move {
            axum::serve(listener, crate::system_relay::router())
                .await
                .unwrap()
        });
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let vaults = tempfile::tempdir().unwrap();
        let expires_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let callbacks = Arc::new(Callbacks {
            http: reqwest::Client::new(),
            base: guest.clone(),
            system_url: system.uri(),
            identity: system_identity::ServiceClient::load(&identity.path).unwrap(),
            ingress: Arc::new(Ingress::new(system.uri(), vaults.path().join("vault")).unwrap()),
            binding: uuid::Uuid::new_v4(),
            generation: 1,
            activity: super::super::agent_activity::Activity::new(),
            cached: tokio::sync::Mutex::new(Some(Credential {
                access_token: "synthetic-callback-token".into(),
                expires_at,
                principal: system_identity::Principal::new("synthetic-issuer", "synthetic")
                    .unwrap(),
                binding_id: uuid::Uuid::nil(),
                generation: 1,
            })),
        });
        let workers = tokio::spawn({
            let callbacks = callbacks.clone();
            async move {
                futures::future::join_all((0..CALLBACK_WORKERS).map(|_| callbacks.worker())).await;
            }
        });
        let slow = tokio::spawn({
            let guest = guest.clone();
            async move { call(&guest, "budget.policy").await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (status, elapsed) = call(&guest, "team.progress").await;
        assert_eq!(status, 200);
        assert!(
            elapsed < Duration::from_secs(3),
            "a queued callback waited {elapsed:?} for an unrelated slow one"
        );
        assert_eq!(slow.await.unwrap().0, 200);
        workers.abort();
        serve.abort();
    }

    /// A Studio at `https://localhost` whose certificate no configured root signs.
    async fn untrusted_tls_studio() -> String {
        use tokio_rustls::rustls::{
            self,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
        };
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.cert.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())),
        )
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = acceptor.accept(socket).await;
                });
            }
        });
        format!("https://localhost:{port}")
    }

    /// A callback, such as a model reservation, waits for Studio whenever Studio or the
    /// identity service did not answer the token step (no connection, a 500, the identity
    /// service down). A revoked or stale binding, an identity service that rejects the
    /// owner's client, or a Studio whose certificate is not trusted answers 403 so the
    /// caller fails at once.
    #[tokio::test]
    async fn a_refused_binding_fails_a_callback_at_once_and_studio_down_is_unavailable() {
        let binding = uuid::Uuid::new_v4();
        let revoked = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&revoked)
            .await;
        let failing = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&failing)
            .await;
        // Studio's answers while its own identity service gives it no answer: a 401
        // would read as a revoked binding, so Studio answers 503.
        let unauthorized = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&unauthorized)
            .await;
        let unavailable = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&unavailable)
            .await;
        let stale = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "accessToken": "synthetic-binding-token",
                "expiresAt": 4_000_000_000u64,
                "principal": system_identity::Principal::new("synthetic-issuer", "synthetic").unwrap(),
                "bindingId": binding,
                "generation": 2,
            })))
            .mount(&stale)
            .await;
        // A complete answer the owner cannot read: Studio answered, so waiting will not
        // change it (a reply cut off mid-body is a transport error instead).
        let unreadable = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/internal/agent-principals/token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"unexpected": true})),
            )
            .mount(&unreadable)
            .await;
        let down = format!("http://{}", crate::model_broker::stream_fixture::REFUSED);
        let identity = system_identity::test_util::IdentityFixture::start().await;
        // Identity configurations whose issuer refuses every connection, answers 500 to
        // everything, or answers 401 to everything, as it does for a misconfigured client.
        let issuers = tempfile::tempdir().unwrap();
        let identity_down =
            system_identity::test_util::configuration(issuers.path(), &down, "down");
        let failing_identity = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(500))
            .mount(&failing_identity)
            .await;
        let identity_failing = system_identity::test_util::configuration(
            issuers.path(),
            &failing_identity.uri(),
            "failing",
        );
        let rejecting = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(401))
            .mount(&rejecting)
            .await;
        let identity_rejecting =
            system_identity::test_util::configuration(issuers.path(), &rejecting.uri(), "rejected");
        let vaults = tempfile::tempdir().unwrap();
        for (system_url, identity, expected, case) in [
            (revoked.uri(), &identity.path, 403, "the binding is revoked"),
            (stale.uri(), &identity.path, 403, "the binding is stale"),
            (
                unreadable.uri(),
                &identity.path,
                403,
                "Studio's credential cannot be read",
            ),
            (
                down.clone(),
                &identity.path,
                503,
                "Studio refuses the connection",
            ),
            (failing.uri(), &identity.path, 503, "Studio answers 500"),
            (
                unauthorized.uri(),
                &identity.path,
                403,
                "Studio answers 401",
            ),
            (unavailable.uri(), &identity.path, 503, "Studio answers 503"),
            (
                revoked.uri(),
                &identity_down,
                503,
                "the identity service is down",
            ),
            // A revoked binding would be 403: only the identity service's 500 makes it 503.
            (
                revoked.uri(),
                &identity_failing,
                503,
                "the identity service answers 500",
            ),
            // Studio is down too: only the identity service's answer can make this 403.
            (
                down.clone(),
                &identity_rejecting,
                403,
                "the identity service answers 401",
            ),
            // A misconfigured CA is not an outage: waiting will not cure it.
            (
                untrusted_tls_studio().await,
                &identity.path,
                403,
                "Studio presents an untrusted certificate",
            ),
        ] {
            let callbacks = Callbacks {
                http: reqwest::Client::new(),
                base: String::new(),
                ingress: Arc::new(
                    Ingress::new(system_url.clone(), vaults.path().join("vault")).unwrap(),
                ),
                system_url,
                identity: system_identity::ServiceClient::load(identity).unwrap(),
                binding,
                generation: 1,
                cached: CachedCredential::default(),
                activity: super::super::agent_activity::Activity::new(),
            };
            let reply = callbacks
                .dispatch(crate::system_relay::Request {
                    id: uuid::Uuid::new_v4(),
                    path: format!("/internal/agent/conversations/{CONVERSATION}/operations"),
                    assertion: None,
                    body: r#"{"capability":"budget.reserve","arguments":{}}"#.into(),
                })
                .await;
            assert_eq!(reply.status, expected, "{case}");
        }
    }

    /// A Studio that does not answer a forwarded callback in time is a 503 that says so.
    /// It is not an authorization failure: the binding's credential was already issued.
    #[tokio::test]
    async fn a_studio_that_does_not_answer_in_time_is_not_an_authorization_failure() {
        let studio = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({}))
                    .set_delay(Duration::from_secs(5)),
            )
            .mount(&studio)
            .await;
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let vaults = tempfile::tempdir().unwrap();
        let callbacks = Callbacks {
            http: reqwest::Client::new(),
            base: String::new(),
            ingress: Arc::new(
                Ingress::with_wait(
                    studio.uri(),
                    vaults.path().join("vault"),
                    Duration::from_millis(200),
                )
                .unwrap(),
            ),
            system_url: studio.uri(),
            identity: system_identity::ServiceClient::load(&identity.path).unwrap(),
            binding: uuid::Uuid::new_v4(),
            generation: 1,
            activity: super::super::agent_activity::Activity::new(),
            cached: tokio::sync::Mutex::new(Some(Credential {
                access_token: "synthetic-callback-token".into(),
                expires_at: 4_000_000_000,
                principal: system_identity::Principal::new("synthetic-issuer", "synthetic")
                    .unwrap(),
                binding_id: uuid::Uuid::nil(),
                generation: 1,
            })),
        };
        let reply = callbacks
            .dispatch(crate::system_relay::Request {
                id: uuid::Uuid::new_v4(),
                path: format!("/internal/agent/conversations/{CONVERSATION}/operations"),
                assertion: None,
                body: r#"{"capability":"team.progress","arguments":{}}"#.into(),
            })
            .await;
        assert_eq!(reply.status, 503);
        let body: serde_json::Value = serde_json::from_str(&reply.body).unwrap();
        let message = body["error"].as_str().unwrap();
        assert!(
            !message.contains("authorization"),
            "a Studio timeout reads as an authorization failure: {message}"
        );
        assert!(
            message.contains("did not answer"),
            "the message does not say Studio did not answer: {message}"
        );
        // Studio may have acted, so the reply is not marked as a call it never received.
        assert!(body.get("code").is_none(), "{body}");
    }

    /// The owner's own refusal of a callback it will not forward is final, so the caller
    /// fails at once instead of waiting it out as an outage (`model_broker` waits out
    /// 502-504). A reply it cannot carry (not UTF-8, over the limit, broken off after its
    /// status) keeps Studio's status, apart from a success, which becomes a final 500. A
    /// Studio that gives no answer to a forwarded callback is still a 503.
    #[tokio::test]
    async fn a_callback_the_owner_refuses_is_a_4xx_and_an_unanswered_one_is_503() {
        async fn studio(status: u16, body: Vec<u8>) -> MockServer {
            let studio = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(status).set_body_bytes(body))
                .mount(&studio)
                .await;
            studio
        }
        let not_utf8 = || vec![b'"', 0xff, b'"'];
        let too_large = || vec![b' '; 2 * 1024 * 1024 + 1];
        let succeeded = studio(200, not_utf8()).await;
        let failing = studio(503, not_utf8()).await;
        let conflict = studio(409, not_utf8()).await;
        let large = studio(200, too_large()).await;
        let large_conflict = studio(409, too_large()).await;
        // Promises more body than it sends, then hangs up.
        let truncating = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let truncated = format!("http://{}", truncating.local_addr().unwrap());
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            loop {
                let (mut socket, _) = truncating.accept().await.unwrap();
                let _ = socket.read(&mut [0; 65536]).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{}")
                    .await;
            }
        });
        let down = format!("http://{}", crate::model_broker::stream_fixture::REFUSED);
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let vaults = tempfile::tempdir().unwrap();
        let callback = r#"{"capability":"budget.reserve","arguments":{}}"#.to_owned();
        let oversized = format!(r#"{{"padding":"{}"}}"#, "x".repeat(2 * 1024 * 1024));
        let mut wrong = Vec::new();
        for (system_url, body, assertion, expected, case) in [
            (
                succeeded.uri(),
                oversized,
                None,
                413,
                "the callback is oversized",
            ),
            (
                succeeded.uri(),
                callback.clone(),
                Some("a".repeat(16385)),
                400,
                "the assertion is oversized",
            ),
            (
                succeeded.uri(),
                callback.clone(),
                None,
                500,
                "Studio's success is not UTF-8",
            ),
            (
                conflict.uri(),
                callback.clone(),
                None,
                409,
                "Studio's 409 is not UTF-8",
            ),
            (
                failing.uri(),
                callback.clone(),
                None,
                503,
                "Studio's 503 is not UTF-8",
            ),
            (
                large.uri(),
                callback.clone(),
                None,
                500,
                "Studio's success is too large",
            ),
            (
                large_conflict.uri(),
                callback.clone(),
                None,
                409,
                "Studio's 409 is too large",
            ),
            (
                truncated,
                callback.clone(),
                None,
                500,
                "Studio breaks off its successful reply",
            ),
            (down, callback, None, 503, "Studio refuses the connection"),
        ] {
            let callbacks = Callbacks {
                http: reqwest::Client::new(),
                base: String::new(),
                ingress: Arc::new(
                    Ingress::new(system_url.clone(), vaults.path().join("vault")).unwrap(),
                ),
                system_url,
                identity: system_identity::ServiceClient::load(&identity.path).unwrap(),
                binding: uuid::Uuid::new_v4(),
                generation: 1,
                activity: super::super::agent_activity::Activity::new(),
                cached: tokio::sync::Mutex::new(Some(Credential {
                    access_token: "synthetic-callback-token".into(),
                    expires_at: 4_000_000_000,
                    principal: system_identity::Principal::new("synthetic-issuer", "synthetic")
                        .unwrap(),
                    binding_id: uuid::Uuid::nil(),
                    generation: 1,
                })),
            };
            let reply = callbacks
                .dispatch(crate::system_relay::Request {
                    id: uuid::Uuid::new_v4(),
                    path: format!("/internal/agent/conversations/{CONVERSATION}/operations"),
                    assertion,
                    body,
                })
                .await;
            if reply.status != expected {
                wrong.push(format!("{case}: {} (expected {expected})", reply.status));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}
