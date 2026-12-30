//! Enforced native call policy. Studio owns durable reservations; this process never refunds unknown calls.
// Match Adam’s public model boundary without changing its structured provider error.
#![allow(clippy::result_large_err)]
use crate::client::StudioClient;
use crate::safety_identifier;
use adam::model::{
    LanguageModel, ModelError, ModelRequest, ModelResult, ModelStream, ModelStreamPart, SharedModel,
};
use adam::{
    BoxFuture,
    context::{ContextReaderExt, keys::SESSION_KEY},
};
use adam_protocol::{
    AssistantContentPart, AssistantMessageContent, FileData, ModelMessage, TaggedFileData,
    ToolContentPart, ToolResultContentPart, ToolResultOutput, UserContentPart, UserMessageContent,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Maximum `create_prototype` calls allowed in one Chief turn.
pub(crate) const MAX_PROTOTYPES_PER_TURN: u32 = 3;
const PROTOTYPE_SESSIONS: usize = 4096;
static PROTOTYPE_TURNS: LazyLock<Mutex<HashMap<String, (String, u32)>>> =
    LazyLock::new(Default::default);

/// Enforce the per-turn `create_prototype` cap before invoking Studio.
pub(crate) fn admit_prototype_call(session: &str, turn: &str) -> anyhow::Result<u32> {
    let mut turns = PROTOTYPE_TURNS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if turns.len() >= PROTOTYPE_SESSIONS && !turns.contains_key(session) {
        turns.clear();
    }
    let entry = turns
        .entry(session.to_owned())
        .or_insert_with(|| (turn.to_owned(), 0));
    if entry.0 != turn {
        *entry = (turn.to_owned(), 0);
    }
    if entry.1 >= MAX_PROTOTYPES_PER_TURN {
        anyhow::bail!(
            "create_prototype limit reached: at most {MAX_PROTOTYPES_PER_TURN} prototypes may be created in one turn. Summarize what you created or ask the member before creating more."
        );
    }
    entry.1 += 1;
    Ok(entry.1)
}

pub fn install() {
    adam::model::install_model_wrapper(Some(Arc::new(wrap)));
}

pub(crate) fn wrap(inner: SharedModel) -> SharedModel {
    Arc::new(BudgetedModel { inner })
}
/// Observe ordinary model calls without enabling budget admission. Like `install`, it names
/// earlier-turn files instead of resending them.
pub fn install_timing() {
    adam::model::install_model_wrapper(Some(Arc::new(timing::wrap)));
}
mod prompt_layout;
mod reply_limit;
mod stuck;
mod timing;

/// A user's files reach the model with the turn that sent them. In later turns they are
/// named, not resent: adam keeps every turn's file parts in history and re-inlines them on
/// each call, so one screenshot would otherwise be counted against the conversation's
/// input-byte window again and again until the window ran out. As in Studio v1, the model
/// still knows which files were shared earlier.
pub(crate) fn earlier_files_as_names(request: &mut ModelRequest) {
    let person = |message: &ModelMessage| matches!(message, ModelMessage::User { kind, .. } if kind.is_none_or(|kind| !kind.is_framework()));
    let Some(current) = request.messages.iter().rposition(person) else {
        return;
    };
    // Composer previews arrive as file parts. Claude's adapter treats files as
    // documents, so mark inline raster previews as images before dispatch.
    if let ModelMessage::User {
        content: UserMessageContent::Parts(parts),
        provider_options,
        ..
    } = &mut request.messages[current]
    {
        for part in parts.iter_mut() {
            if let UserContentPart::File {
                data,
                media_type,
                provider_options,
                ..
            } = part
                && matches!(
                    media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                )
            {
                *part = UserContentPart::Image {
                    image: data.clone(),
                    media_type: Some(media_type.clone()),
                    provider_options: provider_options.clone(),
                };
            }
        }
        // Adam attaches a message cache marker to the last block. The broker
        // admits only a type and a validated base64 source on an image.
        if matches!(parts.last(), Some(UserContentPart::Image { .. }))
            && let Some(options) = provider_options.as_mut()
            && let Some(Value::Object(anthropic)) = options.get_mut("anthropic")
        {
            anthropic.remove("cacheControl");
        }
    }
    for message in &mut request.messages[..current] {
        let ModelMessage::User {
            content: UserMessageContent::Parts(parts),
            ..
        } = message
        else {
            continue;
        };
        for part in parts.iter_mut() {
            let name = match part {
                UserContentPart::File {
                    filename,
                    media_type,
                    ..
                } => filename.clone().unwrap_or_else(|| media_type.clone()),
                UserContentPart::Image { media_type, .. } => {
                    media_type.clone().unwrap_or_else(|| "image".into())
                }
                UserContentPart::Text { .. } => continue,
            };
            *part = UserContentPart::Text {
                text: format!("[file shared in an earlier message: {name}]"),
                provider_options: None,
            };
        }
    }
}

pub(crate) fn signals_discovery(auth: &adam_protocol::SessionAuthContext) -> bool {
    matches!(auth.attributes.get("studio_dream_run"),
        Some(adam_protocol::AuthAttributeValue::One(run)) if run == "signals")
}

#[derive(Clone, Copy, Default)]
enum ToolPolicy {
    #[default]
    Ordinary,
    Signals,
    Knowledge,
}

/// How a call's stream is passed on, decided from its request.
#[derive(Clone, Copy)]
struct Confined {
    tools: ToolPolicy,
    answers_a_person: bool,
}

// Static filesystem and skill tools bypass the dynamic Studio catalog. Limit both
// what the model sees and what Adam receives back from the provider.
fn confine_model(request: &mut ModelRequest, provider: &str) -> Confined {
    let policy = adam::context::load_context()
        .ok()
        .and_then(|context| {
            let guard = context.lock();
            let session = guard.get(&SESSION_KEY)?;
            let auth = session
                .auth
                .current
                .as_ref()
                .or(session.auth.initiator.as_ref())?;
            Some(match auth.attributes.get("studio_dream_run") {
                Some(adam_protocol::AuthAttributeValue::One(kind)) if kind == "knowledge" => {
                    ToolPolicy::Knowledge
                }
                _ if signals_discovery(auth) => ToolPolicy::Signals,
                _ => ToolPolicy::Ordinary,
            })
        })
        .unwrap_or_default();
    match policy {
        ToolPolicy::Knowledge => request.tools.retain(|tool| {
            matches!(tool,
            adam::model::ToolSpec::Function { name, .. } if crate::knowledge_dream::allowed(name))
        }),
        ToolPolicy::Signals => bound_signals_request(request, provider),
        ToolPolicy::Ordinary => {}
    }
    Confined {
        tools: policy,
        answers_a_person: reply_limit::answers_a_person(request),
    }
}

/// Reasoning counts as output, so the analysis reasons at most at Low and its answer still
/// fits the 1,800 tokens it may write. Anthropic's budget-based models think for 4,096
/// tokens at Low and refuse a thinking budget at or above the output limit, so there the
/// analysis reasons at most at Minimal, a 1,024-token budget.
fn bound_signals_request(request: &mut ModelRequest, provider: &str) {
    request.tools.clear();
    request.tool_choice = None;
    request.max_output_tokens = Some(request.max_output_tokens.unwrap_or(1_800).min(1_800));
    let anthropic = provider == "anthropic.messages";
    match request.reasoning {
        Some(adam::Reasoning::None | adam::Reasoning::Minimal) => {}
        Some(adam::Reasoning::Low) if !anthropic => {}
        _ if anthropic => request.reasoning = Some(adam::Reasoning::Minimal),
        _ => request.reasoning = Some(adam::Reasoning::Low),
    }
}

fn confined_stream(stream: ModelStream, confined: Confined) -> ModelStream {
    reply_limit::finish(
        allowed_stream(stream, confined.tools),
        confined.answers_a_person,
    )
}

fn allowed_stream(stream: ModelStream, policy: ToolPolicy) -> ModelStream {
    if matches!(policy, ToolPolicy::Knowledge) {
        return stream
            .map(|part| match &part {
                Ok(
                    ModelStreamPart::ToolInputStart { tool_name, .. }
                    | ModelStreamPart::ToolCall { tool_name, .. },
                ) if !crate::knowledge_dream::allowed(tool_name) => {
                    Err(error("This action is unavailable during knowledge review."))
                }
                _ => part,
            })
            .boxed();
    }
    if matches!(policy, ToolPolicy::Ordinary) {
        return stream;
    }
    stream
        .filter_map(|part| async move {
            match &part {
                Ok(
                    ModelStreamPart::ToolInputStart { .. }
                    | ModelStreamPart::ToolInputDelta { .. }
                    | ModelStreamPart::ToolInputEnd { .. }
                    | ModelStreamPart::ToolCall { .. }
                    | ModelStreamPart::ToolResult { .. },
                ) => None,
                _ => Some(part),
            }
        })
        .boxed()
}

struct BudgetedModel {
    inner: SharedModel,
}
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Policy {
    kind: String,
    budget_id: Option<String>,
    connection_id: Option<String>,
    connection_revision: Option<u64>,
    #[serde(default)]
    max_input_bytes: u64,
    #[serde(default)]
    max_output_bytes: u64,
    #[serde(default)]
    max_tokens: u64,
    #[serde(default)]
    deadline_unix_ms: u64,
}
/// A model call that did not start: Studio did not admit it, or the agent could not send
/// it. Adam labels `ModelError::Config` as a missing provider key, so generic admission,
/// accounting and hosted broker failures use this instead; recognized Studio admission
/// refusals use `AdmissionRefused` and carry their person-facing reason separately.
///
/// The error states its effect, `none`: nothing reached the provider. It is not retryable
/// here, because the agent already waited where waiting helps (`wait_out_unavailability`),
/// and a second layer that also waits multiplies the delay. So Adam's harness neither
/// retries nor reissues it: a conversation parks the turn for the person, and a task run
/// fails with the failure as its output.
pub(crate) fn error(value: impl std::fmt::Display) -> ModelError {
    ModelError::call_failed(
        value.to_string(),
        adam_protocol::FailureEffect::None,
        false,
        None,
    )
}
/// The codes the sandbox's network supervisor answers with when it will not put the model
/// credential on a call (OpenShell's `reject_credential_resolution`).
const SANDBOX_CREDENTIAL_REFUSALS: &[&str] = &[
    "credential_unavailable",
    "credential_endpoint_mismatch",
    "credential_placement_mismatch",
];

/// The sandbox refused to put the model credential on the call: nothing reached the
/// provider, and the same call fails the same way until the connection changes. Its answer
/// is a 500 (a 403 for a mismatch), which Adam's harness reissues, and each reissue
/// reserved another call, so the person waited and read something else than what failed. The
/// call stops here instead, with the refusal's code as its message, which Studio shows as
/// model access being unavailable (`ModelRefusal::MODEL_ACCESS_UNAVAILABLE`).
fn sandbox_credential_refusal(error: ModelError) -> ModelError {
    let refused = matches!(
        &error,
        ModelError::ApiCall { status: 403 | 500, data: Some(data), .. }
            if data["error"].as_str().is_some_and(|code| SANDBOX_CREDENTIAL_REFUSALS.contains(&code))
    );
    if !refused {
        return error;
    }
    tracing::warn!(%error, "sandbox refused the model credential; the call stops");
    self::error("credential_unavailable")
}
/// The agent's own sentence for a model call Studio did not admit, when Studio's answer is
/// not a refusal for the person.
pub(crate) const RESERVATION_FAILED: &str = "Hamster could not start the model call. Start the work again. If it fails again, ask the people who run this Hamster installation.";

/// Studio's answer to an admission call, as the person reads it, on the brokered and the
/// native path alike: a refusal for the person ([`admission_refusal`]), else
/// [`RESERVATION_FAILED`]. Studio's text stays in this log; no event carries it.
pub(crate) fn studio_error(value: anyhow::Error) -> ModelError {
    tracing::warn!(error = %format!("{value:#}"), "hosted model admission failed");
    admission_refusal(&value).unwrap_or_else(|| error(RESERVATION_FAILED))
}

/// Studio's refusal for the person: a coded one as [`ModelError::AdmissionRefused`] with its
/// code, or, from a Studio before `studio-agent-api` level 3, an uncoded one whose text is
/// exactly an earlier Studio sentence (`client::EARLIER_STUDIO_SENTENCES`), passed on as
/// written as it was before. Anything else is not a refusal for the person.
pub(crate) fn admission_refusal(value: &anyhow::Error) -> Option<ModelError> {
    let refused = value.downcast_ref::<crate::client::CapabilityError>()?;
    if let Some(reason) = refused.admission_reason() {
        return Some(ModelError::AdmissionRefused {
            reason: reason.to_owned(),
            message: refused.message.clone(),
            retryable: false,
        });
    }
    refused.earlier_studio_sentence().map(error)
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn vertex_policy(policy: &Policy) -> ModelResult<()> {
    let id = |value: &Option<String>| {
        value
            .as_deref()
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .is_some_and(|value| !value.is_nil())
    };
    if policy.kind != "bounded_calls"
        || !(id(&policy.budget_id)
            && id(&policy.connection_id)
            && policy
                .connection_revision
                .is_some_and(|revision| revision > 0))
        || !(1..=67_108_864).contains(&policy.max_input_bytes)
        || !(1..=16_777_216).contains(&policy.max_output_bytes)
        || !(1..=65_536).contains(&policy.max_tokens)
    {
        return Err(error(
            "Vertex requires a finite current native model reservation",
        ));
    }
    Ok(())
}

/// Whether a call still runs under the policy it started with. Studio counts calls in hourly
/// windows (`budget_id`, `deadline_unix_ms`): the next window is the same policy, so a call
/// goes on when the hour ends.
fn same_policy_identity(current: &Policy, original: &Policy) -> bool {
    if original.budget_id.is_none() {
        return current.kind == original.kind
            && current.deadline_unix_ms == original.deadline_unix_ms;
    }
    current.kind == original.kind
        && current.budget_id.is_some()
        && current.connection_id == original.connection_id
        && current.connection_revision == original.connection_revision
        && current.max_input_bytes == original.max_input_bytes
        && current.max_output_bytes == original.max_output_bytes
        && current.max_tokens == original.max_tokens
}
/// The longest one model call may run.
const MAX_CALL: Duration = Duration::from_secs(30 * 60);
/// When a call that starts now must end. A policy without a window names its own end.
fn call_deadline(policy: &Policy) -> u64 {
    if policy.budget_id.is_none() {
        return policy.deadline_unix_ms;
    }
    now_ms().saturating_add(u64::try_from(MAX_CALL.as_millis()).unwrap_or(u64::MAX))
}
pub(crate) fn scope() -> ModelResult<(StudioClient, adam_protocol::SessionAuthContext)> {
    let ctx = adam::context::load_context().map_err(error)?;
    let guard = ctx.lock();
    let session = guard.require(&SESSION_KEY).map_err(error)?;
    let bundle = guard.require(&adam::runtime::BUNDLE_KEY).map_err(error)?;
    if !matches!(bundle.node_id.as_deref(), None | Some("__root__")) {
        return Err(error("Unknown native budget execution node"));
    }
    let info = adam::SessionInfo {
        id: session.session_id.clone(),
        auth: session.auth.clone(),
        parent: session.parent.clone(),
        turn: session.turn.clone(),
    };
    let auth = info
        .auth
        .current
        .as_ref()
        .or(info.auth.initiator.as_ref())
        .ok_or_else(|| error("Missing native model authority"))?
        .clone();
    let client = StudioClient::from_callback_session(&info).map_err(error)?;
    Ok((client, auth))
}
/// Bound sandboxes use their signed callback; host runtimes retain broker authority.
pub(crate) async fn execute(capability: &str, args: Value) -> anyhow::Result<Value> {
    anyhow::ensure!(
        matches!(
            capability,
            "budget.policy" | "budget.reserve" | "budget.settle"
        ),
        "unsupported budget operation"
    );
    let client = if crate::minion::active() {
        Some(
            scope()
                .map_err(|_| anyhow::anyhow!("Missing model scope"))?
                .0,
        )
    } else {
        None
    };
    execute_bound(client.as_ref(), capability, args).await
}
/// The reservation call `execute` makes, on the route a test names.
#[cfg(test)]
pub(crate) async fn execute_on(
    client: Option<&StudioClient>,
    capability: &str,
    args: Value,
) -> anyhow::Result<Value> {
    execute_bound(client, capability, args).await
}
async fn execute_bound(
    client: Option<&StudioClient>,
    capability: &str,
    args: Value,
) -> anyhow::Result<Value> {
    if let Some(client) = client {
        anyhow::ensure!(
            args["scope"] == client.broker_scope(),
            "Model scope changed"
        );
        client.execute(capability, args).await
    } else {
        StudioClient::broker_execute(capability, args).await
    }
}

async fn budget_rpc(client: &StudioClient, capability: &str, args: Value) -> anyhow::Result<Value> {
    execute_bound(crate::minion::active().then_some(client), capability, args).await
}

async fn policy(
    client: &StudioClient,
    scope: &Value,
    provider: &str,
    model: &str,
) -> ModelResult<Policy> {
    serde_json::from_value(
        budget_rpc(
            client,
            "budget.policy",
            json!({"scope":scope,"provider":provider,"modelId":model}),
        )
        .await
        .map_err(studio_error)?,
    )
    .map_err(error)
}
/// A tool result is measured when every part's bytes are in the request: text, or an
/// inline file or image (base64), as a user's own image is. A file by URL or provider
/// reference, or one carrying provider options, is not.
fn output_is_inline(output: &ToolResultOutput) -> bool {
    let ToolResultOutput::Content { value } = output else {
        return true;
    };
    value.iter().all(|part| match part {
        ToolResultContentPart::Text { .. } => true,
        ToolResultContentPart::Media {
            data,
            provider_options: None,
            ..
        }
        | ToolResultContentPart::FileData {
            data,
            provider_options: None,
            ..
        } => !data.contains("://") && !adam_protocol::attachments::has_internal_ref_scheme(data),
        ToolResultContentPart::File {
            data,
            provider_options: None,
            ..
        } => inline(data),
        _ => false,
    })
}
/// A user's file or image counts toward the byte bound only when its bytes are in the
/// request (inline bytes, base64 or a `data:` URL). A URL or internal reference would let
/// the provider read state the bound never measured.
fn inline(data: &FileData) -> bool {
    match data {
        FileData::Bytes(_) => true,
        FileData::Text(text) => {
            !text.contains("://") && !adam_protocol::attachments::has_internal_ref_scheme(text)
        }
        FileData::Tagged(TaggedFileData::Data { data }) => inline(data),
        FileData::Url(_) | FileData::Tagged(_) => false,
    }
}
/// The byte bound is explicitly bytes, not a fabricated token estimate.
pub(crate) fn request_bytes(
    request: &ModelRequest,
    auth: Option<&adam_protocol::SessionAuthContext>,
) -> ModelResult<Vec<u8>> {
    for message in &request.messages {
        let valid = match message {
            ModelMessage::User {
                content: UserMessageContent::Parts(parts),
                ..
            } => parts.iter().all(|p| match p {
                UserContentPart::Text { .. } => true,
                UserContentPart::Image { image: data, .. } | UserContentPart::File { data, .. } => {
                    inline(data)
                }
            }),
            ModelMessage::Assistant {
                content: AssistantMessageContent::Parts(parts),
                ..
            } => parts.iter().all(|p| match p {
                AssistantContentPart::File { .. } => false,
                // The Anthropic client retains this response diagnostic in
                // history but never projects it into a provider request.
                AssistantContentPart::Custom { kind, .. } => kind == "anthropic.message_start",
                AssistantContentPart::ToolResult {
                    output,
                    provider_executed,
                    tool_name,
                    ..
                } => {
                    (*provider_executed != Some(true)
                        || matches!(tool_name.as_str(), "web_search" | "search_web"))
                        && output_is_inline(output)
                }
                AssistantContentPart::ToolCall {
                    provider_executed,
                    tool_name,
                    ..
                } => {
                    *provider_executed != Some(true)
                        || matches!(tool_name.as_str(), "web_search" | "search_web")
                }
                AssistantContentPart::Text { .. }
                | AssistantContentPart::Reasoning { .. }
                | AssistantContentPart::ToolApprovalRequest { .. } => true,
            }),
            ModelMessage::Tool { content, .. } => content.iter().all(|p| match p {
                ToolContentPart::ToolResult { output, .. } => output_is_inline(output),
                ToolContentPart::ToolApprovalResponse { .. } => true,
            }),
            _ => true,
        };
        if !valid {
            return Err(error("Bounded model calls require text-only input"));
        }
    }
    if request
        .tools
        .iter()
        .any(|t| matches!(t, adam::model::ToolSpec::Provider { name, id, .. }
            if !matches!(name.as_str(), "web_search" | "search_web") || !matches!(id.as_str(), "openai.web_search" | "anthropic.web_search_20250305" | "openai.openrouter:web_search")))
    {
        return Err(error("Bounded model calls admit only configured native web search among provider tools"));
    }
    if let Some(options) = &request.provider_options {
        for (provider, namespace) in options {
            let object = namespace
                .as_object()
                .ok_or_else(|| error("Invalid provider options"))?;
            if object.keys().any(|key| {
                if key == safety_identifier::HARNESS || key == safety_identifier::OPENAI {
                    // The authenticated SDK harness adds this principal digest, and
                    // `safety_identifier::place` gives it OpenAI's field name. Accept only
                    // that exact value, never an authored identity or an external state input.
                    return provider != "openai"
                        || auth.is_none_or(|auth| {
                            object[key].as_str()
                                != Some(
                                    adam_harness::provider_safety::invocation_owner_key(Some(auth))
                                        .as_str(),
                                )
                        });
                }
                if key == "metadata" {
                    // Adam adds Anthropic's equivalent safety identifier. It must
                    // be the authenticated principal digest, with no extra fields.
                    return provider != "anthropic"
                        || auth.is_none_or(|auth| {
                            object[key] != json!({
                                "userId": adam_harness::provider_safety::invocation_owner_key(Some(auth))
                            })
                        });
                }
                ![
                    "reasoning",
                    "include",
                    "parallel_tool_calls",
                    "temperature",
                    "top_p",
                    "max_output_tokens",
                    "max_completion_tokens",
                    "max_tokens",
                    "thinking",
                    "output_config",
                    "store",
                    "stream",
                ]
                .contains(&key.as_str())
            }) {
                return Err(error(
                    "Bounded model calls reject provider input and external state overrides",
                ));
            }
        }
    }
    encode_request(request)
}

fn encode_request(request: &ModelRequest) -> ModelResult<Vec<u8>> {
    // Keep this exhaustive: adopting another SDK request field must include an
    // explicit accounting decision. Cancellation is control state, not input.
    let ModelRequest {
        system,
        messages,
        tools,
        tool_choice,
        max_output_tokens,
        temperature,
        top_p,
        top_k,
        frequency_penalty,
        presence_penalty,
        stop_sequences,
        seed,
        reasoning,
        provider_options,
        headers,
        response_format,
        abort: _,
    } = request;
    serde_json::to_vec(&json!({
        "system": system, "messages": messages, "tools": tools,
        "toolChoice": tool_choice, "responseFormat": response_format,
        "providerOptions": provider_options, "maxOutputTokens": max_output_tokens,
        "temperature": temperature, "topP": top_p, "topK": top_k,
        "frequencyPenalty": frequency_penalty, "presencePenalty": presence_penalty,
        "stopSequences": stop_sequences, "seed": seed, "reasoning": reasoning,
        "headers": headers,
    }))
    .map_err(error)
}
struct Watch(tokio::task::JoinHandle<()>);
impl Drop for Watch {
    fn drop(&mut self) {
        self.0.abort();
    }
}
fn watch(
    client: StudioClient,
    provider: String,
    model: String,
    scope: Value,
    original: Policy,
    abort: adam::CancelToken,
) -> Watch {
    let deadline = call_deadline(&original);
    Watch(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        loop {
            interval.tick().await;
            let live = if now_ms() >= deadline {
                false
            } else {
                tokio::select! {
                    result=policy(&client, &scope, &provider, &model)=>matches!(result,Ok(p) if same_policy_identity(&p, &original)),
                    _=tokio::time::sleep(Duration::from_millis(deadline.saturating_sub(now_ms())))=>false,
                }
            };
            if !live {
                abort.cancel();
                break;
            }
        }
    }))
}
impl LanguageModel for BudgetedModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }
    fn is_mock(&self) -> bool {
        self.inner.is_mock()
    }
    fn verified_terminal_usage(&self, part: &ModelStreamPart) -> Option<adam::model::ModelUsage> {
        self.inner.verified_terminal_usage(part)
    }
    fn stream(&self, mut request: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
        earlier_files_as_names(&mut request);
        // Before anything validates, hashes or sends the request: the output its model
        // selection asks for is this agent's own option and not a provider's.
        crate::model_broker::apply_selected_output(&mut request);
        let confined = confine_model(&mut request, self.inner.provider());
        let stopped = stuck::check(&mut request);
        Box::pin(async move {
            if let Some(stopped) = stopped {
                return stopped;
            }
            let mut timing = timing::Call::start(
                self.inner.provider(),
                self.inner.model_id(),
                request.abort.clone(),
            );
            let model = crate::model_selection::bind_attached_model(self.inner.clone())?;
            let endpoint = crate::model_selection::on_compatible_endpoint(model.model_id());
            safety_identifier::place(&mut request, model.provider(), endpoint);
            let vertex = model.provider() == "google.vertex.chat";
            if vertex && !request.headers.is_empty() {
                return Err(error("Native Vertex request headers are host-owned"));
            }
            if model.provider() == "codex.responses" && !request.headers.is_empty() {
                return Err(error("Connected Codex request headers are provider-owned"));
            }
            let (client, auth) = scope()?;
            let scope = client.broker_scope();
            prompt_layout::record(&request, &scope, model.provider(), model.model_id());
            if crate::model_broker::enabled() {
                let bytes = request_bytes(&request, Some(&auth))?;
                timing.dispatch("broker_dispatch");
                let result =
                    crate::model_broker::stream(model.clone(), request, scope, bytes).await;
                return timing
                    .open(result)
                    .map(|stream| confined_stream(stream, confined));
            }
            let mut observation = crate::telemetry::inference::Observation::new(
                model.provider(),
                model.model_id(),
                &scope,
            );
            if let Some(hash) = static_prefix_hash(&request) {
                observation.static_prefix_hash(&hash);
            }
            let original = policy(&client, &scope, model.provider(), model.model_id()).await?;
            if vertex {
                vertex_policy(&original)?;
            }
            if original.kind == "unmetered" {
                timing.dispatch("model_dispatch");
                let result = crate::model_answer::kept(model.stream(request).await);
                return Ok(confined_stream(
                    observation.stream(timing.open(result)?),
                    confined,
                ));
            }
            metered_stream(
                client,
                model.clone(),
                request,
                scope,
                auth,
                original,
                timing,
                observation,
            )
            .await
            .map(|stream| confined_stream(stream, confined))
        })
    }
}

// Keep the metering context explicit at this internal stream boundary.
#[allow(clippy::too_many_arguments)]
async fn metered_stream(
    client: StudioClient,
    model: SharedModel,
    mut request: ModelRequest,
    scope: Value,
    auth: adam_protocol::SessionAuthContext,
    original: Policy,
    mut timing: timing::Call,
    mut observation: crate::telemetry::inference::Observation,
) -> ModelResult<ModelStream> {
    if !["bounded_calls", "strict_tokens"].contains(&original.kind.as_str()) {
        return Err(error("Unknown native budget policy"));
    }
    if now_ms() >= call_deadline(&original) {
        return Err(error("Native model budget deadline expired"));
    }
    let bytes = request_bytes(&request, Some(&auth))?;
    if bytes.len() as u64 > original.max_input_bytes {
        return Err(error(format!(
            "Model input requires {} bytes; limit is {}",
            bytes.len(),
            original.max_input_bytes
        )));
    }
    let abort = adam::CancelToken::any(request.abort.clone());
    request.abort = Some(abort.clone());
    let watchdog = watch(
        client.clone(),
        model.provider().into(),
        model.model_id().into(),
        scope.clone(),
        original.clone(),
        abort.clone(),
    );
    let strict = original.kind == "strict_tokens";
    let input = if strict {
        if !model.supports_strict_token_budget() {
            return Err(error(
                "Configured provider does not support strict total-token budgets",
            ));
        }
        Some(
            model
                .count_input_tokens(request.clone())
                .await
                .map_err(crate::model_answer::plain)?,
        )
    } else {
        None
    };
    let call_id = uuid::Uuid::new_v4().to_string();
    let request_hash = format!("{:x}", Sha256::digest(&bytes));
    let receipt=budget_rpc(&client, "budget.reserve",json!({"scope":scope,"callId":call_id,"requestHash":request_hash,"provider":model.provider(),"modelId":model.model_id(),"inputBytes":bytes.len(),"inputTokens":input,"requestedOutputTokens":request.max_output_tokens.unwrap_or(original.max_tokens).min(original.max_tokens)})).await.map_err(studio_error)?;
    let max_bytes = reserved_output_bytes(&receipt, &call_id, &original)?;
    observation.admitted(&call_id);
    if model.provider() == "google.vertex.chat" || original.budget_id.is_some() {
        request.max_output_tokens = Some(
            receipt["outputTokens"]
                .as_u64()
                .filter(|limit| *limit > 0 && *limit <= original.max_tokens)
                .ok_or_else(|| error("Invalid native output token ceiling"))?,
        );
    }
    // Once reserved, no failure path refunds this call or its output allowance.
    timing.dispatch("model_dispatch");
    let inner = if strict {
        model
            .stream_with_output_token_ceiling(
                request,
                receipt["outputTokens"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| error("Invalid reserved output ceiling"))?,
            )
            .await
    } else {
        model.stream(request).await
    };
    let inner = crate::model_answer::kept(inner).map_err(sandbox_credential_refusal);
    let inner = timing.open(inner)?;
    observation.headers();
    observation.outcome("cancelled");
    let state = StreamState {
        client,
        observation,
        accounting_model: model.clone(),
        strict,
        inner,
        watchdog,
        abort,
        scope,
        call_id,
        bytes: 0,
        max_bytes,
        ended: false,
    };
    Ok(
        Box::pin(futures::stream::unfold(state, |mut state| async move {
            if state.ended {
                return None;
            }
            state.observation.polling();
            let part = tokio::select! {part=state.inner.next()=>part,_=state.abort.cancelled()=>Some(Err(ModelError::Aborted))};
            let content = matches!(&part, Some(Ok(ModelStreamPart::TextDelta { delta, .. })) if !delta.is_empty());
            if part.is_some() {
                state.observation.received(content);
            }
            if part.is_none() {
                state.observation.outcome("incomplete");
            }
            let part = part?.map_err(sandbox_credential_refusal);
            if part.is_err() {
                state.observation.outcome("failed");
            }
            if let Ok(ref item) = part {
                state.bytes = state
                    .bytes
                    .saturating_add(serde_json::to_vec(item).map_or(u64::MAX, |v| v.len() as u64));
                if state.bytes > state.max_bytes {
                    state.observation.outcome("failed");
                    state.abort.cancel();
                    state.ended = true;
                    return Some((
                        Err(error("Observed model output exceeded its byte budget")),
                        state,
                    ));
                }
                if let ModelStreamPart::Finish { .. } = item {
                    state.observation.outcome("failed");
                    let usage = state.accounting_model.verified_terminal_usage(item);
                    if state.strict && usage.is_none() {
                        state.ended = true;
                        state.abort.cancel();
                        return Some((
                            Err(error(
                                "Missing verified terminal usage; model reservation remains charged",
                            )),
                            state,
                        ));
                    }
                    // Bytes and provider tokens have separate receipts. A normal bounded
                    // Finish settles observed bytes even when token usage is unknown.
                    let mut receipt = json!({"scope":state.scope,"callId":state.call_id,"outputBytes":state.bytes});
                    if let Some(usage) = usage {
                        state.observation.usage(&usage);
                        let Some(tokens) = token_receipt(&usage) else {
                            state.ended = true;
                            return Some((
                                Err(error(
                                    "Provider token receipt overflow; reservation remains charged",
                                )),
                                state,
                            ));
                        };
                        if let (Value::Object(receipt), Value::Object(tokens)) =
                            (&mut receipt, tokens)
                        {
                            receipt.extend(tokens);
                        }
                    }
                    let result = settle_receipt(&state.client, receipt).await;
                    state.ended = true;
                    match result {
                        Ok(receipt) if receipt["providerBudgetViolation"] == true => {
                            state.abort.cancel();
                            return Some((
                                Err(error("Provider exceeded its reserved model budget")),
                                state,
                            ));
                        }
                        Ok(receipt)
                            if receipt["callId"] == state.call_id
                                && receipt["bytesSettled"] == true
                                && (usage.is_none() || receipt["settled"] == true) =>
                        {
                            state.observation.outcome("completed");
                        }
                        Ok(_) => {
                            return Some((
                                Err(error("Model usage settlement was not confirmed")),
                                state,
                            ));
                        }
                        Err(e) => {
                            return Some((
                                Err(error(format!("Model usage requires reconciliation: {e}"))),
                                state,
                            ));
                        }
                    }
                }
            } else {
                state.ended = true;
            }
            Some((part, state))
        })) as ModelStream,
    )
}

/// Provider token usage for `budget.settle`. `inputTokens` stays the total input charged
/// against the budget (uncached + cache reads + cache writes), so a Studio that predates the
/// split still charges every input token; `cacheReadTokens` and `cacheWriteTokens` say how
/// much of that total the provider served from, or wrote to, its prompt cache.
fn token_receipt(usage: &adam::model::ModelUsage) -> Option<Value> {
    let input = usage
        .input_tokens
        .checked_add(usage.cache_read_tokens)?
        .checked_add(usage.cache_write_tokens)?;
    Some(json!({
        "inputTokens": input,
        "cacheReadTokens": usage.cache_read_tokens,
        "cacheWriteTokens": usage.cache_write_tokens,
        "outputTokens": usage.output_tokens,
    }))
}

/// Drift probe for the cacheable prompt prefix, like Studio v1's `staticPrefixHash`: the tool
/// definitions and system prompt, in the order providers place them. When it changes between
/// two calls of one conversation, the cached prefix was rewritten from the start. It does not
/// cover everything that can invalidate a provider cache (model, tool choice, request-level
/// provider options); provider cache usage on the receipt is the hit evidence. The parts stream
/// straight into the digest, so the prompt is not copied.
pub(crate) fn static_prefix_hash(request: &ModelRequest) -> Option<String> {
    struct Digest(Sha256);
    impl std::io::Write for Digest {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut digest = Digest(Sha256::new());
    serde_json::to_writer(&mut digest, &(&request.tools, &request.system)).ok()?;
    Some(format!("{:x}", digest.0.finalize())[..16].to_owned())
}

fn reserved_output_bytes(receipt: &Value, call_id: &str, original: &Policy) -> ModelResult<u64> {
    let identity_matches = original.budget_id.is_some()
        && serde_json::from_value::<Policy>(receipt["policy"].clone())
            .is_ok_and(|current| same_policy_identity(&current, original));
    if receipt["callId"] != call_id || !identity_matches {
        return Err(error("Model reservation does not match its budget"));
    }
    receipt["outputBytes"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= original.max_output_bytes)
        .ok_or_else(|| error("Invalid reserved output byte ceiling"))
}

async fn settle_receipt(client: &StudioClient, receipt: Value) -> anyhow::Result<Value> {
    // This retries only the identical accounting receipt, never the provider send.
    // The server compares both accounting dimensions before applying any change.
    match budget_rpc(client, "budget.settle", receipt.clone()).await {
        Ok(value) => Ok(value),
        Err(_) => budget_rpc(client, "budget.settle", receipt).await,
    }
}

struct StreamState {
    client: StudioClient,
    observation: crate::telemetry::inference::Observation,
    accounting_model: SharedModel,
    strict: bool,
    inner: ModelStream,
    #[allow(dead_code)]
    watchdog: Watch,
    abort: adam::CancelToken,
    scope: Value,
    call_id: String,
    bytes: u64,
    max_bytes: u64,
    ended: bool,
}
#[cfg(test)]
mod tests {
    use super::*;

    fn api_call(status: u16, body: Value) -> ModelError {
        ModelError::ApiCall {
            provider: "openrouter".into(),
            status,
            message: body["error"].as_str().unwrap_or_default().into(),
            body: body.to_string(),
            data: Some(body),
            retryable: None,
        }
    }

    /// The sandbox's credential refusal stops the call: it states that nothing reached the
    /// provider and that the same call does not succeed now, so Adam's harness neither
    /// retries nor reissues it, and no further call is reserved.
    #[test]
    fn a_sandbox_credential_refusal_stops_the_call_as_model_access_unavailable() {
        for (status, code) in [
            (500, "credential_unavailable"),
            (403, "credential_endpoint_mismatch"),
            (403, "credential_placement_mismatch"),
        ] {
            let refused = sandbox_credential_refusal(api_call(
                status,
                json!({"error": code, "message": "Credential placeholder could not be resolved"}),
            ));
            assert!(
                matches!(
                    &refused,
                    ModelError::CallFailed {
                        message,
                        effect: adam_protocol::FailureEffect::None,
                        retryable: false,
                        ..
                    } if message == "credential_unavailable"
                ),
                "{code}: {refused:?}"
            );
        }
    }

    /// Adam's harness stops the turn on it (no retry, no reissue, so no further reservation)
    /// and the failed turn's message is the refusal's code, which Studio reads as model access
    /// being unavailable.
    #[test]
    fn the_harness_stops_on_a_sandbox_credential_refusal_and_names_it() {
        use adam_harness::error::HarnessError;
        use adam_harness::model_call_error::{ModelCallRecovery, describe_model_call_failure};
        let refused = HarnessError::Model(Arc::new(sandbox_credential_refusal(api_call(
            500,
            json!({"error": "credential_unavailable", "message": "Credential placeholder could not be resolved"}),
        ))));
        let failure = describe_model_call_failure(&refused);
        assert_eq!(failure.recovery, ModelCallRecovery::Stop);
        assert!(!failure.retryable);
        assert!(adam_harness::semantic_errors::summarize_known_error(&refused).is_none());
        assert_eq!(refused.error_message(), "credential_unavailable");
    }

    /// A provider's own error keeps its classification.
    #[test]
    fn a_provider_error_is_left_as_it_is() {
        for (status, body) in [
            (500, json!({"error": {"message": "upstream overloaded"}})),
            (429, json!({"error": "credential_unavailable"})),
            (500, json!({"error": "server_error"})),
        ] {
            assert!(matches!(
                sandbox_credential_refusal(api_call(status, body)),
                ModelError::ApiCall { .. }
            ));
        }
    }

    #[test]
    fn a_signals_analysis_reasons_at_most_at_low_within_its_output() {
        let mut unstated = ModelRequest::new(vec![ModelMessage::user_text("hello")]);
        bound_signals_request(&mut unstated, "openai.responses");
        assert_eq!(unstated.reasoning, Some(adam::Reasoning::Low));
        assert_eq!(unstated.max_output_tokens, Some(1_800));
        let mut high = ModelRequest::new(vec![ModelMessage::user_text("hello")]);
        high.reasoning = Some(adam::Reasoning::High);
        high.max_output_tokens = Some(16_384);
        bound_signals_request(&mut high, "openai.responses");
        assert_eq!(high.reasoning, Some(adam::Reasoning::Low));
        assert_eq!(high.max_output_tokens, Some(1_800));
        let mut minimal = ModelRequest::new(vec![ModelMessage::user_text("hello")]);
        minimal.reasoning = Some(adam::Reasoning::Minimal);
        bound_signals_request(&mut minimal, "openai.responses");
        assert_eq!(minimal.reasoning, Some(adam::Reasoning::Minimal));
    }
    #[test]
    fn a_signals_analysis_on_a_budget_based_anthropic_model_thinks_within_its_output() {
        use adam::model::{model_auth::transport::ModelAuth, providers::AnthropicModel};
        let model = AnthropicModel::new("claude-haiku-4-5", ModelAuth::ApiKey("fixture".into()));
        for stated in [
            None,
            Some(adam::Reasoning::Low),
            Some(adam::Reasoning::High),
        ] {
            let mut request = ModelRequest::new(vec![ModelMessage::user_text("hello")]);
            request.reasoning = stated;
            bound_signals_request(&mut request, model.provider());
            assert_eq!(request.reasoning, Some(adam::Reasoning::Minimal));
            let body = model.build_body(&request).unwrap();
            let budget = body["thinking"]["budget_tokens"].as_u64().unwrap();
            assert_eq!(body["max_tokens"], json!(1_800));
            assert!(
                budget < 1_800,
                "thinking budget {budget} must stay below max_tokens"
            );
        }
    }
    fn request_bytes(request: &ModelRequest) -> ModelResult<Vec<u8>> {
        super::request_bytes(request, None)
    }
    /// The output a model selection asks for travels in this agent's own namespace of the
    /// provider options. It is the request's limit by the time the request is validated,
    /// where any other provider option is refused.
    #[test]
    fn a_selections_output_is_the_requests_limit_before_the_request_is_validated() {
        let mut selection = adam::ModelSelection::from(adam::StaticModel::Id("mock/model".into()));
        crate::model_broker::ask_for_output(&mut selection, 32_768);
        let carried = |selection: &adam::ModelSelection| ModelRequest {
            provider_options: selection
                .model_options
                .clone()
                .and_then(|options| options.provider_options)
                .map(|options| {
                    options
                        .into_iter()
                        .map(|(namespace, values)| (namespace, serde_json::Value::Object(values)))
                        .collect()
                }),
            ..ModelRequest::new(vec![ModelMessage::user_text("hello")])
        };
        let mut request = carried(&selection);
        assert!(
            request_bytes(&request).is_err(),
            "the raw option is not a provider's"
        );
        crate::model_broker::apply_selected_output(&mut request);
        assert_eq!(request.max_output_tokens, Some(32_768));
        assert!(request.provider_options.is_none());
        assert!(request_bytes(&request).is_ok());
        // A limit the request names itself wins, and the option still leaves the request.
        let mut named = carried(&selection);
        named.max_output_tokens = Some(1_800);
        crate::model_broker::apply_selected_output(&mut named);
        assert_eq!(named.max_output_tokens, Some(1_800));
        assert!(request_bytes(&named).is_ok());
    }
    /// The native (unbrokered) path reads Studio's answer as the brokered path does
    /// (`studio_error`): a coded refusal keeps its reason, an earlier Studio's sentence passes
    /// on, and any other answer, whatever its status or text, reads as the agent's own
    /// sentence; Studio's capability, status and text are in no error the event carries.
    #[test]
    fn the_native_path_reads_studios_answer_as_the_brokered_path_does() {
        let refused = |status: u16, message: &str, code: Option<&str>| -> anyhow::Error {
            crate::client::CapabilityError {
                capability: "budget.reserve".into(),
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: message.into(),
                code: code.map(str::to_owned),
                retryable: code.map(|_| false),
            }
            .into()
        };
        for (status, message) in [
            (401, "Sign in to continue."),
            (409, "Reload the changed connection."),
            (500, "Capability failed"),
            (
                503,
                "Model access is unavailable. Try again in a few minutes.",
            ),
        ] {
            let error = studio_error(refused(status, message, None));
            // Nothing reached the provider, and the same call does not succeed now.
            assert!(
                matches!(
                    error,
                    ModelError::CallFailed {
                        effect: adam_protocol::FailureEffect::None,
                        retryable: false,
                        ..
                    }
                ),
                "{status}: {error:?}"
            );
            assert_eq!(error.to_string(), RESERVATION_FAILED, "{status}");
            assert!(
                !format!("{error:?}").contains(message),
                "{status}: {error:?}"
            );
        }
        let unreachable = studio_error(anyhow::anyhow!("connection reset"));
        assert_eq!(unreachable.to_string(), RESERVATION_FAILED);
        let earlier = crate::client::EARLIER_STUDIO_SENTENCES[0];
        assert_eq!(
            studio_error(refused(409, earlier, None)).to_string(),
            earlier
        );
        let coded = studio_error(refused(
            409,
            "Studio's sentence",
            Some("model_request_too_large"),
        ));
        assert!(
            matches!(&coded, ModelError::AdmissionRefused { reason, .. } if reason == "model_request_too_large"),
            "{coded:?}"
        );
    }
    #[test]
    fn settlement_charges_all_input_and_reports_the_cached_share() {
        let usage = adam::model::ModelUsage {
            input_tokens: 5,
            cache_read_tokens: 900,
            cache_write_tokens: 120,
            output_tokens: 7,
            reasoning_tokens: 0,
        };
        assert_eq!(
            token_receipt(&usage).unwrap(),
            json!({"inputTokens":1025,"cacheReadTokens":900,"cacheWriteTokens":120,"outputTokens":7})
        );
        let overflow = adam::model::ModelUsage {
            cache_read_tokens: u64::MAX,
            ..usage
        };
        assert!(token_receipt(&overflow).is_none());
    }
    #[test]
    fn static_prefix_hash_is_stable_and_tracks_tools_and_system() {
        let tool = |name: &str| adam::model::ToolSpec::Function {
            name: name.into(),
            description: Some("fixture".into()),
            input_schema: serde_json::from_value(json!({"type":"object"})).unwrap(),
            strict: None,
            provider_options: None,
        };
        let request = |tools: Vec<adam::model::ToolSpec>, system: &str| {
            let mut request = ModelRequest::new(vec![ModelMessage::user_text("turn")]);
            request.system = vec![adam::model::SystemMessage::new(system)];
            request.tools = tools;
            request
        };
        let base = static_prefix_hash(&request(vec![tool("read")], "system")).unwrap();
        assert_eq!(base.len(), 16);
        let mut later = request(vec![tool("read")], "system");
        later.messages.push(ModelMessage::user_text("another turn"));
        assert_eq!(static_prefix_hash(&later).unwrap(), base);
        assert_ne!(
            static_prefix_hash(&request(vec![tool("read"), tool("write")], "system")).unwrap(),
            base
        );
        assert_ne!(
            static_prefix_hash(&request(vec![tool("read")], "changed")).unwrap(),
            base
        );
    }
    #[test]
    fn a_tool_result_image_counts_only_when_its_bytes_are_inline() {
        let with = |part: serde_json::Value| {
            let output: ToolResultOutput = serde_json::from_value(
                json!({"type":"content","value":[{"type":"text","text":"caption"}, part]}),
            )
            .unwrap();
            ModelRequest::new(vec![ModelMessage::Tool {
                content: vec![ToolContentPart::ToolResult {
                    tool_call_id: "call".into(),
                    tool_name: "media_files".into(),
                    output,
                    provider_options: None,
                }],
                provider_options: None,
            }])
        };
        let inline = with(json!({"type":"media","data":"AAAA","mediaType":"image/jpeg"}));
        assert!(request_bytes(&inline).is_ok());
        let by_url = with(
            json!({"type":"media","data":"https://example.test/a.jpg","mediaType":"image/jpeg"}),
        );
        assert!(request_bytes(&by_url).is_err());
    }
    #[test]
    fn safety_identifier_is_unavailable_without_verified_auth() {
        let mut request = ModelRequest::new(vec![]);
        request.provider_options = Some(
            serde_json::from_value(json!({
                "openai": {"safetyIdentifier": "a".repeat(64)}
            }))
            .unwrap(),
        );
        assert!(request_bytes(&request).is_err());
    }
    #[test]
    fn openai_safety_identifier_is_only_the_authenticated_digest() {
        let auth = adam_protocol::SessionAuthContext {
            authenticator: "oidc".into(),
            issuer: Some("https://identity.example".into()),
            principal_id: "member".into(),
            principal_type: "user".into(),
            subject: Some("member".into()),
            attributes: Default::default(),
        };
        let digest = adam_harness::provider_safety::invocation_owner_key(Some(&auth));
        let request = |provider: &str, value: Value| ModelRequest {
            provider_options: json!({provider: {"safety_identifier": value}})
                .as_object()
                .cloned(),
            ..ModelRequest::new(vec![ModelMessage::user_text("hello")])
        };
        let accepted = |provider: &str, value: Value, auth| {
            super::request_bytes(&request(provider, value), auth).is_ok()
        };
        assert!(accepted("openai", json!(digest), Some(&auth)));
        assert!(!accepted("openai", json!(digest), None));
        assert!(!accepted("openai", json!("a".repeat(64)), Some(&auth)));
        assert!(!accepted("anthropic", json!(digest), Some(&auth)));
    }
    #[test]
    fn anthropic_metadata_accepts_only_the_authenticated_safety_identifier() {
        let auth = adam_protocol::SessionAuthContext {
            authenticator: "oidc".into(),
            issuer: Some("https://identity.example".into()),
            principal_id: "member".into(),
            principal_type: "user".into(),
            subject: Some("member".into()),
            attributes: Default::default(),
        };
        let metadata = json!({
            "userId": adam_harness::provider_safety::invocation_owner_key(Some(&auth))
        });
        let request = |provider: &str, metadata: Value| ModelRequest {
            provider_options: Some(
                json!({provider: {"metadata": metadata}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
            ..ModelRequest::new(vec![ModelMessage::user_text("hello")])
        };
        assert!(super::request_bytes(&request("anthropic", metadata.clone()), Some(&auth)).is_ok());
        assert!(super::request_bytes(&request("anthropic", metadata.clone()), None).is_err());
        assert!(super::request_bytes(&request("openai", metadata), Some(&auth)).is_err());
        for wrong in [
            json!({"userId":"forged"}),
            json!({"userId":null}),
            json!({"userId":adam_harness::provider_safety::invocation_owner_key(Some(&auth)),"extra":"value"}),
        ] {
            assert!(super::request_bytes(&request("anthropic", wrong), Some(&auth)).is_err());
        }
    }
    #[test]
    fn standard_request_options_contribute_to_bounded_input_and_identity() {
        let mut request = ModelRequest::new(vec![ModelMessage::user_text("same prompt")]);
        let baseline = request_bytes(&request).unwrap();
        request.max_output_tokens = Some(64);
        request.temperature = Some(0.25);
        request.top_p = Some(0.8);
        request.top_k = Some(16);
        request.frequency_penalty = Some(-0.5);
        request.presence_penalty = Some(0.5);
        request.stop_sequences = Some(vec!["é\nfinished".into()]);
        request.seed = Some(-7);
        request.reasoning = Some(adam::Reasoning::High);
        request
            .headers
            .insert("x-fixture".into(), "bounded header".into());
        let bytes = request_bytes(&request).unwrap();
        let encoded: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(encoded["maxOutputTokens"], 64);
        assert_eq!(encoded["temperature"], 0.25);
        assert_eq!(encoded["topP"], 0.8);
        assert_eq!(encoded["topK"], 16);
        assert_eq!(encoded["frequencyPenalty"], -0.5);
        assert_eq!(encoded["presencePenalty"], 0.5);
        assert_eq!(encoded["stopSequences"], json!(["é\nfinished"]));
        assert_eq!(encoded["seed"], -7);
        assert_eq!(encoded["reasoning"], "high");
        assert_eq!(encoded["headers"]["x-fixture"], "bounded header");
        assert!(bytes.len() > baseline.len());
        assert_ne!(Sha256::digest(&baseline), Sha256::digest(&bytes));
        request.stop_sequences = Some(vec!["é\n".repeat(4096)]);
        assert!(request_bytes(&request).unwrap().len() > 8192);
    }

    #[test]
    fn vertex_interactive_reservations_bind_real_budget_and_current_connection() {
        let value = json!({"kind":"bounded_calls",
            "budgetId":"8c1e02b1-0b0a-41f1-b134-e13a0e888bc8",
            "connectionId":"c3b34820-e3b8-4c5a-8719-51e7da90a013","connectionRevision":1,
            "maxInputBytes":1024,"maxOutputBytes":4096,"maxTokens":16,
            "deadlineUnixMs":now_ms()+60_000});
        let original: Policy = serde_json::from_value(value.clone()).unwrap();
        vertex_policy(&original).unwrap();
        let receipt = json!({"callId":"call","outputBytes":1024,"outputTokens":16,"policy":value});
        assert_eq!(
            reserved_output_bytes(&receipt, "call", &original).unwrap(),
            1024
        );
        for (key, invalid) in [
            ("budgetId", json!(null)),
            (
                "connectionId",
                json!("f3b34820-e3b8-4c5a-8719-51e7da90a013"),
            ),
            ("connectionRevision", json!(2)),
        ] {
            let mut changed = receipt.clone();
            changed["policy"][key] = invalid;
            assert!(reserved_output_bytes(&changed, "call", &original).is_err());
            let policy: Policy = serde_json::from_value(changed["policy"].clone()).unwrap();
            assert!(!same_policy_identity(&policy, &original));
        }
        for (key, invalid) in [
            ("kind", json!("unmetered")),
            ("kind", json!("strict_tokens")),
            ("budgetId", json!("not-an-id")),
            ("connectionId", json!(uuid::Uuid::nil())),
            ("connectionRevision", json!(0)),
            ("maxInputBytes", json!(0)),
            ("maxOutputBytes", json!(0)),
            ("maxTokens", json!(0)),
            ("maxTokens", json!(65537)),
        ] {
            let mut changed = value.clone();
            changed[key] = invalid;
            let policy: Policy = serde_json::from_value(changed).unwrap();
            assert!(vertex_policy(&policy).is_err(), "{key}");
        }
    }

    /// An hour that ends during a call opens another window for the same policy, so the call
    /// goes on, for at most 30 minutes from its start.
    #[test]
    fn a_call_goes_on_when_its_hour_ends() {
        let window = |id: uuid::Uuid, ends: u64| {
            serde_json::from_value::<Policy>(json!({"kind":"bounded_calls","budgetId":id,
                "connectionId":"6d0f9a5e-2f5a-4c55-8a7e-0d8f0c1b2a3d","connectionRevision":1,
                "maxInputBytes":1024,"maxOutputBytes":2048,"maxTokens":512,"deadlineUnixMs":ends}))
            .unwrap()
        };
        let ending = window(uuid::Uuid::new_v4(), now_ms() + 1);
        let next = window(uuid::Uuid::new_v4(), now_ms() + 3_600_000);
        assert!(same_policy_identity(&next, &ending));
        let left = call_deadline(&ending) - now_ms();
        assert!((1_790_000..=1_800_000).contains(&left), "{left}");
        // A policy without a window still names its own end.
        let own = Policy {
            budget_id: None,
            ..ending
        };
        assert_eq!(call_deadline(&own), own.deadline_unix_ms);
    }
    #[test]
    fn bounded_calls_reject_opaque_custom_history_before_reservation() {
        for kind in ["unqualified.provider-content", "anthropic.fallback"] {
            let message = serde_json::from_value(json!({
                "role":"assistant", "content":[{
                    "type":"custom", "kind":kind,
                    "providerOptions":{"anthropic":{
                        "type":"fallback", "from":{"model":"original"},
                        "to":{"model":"other"}
                    }}
                }]
            }))
            .unwrap();
            assert!(request_bytes(&ModelRequest::new(vec![message])).is_err());
        }
    }

    #[test]
    fn bounded_text_and_local_tool_history_keep_signed_provider_metadata() {
        let signature = json!({"google":{"thought_signature":"synthetic-opaque-signature"}});
        let message = serde_json::from_value(json!({
            "role":"assistant", "content":[{
                "type":"text", "text":"summary",
                "providerOptions":{"anthropic":{"type":"compaction","signature":"synthetic-compaction-signature"}}
            },{
                "type":"tool-call", "toolCallId":"existing-call", "toolName":"local_tool", "input":{},
                "providerOptions":{"openaiChat":{"extraContent":signature}}
            }]
        })).unwrap();
        let request = ModelRequest::new(vec![message]);
        let bytes = request_bytes(&request).unwrap();
        let encoded: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            encoded["messages"][0]["content"][1]["providerOptions"]["openaiChat"]["extraContent"],
            signature
        );
        assert_eq!(
            encoded["messages"][0]["content"][0]["providerOptions"]["anthropic"]["signature"],
            "synthetic-compaction-signature"
        );
        assert!(bytes.len() > signature.to_string().len());
    }

    #[test]
    fn byte_bounds_are_not_token_estimates_and_reject_wire_overrides() {
        let mut request = ModelRequest::new(vec![ModelMessage::user_text("hello")]);
        let bytes = request_bytes(&request).unwrap();
        assert!(bytes.len() > 5);
        request.provider_options =
            Some(json!({"openai":{"input":[]}}).as_object().unwrap().clone());
        assert!(request_bytes(&request).is_err());
        request.provider_options = None;
        request.messages = vec![
            serde_json::from_value(
                json!({"role":"user","content":[{"type":"image","image":"https://invalid"}]}),
            )
            .unwrap(),
        ];
        assert!(request_bytes(&request).is_err());
    }

    #[test]
    fn inline_user_files_count_as_bytes_and_references_stay_refused() {
        let message = |part: Value| -> ModelMessage {
            serde_json::from_value(
                json!({"role":"user","content":[{"type":"text","text":"look"}, part]}),
            )
            .unwrap()
        };
        let text =
            request_bytes(&ModelRequest::new(vec![ModelMessage::user_text("look")])).unwrap();
        for inline in [
            json!({"type":"file","mediaType":"image/webp","data":"UklGRg=="}),
            json!({"type":"file","mediaType":"application/pdf","data":"data:application/pdf;base64,JVBERi0="}),
            json!({"type":"image","image":"iVBORw0KGgo="}),
        ] {
            let bytes = request_bytes(&ModelRequest::new(vec![message(inline.clone())])).unwrap();
            assert!(bytes.len() > text.len(), "{inline}");
        }
        for reference in [
            json!({"type":"file","mediaType":"application/pdf","data":"https://invalid/a.pdf"}),
            json!({"type":"file","mediaType":"image/png","data":"eve-sandbox:/workspace/attachments/a.png"}),
            json!({"type":"file","mediaType":"image/png","data":{"type":"url","url":"https://invalid"}}),
        ] {
            assert!(
                request_bytes(&ModelRequest::new(vec![message(reference.clone())])).is_err(),
                "{reference}"
            );
        }
    }

    /// Phase-5 regression: one 700 KB screenshot resent on every later call ran a thread's
    /// 4 MiB interactive window dry within three turns.
    #[test]
    fn earlier_turn_files_are_named_not_resent() {
        let image = "A".repeat(700_000);
        let user = |content: Value| -> ModelMessage {
            serde_json::from_value(json!({"role":"user","kind":"user","content":content})).unwrap()
        };
        let shot = json!([{"type":"text","text":"what is this?"},{"type":"file","mediaType":"image/webp","filename":"shot.webp","data":image}]);
        let mut request = ModelRequest::new(vec![
            user(shot.clone()),
            ModelMessage::assistant_text("ORCHID-42"),
            user(json!("and the colour?")),
        ]);
        earlier_files_as_names(&mut request);
        let bytes = request_bytes(&request).unwrap();
        assert!(bytes.len() < 10_000, "{} bytes", bytes.len());
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .contains("[file shared in an earlier message: shot.webp]")
        );
        // The turn that sends a file keeps it, framework messages after it notwithstanding.
        let mut current = ModelRequest::new(vec![
            user(shot),
            serde_json::from_value(json!({"role":"user","kind":"context.state","content":"state"}))
                .unwrap(),
        ]);
        if let ModelMessage::User {
            provider_options, ..
        } = &mut current.messages[0]
        {
            *provider_options = Some(
                serde_json::from_value(
                    json!({"anthropic":{"cacheControl":{"type":"ephemeral"},"effort":"low"}}),
                )
                .unwrap(),
            );
        }
        earlier_files_as_names(&mut current);
        assert_eq!(
            serde_json::to_value(&current.messages[0]).unwrap()["providerOptions"]["anthropic"],
            json!({"effort":"low"})
        );
        assert!(request_bytes(&current).unwrap().len() > 700_000);
        assert_eq!(
            serde_json::to_value(&current.messages[0]).unwrap()["content"][1]["type"],
            "image"
        );
    }

    #[test]
    fn create_prototype_is_capped_at_three_per_turn() {
        let session = format!("proto-session-{}", uuid::Uuid::new_v4());
        assert_eq!(admit_prototype_call(&session, "turn_1").unwrap(), 1);
        assert_eq!(admit_prototype_call(&session, "turn_1").unwrap(), 2);
        assert_eq!(admit_prototype_call(&session, "turn_1").unwrap(), 3);
        let err = admit_prototype_call(&session, "turn_1").unwrap_err();
        assert!(err.to_string().contains("at most 3 prototypes"), "{err}");
        // A new turn resets the per-turn budget.
        assert_eq!(admit_prototype_call(&session, "turn_2").unwrap(), 1);
    }
}

#[cfg(test)]
#[path = "budgets/smoke.rs"]
pub(crate) mod smoke;

#[cfg(test)]
mod anthropic_history_tests {
    use super::*;

    #[test]
    fn bounded_anthropic_response_metadata_can_continue_after_tools() {
        let request = |kind: &str| {
            ModelRequest {
            messages: vec![ModelMessage::Assistant {
                content: AssistantMessageContent::Parts(vec![AssistantContentPart::Custom {
                    kind: kind.into(),
                    provider_options: Some(json!({"anthropic":{"id":"msg_test","model":"test","usage":{"input_tokens":2}}}).as_object().unwrap().clone()),
                }]),
                provider_options: None,
            }],
            ..ModelRequest::new(vec![])
        }
        };
        let bytes = request_bytes(&request("anthropic.message_start"), None).unwrap();
        assert!(String::from_utf8(bytes).unwrap().contains("msg_test"));
        for kind in ["anthropic.fallback", "provider.custom", ""] {
            assert!(request_bytes(&request(kind), None).is_err());
        }
    }
}
