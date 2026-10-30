use crate::client::FoundryClient;
use adam_protocol::SessionAuthContext;
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inbound {
    pub connection_id: String,
    pub provider: String,
    pub provider_workspace: String,
    pub external_member_id: String,
    pub thread_key: String,
    pub provider_message_id: String,
    pub body_digest: String,
    pub text: String,
    pub authentication_evidence: Value,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Admission {
    pub accepted: bool,
    #[serde(default)]
    pub rejection: Option<String>,
    pub auth: Option<SessionAuthContext>,
    pub conversation_id: Option<String>,
    pub event_id: Option<String>,
    pub lease_id: Option<String>,
    #[serde(default)]
    pub reconcile_only: bool,
    #[serde(default)]
    pub context: Value,
}

pub fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub async fn admit(input: Inbound) -> anyhow::Result<Admission> {
    ensure!(
        input.text.len() <= 64 * 1024,
        "Inbound message exceeds bound"
    );
    uuid::Uuid::parse_str(&input.connection_id)?;
    for value in [
        &input.provider_workspace,
        &input.external_member_id,
        &input.thread_key,
        &input.provider_message_id,
    ] {
        ensure!(
            !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control),
            "Invalid provider correlation identity"
        );
    }
    admit_stored(serde_json::to_value(input)?).await
}

/// Only the owning broker can resolve this opaque confirmation to a verified envelope.
pub async fn admit_stored(input: Value) -> anyhow::Result<Admission> {
    let admission: Admission =
        serde_json::from_value(FoundryClient::broker_execute("channel.admit", input).await?)?;
    if admission.accepted {
        let auth = admission
            .auth
            .as_ref()
            .context("Foundry admission has no scoped identity")?;
        FoundryClient::from_session(auth, "native-channel-admission")?;
        ensure!(
            admission.conversation_id.is_some()
                && admission.event_id.is_some()
                && admission.lease_id.is_some(),
            "Foundry admission has no durable receipt"
        );
    }
    Ok(admission)
}

pub async fn finish_inbound(admission: &Admission, session_id: &str) -> anyhow::Result<()> {
    FoundryClient::broker_execute("event.complete", json!({"id":admission.event_id,"leaseId":admission.lease_id,"state":"complete","receipt":{"sessionId":session_id,"conversationId":admission.conversation_id}})).await?;
    Ok(())
}

pub struct OutboundLease {
    pub scope: Value,
    pub id: String,
    pub lease_id: String,
    pub reconcile_only: bool,
    pub client_message_id: String,
    pub thread_key: String,
}

/// Immutable envelope and lease commit before touching a provider.
pub async fn reserve(
    client: FoundryClient,
    operation: &str,
    connection: &str,
    thread: &str,
    payload: Value,
) -> anyhow::Result<Option<OutboundLease>> {
    let context = client.context().await?;
    ensure!(
        !context.audience.is_empty(),
        "Outbound audience is unavailable"
    );
    let scope = client.broker_scope();
    let envelope = FoundryClient::broker_execute("event.enqueue", json!({
        "scope":scope,
        "resourceId":context.resource_id.or(context.conversation_id), "producer":"system-agent:human-channel",
        "operationId":operation, "direction":"outbox", "kind":"channel.message", "connectionId":connection,
        "threadKey":thread,"bodyDigest":digest(&payload.to_string()),"payload":payload
    })).await?;
    let id = envelope
        .get("id")
        .and_then(Value::as_str)
        .context("Missing outbound event identity")?
        .to_string();
    if matches!(
        envelope.get("state").and_then(Value::as_str),
        Some("complete" | "suppressed")
    ) {
        return Ok(None);
    }
    let lease = FoundryClient::broker_execute(
        "event.lease",
        json!({"id":id,"leaseSeconds":120,"scope":scope}),
    )
    .await?;
    if lease.get("leaseId").and_then(Value::as_str).is_none() {
        return Ok(None);
    }
    // Quiet/audience policy is server-owned and evaluated when a lease is granted.
    if lease.get("suppressed").and_then(Value::as_bool) == Some(true) {
        FoundryClient::broker_execute("event.complete",json!({"scope":scope,"id":id,"leaseId":lease["leaseId"],"state":"suppressed","receipt":{"reason":"audience-or-quiet-policy"}})).await?;
        return Ok(None);
    }
    Ok(Some(OutboundLease {
        scope,
        thread_key: thread.into(),
        client_message_id: envelope
            .get("clientMessageId")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string(),
        id,
        lease_id: lease["leaseId"].as_str().context("Invalid lease")?.into(),
        reconcile_only: lease
            .get("reconcileOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }))
}

impl OutboundLease {
    pub async fn complete(&self, state: &str, receipt: Value) -> anyhow::Result<()> {
        FoundryClient::broker_execute(
                "event.complete",
                json!({"scope":self.scope,"id":self.id,"leaseId":self.lease_id,"state":state,"receipt":receipt}),
            )
            .await?;
        Ok(())
    }
}

pub async fn native_receive(
    channel: &str,
    input: adam::channel::compiled_channel::ReceiveInput,
    ctx: adam::channel::channel_operations::ChannelReceiveContext,
    bind_capability: &str,
) -> Result<adam::channel::session::Session, adam::channel::BoxError> {
    let auth = input.auth.context("Verified conversation scope required")?;
    let address = input
        .target
        .get("conversationId")
        .and_then(Value::as_str)
        .context("Conversation identity required")?;
    let operation = input
        .target
        .get("operationId")
        .and_then(Value::as_str)
        .context("Stable dispatch identity required")?;
    let binding = input
        .target
        .get("binding")
        .cloned()
        .context("Durable dispatch binding required")?;
    let client = FoundryClient::from_session(&auth, "native-receive-admission")?;
    let scope = client.broker_scope();
    let mut preflight = binding.clone();
    let object = preflight
        .as_object_mut()
        .context("Invalid dispatch binding")?;
    if bind_capability == "routine.bind" {
        object.insert("provider".into(), json!("routine"));
    }
    if bind_capability == "invocation.bind" {
        object.insert("provider".into(), json!("invocation"));
    }
    object.insert("conversationId".into(), json!(address));
    object.insert("actorId".into(), scope["actorId"].clone());
    FoundryClient::broker_execute("channel.context", preflight).await?;
    let state = input
        .target
        .as_object()
        .context("Native channel target required")?
        .clone();
    let id = super::prewarm::ensure_session(
        channel,
        address,
        operation,
        &auth,
        state,
        bind_capability,
        binding.clone(),
    )
    .await?;
    let context = input
        .target
        .get("context")
        .map(|value| vec![value.to_string()])
        .unwrap_or_default();
    super::prewarm::dispatch_session(
        channel,
        address,
        &id,
        operation,
        &auth,
        input.message,
        context,
        bind_capability,
        binding,
    )
    .await?;
    let session = ctx
        .resolve_session(address)
        .await?
        .context("Bound native session unavailable; reconcile original dispatch")?;
    if session.id != id {
        return Err("Native conversation owner changed; reconcile original dispatch".into());
    }
    Ok(session)
}
