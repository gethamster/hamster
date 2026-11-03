//! Create and bind an empty native conversation before admitting its first turn.
use adam::channel::{
    adapter::{AdapterBehavior, AdapterInstrumentation, FetchFileFn},
    adapter_context::AdapterContext,
    compiled_channel::{Channel, CompiledChannel},
    http::{ChannelRequest, ChannelResponse},
    route_context::{RouteChannelName, RouteSessionCreator, RouteSessionInput},
    routes::{RouteHandlerArgs, post},
    runtime::RuntimeExt,
    session::{Session, SessionDeliveryOptions, SessionSendOptions},
};
use adam::{BoxError, BoxFuture};
use adam_protocol::{
    DeliverPayload, JsonObject, SendCommand, SessionAuthContext, StepInput, StreamEventBody,
    UserContent,
};
use anyhow::{Context, ensure};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

#[path = "prewarm_observation.rs"]
mod observation;
use observation::observe_existing;
#[path = "prewarm_cancel.rs"]
mod cancellation;

const HEADER: &str = "x-system-prewarm-assertion";
const MAX_BODY: usize = 64 * 1024;
static BUDGETED_WORK_ADMISSION: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Only the installed provider-boundary budget wrapper may enable native work.
pub fn budgeted_work_admission_enabled() -> bool {
    BUDGETED_WORK_ADMISSION.load(std::sync::atomic::Ordering::Acquire)
}

pub fn enable_budgeted_work_admission() {
    BUDGETED_WORK_ADMISSION.store(true, std::sync::atomic::Ordering::Release);
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PrewarmRequest {
    action: String,
    channel: String,
    address: String,
    operation_id: String,
    auth: SessionAuthContext,
    state: JsonObject,
    bind_capability: String,
    binding: JsonObject,
    session_id: Option<String>,
    message: Option<UserContent>,
    context: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claims {
    channel: String,
    operation_id: String,
    body_sha256: String,
}

fn now() -> anyhow::Result<u64> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs())
}

fn secret() -> anyhow::Result<String> {
    let key = std::env::var("SYSTEM_AGENT_INTERNAL_SECRET")
        .context("Native prewarm authentication is not configured")?;
    ensure!(key.len() >= 32, "Native prewarm authentication is invalid");
    Ok(key)
}

pub fn validate_config() -> anyhow::Result<()> {
    secret()?;
    loopback_origin()?;
    Ok(())
}

fn loopback_origin() -> anyhow::Result<String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = if args.first().is_some_and(|arg| {
        matches!(
            arg.as_str(),
            "serve" | "worker" | "adam-worker" | "invoke" | "adam-invoke"
        )
    }) {
        adam::serve::ServeOptions::parse(&args[1..]).map_err(anyhow::Error::msg)?
    } else {
        adam::serve::ServeOptions::default()
    };
    let port = options
        .port
        .clone()
        .or_else(|| std::env::var("PORT").ok())
        .unwrap_or_else(|| "3000".into());
    let raw = options
        .bind
        .clone()
        .or_else(|| {
            if options.host.is_some() || options.port.is_some() {
                let host = options.host.as_deref().unwrap_or("127.0.0.1");
                Some(if host.contains(':') && !host.starts_with('[') {
                    format!("[{host}]:{port}")
                } else {
                    format!("{host}:{port}")
                })
            } else {
                std::env::var("ADAM_BIND").ok()
            }
        })
        .unwrap_or_else(|| format!("127.0.0.1:{port}"));
    let raw = if raw.contains(':') {
        raw
    } else {
        format!("127.0.0.1:{raw}")
    };
    let address: std::net::SocketAddr = raw.parse().context("Invalid native bind address")?;
    ensure!(
        address.ip().is_unspecified() || address.ip().is_loopback(),
        "Native internal transport requires a loopback or wildcard listener"
    );
    let ip = if address.ip().is_unspecified() {
        if address.is_ipv4() {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        } else {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        }
    } else {
        address.ip()
    };
    Ok(format!(
        "http://{}",
        std::net::SocketAddr::new(ip, address.port())
    ))
}

fn digest(body: &[u8]) -> String {
    format!("{:x}", Sha256::digest(body))
}

fn sign_as(
    body: &[u8],
    input: &PrewarmRequest,
    key: &str,
    at: u64,
    principal: &system_identity::Principal,
) -> anyhow::Result<String> {
    let signer = system_identity::proof::SigningKey::derive(key, "native-prewarm")?;
    Ok(signer.sign(
        principal,
        "native-prewarm",
        &Claims {
            channel: input.channel.clone(),
            operation_id: input.operation_id.clone(),
            body_sha256: digest(body),
        },
        at,
    )?)
}

fn verify_as(
    body: &[u8],
    token: &str,
    channel: &str,
    action: &str,
    key: &str,
    at: u64,
    principal: &system_identity::Principal,
) -> anyhow::Result<PrewarmRequest> {
    ensure!(body.len() <= MAX_BODY, "Prewarm body exceeds bound");
    let signer = system_identity::proof::SigningKey::derive(key, "native-prewarm")?;
    let claims: Claims = system_identity::proof::verify(
        token,
        &signer.public_key(),
        principal,
        "native-prewarm",
        at,
    )?;
    ensure!(
        claims.channel == channel && claims.body_sha256 == digest(body),
        "Prewarm assertion mismatch"
    );
    let input: PrewarmRequest = serde_json::from_slice(body)?;
    ensure!(
        input.action == action && matches!(action, "prewarm" | "dispatch" | "cancel" | "observe"),
        "Native action mismatch"
    );
    ensure!(
        if action == "observe" {
            input.message.is_none()
                && input.context.is_empty()
                && input
                    .session_id
                    .as_ref()
                    .is_none_or(|id| !id.is_empty() && id.len() <= 256)
        } else if action == "prewarm" {
            input.message.is_none() && input.session_id.is_none() && input.context.is_empty()
        } else {
            (input.message.is_some() || action == "cancel")
                && input
                    .session_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty() && id.len() <= 256)
        },
        "Invalid native action payload"
    );
    ensure!(
        input.channel == channel && input.operation_id == claims.operation_id,
        "Prewarm operation mismatch"
    );
    ensure!(
        matches!(channel, "slack" | "email" | "work"),
        "Unknown native channel"
    );
    ensure!(
        !input.operation_id.is_empty()
            && input.operation_id.len() <= 256
            && !input.operation_id.chars().any(char::is_control),
        "Invalid operation identity"
    );
    ensure!(
        if matches!(action, "cancel" | "observe") {
            channel == "work"
                && input.bind_capability.is_empty()
                && input.binding.is_empty()
                && input.message.is_none()
                && input.context.is_empty()
                && input.state.is_empty()
        } else {
            matches!(
                (channel, input.bind_capability.as_str()),
                ("work", "routine.bind" | "invocation.bind") | ("slack" | "email", "channel.bind")
            )
        },
        "Invalid binding capability"
    );
    ensure!(
        verified_conversation(&input.auth)? == input.address,
        "Prewarm address must be the authorized conversation"
    );
    ensure!(
        !input.binding.contains_key("sessionId"),
        "Native session identity cannot be supplied"
    );
    // Work admission requires the host wrapper that reserves every model call.
    // It enforces the approved bounded-call or qualified strict-token policy
    // before either a first turn or an existing-session continuation.
    ensure!(
        channel != "work"
            || matches!(action, "cancel" | "observe")
            || budgeted_work_admission_enabled(),
        "Work model admission requires the runtime budget wrapper"
    );
    Ok(input)
}

fn verified_conversation(auth: &SessionAuthContext) -> anyhow::Result<String> {
    crate::session_proof::authenticated_principal(auth)?;
    let attribute = |key: &str| -> anyhow::Result<&str> {
        match auth.attributes.get(key) {
            Some(adam_protocol::AuthAttributeValue::One(value)) => {
                uuid::Uuid::parse_str(value)?;
                Ok(value)
            }
            _ => anyhow::bail!("Verified Studio scope is missing"),
        }
    };
    attribute("studio_organization_id")?;
    let conversation = attribute("studio_conversation_id")?;
    attribute("studio_actor_id")?;
    Ok(conversation.into())
}

/// Extends a channel while preserving its native adapter, metadata and callbacks.
pub fn attach_route(base: Channel, name: &'static str) -> Channel {
    let actions: &[&'static str] = if name == "work" {
        &["prewarm", "dispatch", "cancel", "observe"]
    } else {
        &["prewarm", "dispatch"]
    };
    let routes = actions.iter().copied().map(|action| post(
        format!("/internal/channels/{name}/{action}"),
        move |request, args| async move {
            let result = handle(request, args, name, action).await;
            Ok(match result {
                Ok(receipt) => ChannelResponse::ok_json(&receipt),
                Err(error) => {
                    tracing::warn!(channel=name, error=%error, "Native prewarm rejected; retry the original operation");
                    ChannelResponse::json(
                        http::StatusCode::SERVICE_UNAVAILABLE,
                        &json!({"error":"Native prewarm was not confirmed; reconcile the original operation"}),
                    )
                }
            })
        },
    ));
    let adapter = adam::channel::adapter::ChannelAdapter {
        kind: format!("system-{name}"),
        behavior: Arc::new(PrewarmState(base.adapter.behavior.clone())),
        ..base.adapter.clone()
    };
    let mut extended = CompiledChannel::new(
        base.routes
            .iter()
            .cloned()
            .chain(routes)
            .chain((name == "work").then(|| {
                post(
                    "/internal/channels/work/session/transport",
                    |request, _| async move {
                        let result = managed_work(request).await;
                        Ok(match result {
                            Ok(value) => ChannelResponse::ok_json(&value),
                            Err(_) => ChannelResponse::json(
                                http::StatusCode::SERVICE_UNAVAILABLE,
                                &json!({"error":"Managed work transport unavailable"}),
                            ),
                        })
                    },
                )
            }))
            .collect(),
        adapter,
        base.cors.clone(),
        base.receive.clone(),
        base.turn_policy,
    )
    .with_metadata(base.metadata.clone());
    extended.has_state = base.has_state;
    extended.event_names = base.event_names.clone();
    Arc::new(extended)
}

async fn handle(
    request: ChannelRequest,
    args: RouteHandlerArgs,
    name: &str,
    action: &str,
) -> anyhow::Result<Value> {
    ensure!(
        args.extensions
            .get::<RouteChannelName>()
            .is_some_and(|actual| actual.0 == name),
        "Native route channel mismatch"
    );
    ensure!(
        request.headers.get_all(HEADER).iter().count() == 1,
        "One prewarm assertion is required"
    );
    let (_, principal) = crate::session_proof::sender()?;
    let input = verify_as(
        &request.body,
        request
            .header(HEADER)
            .context("Prewarm assertion missing")?,
        name,
        action,
        &secret()?,
        now()?,
        &principal,
    )?;
    if action == "observe" {
        return tokio::time::timeout(
            std::time::Duration::from_secs(20),
            observe_existing(&args, &input),
        )
        .await?;
    }
    if action == "cancel" {
        return tokio::time::timeout(
            std::time::Duration::from_secs(20),
            cancellation::cancel_existing(&args, &input),
        )
        .await?;
    }
    let session = if action == "prewarm" {
        resolve_empty_session(&args, &input).await?
    } else {
        let session = (args.resolve_session)(&input.address)
            .await
            .map_err(anyhow::Error::from_boxed)?
            .context("Native conversation no longer has a session")?;
        ensure!(
            Some(session.id.as_str()) == input.session_id.as_deref(),
            "Native conversation owner changed"
        );
        session
    };
    let binding: JsonObject = input
        .binding
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .chain([("sessionId".into(), Value::String(session.id.clone()))])
        .chain(
            (action == "prewarm"
                && matches!(
                    input.bind_capability.as_str(),
                    "invocation.bind" | "routine.bind"
                ))
            .then(|| ("dispatchStage".into(), json!("prewarmed"))),
        )
        .collect();
    work_callback(
        &input.auth,
        &session.id,
        &input.bind_capability,
        Value::Object(binding.clone()),
    )
    .await?;
    if action == "dispatch" {
        if name == "slack" {
            return super::ingress::dispatch(
                &session,
                &input.operation_id,
                input.auth,
                input.message.context("Dispatch input is required")?,
                input.context,
                Value::Object(binding),
            )
            .await;
        }
        if matches!(
            input.bind_capability.as_str(),
            "invocation.bind" | "routine.bind"
        ) {
            let fence = binding
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .chain([("operationId".into(), json!(input.operation_id))])
                .collect();
            work_callback(
                &input.auth,
                &session.id,
                "invocation.dispatching",
                Value::Object(fence),
            )
            .await?;
        }
        let result = session
            .send(
                input.message.context("Dispatch input is required")?,
                SessionSendOptions {
                    delivery: SessionDeliveryOptions {
                        delivery_id: Some(input.operation_id),
                        auth: Some(input.auth),
                        context: (!input.context.is_empty()).then_some(input.context),
                        ..Default::default()
                    },
                    turn_policy: Some(adam_protocol::TurnPolicy::Queue),
                    ..Default::default()
                },
            )
            .await
            .map_err(anyhow::Error::from_boxed)?;
        ensure!(
            matches!(
                result,
                adam_protocol::SessionSendCommandResult::Accepted { .. }
            ),
            "Native dispatch was not accepted"
        );
        return Ok(json!({"sessionId":session.id}));
    }
    // Fixed-ID dispatch cannot accidentally create a replacement if the address retires.
    let result = session
        .runtime()
        .send_to_session(
            &session.id,
            SendCommand {
                delivery_id: Some(format!(
                    "prewarm-state:{}",
                    digest(format!("{}:{}", name, input.operation_id).as_bytes())
                )),
                auth: Some(Some(input.auth)),
                payload: DeliverPayload {
                    state: Some(input.state),
                    extra: json!({"systemPrewarmState":true})
                        .as_object()
                        .unwrap()
                        .clone(),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .map_err(anyhow::Error::from_boxed)?;
    ensure!(
        matches!(
            result,
            adam_protocol::SessionSendCommandResult::Accepted { .. }
        ),
        "Native state initialization was not accepted"
    );
    Ok(json!({"sessionId":session.id}))
}

async fn resolve_empty_session(
    args: &RouteHandlerArgs,
    input: &PrewarmRequest,
) -> anyhow::Result<Session> {
    if let Some(session) = (args.resolve_session)(&input.address)
        .await
        .map_err(anyhow::Error::from_boxed)?
    {
        return Ok(session);
    }
    let creator = args
        .extensions
        .get::<RouteSessionCreator>()
        .context("Native session creator unavailable")?;
    let _accepted = creator
        .create(RouteSessionInput {
            auth: Some(input.auth.clone()),
            audience_auth: Some(Some(input.auth.clone())),
            continuation_token: Some(input.address.clone()),
            conversation_id: Some(input.address.clone()),
            input: adam::channel::RunInputMessage::default(),
            capabilities: Some(adam_protocol::SessionCapabilities {
                request_input: Some(true),
            }),
            ..Default::default()
        })
        .await
        .map_err(anyhow::Error::from_boxed)?;
    // The winner of a concurrent native continuation claim is authoritative.
    for _ in 0..50 {
        if let Some(session) = (args.resolve_session)(&input.address)
            .await
            .map_err(anyhow::Error::from_boxed)?
        {
            return Ok(session);
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    anyhow::bail!("Native continuation claim is not confirmed")
}

/// Makes a private loopback request; callers send input only after this returns.
pub async fn ensure_session(
    channel: &str,
    address: &str,
    operation_id: &str,
    auth: &SessionAuthContext,
    state: JsonObject,
    bind_capability: &str,
    binding: Value,
) -> anyhow::Result<String> {
    let input = PrewarmRequest {
        action: "prewarm".into(),
        channel: channel.into(),
        address: address.into(),
        operation_id: operation_id.into(),
        auth: auth.clone(),
        state,
        bind_capability: bind_capability.into(),
        binding: binding
            .as_object()
            .context("Binding must be an object")?
            .clone(),
        session_id: None,
        message: None,
        context: Vec::new(),
    };
    receipt_session(&request_native(input).await?)
}

/// Rechecks the binding and sends to the exact existing session with a stable delivery ID.
#[allow(clippy::too_many_arguments)] // Explicit authority and delivery inputs at the private transport boundary.
pub async fn dispatch_session(
    channel: &str,
    address: &str,
    session_id: &str,
    operation_id: &str,
    auth: &SessionAuthContext,
    message: UserContent,
    context: Vec<String>,
    bind_capability: &str,
    binding: Value,
) -> anyhow::Result<()> {
    let returned = request_native(PrewarmRequest {
        action: "dispatch".into(),
        channel: channel.into(),
        address: address.into(),
        operation_id: operation_id.into(),
        auth: auth.clone(),
        state: JsonObject::new(),
        bind_capability: bind_capability.into(),
        binding: binding
            .as_object()
            .context("Binding must be an object")?
            .clone(),
        session_id: Some(session_id.into()),
        message: Some(message),
        context,
    })
    .await?;
    ensure!(
        receipt_session(&returned)? == session_id,
        "Native dispatch session mismatch"
    );
    Ok(())
}

/// Cancels only the exact managed work session; expired authority never creates replacement work.
pub async fn cancel_session(
    address: &str,
    session_id: &str,
    operation_id: &str,
    auth: &SessionAuthContext,
) -> anyhow::Result<()> {
    let returned = request_native(PrewarmRequest {
        action: "cancel".into(),
        channel: "work".into(),
        address: address.into(),
        operation_id: operation_id.into(),
        auth: auth.clone(),
        state: JsonObject::new(),
        bind_capability: String::new(),
        binding: JsonObject::new(),
        session_id: Some(session_id.into()),
        message: None,
        context: Vec::new(),
    })
    .await?;
    ensure!(
        receipt_session(&returned)? == session_id,
        "Native cancellation session mismatch"
    );
    Ok(())
}

/// Reads the original native address and its recorded events without admitting any input.
pub async fn observe_session(
    address: &str,
    session_id: Option<&str>,
    operation_id: &str,
    auth: &SessionAuthContext,
) -> anyhow::Result<Value> {
    request_native(PrewarmRequest {
        action: "observe".into(),
        channel: "work".into(),
        address: address.into(),
        operation_id: operation_id.into(),
        auth: auth.clone(),
        state: JsonObject::new(),
        bind_capability: String::new(),
        binding: JsonObject::new(),
        session_id: session_id.map(str::to_owned),
        message: None,
        context: Vec::new(),
    })
    .await
}

async fn request_native(input: PrewarmRequest) -> anyhow::Result<Value> {
    if input.channel == "work"
        && !crate::minion::active()
        && std::env::var("SYSTEM_AGENT_WORKSPACE_WORK").as_deref() == Ok("1")
    {
        return crate::client::StudioClient::broker_execute(
            "invocation.transport",
            serde_json::to_value(input)?,
        )
        .await;
    }
    let body = serde_json::to_vec(&input)?;
    ensure!(body.len() <= MAX_BODY, "Prewarm body exceeds bound");
    let key = secret()?;
    let at = now()?;
    let (_, principal) = crate::session_proof::sender()?;
    let token = sign_as(&body, &input, &key, at, &principal)?;
    verify_as(
        &body,
        &token,
        &input.channel,
        &input.action,
        &key,
        at,
        &principal,
    )?;
    let endpoint = format!(
        "{}/internal/channels/{}/{}",
        loopback_origin()?,
        input.channel,
        input.action
    );
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(40))
        .build()?
        .post(endpoint)
        .header(HEADER, token)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await?;
    ensure!(
        response.status().is_success(),
        "Native prewarm was not confirmed; retry the original operation"
    );
    let bytes = response.bytes().await?;
    ensure!(bytes.len() <= 16 * 1024, "Native receipt exceeded bound");
    let result: Value = serde_json::from_slice(&bytes)?;
    Ok(result)
}

fn receipt_session(result: &Value) -> anyhow::Result<String> {
    Ok(result["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
        .context("Invalid native prewarm receipt")?
        .into())
}

/// A state-only initialization command must never become a model turn.
struct PrewarmState(Arc<dyn AdapterBehavior>);
impl AdapterBehavior for PrewarmState {
    fn has_deliver(&self) -> bool {
        true
    }
    fn deliver<'a>(
        &'a self,
        payload: &'a DeliverPayload,
        ctx: &'a AdapterContext,
    ) -> BoxFuture<'a, Result<Option<StepInput>, BoxError>> {
        Box::pin(async move {
            if payload.extra.get("systemPrewarmState") == Some(&Value::Bool(true)) {
                if payload.message.is_some()
                    || payload.context.is_some()
                    || payload.input_responses.is_some()
                {
                    return Err("Prewarm state cannot contain turn input".into());
                }
                if let Some(state) = &payload.state {
                    ctx.merge_state(state);
                }
                return Ok(None);
            }
            self.0.deliver(payload, ctx).await
        })
    }
    fn event_types(&self) -> Vec<&'static str> {
        self.0.event_types()
    }
    fn on_event<'a>(
        &'a self,
        event: &'a StreamEventBody,
        ctx: &'a AdapterContext,
    ) -> BoxFuture<'a, Result<(), BoxError>> {
        self.0.on_event(event, ctx)
    }
    fn has_adapter_context_factory(&self) -> bool {
        self.0.has_adapter_context_factory()
    }
    fn fetch_file(&self) -> Option<FetchFileFn> {
        self.0.fetch_file()
    }
    fn instrumentation(&self) -> AdapterInstrumentation {
        self.0.instrumentation()
    }
}

#[cfg(test)]
#[path = "prewarm_tests.rs"]
mod tests;

#[cfg(test)]
fn sign(body: &[u8], input: &PrewarmRequest, key: &str, at: u64) -> anyhow::Result<String> {
    sign_as(
        body,
        input,
        key,
        at,
        &system_identity::Principal::new("https://identity.example", "runtime")?,
    )
}
#[cfg(test)]
fn verify(
    body: &[u8],
    token: &str,
    channel: &str,
    action: &str,
    key: &str,
    at: u64,
) -> anyhow::Result<PrewarmRequest> {
    verify_as(
        body,
        token,
        channel,
        action,
        key,
        at,
        &system_identity::Principal::new("https://identity.example", "runtime")?,
    )
}

async fn managed_work(request: ChannelRequest) -> anyhow::Result<Value> {
    ensure!(
        crate::minion::active(),
        "Managed work requires a bound workspace"
    );
    let auth = crate::conversation_auth::authenticate_work(&request)
        .map_err(|_| anyhow::anyhow!("Managed work authentication failed"))?;
    ensure!(
        request.body.len() <= MAX_BODY,
        "Managed work exceeds bounds"
    );
    let mut input: PrewarmRequest = serde_json::from_slice(&request.body)?;
    let attribute = |key: &str| match auth.attributes.get(key) {
        Some(adam_protocol::AuthAttributeValue::One(v)) => Some(v.as_str()),
        _ => None,
    };
    let invocation = if input.action == "cancel" {
        input.operation_id.strip_prefix("cancel:")
    } else {
        Some(input.operation_id.as_str())
    };
    ensure!(
        input.channel == "work"
            && Some(input.address.as_str()) == attribute("studio_conversation_id")
            && invocation.is_some()
            && invocation == attribute("studio_invocation_id"),
        "Managed work identity changed"
    );
    input.auth = auth;
    request_native(input).await
}

async fn work_callback(
    auth: &SessionAuthContext,
    session: &str,
    operation: &str,
    arguments: Value,
) -> anyhow::Result<Value> {
    if crate::minion::active() {
        crate::client::StudioClient::from_session(auth, session)?
            .execute(
                "runtime.work",
                json!({"operation":operation,"arguments":arguments}),
            )
            .await
    } else {
        crate::client::StudioClient::broker_execute(operation, arguments).await
    }
}
