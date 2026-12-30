//! Request-scoped hosted inference. Provider and cloud credentials remain in the trusted broker.
#![allow(clippy::result_large_err)]
use crate::budgets;
#[cfg(test)]
use adam::context::keys::MODE_KEY;
use adam::model::{
    ModelError, ModelRequest, ModelResult, ModelStream, ModelStreamPart, SharedModel,
    model_auth::{
        protocol::{CredentialKind, DevelopmentModelCredential},
        transport::{ModelAuth, ModelCredentialSource},
    },
    providers::{AnthropicModel, GoogleModel, OpenAiChatModel, OpenAiResponsesModel},
};
use adam::{BoxFuture, CancelToken};
#[cfg(test)]
use adam_harness::{
    HarnessError,
    model_call_error::{ModelCallErrorClass, classify_model_call_error},
};
use adam_protocol::FailureEffect;
#[cfg(test)]
use adam_protocol::RunMode;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use system_service_lifecycle::wait::{Backoff, Wait};

static CONFIG: OnceLock<Option<Config>> = OnceLock::new();
pub(crate) struct Config {
    pub(crate) url: String,
    pub(crate) service: String,
    /// Shared pooled client for hosted calls to this broker (or sandbox relay), with
    /// [`RecordConnect`] attached so [`send`] distinguishes pre-connect failures from
    /// post-connect interruptions without building a new client per call.
    pub(crate) client: reqwest::Client,
}

/// The broker transport: no proxy, no redirects, pooled keep-alive connections,
/// [`RecordConnect`] for per-call connect-failure tracking, and only the given TLS roots.
fn transport(roots: &[reqwest::Certificate]) -> reqwest::ClientBuilder {
    roots.iter().fold(
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            // Below the broker proxy's 75 s keep-alive (nginx's default), so the client drops
            // an idle connection before the broker closes it under a new call; a call that
            // raced that close would end with an unknown outcome instead of a fresh connect.
            .pool_idle_timeout(Duration::from_secs(50))
            .tcp_keepalive(Duration::from_secs(30))
            .tls_built_in_root_certs(false)
            .connector_layer(RecordConnect),
        |builder, root| builder.add_root_certificate(root.clone()),
    )
}

tokio::task_local! {
    /// Set to `true` when the current hosted call fails before a connection is made.
    ///
    /// Reused pooled connections never invoke [`RecordedConnect`], so this stays `false`
    /// (connected). If a new connect attempt fails or is dropped before completing
    /// (for example when `reqwest`'s outer `connect_timeout` layer fires), [`ConnectGuard`]
    /// marks it `true` in the caller's task. A speculative connect that hyper moves to a
    /// background task after a pooled checkout wins runs outside this task-local scope and
    /// cannot overwrite the caller's state.
    static CALL_CONNECT_FAILED: Arc<AtomicBool>;
}

fn set_connect_failed(failed_now: bool) {
    let _ = CALL_CONNECT_FAILED.try_with(|failed| {
        failed.store(failed_now, Ordering::SeqCst);
    });
}

struct ConnectGuard {
    finished: bool,
}

impl ConnectGuard {
    fn new() -> Self {
        Self { finished: false }
    }

    fn finish(&mut self, ok: bool) {
        self.finished = true;
        set_connect_failed(!ok);
    }
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        if !self.finished {
            set_connect_failed(true);
        }
    }
}

/// Connector layer for the pooled broker client that records whether a call's connection
/// attempt failed before reaching the broker (or sandbox relay). Before connect succeeds,
/// nothing was written so a failure is a call never sent; after it (or on a reused pooled
/// connection), the broker may have the call. The relay owner draws the same line with
/// `is_connect` (`sandbox_owner::model_relay`). Adam reports both as one network error,
/// so [`send`] scopes [`CALL_CONNECT_FAILED`] per call to tell them apart while sharing
/// one connection pool.
#[derive(Clone)]
struct RecordConnect;
impl<S> tower::Layer<S> for RecordConnect {
    type Service = RecordedConnect<S>;
    fn layer(&self, inner: S) -> Self::Service {
        RecordedConnect { inner }
    }
}
#[derive(Clone)]
struct RecordedConnect<S> {
    inner: S,
}
impl<S, R> tower::Service<R> for RecordedConnect<S>
where
    S: tower::Service<R>,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = BoxFuture<'static, Result<S::Response, S::Error>>;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        let ready = self.inner.poll_ready(cx);
        if matches!(ready, Poll::Ready(Err(_))) {
            // The connector refused before connecting: nothing was sent.
            set_connect_failed(true);
        }
        ready
    }
    fn call(&mut self, request: R) -> Self::Future {
        let connecting = self.inner.call(request);
        Box::pin(async move {
            let mut guard = ConnectGuard::new();
            let connection = connecting.await;
            guard.finish(connection.is_ok());
            connection
        })
    }
}
struct PermitSource(String);
struct NoDirectProvider;
impl ModelCredentialSource for NoDirectProvider {
    fn resolve<'a>(
        &'a self,
        _: Option<&'a str>,
        _: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async {
            Err(budgets::error(
                "Hosted models are served through the model broker; direct providers are disabled.",
            ))
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        false
    }
}
impl ModelCredentialSource for PermitSource {
    fn resolve<'a>(
        &'a self,
        _rejected: Option<&'a str>,
        abort: Option<&'a CancelToken>,
    ) -> BoxFuture<'a, ModelResult<DevelopmentModelCredential>> {
        Box::pin(async move {
            if abort.is_some_and(CancelToken::is_cancelled) {
                return Err(ModelError::Aborted);
            }
            Ok(DevelopmentModelCredential::new(
                CredentialKind::Oidc,
                &self.0,
            ))
        })
    }
    fn retry_unauthorized(&self, _: &DevelopmentModelCredential) -> bool {
        false
    }
}
/// Validate once before serving; absence preserves standalone authentication and budgets.
pub(crate) fn configure() -> Result<(), String> {
    let url = match std::env::var("SYSTEM_AGENT_MODEL_BROKER_URL") {
        Ok(url) => Some(url),
        Err(std::env::VarError::NotPresent) => None,
        Err(_) => return Err("Invalid model broker configuration.".into()),
    };
    let relay = std::env::var("SYSTEM_AGENT_MODEL_BROKER_RELAY").ok();
    let config = if relay.as_deref() == Some("1") {
        if url.is_some()
            || std::env::var_os("SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE").is_some()
            || std::env::var_os("SYSTEM_AGENT_MODEL_BROKER_CA_FILE").is_some()
            || !crate::minion::active()
            || std::env::var("SYSTEM_AGENT_NATIVE_BUDGETS").as_deref() != Ok("1")
            || std::env::var_os("SYSTEM_AGENT_MODEL_FEDERATION_JSON").is_some()
            || std::env::var("EVE_DEV").as_deref() == Ok("1")
            || std::env::var("EVE_MOCK_AUTHORED_MODELS").as_deref() == Ok("1")
        {
            return Err(
                "Sandbox model relay requires a bound runtime without provider credentials.".into(),
            );
        }
        crate::minion::binding()
            .map_err(|_| "Invalid sandbox binding.")?
            .ok_or("Sandbox model relay requires a binding.")?;
        Some(Config {
            url: format!("http://127.0.0.1:{}", system_identity::SYSTEM_RELAY_PORT),
            service: String::new(),
            client: transport(&[])
                .build()
                .map_err(|_| "Sandbox model relay is unavailable.")?,
        })
    } else {
        if relay.is_some() {
            return Err("Invalid sandbox model relay selection.".into());
        }
        match url {
            None => None,
            Some(url) => {
                if std::env::var("SYSTEM_AGENT_NATIVE_BUDGETS").as_deref() != Ok("1")
                    || std::env::var_os("SYSTEM_AGENT_MODEL_FEDERATION_JSON").is_some()
                    || std::env::var("EVE_DEV").as_deref() == Ok("1")
                    || std::env::var("EVE_MOCK_AUTHORED_MODELS").as_deref() == Ok("1")
                {
                    return Err("Hosted model broker requires deployed native budgets and exclusive credential ownership.".into());
                }
                let file = std::env::var("SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE")
                    .map_err(|_| "Model broker service credential is required.")?;
                let ca_file = std::env::var("SYSTEM_AGENT_MODEL_BROKER_CA_FILE")
                    .map_err(|_| "Model broker CA is required.")?;
                let ca = read_ca(Path::new(&ca_file))?;
                Some(Config::parse(&url, read_service(Path::new(&file))?, &ca)?)
            }
        }
    };
    if config.is_some() {
        // Resolve authored provider identities without granting direct provider transport.
        // The budget wrapper replaces these clients only after Studio issues a call permit.
        adam::model::model_auth::host_source::install_host_credential_factory(Some(Arc::new(
            |provider| {
                matches!(provider, "openai" | "anthropic")
                    .then(|| Arc::new(NoDirectProvider) as Arc<dyn ModelCredentialSource>)
            },
        )));
    }
    CONFIG
        .set(config)
        .map_err(|_| "Model broker configured more than once.".to_owned())
}
/// Owner-only broker transport. This credential is never written to guest boot files.
pub(crate) fn owner_config() -> anyhow::Result<Option<Arc<Config>>> {
    let Some(raw) = std::env::var_os("SYSTEM_AGENT_MODEL_BROKER_URL") else {
        return Ok(None);
    };
    let raw = raw
        .into_string()
        .map_err(|_| anyhow::anyhow!("Invalid model broker endpoint"))?;
    let token = std::env::var("SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE")?;
    let ca = std::env::var("SYSTEM_AGENT_MODEL_BROKER_CA_FILE")?;
    let config = Config::parse(
        &raw,
        read_service(Path::new(&token)).map_err(anyhow::Error::msg)?,
        &read_ca(Path::new(&ca)).map_err(anyhow::Error::msg)?,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(Some(Arc::new(config)))
}

/// Descriptor for the native Google client. Only the budgeted broker request can send.
pub(crate) fn google_model(model: &str) -> ModelResult<SharedModel> {
    let config = CONFIG
        .get()
        .and_then(Option::as_ref)
        .ok_or_else(broker_unavailable)?;
    Ok(Arc::new(
        GoogleModel::new(model, ModelAuth::Source(Arc::new(NoDirectProvider)))
            .with_vertex_base_url(format!("{}/google/v1", config.url))
            .with_http_client(config.client.clone()),
    ))
}

/// Bedrock speaks Anthropic Messages; only the permit-bearing broker transport sends it.
pub(crate) fn install_bedrock() -> Result<(), String> {
    if !enabled() {
        return Err("Bedrock requires the hosted model broker.".into());
    }
    adam::model::resolve::install_host_model_factory(Some(Arc::new(|instance| {
        if instance.provider != "anthropic" || instance.api_key_env.is_some() {
            return crate::model_selection::attached_model(instance);
        }
        if instance.base_url.is_some()
            || instance.api != Some(adam::ModelApi::Messages)
            || instance.provider_options.is_some()
            || !instance
                .model_id
                .strip_prefix("us.")
                .unwrap_or(&instance.model_id)
                .starts_with("anthropic.claude-")
        {
            return Err(budgets::error("Invalid Bedrock model descriptor."));
        }
        Ok(Arc::new(AnthropicModel::new(
            &instance.model_id,
            descriptor_auth(),
        )))
    })));
    Ok(())
}

impl Config {
    fn parse(raw: &str, service: String, ca: &[u8]) -> Result<Self, String> {
        let url = url::Url::parse(raw).map_err(|_| "Invalid model broker endpoint.")?;
        if url.scheme() != "https"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || service.len() != 64
            || !service.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("Invalid model broker configuration.".into());
        }
        let roots =
            reqwest::Certificate::from_pem_bundle(ca).map_err(|_| "Invalid broker CA bundle.")?;
        if roots.is_empty() {
            return Err("Model broker CA bundle is empty.".into());
        }
        Ok(Self {
            url: raw.trim_end_matches('/').to_owned(),
            service,
            client: transport(&roots)
                .build()
                .map_err(|_| "Model broker TLS transport unavailable.")?,
        })
    }
    /// A plain-HTTP configuration for a test server.
    #[cfg(test)]
    pub(crate) fn plain(url: String, service: String) -> Self {
        Self {
            url,
            service,
            client: transport(&[]).build().expect("plain test broker transport"),
        }
    }
}
fn read_ca(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if !path.is_absolute() {
        return Err("Model broker CA must use an absolute path.".into());
    }
    let file = std::fs::File::open(path).map_err(|_| "Model broker CA unavailable.")?;
    if !file
        .metadata()
        .map_err(|_| "Model broker CA unavailable.")?
        .is_file()
    {
        return Err("Invalid broker CA file.".into());
    }
    let mut bytes = Vec::new();
    file.take(256 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Model broker CA unavailable.")?;
    if bytes.len() > 256 * 1024 {
        return Err("Model broker CA too large.".into());
    }
    Ok(bytes)
}
fn read_service(path: &Path) -> Result<String, String> {
    use std::{
        io::Read,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "Model broker credential unavailable.")?;
    let meta = file
        .metadata()
        .map_err(|_| "Model broker credential unavailable.")?;
    if !path.is_absolute()
        || !meta.is_file()
        || meta.len() > 256
        || meta.permissions().mode() & 0o077 != 0
    {
        return Err("Model broker credential must be a private regular file.".into());
    }
    let mut value = String::new();
    file.take(257)
        .read_to_string(&mut value)
        .map_err(|_| "Model broker credential unavailable.")?;
    Ok(value.trim().to_owned())
}
pub(crate) fn descriptor_auth() -> ModelAuth {
    ModelAuth::Source(Arc::new(NoDirectProvider))
}

pub(crate) fn enabled() -> bool {
    CONFIG.get().is_some_and(Option::is_some)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    call_id: String,
    call_permit: String,
    connection_id: uuid::Uuid,
    connection_revision: u64,
    output_tokens: u64,
    output_bytes: u64,
    policy: Policy,
    /// The call runs on a person's own provider connection. An earlier Studio says neither.
    #[serde(default)]
    personal_connection: bool,
    /// The person's own settings chose the model.
    #[serde(default)]
    personal_model: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Policy {
    kind: String,
    deadline_unix_ms: u64,
    max_input_bytes: u64,
    max_output_bytes: u64,
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
/// The output a model call asks Studio for when its request names no limit. Studio grants
/// at most its policy's `max_output_tokens`. A reasoning model spends this allowance on its
/// reasoning first: with 4,096, a call that reasoned at length ended (`length`) before its
/// answer or tool call, and the turn failed on an empty reply.
const DEFAULT_OUTPUT_TOKENS: u64 = 16_384;
/// The most output tokens Studio's reservation accepts for one call.
pub(crate) const MAX_REQUESTED_OUTPUT_TOKENS: u64 = 64_000;
/// This agent's own namespace in a model request's provider options. It carries what a model
/// selection asks of each call and never reaches a provider: [`take_selected_output`] removes it.
const SYSTEM_OPTIONS: &str = "system";
const OUTPUT_OPTION: &str = "maxOutputTokens";

/// Makes every call of `selection` ask Studio for `tokens` of output. Studio sizes them for
/// the reasoning level in effect, and the selection is journaled with the session.
pub(crate) fn ask_for_output(selection: &mut adam::ModelSelection, tokens: u64) {
    selection
        .model_options
        .get_or_insert_with(Default::default)
        .provider_options
        .get_or_insert_with(Default::default)
        .entry(SYSTEM_OPTIONS.into())
        .or_default()
        .insert(OUTPUT_OPTION.into(), json!(tokens));
}

/// The installation's explicit choice, returned with the already-required model selection.
/// Off adds neither a provider tool nor a provider call.
pub(crate) fn select_web_search(
    selection: &mut adam::ModelSelection,
    provider: &str,
    enabled: bool,
) {
    if crate::web_research::native_tool(provider, enabled).is_none() {
        return;
    }
    selection
        .model_options
        .get_or_insert_with(Default::default)
        .provider_options
        .get_or_insert_with(Default::default)
        .entry(SYSTEM_OPTIONS.into())
        .or_default()
        .insert("webSearch".into(), json!(provider));
}

/// Removes this agent's namespace from `request` and returns the output its selection asks for.
fn take_selected_output(request: &mut ModelRequest) -> Option<u64> {
    let options = request.provider_options.as_mut()?;
    let selected = options.remove(SYSTEM_OPTIONS)?;
    if options.is_empty() {
        request.provider_options = None;
    }
    if request.tools.iter().any(
        |tool| matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"),
    ) && let Some(provider) = selected.get("webSearch").and_then(Value::as_str)
        && let Some(tool) = crate::web_research::native_tool(provider, true)
    {
        // OpenRouter's server tool has a different name on the wire. Keep the
        // ordinary function as an explicit, query-driven fallback for its models.
        if provider != "openrouter" {
            request.tools.retain(|tool| !matches!(tool, adam::model::ToolSpec::Function { name, .. } if name == "search_web"));
        }
        request.tools.push(tool);
    }
    selected.get(OUTPUT_OPTION)?.as_u64()
}

/// Turns what the model selection asks for into the request's own output limit, unless the
/// request names one. Every model call does this first: the request is then validated,
/// hashed and sent without this agent's namespace, which a bounded call would refuse.
pub(crate) fn apply_selected_output(request: &mut ModelRequest) {
    let selected = take_selected_output(request);
    if request.max_output_tokens.is_none() {
        request.max_output_tokens = selected;
    }
}

/// A limit the request names (its own, or its model selection's), else the default.
fn requested_output_tokens(request: &ModelRequest) -> u64 {
    request
        .max_output_tokens
        .unwrap_or(DEFAULT_OUTPUT_TOKENS)
        .min(MAX_REQUESTED_OUTPUT_TOKENS)
}

/// Studio bounds a call at 30 minutes from its own clock (`permits::call_deadline`).
const MAX_CALL_MS: u64 = 30 * 60 * 1000;
/// Studio stamps the deadline on the host; a sandbox guest that has just booted can
/// trail the host clock briefly, so its first reservation must not look over-long.
const CLOCK_SKEW_MS: u64 = 60 * 1000;
fn validate_receipt(receipt: &Receipt, call: &str, input: usize) -> ModelResult<()> {
    if receipt.call_id != call
        || receipt.connection_id.is_nil()
        || receipt.connection_revision == 0
        || !(32..=256).contains(&receipt.call_permit.len())
        || !receipt.call_permit.bytes().all(|b| b.is_ascii_graphic())
        || receipt.policy.kind != "bounded_calls"
        || receipt.policy.deadline_unix_ms <= now_ms()
        || receipt.policy.deadline_unix_ms > now_ms().saturating_add(MAX_CALL_MS + CLOCK_SKEW_MS)
        // `maxInputBytes` is the call's input reservation, the request's own size; it is
        // not the bound the broker enforces, which the claim may raise to the wire size.
        || receipt.policy.max_input_bytes < input as u64
        || receipt.output_bytes == 0
        || receipt.output_bytes > receipt.policy.max_output_bytes
        || receipt.output_tokens == 0
        || receipt.output_tokens > 64_000
    {
        return Err(invalid_receipt());
    }
    Ok(())
}
fn invalid_receipt() -> ModelError {
    tracing::warn!("Studio's hosted model reservation is not valid");
    budgets::error(budgets::RESERVATION_FAILED)
}
fn broker_unavailable() -> ModelError {
    budgets::error("Model broker is unavailable.")
}
/// A release restarts Studio, the model broker and the lifecycle owner's relay. A hosted
/// call that failed only because one of them could not reserve, admit or receive it waits
/// this long before it fails. The model call owns this wait: the reservation is sent
/// without the Studio client's own wait (`client::waits_for_studio`).
const UNAVAILABLE: Wait = Wait::CALLER;

/// Why one reservation-and-send attempt failed.
enum Attempt {
    /// Nothing was sent: Studio could not take the reservation or the broker's admission,
    /// or the owner's relay could not reach Studio or the broker. A later attempt reserves
    /// a fresh call. The error carries no HTTP status: Adam's harness retries a 5xx, and
    /// each retry would start the wait again.
    Unavailable(ModelError),
    /// The broker answered 429: the provider, or the team's share of the broker, rate
    /// limited the call, with the wait the provider asked for. Nothing ran. Waited out
    /// with [`crate::model_rate_limit`].
    RateLimited {
        limiter: crate::model_rate_limit::Limiter,
        asked: Option<Duration>,
        error: ModelError,
    },
    Failed(ModelError),
    /// A brief provider class (5xx, timeout, other). Retried here, then shown as its
    /// plain reason. An old broker sends no class, so this path is unused and the
    /// harness retries the 502 as today.
    Brief {
        error: ModelError,
        reason: &'static str,
    },
}

/// Studio being down is worth waiting out. Any other answer fails the call as the person
/// reads it ([`budgets::studio_error`]): a refusal Studio typed for the person keeps its
/// reason, an earlier Studio's uncoded sentence passes on as written, and every other answer
/// reads as the agent's own sentence, Studio's text staying in the log. Nothing was sent, so
/// a retry never repeats a provider call.
fn reservation_error(error: anyhow::Error) -> Attempt {
    if studio_unavailable(&error) {
        tracing::warn!(error = %format!("{error:#}"), "hosted model reservation failed");
        let replacement = crate::minion::binding()
            .ok()
            .flatten()
            .is_some_and(|binding| binding.kind == "thread" && binding.generation > 1);
        return Attempt::Unavailable(reservation_unavailable(&error, replacement));
    }
    Attempt::Failed(budgets::studio_error(error))
}
/// A replacement can outlive Studio's restart window. Only a 503 before
/// admission can hand the unsent turn back to the harness for a fresh attempt.
/// A provider call, an explicit denial and an unknown outcome never come here.
fn reservation_unavailable(error: &anyhow::Error, replacement: bool) -> ModelError {
    let retry = replacement
        && error
            .downcast_ref::<crate::client::CapabilityError>()
            .is_some_and(|e| {
                e.status == reqwest::StatusCode::SERVICE_UNAVAILABLE && e.retryable != Some(false)
            });
    ModelError::call_failed(RESERVATION_UNAVAILABLE, FailureEffect::None, retry, None)
}

const RESERVATION_UNAVAILABLE: &str =
    "Studio did not answer, so the model call did not start. Try again in a few minutes.";

/// Studio's relay or proxy reported it down (502, 503, 504), or no connection was made.
/// Both transports read these the same way (`client::capability_response`). Studio's
/// refusals (4xx), internal errors and local checks are not waited out; they fail the
/// attempt with an `Other` error (see [`reservation_error`]).
///
/// Only on the direct transport is a late reservation not waited out: a request
/// with no reply in time is a reqwest timeout, not a connect error. There the 75-second
/// client timeout (`client_transport::scoped`) already outlasts the 45-second wait. On the
/// relay transport the host relay turns its own 30-second upstream timeout into a 503
/// (`sandbox_owner::relay`), and the guest relay answers 504 after 40 seconds with no reply
/// (`system_relay`). Neither tells "not taken" from "taken, reply late", so a relayed late
/// reservation is waited out and reserved again. That adds no call: every attempt sends the
/// same request hash from the same session, and Studio replaces that session's unclaimed
/// reservation for the request while it has more than 60 of its 110 seconds left. Every
/// attempt of this wait-out starts within 45 seconds of the first; one whose replacement
/// runs, after its locks, with 60 seconds or less left adds a call.
fn studio_unavailable(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<crate::client::CapabilityError>() {
        Some(refused) => matches!(refused.status.as_u16(), 502..=504),
        None => error
            .chain()
            .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
            .is_some_and(reqwest::Error::is_connect),
    }
}

/// The broker's own unknown upstream outcome, or the sandbox owner's relay failing after
/// the broker may have received the request. The same call is never sent again on its
/// permit; Adam's harness reissues the step as a new call with a new reservation.
pub(crate) use system_model_federation::OUTCOME_UNKNOWN;

/// A 503 means nothing reached the provider: the broker answers it only when Studio could
/// not admit the call, and the owner's relay only when it could not reach Studio or the
/// broker. So does a network error before the connection was made (`connected` false).
/// Like an unavailable reservation, these are waited out here, and when the wait runs out
/// they fail as a call that did not start ([`budgets::error`]).
/// No other failure is waited out. A 502 marked [`OUTCOME_UNKNOWN`], or a network error
/// after the connection was made, becomes [`outcome_unknown_error`]: the broker may have
/// the call. Any other status passes through as the broker gave it: a 502 for a provider
/// error (a 429, an overload) stays retryable.
fn broker_error(error: ModelError, connected: bool) -> Attempt {
    if let Some((limiter, asked)) = rate_limited(&error) {
        tracing::warn!(%error, ?limiter, retry_after_ms = asked.map(|d| d.as_millis() as u64), "hosted model call rate limited");
        return Attempt::RateLimited {
            limiter,
            asked,
            error,
        };
    }
    let outcome_unknown = match &error {
        ModelError::ApiCall {
            status: 502,
            data: Some(data),
            ..
        } => data["error"]["type"] == OUTCOME_UNKNOWN,
        ModelError::Network { .. } => connected,
        _ => false,
    };
    if error.status_code() == Some(503) || matches!(error, ModelError::Network { .. }) && !connected
    {
        tracing::warn!(%error, "hosted model call not sent");
        Attempt::Unavailable(budgets::error("Hosted model broker is unavailable."))
    } else if outcome_unknown {
        tracing::warn!(%error, "hosted model call outcome unknown");
        Attempt::Failed(outcome_unknown_error())
    } else if let Some(attempt) = classified_attempt(&error) {
        attempt
    } else {
        Attempt::Failed(error)
    }
}

fn person_refusal(reason: &str, message: &str) -> ModelError {
    ModelError::AdmissionRefused {
        reason: reason.to_owned(),
        message: message.to_owned(),
        retryable: false,
    }
}

/// Says a long-lasting failure is a person's own choice, never the team's.
fn owned_failure(attempt: Attempt, personal_connection: bool, personal_model: bool) -> Attempt {
    let Attempt::Failed(ModelError::AdmissionRefused {
        reason, message, ..
    }) = &attempt
    else {
        return attempt;
    };
    let own = match reason.as_str() {
        "team_model_out_of_credit" if personal_connection => "personal_model_out_of_credit",
        "team_model_key_invalid" if personal_connection => "personal_model_key_invalid",
        "team_model_not_offered" if personal_connection || personal_model => {
            "personal_model_not_offered"
        }
        _ => return attempt,
    };
    Attempt::Failed(person_refusal(own, message))
}

/// Read the broker's class. Missing class: old broker, today's handling.
fn classified_attempt(error: &ModelError) -> Option<Attempt> {
    let ModelError::ApiCall { status, data, .. } = error else {
        return None;
    };
    let answer = data.as_ref()?.get("error")?;
    if answer["code"] == system_model_federation::CODE_OVER_CONTEXT {
        tracing::warn!(%error, "hosted model call over the model's context");
        return Some(Attempt::Failed(over_context_error()));
    }
    let class = answer.get("class")?.as_str()?;
    if *status == 402 && class == system_model_federation::CLASS_BILLING {
        return Some(Attempt::Failed(person_refusal(
            "installation_model_billing",
            "This installation's model billing refused the call.",
        )));
    }
    if *status == 403 && class == system_model_federation::CLASS_BILLING_ENDED {
        return Some(Attempt::Failed(person_refusal(
            "installation_billing_ended",
            "Billing has ended for this instance, so it cannot use hosted models. Suspend and \
             resume the instance in the Dashboard to start billing again.",
        )));
    }
    if system_model_federation::long_lasting_class(class) {
        let reason = match class {
            system_model_federation::CLASS_CREDIT => "team_model_out_of_credit",
            system_model_federation::CLASS_KEY => "team_model_key_invalid",
            system_model_federation::CLASS_MODEL_NOT_FOUND => "team_model_not_offered",
            _ => return None,
        };
        tracing::warn!(%error, class, "hosted model call failed with a long-lasting class");
        return Some(Attempt::Failed(person_refusal(
            reason,
            "The model did not answer.",
        )));
    }
    let reason = match class {
        system_model_federation::CLASS_PROVIDER => "team_model_provider_problems",
        system_model_federation::CLASS_OTHER => "team_model_unreachable",
        system_model_federation::CLASS_BUSY => "team_model_busy",
        _ => return None,
    };
    Some(Attempt::Brief {
        error: ModelError::other("brief provider error"),
        reason,
    })
}

/// The provider measured the request and it is longer than the model's context. Sending it again
/// changes nothing. Adam's harness reads the code and says what helps: a new conversation, or
/// only another model. The coding session reads the message and shortens its history.
fn over_context_error() -> ModelError {
    let message = "The request exceeds the context window of the model.";
    ModelError::ApiCall {
        provider: "model-broker".into(),
        status: 400,
        message: message.into(),
        body: String::new(),
        data: Some(json!({"error":{
            "code": system_model_federation::CODE_OVER_CONTEXT, "message": message,
        }})),
        retryable: Some(false),
    }
}

/// A 429 from the broker: its own (typed `model_broker_error`: running calls hold the credit
/// when its class says so, otherwise the team's share is full) or the provider's (typed
/// [`PROVIDER_RATE_LIMITED`], with `retryAfterMs` when the provider gave a wait). A broker
/// from before the typed 429 answers a provider's 429 with a plain 502, which stays a provider
/// error the harness retries.
fn rate_limited(
    error: &ModelError,
) -> Option<(crate::model_rate_limit::Limiter, Option<Duration>)> {
    use crate::model_rate_limit::Limiter;
    let ModelError::ApiCall {
        status: 429, data, ..
    } = error
    else {
        return None;
    };
    let error = data.as_ref().map(|data| &data["error"]);
    let text = |key| error.and_then(|error| error[key].as_str());
    let limiter = match (text("type"), text("class")) {
        (Some(PROVIDER_RATE_LIMITED), _) => Limiter::Provider,
        (_, Some(system_model_federation::CLASS_CREDIT_HELD)) => Limiter::Credit,
        _ => Limiter::Broker,
    };
    let asked = error
        .and_then(|error| error["retryAfterMs"].as_u64())
        .map(Duration::from_millis);
    Some((limiter, asked))
}
pub(crate) use system_model_federation::PROVIDER_RATE_LIMITED;

/// A hosted call whose reply did not arrive: the provider may have received it, and may
/// have billed it. The error states that effect, `unknown`, in Adam's failure type. It
/// does not hide it in the absence of an HTTP status, as it did before ADR 0014.
///
/// Adam's harness does not send the same call again (a short retry is for a call that did
/// nothing). It reissues the step instead: a new model call on the same conversation, with
/// a new reservation, inside the turn's recovery budget. The permit of the failed call is
/// never used again, so Studio's accounting stays exact; the cost is at most one call paid
/// twice. This holds in a conversation and in a task run. When the budget is used up, a
/// conversation parks the turn with this message, and a task run fails with the failure as
/// its output: the harness does not hand the failure to Adam's durable step retry, so
/// nothing above the harness sends the call again.
fn outcome_unknown_error() -> ModelError {
    ModelError::call_failed(
        "A model call was interrupted before it finished. The work done before it stands. Send a message to continue.",
        FailureEffect::Unknown,
        true,
        None,
    )
}

/// Google ended the call with `CONTINUATION` (long decode): the provider finished and
/// billed this part, and the broker settled it. Adam then sends a second request with the
/// continuation token in the same stream, on the same, already spent permit. The broker's
/// Google policy admits no `continuationToken`, so it refuses that request with 400
/// before any claim, and Adam reports it as an error part. The effect is `done`: the call
/// was made and paid for, and only its reply cannot be used. A call that was done is never
/// made again, so the harness stops the turn and does not reissue it.
fn continuation_error() -> ModelError {
    ModelError::call_failed(
        "Hosted Google model output needs a continuation, which a hosted call cannot send, so it was not sent again.",
        FailureEffect::Done,
        false,
        None,
    )
}

/// Retries an attempt while it reports Studio unavailable, with the pauses and the total
/// budget of [`UNAVAILABLE`], and while it is rate limited, with the waits of
/// [`crate::model_rate_limit`].
async fn wait_out_unavailability<T, F, Fut>(
    abort: Option<&CancelToken>,
    attempt: F,
) -> ModelResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Attempt>>,
{
    wait_out(abort, crate::model_rate_limit::unit, attempt).await
}

/// [`wait_out_unavailability`] with the random numbers of the rate-limit waits given.
async fn wait_out<T, F, Fut>(
    abort: Option<&CancelToken>,
    mut unit: impl FnMut() -> f64,
    mut attempt: F,
) -> ModelResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Attempt>>,
{
    let mut backoff = Backoff::start(UNAVAILABLE);
    let mut limited = crate::model_rate_limit::RateLimitWait::default();
    let mut brief_tries = 0u32;
    loop {
        let delay = match attempt().await {
            Ok(value) => return Ok(value),
            Err(Attempt::Failed(error)) => return Err(error),
            Err(Attempt::Brief { error, reason }) => {
                brief_tries += 1;
                if brief_tries >= 6 {
                    tracing::warn!(%error, reason, "hosted model call still failing after retries");
                    return Err(person_refusal(reason, "The model did not answer."));
                }
                let delay = Duration::from_secs(1 << brief_tries);
                tracing::warn!(%error, reason, retry_in_ms = delay.as_millis() as u64, "hosted model call retrying a brief provider error");
                delay
            }
            Err(Attempt::Unavailable(error)) => {
                let Some(delay) = backoff.next_delay() else {
                    return Err(error);
                };
                tracing::warn!(%error, retry_in_ms = delay.as_millis() as u64, "hosted model call waiting for Studio");
                delay
            }
            Err(Attempt::RateLimited {
                limiter,
                asked,
                error,
            }) => {
                let Some(delay) = limited.next(asked, unit()) else {
                    tracing::warn!(%error, ?limiter, "hosted model call still rate limited; the wait is used up");
                    return Err(crate::model_rate_limit::exhausted(limiter, asked));
                };
                tracing::warn!(
                    ?limiter,
                    retry_in_ms = delay.as_millis() as u64,
                    asked_ms = asked.map(|d| d.as_millis() as u64),
                    "hosted model call waiting out a rate limit"
                );
                delay
            }
        };
        match abort {
            Some(abort) => tokio::select! {
                biased;
                _ = abort.cancelled() => return Err(ModelError::Aborted),
                _ = tokio::time::sleep(delay) => {}
            },
            None => tokio::time::sleep(delay).await,
        }
    }
}

/// Reserve even interactive calls; Studio denies absent finite policies and unsupported strict modes.
pub(crate) async fn stream(
    model: SharedModel,
    request: ModelRequest,
    scope: Value,
    bytes: Vec<u8>,
) -> ModelResult<ModelStream> {
    sendable(&model, &request)?;
    let config = CONFIG
        .get()
        .and_then(Option::as_ref)
        .ok_or_else(broker_unavailable)?;
    let abort = request.abort.clone();
    wait_out_unavailability(abort.as_ref(), || {
        reserve_and_send(config, &model, &request, &scope, &bytes)
    })
    .await
}

/// How the hosted transport sends a provider's calls.
#[derive(Clone, Copy)]
enum Transport {
    ChatCompletions,
    Responses,
    Messages,
    Gemini,
}

/// The one list of Adam's provider names the hosted transport sends; `None` for any other.
fn hosted_transport(provider: &str) -> Option<Transport> {
    match provider {
        "openrouter.chat" | "tuara.chat" | "openai.chat" => Some(Transport::ChatCompletions),
        "openai.responses" | "openai-compatible.responses" => Some(Transport::Responses),
        "anthropic.messages" => Some(Transport::Messages),
        "google.vertex.chat" => Some(Transport::Gemini),
        _ => None,
    }
}

/// The broker route a hosted call of `provider` is sent on, as [`reserve_and_send_with`]
/// builds its base URL.
fn hosted_route(provider: &str, model_id: &str) -> Option<String> {
    Some(match hosted_transport(provider)? {
        Transport::ChatCompletions => format!(
            "/{}/v1/chat/completions",
            provider.trim_end_matches(".chat")
        ),
        Transport::Responses => "/openai/v1/responses".into(),
        Transport::Messages => "/anthropic/v1/messages".into(),
        Transport::Gemini => {
            format!("/google/v1/models/{model_id}:streamGenerateContent?alt=sse")
        }
    })
}

/// Whether the sandbox's model relay, and the owner's forward behind it, carry this call.
fn relayable(provider: &str, model_id: &str) -> bool {
    hosted_route(provider, model_id).is_some_and(|path| crate::model_relay::allowed_path(&path))
}

const NO_TRANSPORT: &str =
    "Hosted inference requires supported stateless transport and host-owned headers.";
const NOT_RELAYED: &str =
    "The sandbox's model relay does not carry this model's route, so the call was not sent.";
/// The same call fails the same way again, so this does not say to try again. Studio links the
/// `Settings → …` path to that page where it shows a delivery question.
const CODING_NOT_SENDABLE: &str = "Hamster cannot run the built-in coding session on this installation's model. Connect a coding subscription in Settings → Personal → Inference, or ask the people who run this Hamster installation to choose another model.";

/// Refuses, before a permit is reserved, a call the hosted transport cannot send.
fn sendable(model: &SharedModel, request: &ModelRequest) -> ModelResult<()> {
    let (provider, model_id) = (model.provider(), model.model_id());
    if hosted_transport(provider).is_none() || !request.headers.is_empty() {
        tracing::warn!(provider, "hosted model call has no supported transport");
        return Err(budgets::error(NO_TRANSPORT));
    }
    // A route the sandbox's model relay does not carry is refused inside the sandbox with a
    // bare 403: say what happened before reserving.
    if !relayable(provider, model_id) {
        tracing::warn!(
            provider,
            model = model_id,
            "hosted model route is not relayed"
        );
        return Err(budgets::error(NOT_RELAYED));
    }
    Ok(())
}

/// The relay configuration [`configure`] validated, when this process sends hosted calls.
pub(crate) fn relay_config() -> Option<&'static Config> {
    CONFIG.get().and_then(Option::as_ref)
}

/// Who reserves a hosted call's permit.
#[derive(Clone, Copy)]
enum Reservation<'a> {
    /// The Adam turn the call belongs to ([`budgets::execute`]).
    Turn,
    /// The built-in coding session, outside any Adam turn: its own client reserves in
    /// Studio's `coding` budget class. `chosen`: Studio named the model, so it checks the
    /// call against the team's current choice.
    Coding {
        studio: &'a crate::client::StudioClient,
        chosen: bool,
    },
}

/// Why a call of the built-in coding session did not start or did not finish.
#[derive(Debug)]
pub(crate) enum CodingFailure {
    /// Nothing was sent: Studio, the sandbox relay or the broker could not take the call
    /// now. The same request may be sent again later. The sentence says which one.
    Unavailable(String),
    /// Studio refused the call, or it failed. Studio's typed refusals keep their reason
    /// ([`ModelError::AdmissionRefused`]); Studio's 402 (no credit left) is an
    /// [`ModelError::ApiCall`] with status 402.
    Failed(ModelError),
}

/// One hosted call of the built-in coding session (`native_coding`): reserved by `client`
/// with `class: "coding"`, then sent through the relay in `config` as a turn's call is.
/// Nothing is waited out here: the session waits, visibly, and sends again.
pub(crate) async fn coding_stream(
    config: &Config,
    client: &crate::client::StudioClient,
    model: &SharedModel,
    request: &ModelRequest,
    bytes: &[u8],
    chosen: bool,
) -> Result<ModelStream, CodingFailure> {
    // Checked before a permit is reserved, as `stream` does. The cause stays in the log: the
    // session gives this message to the member as it is.
    sendable(model, request).map_err(|cause| {
        tracing::warn!(%cause, "the built-in coding session cannot send its call");
        CodingFailure::Failed(budgets::error(CODING_NOT_SENDABLE))
    })?;
    let scope = client.broker_scope();
    reserve_and_send_with(
        config,
        model,
        request,
        &scope,
        bytes,
        Reservation::Coding {
            studio: client,
            chosen,
        },
    )
    .await
    .map_err(coding_failure)
}

/// Keeps why a call failed. `native_coding::hosted::classify` says a lasting reason in words
/// for the person who reads the session.
fn coding_failure(attempt: Attempt) -> CodingFailure {
    let error = match attempt {
        Attempt::Unavailable(error) => return CodingFailure::Unavailable(error.to_string()),
        Attempt::RateLimited { limiter, asked, .. } => {
            crate::model_rate_limit::exhausted(limiter, asked)
        }
        Attempt::Brief { reason, .. } => person_refusal(reason, brief_sentence(reason)),
        Attempt::Failed(error) => error,
    };
    CodingFailure::Failed(error)
}

/// The session sends these calls again, so the text needs no step for the person yet.
fn brief_sentence(reason: &str) -> &'static str {
    match reason {
        "team_model_busy" => "The model is busy.",
        // The broker gives this class also when it could not get its own credential.
        "team_model_provider_problems" => {
            "The model provider is having problems, or this installation cannot sign in to it."
        }
        _ => "The model provider did not accept the call.",
    }
}

fn coding_reservation_error(error: anyhow::Error) -> Attempt {
    if studio_unavailable(&error) {
        return reservation_error(error);
    }
    Attempt::Failed(coding_refusal(error))
}

/// Studio's refusal of a coding reservation. Kept as a `studio` status so the session can
/// tell the person: 402, the organization has no credit left; an uncoded 403, a newer
/// session or generation replaced this one, or the reservation is not one Studio takes.
/// Any other answer reads as a turn's does.
pub(crate) fn coding_refusal(error: anyhow::Error) -> ModelError {
    if let Some(refused) = error.downcast_ref::<crate::client::CapabilityError>()
        && (refused.status.as_u16() == 402
            || (refused.status.as_u16() == 403 && refused.code.is_none()))
    {
        tracing::warn!(error = %format!("{error:#}"), "coding model reservation refused");
        return ModelError::ApiCall {
            provider: "studio".into(),
            status: refused.status.as_u16(),
            message: refused.message.clone(),
            body: String::new(),
            data: None,
            retryable: Some(false),
        };
    }
    budgets::studio_error(error)
}

async fn reserve_and_send(
    config: &Config,
    model: &SharedModel,
    request: &ModelRequest,
    scope: &Value,
    bytes: &[u8],
) -> Result<ModelStream, Attempt> {
    reserve_and_send_with(config, model, request, scope, bytes, Reservation::Turn).await
}

async fn reserve_and_send_with(
    config: &Config,
    model: &SharedModel,
    request: &ModelRequest,
    scope: &Value,
    bytes: &[u8],
    reservation: Reservation<'_>,
) -> Result<ModelStream, Attempt> {
    let provider = if model.provider() == "openai-compatible.responses" {
        "openai.responses"
    } else {
        model.provider()
    };
    let mut observation =
        crate::telemetry::inference::Observation::new(provider, model.model_id(), scope);
    let call = uuid::Uuid::new_v4().to_string();
    let mut args = json!({"scope":scope,"hostedBroker":true,"callId":call,"requestHash":format!("{:x}",Sha256::digest(bytes)),"provider":provider,"modelId":model.model_id(),"inputBytes":bytes.len(),"inputTokens":null,"requestedOutputTokens":requested_output_tokens(request)});
    let client = config.client.clone();
    let reserved = match reservation {
        Reservation::Turn => budgets::execute("budget.reserve", args)
            .await
            .map_err(reservation_error)?,
        Reservation::Coding { studio, chosen } => {
            args["class"] = json!("coding");
            if chosen {
                args["codingModel"] = json!(true);
            }
            studio
                .execute("budget.reserve", args)
                .await
                .map_err(coding_reservation_error)?
        }
    };
    let receipt: Receipt =
        serde_json::from_value(reserved).map_err(|_| Attempt::Failed(invalid_receipt()))?;
    validate_receipt(&receipt, &call, bytes.len()).map_err(Attempt::Failed)?;
    observation.admitted(&call);
    // Sending consumes the request, and a broker 503 sends again with a fresh permit, so
    // only an admitted reservation pays for a copy.
    let mut request = request.clone();
    request.max_output_tokens = Some(receipt.output_tokens);
    let abort = CancelToken::any(request.abort.clone());
    request.abort = Some(abort.clone());
    let auth = ModelAuth::Source(Arc::new(PermitSource(receipt.call_permit)));
    let traceparent = observation.traceparent();
    let remote: SharedModel = match hosted_transport(model.provider()) {
        Some(Transport::ChatCompletions) => {
            let provider = model.provider().trim_end_matches(".chat");
            let mut remote = OpenAiChatModel::new(model.model_id(), auth)
                .with_provider(model.provider(), provider)
                .with_base_url(format!("{}/{provider}/v1", config.url))
                .with_http_client(client)
                .with_header("traceparent", traceparent.clone());
            if !config.service.is_empty() {
                remote = remote.with_header(
                    "x-model-service-authorization",
                    format!("Bearer {}", config.service),
                );
            }
            Arc::new(remote)
        }
        Some(Transport::Responses) => {
            let mut remote = OpenAiResponsesModel::new(model.model_id(), auth)
                .with_base_url(format!("{}/openai/v1", config.url))
                .with_http_client(client)
                .with_header("traceparent", traceparent.clone());
            if model.provider() == "openai-compatible.responses" {
                remote = remote.with_header(crate::model_relay::ENDPOINT_CAPABLE, "1");
            }
            if !config.service.is_empty() {
                remote = remote.with_header(
                    "x-model-service-authorization",
                    format!("Bearer {}", config.service),
                );
            }
            Arc::new(remote)
        }
        Some(Transport::Messages) => {
            let mut remote = AnthropicModel::new(model.model_id(), auth)
                .with_base_url(format!("{}/anthropic/v1", config.url))
                .with_http_client(client)
                .with_header("traceparent", traceparent.clone());
            if !config.service.is_empty() {
                remote = remote.with_header(
                    "x-model-service-authorization",
                    format!("Bearer {}", config.service),
                );
            }
            Arc::new(remote)
        }
        Some(Transport::Gemini) => {
            let mut remote = GoogleModel::new(model.model_id(), auth)
                .with_vertex_base_url(format!("{}/google/v1", config.url))
                .with_http_client(client)
                .with_header("traceparent", traceparent.clone());
            if !config.service.is_empty() {
                remote = remote.with_header(
                    "x-model-service-authorization",
                    format!("Bearer {}", config.service),
                );
            }
            Arc::new(remote)
        }
        // `sendable` refuses such a model before the reservation.
        None => return Err(Attempt::Failed(budgets::error(NO_TRANSPORT))),
    };
    let deadline = Duration::from_millis(receipt.policy.deadline_unix_ms.saturating_sub(now_ms()));
    let (personal_connection, personal_model) =
        (receipt.personal_connection, receipt.personal_model);
    let stream = send(remote, request, &abort, deadline)
        .await
        .map_err(|attempt| owned_failure(attempt, personal_connection, personal_model))?;
    observation.headers();
    Ok(observation.stream(stream))
}

/// Sends one admitted call. No replay of its permit: the broker owns single admission
/// and wire accounting.
///
/// Once response headers arrive the broker has the call, so a body that breaks off (the
/// connection drops, or the broker interrupts it: an unknown upstream outcome, a
/// revocation, the deadline, or an output overrun at a broker from before it ended such a
/// reply as a length finish) leaves its outcome unknown here. Adam
/// reads a broken body as a retryable network error, which its harness would send again
/// as the same call; the stream states the effect instead ([`outcome_unknown_error`]),
/// like the marked 502 in [`broker_error`], so the harness reissues the step with a new
/// reservation. A failure the provider reported itself arrives as its own event (the
/// broker forwards it and ends the body cleanly) and keeps the provider's classification:
/// the harness retries an overload, and reissues a failure nobody classified, in a
/// conversation and in a task run alike. A Google continuation Adam could not send was
/// done and is never made again ([`continuation_error`]). Connect failures are tracked
/// per call via [`CALL_CONNECT_FAILED`] on the pooled [`Config::client`].
async fn send(
    remote: SharedModel,
    request: ModelRequest,
    abort: &CancelToken,
    deadline: Duration,
) -> Result<ModelStream, Attempt> {
    use futures::StreamExt;
    let connect_failed = Arc::new(AtomicBool::new(false));
    let stream = CALL_CONNECT_FAILED
        .scope(connect_failed.clone(), async {
            tokio::select! {
                biased;
                _ = abort.cancelled() => Err(ModelError::Aborted),
                _ = tokio::time::sleep(deadline) => {
                    abort.cancel();
                    Err(ModelError::Aborted)
                }
                result = remote.stream(request) => crate::model_answer::kept(result),
            }
        })
        .await
        .map_err(|error| broker_error(error, !connect_failed.load(Ordering::SeqCst)))?;
    Ok(Box::pin(stream.map(move |part| match part {
        Err(error @ ModelError::Network { .. }) => {
            tracing::warn!(%error, "hosted model stream interrupted");
            Err(outcome_unknown_error())
        }
        Ok(ModelStreamPart::Error {
            error_type: Some(kind),
            message,
        }) if kind.starts_with("CONTINUATION_") => {
            tracing::warn!(%kind, %message, "hosted Google continuation not sent");
            Err(continuation_error())
        }
        part => part,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budgets::RESERVATION_FAILED;

    mod provider_table;

    #[test]
    fn a_long_lasting_failure_names_a_personal_provider_or_model() {
        for (class, connection, model, expected) in [
            ("credit", false, false, "team_model_out_of_credit"),
            ("credit", false, true, "team_model_out_of_credit"),
            ("credit", true, false, "personal_model_out_of_credit"),
            ("key", false, true, "team_model_key_invalid"),
            ("key", true, true, "personal_model_key_invalid"),
            ("model_not_found", false, false, "team_model_not_offered"),
            ("model_not_found", false, true, "personal_model_not_offered"),
            ("model_not_found", true, false, "personal_model_not_offered"),
        ] {
            let error = ModelError::ApiCall {
                provider: "openrouter.chat".into(),
                status: 502,
                message: "denied".into(),
                body: String::new(),
                data: Some(json!({"error":{"type":"model_broker_error","class":class}})),
                retryable: None,
            };
            let Attempt::Failed(ModelError::AdmissionRefused { reason, .. }) =
                owned_failure(broker_error(error, true), connection, model)
            else {
                panic!("{class} should fail at once");
            };
            assert_eq!(reason, expected, "{class} {connection} {model}");
        }
    }

    /// A conversation that does not fit is not a model out of reach: nothing is sent again, and
    /// the harness and the coding session each learn what happened.
    #[test]
    fn a_request_over_the_models_context_is_not_retried_and_says_so() {
        use adam_harness::model_call_error::{ModelCallRecovery, describe_model_call_failure};
        let answer = |code: Value| ModelError::ApiCall {
            provider: "openai-compatible".into(),
            status: 502,
            message: "Model request denied or unavailable.".into(),
            body: String::new(),
            data: Some(json!({"error":{
                "type":"model_broker_error","class":"other","code":code}})),
            retryable: None,
        };
        for own in [false, true] {
            let over = || {
                let attempt = broker_error(answer(json!("context_length_exceeded")), true);
                let Attempt::Failed(error) = owned_failure(attempt, own, own) else {
                    panic!("an over-long request should fail at once");
                };
                error
            };
            assert_eq!(
                crate::native_coding::hosted::classify(over()),
                crate::native_coding::hosted::Failure::TooLarge
            );
            let failure = describe_model_call_failure(&over().into());
            assert_eq!(failure.code.as_str(), "conversation_too_long");
            assert_eq!(failure.recovery, ModelCallRecovery::Stop);
        }
        // An older broker names no code: the answer stays a brief provider error.
        assert!(matches!(
            broker_error(answer(Value::Null), true),
            Attempt::Brief {
                reason: "team_model_unreachable",
                ..
            }
        ));
    }

    /// The broker's own billing refusals end the call at once, each with its own reason. A 403
    /// from a broker that names no class, or another one, stays the plain error it was.
    #[test]
    fn a_billing_refusal_names_credit_or_ended_billing_and_is_not_retried() {
        use adam_harness::model_call_error::{ModelCallErrorClass, classify_model_call_error};
        let refused = |status, class: Value| {
            broker_error(
                ModelError::ApiCall {
                    provider: "openrouter.chat".into(),
                    status,
                    message: "denied".into(),
                    body: String::new(),
                    data: Some(json!({"error":{"type":"model_broker_error","class":class}})),
                    retryable: None,
                },
                true,
            )
        };
        for (status, class, reason) in [
            (402, "billing", "installation_model_billing"),
            (403, "billing_ended", "installation_billing_ended"),
        ] {
            let Attempt::Failed(error) = refused(status, json!(class)) else {
                panic!("{class} should fail at once");
            };
            let ModelError::AdmissionRefused { reason: named, .. } = &error else {
                panic!("{class} should be a refusal: {error}");
            };
            assert_eq!(named, reason);
            assert_ne!(
                classify_model_call_error(&HarnessError::from(error)),
                ModelCallErrorClass::Retry
            );
        }
        for (status, class) in [
            (403, Value::Null),
            (403, json!("billing")),
            (502, json!("billing_ended")),
        ] {
            assert!(matches!(
                refused(status, class),
                Attempt::Failed(ModelError::ApiCall { .. })
            ));
        }
    }

    /// The broker's own 429 says when running calls hold the credit. From a broker that names
    /// no class it reads as a full share, as before; the provider's own limit stays its own.
    #[test]
    fn a_429_tells_held_credit_from_a_full_share_and_from_the_provider() {
        use crate::model_rate_limit::Limiter;
        for (error, expected) in [
            (
                json!({"type":"model_broker_error","class":"credit_held"}),
                Limiter::Credit,
            ),
            (json!({"type":"model_broker_error"}), Limiter::Broker),
            (
                json!({"type":PROVIDER_RATE_LIMITED,"class":"busy"}),
                Limiter::Provider,
            ),
        ] {
            let refused = ModelError::ApiCall {
                provider: "openrouter.chat".into(),
                status: 429,
                message: "denied".into(),
                body: String::new(),
                data: Some(json!({ "error": error })),
                retryable: None,
            };
            let Attempt::RateLimited { limiter, .. } = broker_error(refused, true) else {
                panic!("a 429 is waited out: {error}");
            };
            assert_eq!(limiter, expected, "{error}");
        }
    }

    #[test]
    fn a_long_lasting_class_is_not_retried_and_an_old_broker_502_stays_retryable() {
        use adam_harness::model_call_error::{ModelCallErrorClass, classify_model_call_error};
        let credit = ModelError::ApiCall {
            provider: "openai.responses".into(),
            status: 502,
            message: "denied".into(),
            body: String::new(),
            data: Some(json!({"error":{"type":"model_broker_error","class":"credit"}})),
            retryable: None,
        };
        let Attempt::Failed(error) = broker_error(credit, true) else {
            panic!("credit should fail at once");
        };
        let harness = HarnessError::from(error);
        assert_ne!(
            classify_model_call_error(&harness),
            ModelCallErrorClass::Retry
        );
        let old = ModelError::ApiCall {
            provider: "openai.responses".into(),
            status: 502,
            message: "denied".into(),
            body: String::new(),
            data: Some(json!({"error":{"type":"model_broker_error"}})),
            retryable: None,
        };
        let Attempt::Failed(error) = broker_error(old, true) else {
            panic!("an old 502 stays a provider error");
        };
        assert_eq!(
            classify_model_call_error(&HarnessError::from(error)),
            ModelCallErrorClass::Retry
        );
        let brief = ModelError::ApiCall {
            provider: "openai.responses".into(),
            status: 502,
            message: "denied".into(),
            body: String::new(),
            data: Some(json!({"error":{"type":"model_broker_error","class":"provider"}})),
            retryable: None,
        };
        assert!(matches!(broker_error(brief, true), Attempt::Brief { .. }));
    }

    /// A call that did not start states that nothing reached the provider and that the
    /// same call does not succeed now, so Adam's harness neither retries nor reissues it.
    fn not_started(error: &ModelError) -> bool {
        matches!(
            error,
            ModelError::CallFailed {
                effect: FailureEffect::None,
                retryable: false,
                ..
            }
        )
    }
    use wiremock::{Mock, MockServer, Respond, ResponseTemplate, matchers::path};

    /// Every provider [`stream`] accepts is sent on a route the sandbox's model relay
    /// carries. On Foundry (15 December 2026) `openai.chat`, a Delivery model on an
    /// OpenAI-compatible endpoint, was not, and each such delivery failed on its first call.
    #[test]
    fn every_hosted_provider_route_is_relayed() {
        for provider in [
            "openai.responses",
            "openai.chat",
            "openai-compatible.responses",
            "anthropic.messages",
            "openrouter.chat",
            "tuara.chat",
        ] {
            assert!(
                relayable(provider, "any/model"),
                "{provider} is not relayed"
            );
        }
        for model in ["gemini-4-hydrogen", "gemini-4-carbon", "gemini-4-argon"] {
            assert!(relayable("google.vertex.chat", model), "{model}");
        }
        assert!(!relayable("google.vertex.chat", "gemini-other"));
        assert!(!relayable("codex.responses", "gpt"));
    }

    /// A call the relay would turn away is not reserved or sent, and says it did not start,
    /// so the person reads that Hamster stopped it, not that the model refused.
    #[tokio::test]
    async fn an_unrelayed_route_fails_as_not_started() {
        let model: SharedModel = Arc::new(
            GoogleModel::new("gemini-other", ModelAuth::ApiKey("unused".into()))
                .with_vertex_base_url("https://unused.example/google/v1"),
        );
        let error = stream(model, ModelRequest::default(), json!({}), vec![])
            .await
            .err()
            .expect("an unrelayed route is refused before it is sent");
        assert!(not_started(&error), "{error:?}");
        use adam_harness::model_call_error::describe_model_call_failure;
        use adam_protocol::FailureCode;
        let reported = |error: ModelError| {
            describe_model_call_failure(&adam_harness::HarnessError::from(error)).code
        };
        assert_eq!(reported(error), FailureCode::ModelCallNotStarted);
        // A relay's bare 403 is not the model refusing: it is a rejected call with its status.
        let relay_rejection = ModelError::ApiCall {
            provider: "openai.chat".into(),
            status: 403,
            message: "HTTP 403".into(),
            body: String::new(),
            data: None,
            retryable: None,
        };
        let rejected =
            describe_model_call_failure(&adam_harness::HarnessError::from(relay_rejection));
        assert_eq!(rejected.code, FailureCode::ModelCallRejected);
        assert_eq!(rejected.upstream_status, Some(403));
    }

    #[test]
    fn native_web_search_selection_reaches_each_provider_and_off_adds_nothing() {
        for (provider, wire_type) in [
            ("openai", "web_search"),
            ("anthropic", "web_search_20250305"),
            ("openrouter", "openrouter:web_search"),
        ] {
            let mut selection =
                adam::ModelSelection::from(adam::StaticModel::Id("mock/model".into()));
            select_web_search(&mut selection, provider, false);
            assert!(selection.model_options.is_none());
            select_web_search(&mut selection, provider, true);
            let options = selection.model_options.unwrap().provider_options.unwrap();
            let mut request = ModelRequest {
                tools: vec![adam::model::ToolSpec::Function {
                    name: "search_web".into(),
                    description: None,
                    strict: None,
                    input_schema: json!({"type":"object"}).as_object().unwrap().clone(),
                    provider_options: None,
                }],
                provider_options: Some(
                    options
                        .into_iter()
                        .map(|(k, v)| (k, Value::Object(v)))
                        .collect(),
                ),
                ..ModelRequest::default()
            };
            let mut tool_free = request.clone();
            tool_free.tools.clear();
            apply_selected_output(&mut tool_free);
            assert!(
                tool_free.tools.is_empty(),
                "{provider}: utility calls must stay tool-free"
            );
            assert!(tool_free.provider_options.is_none());
            apply_selected_output(&mut request);
            assert!(request.provider_options.is_none());
            assert_eq!(
                request.tools.len(),
                if provider == "openrouter" { 2 } else { 1 },
                "OpenRouter retains an executable function fallback"
            );
            let body = match provider {
                "anthropic" => AnthropicModel::new("claude-test", "unused")
                    .build_body(&request)
                    .unwrap(),
                "openrouter" => OpenAiChatModel::new("any/model", "unused")
                    .build_body(&request)
                    .unwrap(),
                _ => OpenAiResponsesModel::new("gpt-test", "unused")
                    .build_body(&request)
                    .unwrap(),
            };
            let native_index = usize::from(provider == "openrouter");
            assert_eq!(body["tools"][native_index]["type"], wire_type);
            if provider == "openrouter" {
                assert_eq!(body["tools"][0]["function"]["name"], "search_web");
                assert_eq!(
                    body["tools"][native_index]["parameters"],
                    json!({"engine":"exa","max_results":10,"max_characters":1000,"max_uses":20})
                );
            }
            if provider == "anthropic" {
                assert_eq!(body["tools"][0]["max_uses"], 20);
            }
        }
        assert!(crate::web_research::native_tool("vertex", true).is_none());
    }

    #[test]
    fn a_call_without_a_limit_asks_for_room_to_reason_and_answer() {
        let unlimited = ModelRequest::default();
        assert_eq!(requested_output_tokens(&unlimited), 16_384);
        let named = |tokens| ModelRequest {
            max_output_tokens: Some(tokens),
            ..ModelRequest::default()
        };
        assert_eq!(requested_output_tokens(&named(1_800)), 1_800);
        assert_eq!(requested_output_tokens(&named(1_000_000)), 64_000);
    }

    #[test]
    fn a_call_asks_for_the_output_its_model_selection_was_sized_for() {
        let mut selection = adam::ModelSelection::from(adam::StaticModel::Id("mock/model".into()));
        ask_for_output(&mut selection, 32_768);
        let options = selection.model_options.unwrap().provider_options.unwrap();
        let mut request = ModelRequest {
            provider_options: Some(
                options
                    .into_iter()
                    .map(|(namespace, values)| (namespace, serde_json::Value::Object(values)))
                    .collect(),
            ),
            ..ModelRequest::default()
        };
        // Until it is applied, the request names no limit of its own.
        assert_eq!(requested_output_tokens(&request), 16_384);
        apply_selected_output(&mut request);
        assert_eq!(requested_output_tokens(&request), 32_768);
        // Nothing of this agent's namespace is left for a provider to read.
        assert!(request.provider_options.is_none());
        assert_eq!(take_selected_output(&mut request), None);
    }

    /// The two ways an agent reaches Studio for a model call's admission: the host
    /// runtime's broker route, and a sandboxed runtime's conversation operations route.
    #[derive(Clone, Copy, Debug)]
    enum Route {
        Host,
        Operations,
    }
    impl Route {
        fn path(self) -> &'static str {
            match self {
                Route::Host => "/internal/agent/broker",
                Route::Operations => "/internal/agent/conversations/conversation/operations",
            }
        }
        /// The client this route calls through ([`budgets::execute_on`]).
        fn client(
            self,
            operations: &crate::client::StudioClient,
        ) -> Option<&crate::client::StudioClient> {
            match self {
                Route::Host => None,
                Route::Operations => Some(operations),
            }
        }
    }

    /// The Studio test environment both routes use, pointed at `studio`, and the client of
    /// the operations route.
    async fn studio_environment(
        studio: &MockServer,
    ) -> (
        crate::budgets::smoke::StudioEnvironment,
        crate::client::StudioClient,
    ) {
        let environment = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
        let operations = crate::client::StudioClient::for_tests_at(&format!("{}/", studio.uri()));
        (environment, operations)
    }

    /// Studio's answer to an admission call it refused with `code`.
    fn coded_refusal(code: &str, error: &str) -> Value {
        json!({"error": error, "code": code, "retryable": false})
    }

    /// A JSON file of the web app's, which its tests and these share.
    fn web_file(path: &str) -> Value {
        let file = format!("{}/../studio/web/{path}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    #[test]
    fn studio_has_reader_sentences_for_harness_failures() {
        use adam_protocol::FailureCode::*;

        let table = web_file("src/turn-failures.json");
        for code in [
            SessionEffectOutcomeUnknown,
            ModelReplyEmpty,
            ModelCallOutcomeUnknown,
            ModelCallUnavailable,
            ModelCallFailed,
            ModelReplyUnusable,
            ModelReplyFiltered,
            ModelCallNotStarted,
            ModelRequestRefused,
            ConversationTooLong,
            ModelContextTooSmall,
            ModelCallRejected,
            ModelConfigurationInvalid,
            ModelAccessRefused,
            ModelChoiceFailed,
            SandboxFilesNotWritten,
        ] {
            match code {
                SessionEffectOutcomeUnknown
                | ModelReplyEmpty
                | ModelCallOutcomeUnknown
                | ModelCallUnavailable
                | ModelCallFailed
                | ModelReplyUnusable
                | ModelReplyFiltered
                | ModelCallNotStarted
                | ModelRequestRefused
                | ConversationTooLong
                | ModelContextTooSmall
                | ModelCallRejected
                | ModelConfigurationInvalid
                | ModelAccessRefused
                | ModelChoiceFailed
                | SandboxFilesNotWritten => {}
            }
            let row = &table["failures"][code.as_str()];
            assert!(
                row["reason"].is_string() && row["next"].is_string(),
                "{code:?}"
            );
        }
    }

    /// Studio admits a reservation: a receipt for the call it was asked for.
    struct Admit;
    impl Respond for Admit {
        fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            ResponseTemplate::new(200).set_body_json(json!({
                "callId": body["arguments"]["callId"], "callPermit": "p".repeat(64),
                "connectionId": uuid::Uuid::new_v4(), "connectionRevision": 1,
                "outputTokens": 512, "outputBytes": 4096,
                "policy": {"kind": "bounded_calls", "deadlineUnixMs": now_ms() + 60_000,
                    "maxInputBytes": 4096, "maxOutputBytes": 4096},
            }))
        }
    }

    /// Studio's typed refusals reach the person by their code, on both routes: Adam's
    /// `turn.failed` carries `personFacingReason`. An earlier Studio's uncoded sentence passes
    /// on as written, with no reason. Any other refusal, whatever Studio wrote, reads as the
    /// agent's own sentence with no reason. Nothing is waited out and
    /// no provider call is sent.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
    async fn only_studios_coded_refusals_reach_the_person_on_both_routes() {
        use adam_harness::model_call_error::extract_model_call_error_details;
        const MESSAGE: &str = "Studio's sentence, which only the agent's log keeps.";
        let studio = MockServer::start().await;
        let provider = MockServer::start().await;
        let (_environment, operations) = studio_environment(&studio).await;
        let remote: SharedModel = Arc::new(
            AnthropicModel::new("claude-test", ModelAuth::ApiKey("fixture".into()))
                .with_base_url(format!("{}/anthropic/v1", provider.uri())),
        );
        let mut cases: Vec<(&str, u16, Value, Option<&str>, &str)> = Vec::new();
        for code in crate::client::ADMISSION_REASONS {
            for capability in ["budget.policy", "budget.reserve"] {
                cases.push((
                    capability,
                    409,
                    coded_refusal(code, MESSAGE),
                    Some(*code),
                    "",
                ));
            }
        }
        // A Studio before studio-agent-api level 3 answers with an uncoded sentence (main's
        // `AppError::Conflict` body): an earlier Studio sentence passes on as written, as it
        // did before; any other uncoded text does not.
        for sentence in crate::client::EARLIER_STUDIO_SENTENCES.iter().copied() {
            cases.push((
                "budget.reserve",
                409,
                json!({ "error": sentence }),
                None,
                sentence,
            ));
        }
        cases.extend([
            (
                "budget.reserve",
                409,
                json!({"error": "Reload the changed connection."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                409,
                coded_refusal("unknown", MESSAGE),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                400,
                json!({"error": "The request is missing its scope."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                401,
                json!({"error": "Sign in to continue."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                404,
                json!({"error": "The requested item was not found."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                403,
                json!({"error": "You do not have access to this action."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.reserve",
                500,
                json!({"error": "The request could not be completed."}),
                None,
                RESERVATION_FAILED,
            ),
            (
                "budget.settle",
                409,
                coded_refusal("hosted_model_not_enrolled", MESSAGE),
                None,
                RESERVATION_FAILED,
            ),
        ]);
        for route in [Route::Host, Route::Operations] {
            for (capability, status, body, reason, fixed) in &cases {
                let case = format!("{route:?} {capability} {status} {body}");
                studio.reset().await;
                Mock::given(path(route.path()))
                    .respond_with(ResponseTemplate::new(*status).set_body_json(body))
                    .expect(1)
                    .mount(&studio)
                    .await;
                let attempts = std::cell::Cell::new(0);
                let result: ModelResult<ModelStream> = wait_out_unavailability(None, || {
                    attempts.set(attempts.get() + 1);
                    let remote = &remote;
                    let args = json!({"scope": operations.broker_scope()});
                    let client = route.client(&operations);
                    async move {
                        budgets::execute_on(client, capability, args)
                            .await
                            .map_err(reservation_error)?;
                        remote
                            .stream(ModelRequest::default())
                            .await
                            .map_err(Attempt::Failed)
                    }
                })
                .await;
                let Err(error) = result else {
                    panic!("{case}: Studio's refusal admitted the call");
                };
                assert_eq!(attempts.get(), 1, "{case}");
                studio.verify().await;
                if let Route::Host = route {
                    let requests = studio.received_requests().await.unwrap();
                    let assertion = requests[0].headers["x-system-broker-assertion"]
                        .to_str()
                        .unwrap();
                    let claims = crate::session_proof::decode_callback(
                        assertion,
                        &std::env::var("ADAM_STUDIO_SERVICE_SECRET").unwrap(),
                    );
                    assert_eq!(claims["capability"], *capability, "{case}");
                    assert_eq!(claims["application_revision"], "budget-fixture");
                }
                assert!(provider.received_requests().await.unwrap().is_empty());
                let error = HarnessError::from(error);
                let details = extract_model_call_error_details(&error);
                match reason {
                    Some(code) => {
                        assert_eq!(
                            details.get("personFacingReason"),
                            Some(&json!(code)),
                            "{case}"
                        );
                        assert_eq!(details.get("retryable"), Some(&json!(false)), "{case}");
                        assert_eq!(
                            classify_model_call_error(&error),
                            ModelCallErrorClass::Recoverable,
                            "{case}"
                        );
                    }
                    None => {
                        assert!(
                            !details.contains_key("personFacingReason"),
                            "{case}: {details:?}"
                        );
                        assert!(!details.contains_key("retryable"), "{case}: {details:?}");
                        assert_eq!(error.error_message(), *fixed, "{case}");
                    }
                }
            }
        }
    }

    /// Studio down for one reservation, with an empty 504 or a proxy's HTML 502, is waited
    /// out within the model call's one wait on both routes. The next reservation is
    /// admitted and the provider gets exactly one call. The host route runs the whole
    /// `reserve_and_send`; the operations route runs the same reservation call
    /// (`budgets::execute_on`) and then the provider call.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
    async fn studio_down_for_a_reservation_is_waited_out_on_both_routes() {
        let studio = MockServer::start().await;
        let provider = MockServer::start().await;
        let (_environment, operations) = studio_environment(&studio).await;
        let config = Config::plain(provider.uri(), String::new());
        let model: SharedModel = Arc::new(
            AnthropicModel::new("claude-test", ModelAuth::ApiKey("fixture".into()))
                .with_base_url(format!("{}/anthropic/v1", provider.uri())),
        );
        let scope = operations.broker_scope();
        for route in [Route::Host, Route::Operations] {
            for (label, down) in [
                ("empty 504", ResponseTemplate::new(504)),
                (
                    "HTML 502",
                    ResponseTemplate::new(502)
                        .set_body_raw("<html><body>502 Bad Gateway</body></html>", "text/html"),
                ),
            ] {
                let case = format!("{route:?} {label}");
                studio.reset().await;
                provider.reset().await;
                Mock::given(path(route.path()))
                    .respond_with(down)
                    .up_to_n_times(1)
                    .with_priority(1)
                    .mount(&studio)
                    .await;
                Mock::given(path(route.path()))
                    .respond_with(Admit)
                    .with_priority(2)
                    .mount(&studio)
                    .await;
                Mock::given(path("/anthropic/v1/messages"))
                    .respond_with(ResponseTemplate::new(200).set_body_raw("", "text/event-stream"))
                    .mount(&provider)
                    .await;
                let result = wait_out_unavailability(None, || {
                    let (config, model, scope) = (&config, &model, &scope);
                    let client = route.client(&operations);
                    async move {
                        let Some(client) = client else {
                            return reserve_and_send(
                                config,
                                model,
                                &ModelRequest::default(),
                                scope,
                                b"{}",
                            )
                            .await;
                        };
                        budgets::execute_on(
                            Some(client),
                            "budget.reserve",
                            json!({"scope": scope, "callId": "call"}),
                        )
                        .await
                        .map_err(reservation_error)?;
                        model
                            .stream(ModelRequest::default())
                            .await
                            .map_err(Attempt::Failed)
                    }
                })
                .await;
                assert!(result.is_ok(), "{case}: {:?}", result.err());
                assert_eq!(studio.received_requests().await.unwrap().len(), 2, "{case}");
                assert_eq!(
                    provider.received_requests().await.unwrap().len(),
                    1,
                    "{case}"
                );
            }
        }
    }

    /// The broker answers 503 for two seconds, then serves the call. The wait-out reserves
    /// again on each attempt with a new call id but the same request hash, which is what
    /// lets Studio replace the earlier unclaimed reservation; the call then completes.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
    async fn a_two_second_broker_outage_is_waited_out_with_one_request_hash() {
        use futures::StreamExt;
        use wiremock::Request;
        // The fixture's opening, then the events that finish the message.
        let answer = [
            super::stream_fixture::OPENING,
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ]
        .concat();
        let studio = MockServer::start().await;
        let broker = MockServer::start().await;
        let _environment = studio_environment(&studio).await;
        // Studio admits every reservation for the call it names.
        Mock::given(path("/internal/agent/broker"))
            .respond_with(|request: &Request| {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                ResponseTemplate::new(200).set_body_json(json!({
                    "callId": body["arguments"]["callId"], "callPermit": "p".repeat(43),
                    "connectionId": uuid::Uuid::new_v4(), "connectionRevision": 1,
                    "outputTokens": 100, "outputBytes": 40_000,
                    "policy": {"kind": "bounded_calls", "deadlineUnixMs": now_ms() + 600_000,
                        "maxInputBytes": 1_048_576, "maxOutputBytes": 40_000}}))
            })
            .mount(&studio)
            .await;
        let started = std::time::Instant::now();
        Mock::given(path("/anthropic/v1/messages"))
            .respond_with(move |_: &Request| {
                if started.elapsed() < Duration::from_secs(2) {
                    ResponseTemplate::new(503).set_body_json(json!({"error":{
                        "message":"Model request denied or unavailable.","type":"unavailable"}}))
                } else {
                    ResponseTemplate::new(200).set_body_raw(answer.clone(), "text/event-stream")
                }
            })
            .mount(&broker)
            .await;
        let model: SharedModel = Arc::new(AnthropicModel::new(
            "claude-test",
            ModelAuth::ApiKey("fixture".into()),
        ));
        let config = Config::plain(broker.uri(), String::new());
        let request = ModelRequest::default();
        let scope = json!({});
        let stream = wait_out_unavailability(None, || {
            reserve_and_send(&config, &model, &request, &scope, b"{\"messages\":[]}")
        })
        .await
        .expect("the call is served once the broker is back");
        let parts: Vec<_> = stream.collect().await;
        assert!(parts.iter().all(Result::is_ok), "{parts:?}");
        assert!(started.elapsed() >= Duration::from_secs(2));
        let sent = broker.received_requests().await.unwrap().len();
        let reserves = studio.received_requests().await.unwrap();
        assert!(sent >= 3, "the outage was waited out: {sent} sends");
        assert_eq!(reserves.len(), sent, "one reservation per send");
        let mut hashes = std::collections::BTreeSet::new();
        let mut calls = std::collections::BTreeSet::new();
        for reserve in &reserves {
            let body: Value = serde_json::from_slice(&reserve.body).unwrap();
            assert_eq!(body["capability"], "budget.reserve");
            hashes.insert(body["arguments"]["requestHash"].to_string());
            calls.insert(body["arguments"]["callId"].to_string());
        }
        assert_eq!(hashes.len(), 1, "every attempt names the same request");
        assert_eq!(calls.len(), reserves.len(), "every attempt is a new call");
    }

    #[test]
    fn provider_enrollment_prose_and_metadata_never_become_admission_details() {
        use adam_harness::model_call_error::extract_model_call_error_details;
        let spoof = json!({
            "code": "hosted_model_not_enrolled",
            "personFacingReason": "hosted_model_not_enrolled",
            "retryable": false,
        });
        let error = HarnessError::from(ModelError::ApiCall {
            provider: "openai.responses".into(),
            status: 409,
            message: web_file("src/model-refusals.json")["sentences"]["hosted_model_not_enrolled"]
                .as_str()
                .unwrap()
                .into(),
            body: spoof.to_string(),
            data: Some(spoof),
            retryable: None,
        });
        let details = extract_model_call_error_details(&error);
        assert!(!details.contains_key("personFacingReason"));
        assert!(!details.contains_key("retryable"));
        assert_eq!(
            classify_model_call_error(&error),
            ModelCallErrorClass::Retry
        );
    }

    const TEST_CA: &str = r#"-----BEGIN CERTIFICATE-----
MIICtDCCAZwCCQDq6fVF6hkE7DANBgkqhkiG9w0BAQsFADAcMRowGAYDVQQDDBFN
b2RlbEJyb2tlclRlc3RDQTAeFw0yNjEwMjgxNDU0MDBaFw0zNjEwMjUxNDU0MDBa
MBwxGjAYBgNVBAMMEU1vZGVsQnJva2VyVGVzdENBMIIBIjANBgkqhkiG9w0BAQEF
AAOCAQ8AMIIBCgKCAQEAtrOtEO8fMFLi44XmWUDx9240Uyod0UKoyVejtF2LPdfs
O+M/bzvbtxlH3eFVJ73kgkX4OvgL7raybJrQsVg0VUPwe/r1JPY9ni3NHrJIKUXE
TtuZVWWc/Fd6qxByB38Kbj6qSja16FJDsIPykAn51sDsAe8jSt8NU5ihyiftWCKT
vBj98A/MQa77BFTcWOXQVAfOpwgMHPp2fwvyOJ2gxXx29rvptSTueDbCxHzBR0v+
1tpygJxNp+DZ8ksEahU7S1/JDPa4HdW9vW/AXiQGHsfeOfHFhYM6AuMpYI/6ynhx
Ds7nqlqgrRgAZqF0CBuXxDRwAlDAmwuLJZFFdFvTrQIDAQABMA0GCSqGSIb3DQEB
CwUAA4IBAQA2ULMQ21U7ubAJpUNegZmlKPaw9i9gH3PeDai+APnzMKjNwh9DWQCK
LyeZnUeaQ3dlU0JL/NIROLRMDz8PlEYNHnrsqEFcnXbbYBLiQhvjDT497kG+w75F
Ze/vkyeQKYDG0iA0e+WtNntss6wnvU/Aiuw8G4f82xnxDefU30haGb0t2vGOgeBx
8wwSdqcWkfJck8QrKM/W0tbPLHoc3aDDewvKd3dfFllWVbjL2kJfjbYn+1wkBwsv
xWi6JbJ11yn/Wm/NCWw7n1t5R6K2rpiEtozVXsudKSMmTih5vMiJkDseJBK635pN
6Hl8VVfK+X4V3dERkGSD0CGx3PdPUW/T
-----END CERTIFICATE-----
"#;
    #[test]
    fn endpoints_and_service_credentials_are_fixed_and_private() {
        assert!(
            Config::parse(
                "https://broker.internal/",
                "a".repeat(64),
                TEST_CA.as_bytes()
            )
            .is_ok()
        );
        for url in [
            "http://broker/",
            "https://user@broker/",
            "https://broker/path",
            "https://broker/?url=evil",
            "https://broker/#x",
        ] {
            assert!(Config::parse(url, "a".repeat(64), TEST_CA.as_bytes()).is_err());
        }
        assert!(Config::parse("https://broker/", "short".into(), TEST_CA.as_bytes()).is_err());
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "a".repeat(64)).unwrap();
        assert_eq!(read_service(file.path()).unwrap(), "a".repeat(64));
    }
    #[tokio::test]
    async fn direct_providers_never_read_as_a_missing_key() {
        let Err(error) = NoDirectProvider.resolve(None, None).await else {
            panic!("direct providers are disabled in hosted broker mode");
        };
        assert!(not_started(&error), "{error:?}");
        assert_eq!(
            error.to_string(),
            "Hosted models are served through the model broker; direct providers are disabled."
        );
    }
    #[tokio::test]
    async fn permits_are_real_bearers_with_no_retry_or_cancel_fallback() {
        let source = PermitSource("opaque-reservation-permit".into());
        let credential = source.resolve(None, None).await.unwrap();
        assert_eq!(credential.token, "opaque-reservation-permit");
        assert!(!source.retry_unauthorized(&credential));
        let abort = CancelToken::new();
        abort.cancel();
        assert!(source.resolve(None, Some(&abort)).await.is_err());
    }
    /// End to end within the agent: the broker answers the first call with its marked 502
    /// (the provider may have received it), through the real client on the host route and
    /// Adam's real conversation loop. The harness reissues the step, and the reissue is a
    /// new call to Studio: its own call ID, its own request hash and its own permit. The
    /// permit of the failed call is used once and never again, so Studio's accounting stays
    /// exact.
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
    async fn a_reissue_after_an_unknown_outcome_reserves_a_fresh_permit() {
        use super::stream_fixture::{FINISH, InstantClock, OPENING};
        use adam::model::LanguageModel;
        use adam_harness::{
            CompactionConfig, HarnessEmitFn, HarnessSession, SessionAgent, ToolLoopHarness,
            ToolLoopHarnessConfig,
        };
        /// A hosted model that reserves through Studio before each call, as `stream` does.
        struct Reserving {
            descriptor: SharedModel,
            config: Config,
        }
        impl LanguageModel for Reserving {
            fn provider(&self) -> &str {
                self.descriptor.provider()
            }
            fn model_id(&self) -> &str {
                self.descriptor.model_id()
            }
            fn stream(&self, request: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
                Box::pin(async move {
                    let scope = json!({});
                    let bytes = serde_json::to_vec(&request.messages).unwrap();
                    wait_out_unavailability(None, || {
                        reserve_and_send(&self.config, &self.descriptor, &request, &scope, &bytes)
                    })
                    .await
                })
            }
        }
        /// Studio admits each reservation with a permit of its own.
        struct AdmitEach;
        fn permit_for(call: &str) -> String {
            format!("{:x}", Sha256::digest(call.as_bytes()))
        }
        impl Respond for AdmitEach {
            fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let call = body["arguments"]["callId"].as_str().unwrap();
                ResponseTemplate::new(200).set_body_json(json!({
                    "callId": call, "callPermit": permit_for(call),
                    "connectionId": uuid::Uuid::new_v4(), "connectionRevision": 1,
                    "outputTokens": 512, "outputBytes": 4096,
                    "policy": {"kind": "bounded_calls", "deadlineUnixMs": now_ms() + 60_000,
                        "maxInputBytes": 65_536, "maxOutputBytes": 4096},
                }))
            }
        }
        let studio = MockServer::start().await;
        let broker = MockServer::start().await;
        let _environment = studio_environment(&studio).await;
        Mock::given(path(Route::Host.path()))
            .respond_with(AdmitEach)
            .mount(&studio)
            .await;
        Mock::given(path("/anthropic/v1/messages"))
            .respond_with(ResponseTemplate::new(502).set_body_json(
                json!({"error":{"message":"Model request outcome unknown.","type":OUTCOME_UNKNOWN}}),
            ))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&broker)
            .await;
        Mock::given(path("/anthropic/v1/messages"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(format!("{OPENING}{FINISH}"), "text/event-stream"),
            )
            .with_priority(2)
            .mount(&broker)
            .await;
        let model: SharedModel = Arc::new(Reserving {
            descriptor: Arc::new(
                AnthropicModel::new("claude-test", ModelAuth::ApiKey("fixture".into()))
                    .with_base_url(format!("{}/anthropic/v1", broker.uri())),
            ),
            config: Config::plain(broker.uri(), String::new()),
        });
        let mut config = ToolLoopHarnessConfig::new(
            RunMode::Conversation,
            Default::default(),
            Arc::new(move |_, _| {
                let model = model.clone();
                Box::pin(async move { Ok(model) })
            }),
        );
        let events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let emitted = events.clone();
        let emit: HarnessEmitFn = Arc::new(move |event, _| {
            emitted
                .lock()
                .unwrap()
                .push(serde_json::to_value(&event).unwrap());
            Box::pin(async { Ok(()) })
        });
        config.handle_event = Some(emit);
        config.clock = Arc::new(InstantClock);
        let harness = ToolLoopHarness::new(config);
        let mut context = adam::context::ContextContainer::new();
        context.set(&MODE_KEY, RunMode::Conversation);
        let session = HarnessSession {
            session_id: "conversation".into(),
            continuation_token: "conversation".into(),
            agent: SessionAgent {
                model_reference: Some(adam::model::reference_for_id("anthropic/claude-test")),
                ..Default::default()
            },
            compaction: CompactionConfig {
                threshold: 100_000,
                recent_window_size: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let input = adam_protocol::StepInput {
            message: Some(adam_protocol::UserContent::Text("hi".into())),
            ..Default::default()
        };
        adam::context::scoped(
            adam::context::share(context),
            harness.run_step(session, Some(input)),
        )
        .await
        .unwrap();

        // The turn finished without a failure event.
        let types: Vec<String> = events
            .lock()
            .unwrap()
            .iter()
            .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
            .collect();
        assert!(
            types.iter().any(|kind| kind == "turn.completed"),
            "{types:?}"
        );
        assert!(
            !types.iter().any(|kind| kind.ends_with(".failed")),
            "{types:?}"
        );

        // Two reservations: the failed call's and the reissue's, each its own call.
        let reservations: Vec<Value> = studio
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| {
                serde_json::from_slice::<Value>(&request.body).unwrap()["arguments"].clone()
            })
            .filter(|arguments| arguments["callId"].is_string())
            .collect();
        assert_eq!(reservations.len(), 2, "{reservations:?}");
        let calls: Vec<&str> = reservations
            .iter()
            .map(|arguments| arguments["callId"].as_str().unwrap())
            .collect();
        assert_ne!(calls[0], calls[1]);
        assert_ne!(
            reservations[0]["requestHash"], reservations[1]["requestHash"],
            "the reissue ends with a framework note, so it is a new request"
        );

        // The broker saw each permit once: the reissue did not use the failed call's permit.
        let sent = broker.received_requests().await.unwrap();
        assert_eq!(sent.len(), 2);
        let permits: Vec<String> = sent
            .iter()
            .map(|request| {
                request
                    .headers
                    .iter()
                    .map(|(_, value)| value.to_str().unwrap_or_default().to_owned())
                    .find(|value| calls.iter().any(|call| value.contains(&permit_for(call))))
                    .expect("the call carries a permit Studio issued")
            })
            .collect();
        assert!(permits[0].contains(&permit_for(calls[0])), "{permits:?}");
        assert!(permits[1].contains(&permit_for(calls[1])), "{permits:?}");
        assert_ne!(permits[0], permits[1]);
    }

    /// End to end within the agent: Studio's coded 409 on a reservation, through the real
    /// client on the host route and Adam's real conversation loop, becomes the
    /// `turn.failed` event Studio stores and the web app reads. Studio is a stub that
    /// answers with the body Studio's own test pins
    /// (`model_refusals_answer_their_code_and_sentence`).
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
    async fn a_coded_reservation_refusal_becomes_the_failed_turns_reason() {
        use adam::model::LanguageModel;
        use adam_harness::{
            CompactionConfig, HarnessEmitFn, HarnessSession, SessionAgent, ToolLoopHarness,
            ToolLoopHarnessConfig,
        };
        let fixture = web_file("tests/fixtures/failed-turns.json");
        let coded = &fixture["coded"];
        let reason = coded["data"]["details"]["personFacingReason"]
            .as_str()
            .unwrap();
        let sentence = web_file("src/model-refusals.json")["sentences"][reason].clone();
        /// A hosted model that reserves through Studio before each call, as `stream` does.
        struct Reserving {
            descriptor: SharedModel,
            config: Config,
        }
        impl LanguageModel for Reserving {
            fn provider(&self) -> &str {
                self.descriptor.provider()
            }
            fn model_id(&self) -> &str {
                self.descriptor.model_id()
            }
            fn stream(&self, request: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
                Box::pin(async move {
                    let scope = json!({});
                    wait_out_unavailability(None, || {
                        reserve_and_send(&self.config, &self.descriptor, &request, &scope, b"{}")
                    })
                    .await
                })
            }
        }
        let studio = MockServer::start().await;
        let provider = MockServer::start().await;
        let _environment = studio_environment(&studio).await;
        Mock::given(path(Route::Host.path()))
            .respond_with(
                ResponseTemplate::new(409)
                    .set_body_json(coded_refusal(reason, sentence.as_str().unwrap())),
            )
            .expect(1)
            .mount(&studio)
            .await;
        let model: SharedModel = Arc::new(Reserving {
            descriptor: Arc::new(
                AnthropicModel::new("claude-test", ModelAuth::ApiKey("fixture".into()))
                    .with_base_url(format!("{}/anthropic/v1", provider.uri())),
            ),
            config: Config::plain(provider.uri(), String::new()),
        });
        let mut config = ToolLoopHarnessConfig::new(
            RunMode::Conversation,
            Default::default(),
            Arc::new(move |_, _| {
                let model = model.clone();
                Box::pin(async move { Ok(model) })
            }),
        );
        let events = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let emitted = events.clone();
        let emit: HarnessEmitFn = Arc::new(move |event, _| {
            emitted
                .lock()
                .unwrap()
                .push(serde_json::to_value(&event).unwrap());
            Box::pin(async { Ok(()) })
        });
        config.handle_event = Some(emit);
        let harness = ToolLoopHarness::new(config);
        let mut context = adam::context::ContextContainer::new();
        context.set(&MODE_KEY, RunMode::Conversation);
        let session = HarnessSession {
            session_id: "conversation".into(),
            continuation_token: "conversation".into(),
            agent: SessionAgent {
                model_reference: Some(adam::model::reference_for_id("anthropic/claude-test")),
                ..Default::default()
            },
            compaction: CompactionConfig {
                threshold: 100_000,
                recent_window_size: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let input = adam_protocol::StepInput {
            message: Some(adam_protocol::UserContent::Text("hi".into())),
            ..Default::default()
        };
        adam::context::scoped(
            adam::context::share(context),
            harness.run_step(session, Some(input)),
        )
        .await
        .unwrap();
        studio.verify().await;
        assert!(provider.received_requests().await.unwrap().is_empty());
        let events = events.lock().unwrap();
        let failed = events
            .iter()
            .find(|event| event["type"] == "turn.failed")
            .unwrap_or_else(|| panic!("no failed turn: {events:?}"));
        // The web app's browser tests render this same event (`fixtures/failed-turns.json`,
        // `coded`): every field it has is the agent's own; the rest (ids, sequence, the
        // message and its copies) the web app never reads. The message is Studio's sentence.
        assert_eq!(failed["type"], coded["type"]);
        assert_eq!(failed["data"]["code"], coded["data"]["code"], "{failed}");
        for field in ["personFacingReason", "retryable"] {
            assert_eq!(
                failed["data"]["details"][field], coded["data"]["details"][field],
                "{field}: {failed}"
            );
        }
        assert_eq!(failed["data"]["message"], sentence, "{failed}");
        assert_eq!(
            events.last().unwrap()["type"],
            "session.waiting",
            "{events:?}"
        );
    }
    /// Before, any uncoded 4xx passed Studio's text to the person as the agent's error (also
    /// "Sign in to continue."). Now a coded refusal is `AdmissionRefused`, and an uncoded one
    /// passes on only when its text is exactly an earlier Studio sentence.
    #[test]
    fn an_uncoded_refusal_passes_only_an_earlier_studio_sentence_and_a_coded_one_is_admission_refused()
     {
        let refusal = |status: reqwest::StatusCode, message: &str, code: Option<&str>| {
            reservation_error(
                crate::client::CapabilityError {
                    capability: "budget.reserve".into(),
                    status,
                    message: message.into(),
                    code: code.map(str::to_owned),
                    retryable: code.map(|_| false),
                }
                .into(),
            )
        };
        // Adam names every `Config` error "Model provider API key missing".
        let earlier = crate::client::EARLIER_STUDIO_SENTENCES[0];
        let Attempt::Failed(uncoded) = refusal(reqwest::StatusCode::CONFLICT, earlier, None) else {
            panic!("a denied reservation was waited out");
        };
        assert!(not_started(&uncoded), "{uncoded:?}");
        assert_eq!(uncoded.to_string(), earlier);
        let Attempt::Failed(other) = refusal(
            reqwest::StatusCode::CONFLICT,
            "Reload the changed connection.",
            None,
        ) else {
            panic!("a denied reservation was waited out");
        };
        assert_eq!(other.to_string(), RESERVATION_FAILED);
        let Attempt::Failed(coded) = refusal(
            reqwest::StatusCode::CONFLICT,
            "Studio's sentence",
            Some("conversation_model_budget_used"),
        ) else {
            panic!("a coded refusal was waited out");
        };
        assert!(
            matches!(&coded, ModelError::AdmissionRefused { reason, retryable: false, .. } if reason == "conversation_model_budget_used"),
            "{coded:?}"
        );
        let Attempt::Failed(unreachable) = reservation_error(anyhow::anyhow!("connection reset"))
        else {
            panic!("an unclassified reservation failure was waited out");
        };
        assert!(not_started(&unreachable), "{unreachable:?}");
        assert_eq!(unreachable.to_string(), RESERVATION_FAILED);
        let Attempt::Failed(internal) = refusal(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            "Capability failed",
            None,
        ) else {
            panic!("a failed reservation was waited out");
        };
        assert_eq!(internal.to_string(), RESERVATION_FAILED);
        let Attempt::Failed(forbidden) = refusal(
            reqwest::StatusCode::FORBIDDEN,
            "You do not have access to this action.",
            None,
        ) else {
            panic!("a refused reservation was waited out");
        };
        assert_eq!(forbidden.to_string(), RESERVATION_FAILED);
    }
    #[tokio::test]
    async fn broker_deployment_faults_never_read_as_a_missing_key() {
        // This process never configures the broker.
        let Err(absent) = google_model("gemini-2.5-pro") else {
            panic!("an unconfigured broker built a model");
        };
        assert!(not_started(&absent), "{absent:?}");
        let call = |provider: &str| {
            let model: SharedModel =
                Arc::new(adam::model::MockModel::default().with_provider(provider));
            stream(model, ModelRequest::default(), json!({}), Vec::new())
        };
        let Err(absent) = call("anthropic.messages").await else {
            panic!("an unconfigured broker streamed");
        };
        assert!(not_started(&absent), "{absent:?}");
        assert_eq!(absent.to_string(), "Model broker is unavailable.");
        let Err(unsupported) = call("mock").await else {
            panic!("an unsupported transport streamed");
        };
        assert!(not_started(&unsupported), "{unsupported:?}");
        assert!(
            unsupported
                .to_string()
                .starts_with("Hosted inference requires"),
            "{unsupported}"
        );
    }
    #[tokio::test]
    async fn only_studio_being_down_reads_as_unavailable() {
        let refused = |status: u16| -> anyhow::Error {
            crate::client::CapabilityError {
                capability: "budget.reserve".into(),
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                message: "Capability was denied or unavailable".into(),
                code: None,
                retryable: None,
            }
            .into()
        };
        // The host relay answers 503 when its upstream fails (`sandbox_owner::relay`).
        for status in [502, 503, 504] {
            assert!(studio_unavailable(&refused(status)), "{status}");
            let Attempt::Unavailable(error) = reservation_error(refused(status)) else {
                panic!("relay {status} was not waited out");
            };
            assert_eq!(error.to_string(), RESERVATION_UNAVAILABLE);
            assert!(not_started(&error));
            let replacement = HarnessError::from(reservation_unavailable(&refused(status), true));
            assert_eq!(
                classify_model_call_error(&replacement) == ModelCallErrorClass::Retry,
                status == 503
            );
        }
        for status in [400, 403, 409, 500] {
            assert!(!studio_unavailable(&refused(status)), "{status}");
        }
        let address = super::stream_fixture::REFUSED;
        let refused_connection = reqwest::Client::new()
            .post(format!("http://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert!(studio_unavailable(&refused_connection.into()));
        // A direct request with no reply in time may already have been taken, so it is not
        // waited out.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let timed_out = reqwest::Client::builder()
            .timeout(Duration::from_millis(100))
            .build()
            .unwrap()
            .post(format!("http://{}/", silent.local_addr().unwrap()))
            .send()
            .await
            .unwrap_err();
        assert!(timed_out.is_timeout(), "{timed_out}");
        assert!(!studio_unavailable(&timed_out.into()));
        assert!(!studio_unavailable(&anyhow::anyhow!("Model scope changed")));
    }
    #[tokio::test(start_paused = true)]
    async fn a_studio_restart_is_waited_out_and_a_denial_is_not() {
        // Studio is down for the first three attempts (three growing pauses), then admits.
        let attempts = std::cell::Cell::new(0);
        let served = wait_out_unavailability(None, || {
            attempts.set(attempts.get() + 1);
            let n = attempts.get();
            async move {
                if n <= 3 {
                    Err(Attempt::Unavailable(ModelError::other("down")))
                } else {
                    Ok(n)
                }
            }
        })
        .await;
        assert_eq!(served.unwrap(), 4);

        // A denial is not waited out.
        attempts.set(0);
        let denied: ModelResult<()> = wait_out_unavailability(None, || {
            attempts.set(attempts.get() + 1);
            async { Err(Attempt::Failed(ModelError::other("denied"))) }
        })
        .await;
        assert_eq!(denied.unwrap_err().to_string(), "denied");
        assert_eq!(attempts.get(), 1);

        // Studio that never returns fails within the bound with the last error.
        let started = tokio::time::Instant::now();
        let down: ModelResult<()> = wait_out_unavailability(None, || async {
            Err(Attempt::Unavailable(ModelError::other("still down")))
        })
        .await;
        assert_eq!(down.unwrap_err().to_string(), "still down");
        assert!(started.elapsed() <= UNAVAILABLE.budget);
        assert!(started.elapsed() >= UNAVAILABLE.budget - UNAVAILABLE.cap);

        // Cancelling the turn ends the wait.
        let abort = CancelToken::new();
        abort.cancel();
        let cancelled: ModelResult<()> = wait_out_unavailability(Some(&abort), || async {
            Err(Attempt::Unavailable(ModelError::other("down")))
        })
        .await;
        assert!(matches!(cancelled, Err(ModelError::Aborted)));
    }
    #[tokio::test(start_paused = true)]
    async fn a_broker_outage_is_waited_out_once_not_once_per_harness_retry() {
        use adam_harness::model_call_error::{
            ModelCallErrorClass, ModelCallRecovery, classify_model_call_error,
            describe_model_call_failure,
        };
        // Adam's tool loop makes up to three model calls (`MODEL_CALL_MAX_ATTEMPTS`) while
        // `classify_model_call_error` says `Retry`, which it does for any 5xx.
        let started = tokio::time::Instant::now();
        let mut calls = 0;
        let last = loop {
            calls += 1;
            let result: ModelResult<()> = wait_out_unavailability(None, || async {
                Err(broker_error(
                    ModelError::ApiCall {
                        provider: "openai.responses".into(),
                        status: 503,
                        message: "Service Unavailable".into(),
                        body: String::new(),
                        data: None,
                        retryable: None,
                    },
                    true,
                ))
            })
            .await;
            let error = adam_harness::HarnessError::from(result.unwrap_err());
            if calls == 3 || classify_model_call_error(&error) != ModelCallErrorClass::Retry {
                break error;
            }
        };
        assert_eq!(calls, 1, "the harness retried the whole wait: {last}");
        assert_eq!(last.to_string(), "Hosted model broker is unavailable.");
        // Nor does the harness reissue it: one layer waits for a call that was not sent.
        assert_eq!(
            describe_model_call_failure(&last).recovery,
            ModelCallRecovery::Stop
        );
        assert!(started.elapsed() <= UNAVAILABLE.budget);
    }
    #[tokio::test(start_paused = true)]
    async fn a_call_the_broker_may_have_received_states_its_effect_and_a_refused_binding_is_final()
    {
        use adam_harness::model_call_error::{
            ModelCallErrorClass, ModelCallRecovery, classify_model_call_error,
            describe_model_call_failure,
        };
        // The owner's relay answers 502 marked `OUTCOME_UNKNOWN` once the broker may have
        // the request, and 403 for a revoked or stale binding (`sandbox_owner::model_relay`).
        let unknown =
            json!({"error":{"message":"Model request outcome unknown","type":OUTCOME_UNKNOWN}});
        for (status, data) in [(502, Some(unknown.clone())), (403, None)] {
            let attempts = std::cell::Cell::new(0);
            let started = tokio::time::Instant::now();
            let result: ModelResult<()> = wait_out_unavailability(None, || {
                attempts.set(attempts.get() + 1);
                let data = data.clone();
                async move {
                    Err(broker_error(
                        ModelError::ApiCall {
                            provider: "openai.responses".into(),
                            status,
                            message: "Model request outcome unknown".into(),
                            body: String::new(),
                            data,
                            retryable: None,
                        },
                        true,
                    ))
                }
            })
            .await;
            // Neither is waited out here, and neither is sent again as the same call by
            // the short retries of Adam's tool loop.
            assert_eq!(attempts.get(), 1, "{status} was reserved again");
            assert_eq!(started.elapsed(), Duration::ZERO, "{status} waited");
            let error = result.unwrap_err();
            let harness_error = adam_harness::HarnessError::from(error);
            let class = classify_model_call_error(&harness_error);
            assert_ne!(
                class,
                ModelCallErrorClass::Retry,
                "{status}: {harness_error}"
            );
            let failure = describe_model_call_failure(&harness_error);
            if status == 502 {
                // The effect is stated, not hidden in a missing status: the harness
                // reissues the step as a new call with a new reservation.
                assert_eq!(failure.effect, FailureEffect::Unknown);
                assert_eq!(failure.code.as_str(), "model_call_outcome_unknown");
                assert!(failure.retryable);
                assert_eq!(failure.recovery, ModelCallRecovery::Reissue);
            } else {
                // The same request is refused the same way, so it is not reissued.
                assert_eq!(class, ModelCallErrorClass::Terminal);
                assert_eq!(failure.recovery, ModelCallRecovery::Stop);
            }
        }
    }
    /// A 429 burst as OpenRouter sent it on Foundry, replayed through the broker's typed
    /// 429: once with `Retry-After` (3 s), twice without, then a success. The call waits
    /// 3 s as asked, then draws between 4 and 8 s and between 8 and 16 s (here, with the
    /// draw fixed at one half, 6 s and 12 s), and succeeds on the fourth send. A provider that never stops limiting
    /// fails the call within the budget as rate limited, and the harness neither retries
    /// nor reissues it.
    #[tokio::test(start_paused = true)]
    async fn a_rate_limited_burst_waits_as_asked_then_backs_off_and_succeeds() {
        use crate::model_rate_limit::BUDGET;
        use adam::model::LanguageModel;
        use adam_harness::model_call_error::{ModelCallRecovery, describe_model_call_failure};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let limited = |wait_ms: Option<u64>| {
            let mut error = json!({"message":"The model provider is rate limiting calls.","type":PROVIDER_RATE_LIMITED});
            let mut response = ResponseTemplate::new(429);
            if let Some(wait_ms) = wait_ms {
                error["retryAfterMs"] = wait_ms.into();
                response =
                    response.insert_header("retry-after", (wait_ms / 1000).to_string().as_str());
            }
            response.set_body_json(json!({ "error": error }))
        };
        let send = |broker: String| async move {
            let model = OpenAiChatModel::new(
                "particle-ai/particle-1",
                ModelAuth::Source(Arc::new(PermitSource("opaque-real-call-permit".into()))),
            )
            .with_provider("openrouter.chat", "openrouter")
            .with_base_url(format!("{broker}/openrouter/v1"))
            .with_http_client(reqwest::Client::new());
            model
                .stream(ModelRequest::default())
                .await
                .map(|_| ())
                .map_err(|error| broker_error(error, true))
        };

        let broker = MockServer::start().await;
        for wait_ms in [Some(3_000), None, None] {
            Mock::given(path("/openrouter/v1/chat/completions"))
                .respond_with(limited(wait_ms))
                .up_to_n_times(1)
                .mount(&broker)
                .await;
        }
        Mock::given(path("/openrouter/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: {\"id\":\"gen-1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n",
                "text/event-stream",
            ))
            .mount(&broker)
            .await;
        let sends = std::cell::RefCell::new(Vec::new());
        let started = tokio::time::Instant::now();
        let served = wait_out(
            None,
            || 0.5,
            || {
                sends.borrow_mut().push(started.elapsed());
                send(broker.uri())
            },
        )
        .await;
        assert!(served.is_ok(), "{:?}", served.err());
        assert_eq!(
            *sends.borrow(),
            [0, 3_000, 9_000, 21_000].map(Duration::from_millis),
            "sends at"
        );

        // A provider that keeps limiting, without a hint: the call fails within the budget,
        // as rate limited, and is not sent again by the harness.
        let broker = MockServer::start().await;
        Mock::given(path("/openrouter/v1/chat/completions"))
            .respond_with(limited(None))
            .mount(&broker)
            .await;
        let started = tokio::time::Instant::now();
        let sends = std::cell::Cell::new(0);
        let error = wait_out(
            None,
            || 0.999,
            || {
                sends.set(sends.get() + 1);
                send(broker.uri())
            },
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() <= BUDGET, "{:?}", started.elapsed());
        assert_eq!(
            sends.get(),
            6,
            "4+8+16+32+45 s of waits, then the sixth fails"
        );
        assert!(error.to_string().contains("busy right now"), "{error}");
        let error = HarnessError::from(error);
        assert_ne!(
            classify_model_call_error(&error),
            ModelCallErrorClass::Retry
        );
        // Foundry, 17 December 2026: this failed as `model_call_not_started`, which every
        // reader showed as "Hamster could not start the model call … ask the people who run
        // this installation", not retryable. It is now the provider's rate limit, for the
        // person (whom Studio tells to try again), and the harness neither retries nor
        // reissues it, so no second round of waits starts.
        let failure = describe_model_call_failure(&error);
        assert_eq!(failure.recovery, ModelCallRecovery::Person);
        assert_ne!(failure.code.as_str(), "model_call_not_started");
        assert!(!failure.retryable);
        let details = adam_harness::model_call_error::extract_model_call_error_details(&error);
        assert_eq!(details["personFacingReason"], "team_model_busy");

        // A wait longer than the budget is not waited: the call fails at once and says so.
        let broker = MockServer::start().await;
        Mock::given(path("/openrouter/v1/chat/completions"))
            .respond_with(limited(Some(600_000)))
            .expect(1)
            .mount(&broker)
            .await;
        let error = wait_out(None, || 0.5, || send(broker.uri()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("600 seconds"), "{error}");
        broker.verify().await;
    }
    /// On the direct transport the broker's own bodies reach Adam's provider client. Only
    /// its unknown upstream outcome stops a retry of the same call; a provider error stays
    /// retryable.
    #[tokio::test]
    async fn a_direct_broker_call_with_an_unknown_outcome_is_not_retried_as_the_same_call() {
        use adam::model::LanguageModel;
        use adam_harness::model_call_error::{ModelCallErrorClass, classify_model_call_error};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        // `packages/model-broker` `proxy::execute` bodies.
        for (error_type, retryable) in [(OUTCOME_UNKNOWN, false), ("model_broker_error", true)] {
            let broker = MockServer::start().await;
            Mock::given(path("/openai/v1/responses"))
                .respond_with(ResponseTemplate::new(502).set_body_json(
                    json!({"error":{"message":"Model request outcome unknown.","type":error_type}}),
                ))
                .expect(1)
                .mount(&broker)
                .await;
            let model = OpenAiResponsesModel::new(
                "gpt-test",
                ModelAuth::Source(Arc::new(PermitSource("opaque-real-call-permit".into()))),
            )
            .with_base_url(format!("{}/openai/v1", broker.uri()))
            .with_http_client(reqwest::Client::new());
            let Err(error) = model.stream(ModelRequest::default()).await else {
                panic!("a 502 streamed");
            };
            let Attempt::Failed(error) = broker_error(error, true) else {
                panic!("{error_type} was waited out");
            };
            let error = adam_harness::HarnessError::from(error);
            assert_eq!(
                classify_model_call_error(&error) == ModelCallErrorClass::Retry,
                retryable,
                "{error_type}: {error}"
            );
            broker.verify().await;
        }
    }
    /// Once the request was written the broker may have the call. A connection that
    /// drops before headers, or a body that breaks off after them, leaves its outcome
    /// unknown, so the call is sent exactly once; a failure the provider reported itself
    /// keeps the provider's classification and is retried.
    #[tokio::test]
    async fn a_broken_off_direct_call_is_sent_once_and_a_provider_error_is_retried() {
        use super::stream_fixture::{Ending, assert_sent, broker};
        for ending in [
            Ending::DropsBeforeHeaders,
            Ending::Drops,
            Ending::ProviderError,
        ] {
            let (url, received) = broker(ending).await;
            assert_sent(&url, &received, ending).await;
        }
    }
    /// A reply lost after headers leaves the outcome unknown. The harness reissues the
    /// step: a new call, sent once, which the broker answers. The task finishes, and
    /// Adam's durable step retry sends nothing.
    #[tokio::test]
    async fn a_task_call_whose_reply_was_lost_is_reissued_once_and_the_task_finishes() {
        use super::stream_fixture::{Ending, broker, hosted, run_task};
        use std::sync::atomic::Ordering;
        let (url, received) = broker(Ending::DropsOnce).await;
        let done = run_task(hosted(&url)).await.unwrap();
        assert_eq!(received.load(Ordering::SeqCst), 2, "{done}");
        assert_eq!(done["is_error"], Value::Null, "{done}");
        assert_eq!(done["output"], "partial", "{done}");
    }
    /// A task run has no user to ask. When every reply is lost, the harness reissues the
    /// step inside the turn's budget (five recovered failures) and the task then fails with
    /// the failure as its output. The harness does not hand the failure to Adam's durable
    /// step retry, which would send the call again above it.
    #[tokio::test]
    async fn a_task_call_that_loses_every_reply_fails_with_the_envelope_after_the_budget() {
        use super::stream_fixture::{Ending, broker, hosted, run_task};
        use std::sync::atomic::Ordering;
        let (url, received) = broker(Ending::Drops).await;
        let done = run_task(hosted(&url)).await;
        assert_eq!(
            received.load(Ordering::SeqCst),
            6,
            "the first call and five reissues, with no durable step retry: {done:?}"
        );
        let done = done.unwrap();
        assert_eq!(done["is_error"], true, "{done}");
        assert_eq!(
            done["output"],
            json!({
                "success": false,
                "code": "model_call_outcome_unknown",
                "reason": "The reply to a model call did not arrive.",
                "effect": "unknown",
                "retryable": true,
                "next": "The work done before the call stands. Send a message to continue.",
            })
        );
    }
    /// A task run whose provider keeps rate limiting: the call waits out the limit once
    /// (here the provider asks for 1 ms, so the eight waits pass at once), then the task
    /// fails with its output. Neither the harness's reissues nor Adam's durable step retry
    /// start another round of waits: as a typed refusal it ran four rounds (36 sends).
    #[tokio::test]
    async fn a_task_call_still_rate_limited_after_its_wait_fails_once_for_the_person() {
        use super::stream_fixture::{hosted_waited, run_task};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        let broker = MockServer::start().await;
        Mock::given(path("/anthropic/v1/messages"))
            .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error":{
                "message":"The model provider is rate limiting calls.",
                "type":PROVIDER_RATE_LIMITED,"retryAfterMs":1}})))
            .mount(&broker)
            .await;
        let done = run_task(hosted_waited(&broker.uri())).await;
        let sent = broker.received_requests().await.unwrap().len();
        assert_eq!(sent, 9, "the first send and eight waits, once: {done:?}");
        let done = done.unwrap();
        assert_eq!(done["is_error"], true, "{done}");
        assert_eq!(done["output"]["code"], "model_call_not_started", "{done}");
        assert_eq!(done["output"]["retryable"], false, "{done}");
    }
    /// A provider failure reported in its own event after output started: the broker
    /// relays it and ends the body cleanly. Adam classifies OpenAI's `error` and
    /// `response.failed` (as `Other`) and a Google `error` (an error part) `Recoverable`:
    /// nobody knows how far such a call got. The harness reissues it inside the turn's
    /// budget, and the task then fails with the failure as its output. Before ADR 0014 a
    /// durable step retry sent the whole call again instead; it sends nothing now.
    #[tokio::test]
    async fn a_provider_failure_after_output_is_reissued_inside_the_budget_then_fails_the_task() {
        use super::stream_fixture::{hosted_google, hosted_openai, run_task};
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};
        const OPENAI_OUTPUT: &str = "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"m\",\"role\":\"assistant\",\"content\":[]}}\n\ndata: {\"type\":\"response.output_text.delta\",\"item_id\":\"m\",\"output_index\":0,\"content_index\":0,\"delta\":\"partial\"}\n\n";
        const GOOGLE_OUTPUT: &str = "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"partial\"}]}}]}\n\n";
        type Hosted = fn(&str) -> SharedModel;
        let cases: [(Hosted, &str, &str, String, &str); 3] = [
            (
                hosted_openai,
                "/openai/v1/responses",
                "openai error",
                format!(
                    "{OPENAI_OUTPUT}data: {{\"type\":\"error\",\"message\":\"The server had an error\"}}\n\n"
                ),
                "The server had an error",
            ),
            (
                hosted_openai,
                "/openai/v1/responses",
                "openai response.failed",
                format!(
                    "{OPENAI_OUTPUT}data: {{\"type\":\"response.failed\",\"response\":{{\"error\":{{\"code\":\"server_error\",\"message\":\"Response failed\"}}}}}}\n\n"
                ),
                "Response failed",
            ),
            (
                hosted_google,
                "/google/v1/models/gemini-4-argon:streamGenerateContent",
                "google error",
                format!(
                    "{GOOGLE_OUTPUT}data: {{\"error\":{{\"code\":500,\"message\":\"Internal error\",\"status\":\"INTERNAL\"}}}}\n\n"
                ),
                "Internal error",
            ),
        ];
        for (hosted, generate, case, body, _message) in cases {
            let broker = MockServer::builder().start().await;
            Mock::given(path(generate))
                .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
                .mount(&broker)
                .await;
            let done = run_task(hosted(&broker.uri())).await;
            let sent = broker.received_requests().await.unwrap().len();
            assert_eq!(sent, 6, "{case}: sent {sent} times: {done:?}");
            let done = done.unwrap();
            assert_eq!(done["is_error"], true, "{case}: {done}");
            // The provider's own text stays in logs and in `turn.failed`, not in the output.
            assert_eq!(
                done["output"]["code"], "model_call_failed",
                "{case}: {done}"
            );
            assert_eq!(done["output"]["effect"], "unknown", "{case}: {done}");
        }
    }

    /// A call whose connection to the broker was never made reached nobody: like the
    /// relay owner's 503 for a connect failure, it is waited out with a fresh permit.
    /// Once connected, a failure before headers may have reached the broker, so it is
    /// final (`Ending::DropsBeforeHeaders` above).
    #[tokio::test]
    async fn a_direct_call_that_never_connected_is_waited_out() {
        let client = transport(&[]).build().unwrap();
        let remote: SharedModel = Arc::new(
            AnthropicModel::new(
                "claude-test",
                ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
            )
            .with_base_url(format!(
                "http://{}/anthropic/v1",
                super::stream_fixture::REFUSED
            ))
            .with_http_client(client),
        );
        let attempt = send(
            remote,
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
        )
        .await;
        assert!(matches!(attempt, Err(Attempt::Unavailable(_))));
    }
    /// Google ends a long generation with `CONTINUATION` and a token, and Adam asks for
    /// the rest with a second request on the same, already spent permit. The broker
    /// settled the first part and refuses the second with 400 before any claim
    /// (`packages/model-broker` `google::inspect` admits no `continuationToken`). The
    /// task must fail there: a durable step retry would pay for the first part again.
    #[tokio::test]
    async fn a_google_continuation_fails_the_task_without_sending_the_call_again() {
        use super::stream_fixture::{hosted_google, run_task};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{body_string_contains, path},
        };
        let broker = MockServer::start().await;
        let generate = "/google/v1/models/gemini-4-argon:streamGenerateContent";
        // `proxy::admit` answers a request its policy refuses with this 400.
        Mock::given(path(generate))
            .and(body_string_contains("continuationToken"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({"error":{"message":"Model request denied or unavailable.","type":"model_broker_error"}})))
            .with_priority(1)
            .mount(&broker)
            .await;
        Mock::given(path(generate))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"first part\"}]},\"finishReason\":\"CONTINUATION\",\"continuationToken\":\"next\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":3}}\n\n",
                "text/event-stream",
            ))
            .with_priority(2)
            .mount(&broker)
            .await;
        let done = run_task(hosted_google(&broker.uri())).await;
        let requests: Vec<_> = broker
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == generate)
            .collect();
        let continued = requests
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains("continuationToken"))
            .count();
        assert_eq!(
            (requests.len() - continued, continued),
            (1, 1),
            "a reissue or a durable step retry sent the call again: {done:?}"
        );
        // The call was done and paid for: the harness never makes it again, and the task
        // fails with that effect in its output.
        let done = done.unwrap();
        assert_eq!(done["is_error"], true, "{done}");
        assert_eq!(done["output"]["code"], "model_reply_unusable", "{done}");
        assert_eq!(done["output"]["effect"], "done", "{done}");
        assert_eq!(done["output"]["retryable"], false, "{done}");
    }
    #[test]
    fn paid_calls_require_current_finite_bounded_receipts() {
        let valid = json!({"callId":"call","callPermit":"a".repeat(64),"connectionId":uuid::Uuid::new_v4(),"connectionRevision":1,"outputTokens":512,"outputBytes":4096,"policy":{"kind":"bounded_calls","deadlineUnixMs":now_ms()+60_000,"maxInputBytes":4096,"maxOutputBytes":4096}});
        assert!(
            validate_receipt(&serde_json::from_value(valid.clone()).unwrap(), "call", 128).is_ok()
        );
        // A host-stamped 30-minute deadline seen from a guest a few seconds behind.
        let mut skewed = valid.clone();
        skewed["policy"]["deadlineUnixMs"] = json!(now_ms() + MAX_CALL_MS + 5_000);
        assert!(validate_receipt(&serde_json::from_value(skewed).unwrap(), "call", 128).is_ok());
        for patch in [
            json!({"callId":"wrong"}),
            json!({"outputTokens":0}),
            json!({"connectionRevision":0}),
            json!({"policy":{"kind":"unmetered","deadlineUnixMs":now_ms()+60_000,"maxInputBytes":4096,"maxOutputBytes":4096}}),
            json!({"policy":{"kind":"bounded_calls","deadlineUnixMs":now_ms()+MAX_CALL_MS+CLOCK_SKEW_MS+1_000,"maxInputBytes":4096,"maxOutputBytes":4096}}),
        ] {
            let mut value = valid.clone();
            value
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            assert!(
                validate_receipt(&serde_json::from_value(value).unwrap(), "call", 128).is_err()
            );
        }
    }
}

#[cfg(test)]
mod tls_tests {
    use super::*;
    use adam::model::LanguageModel;
    use futures::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{
            self,
            pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer},
        },
    };

    #[tokio::test]
    async fn injected_client_trusts_the_second_bundle_certificate_and_rejects_untrusted_tls() {
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let other = rcgen::generate_simple_self_signed(vec!["unrelated.invalid".into()]).unwrap();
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
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let mut served = 0;
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let Ok(mut socket) = acceptor.accept(socket).await else {
                    continue;
                };
                let mut request = vec![0_u8; 16384];
                let read = socket.read(&mut request).await.unwrap();
                let request = String::from_utf8_lossy(&request[..read]);
                assert!(
                    request.starts_with("POST /openai/v1/responses")
                        || request.starts_with("POST /anthropic/v1/messages")
                        || request.starts_with(
                            "POST /google/v1/models/gemini-4-argon:streamGenerateContent?alt=sse"
                        )
                );
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: bearer opaque-real-call-permit")
                );
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("x-model-service-authorization: bearer")
                );
                let body = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":3}}}\n\n";
                let body = if request.starts_with("POST /anthropic") {
                    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-test\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n"
                } else if request.starts_with("POST /google") {
                    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"ok\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":3,\"totalTokenCount\":5}}\n\n"
                } else {
                    body
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
                served += 1;
                if served == 3 {
                    break;
                }
            }
        });
        let root = format!("https://localhost:{port}");
        assert!(
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .get(&root)
                .send()
                .await
                .is_err()
        );
        let bundle = format!("{}{}", other.cert.pem(), leaf.cert.pem());
        let configured = Config::parse(&root, "a".repeat(64), bundle.as_bytes()).unwrap();
        let model = OpenAiResponsesModel::new(
            "gpt-test",
            ModelAuth::Source(Arc::new(PermitSource("opaque-real-call-permit".into()))),
        )
        .with_base_url(format!("{root}/openai/v1"))
        .with_http_client(configured.client.clone())
        .with_header(
            "x-model-service-authorization",
            format!("Bearer {}", configured.service),
        );
        let mut stream = model.stream(ModelRequest::default()).await.unwrap();
        while let Some(part) = stream.next().await {
            part.unwrap();
        }
        let model = AnthropicModel::new(
            "claude-haiku-4-5",
            ModelAuth::Source(Arc::new(PermitSource("opaque-real-call-permit".into()))),
        )
        .with_base_url(format!("{root}/anthropic/v1"))
        .with_http_client(configured.client.clone())
        .with_header(
            "x-model-service-authorization",
            format!("Bearer {}", configured.service),
        );
        let mut stream = model.stream(ModelRequest::default()).await.unwrap();
        while let Some(part) = stream.next().await {
            part.unwrap();
        }
        let model = GoogleModel::new(
            "gemini-4-argon",
            ModelAuth::Source(Arc::new(PermitSource("opaque-real-call-permit".into()))),
        )
        .with_vertex_base_url(format!("{root}/google/v1"))
        .with_http_client(configured.client.clone())
        .with_header(
            "x-model-service-authorization",
            format!("Bearer {}", configured.service),
        );
        let mut stream = model
            .stream(ModelRequest::new(vec![
                adam_protocol::ModelMessage::user_text("hello"),
            ]))
            .await
            .unwrap();
        while let Some(part) = stream.next().await {
            part.unwrap();
        }
        task.await.unwrap();
    }
    #[test]
    fn sandbox_relay_configuration_is_exclusive() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let binding = directory.path().join("binding.json");
        std::fs::write(
            &binding,
            json!({"bindingId":uuid::Uuid::new_v4(),"kind":"workspace",
            "workspaceId":uuid::Uuid::new_v4(),"provider":"openshell","sandboxId":"test",
            "sandboxName":"test","generation":1})
            .to_string(),
        )
        .unwrap();
        std::fs::set_permissions(&binding, std::fs::Permissions::from_mode(0o600)).unwrap();
        for variant in ["valid", "credential", "endpoint", "unbound", "unbudgeted"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .env_clear()
                .arg("--ignored")
                .arg("--exact")
                .arg("model_broker::tls_tests::relay_configuration_child")
                .env("MODEL_RELAY_TEST", variant)
                .env("SYSTEM_AGENT_MODEL_BROKER_RELAY", "1")
                .env("SYSTEM_AGENT_NATIVE_BUDGETS", "1")
                .env("SYSTEM_MINION_CONFIG", &binding);
            match variant {
                "credential" => {
                    child.env("SYSTEM_AGENT_MODEL_BROKER_TOKEN_FILE", "/not-used");
                }
                "endpoint" => {
                    child.env(
                        "SYSTEM_AGENT_MODEL_BROKER_URL",
                        "https://elsewhere.example/",
                    );
                }
                "unbound" => {
                    child.env_remove("SYSTEM_MINION_CONFIG");
                }
                "unbudgeted" => {
                    child.env_remove("SYSTEM_AGENT_NATIVE_BUDGETS");
                }
                _ => {}
            }
            assert!(child.status().unwrap().success(), "{variant}");
        }
    }

    #[test]
    #[ignore = "isolated child of sandbox_relay_configuration_is_exclusive"]
    fn relay_configuration_child() {
        let valid = std::env::var("MODEL_RELAY_TEST").as_deref() == Ok("valid");
        assert_eq!(configure().is_ok(), valid);
        if valid {
            let config = CONFIG.get().unwrap().as_ref().unwrap();
            assert_eq!(config.url, "http://127.0.0.1:18786");
            assert!(
                config.service.is_empty(),
                "no service credential in a sandbox"
            );
            let selected = crate::execution::ExecutionConfig::parse(
                "studio",
                "openrouter",
                Some("particle-ai/particle-1"),
            )
            .unwrap();
            let adam::AgentModel::Static(adam::StaticModel::Instance(mut instance)) =
                selected.definition("Selected").model
            else {
                panic!("expected selected provider descriptor");
            };
            instance.api_key_env = Some("OPENROUTER_API_KEY".into());
            let model = crate::model_selection::attached_model(&instance).unwrap();
            assert_eq!(model.provider(), "openrouter.chat");
            assert_eq!(model.model_id(), "particle-ai/particle-1");
            instance.base_url = Some("https://untrusted.example".into());
            assert!(crate::model_selection::attached_model(&instance).is_err());
        }
    }

    #[tokio::test]
    async fn pooled_client_reuses_tls_connection_across_sequential_calls() {
        use http_body_util::Full;
        use hyper::{Request, Response, body::Bytes, service::service_fn};
        use hyper_util::rt::TokioIo;
        use std::sync::atomic::AtomicUsize;

        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let tls_config = rustls::ServerConfig::builder_with_provider(Arc::new(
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
        let acceptor = TlsAcceptor::from(Arc::new(tls_config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted_conns = Arc::new(AtomicUsize::new(0));
        let served_reqs = Arc::new(AtomicUsize::new(0));
        let accepted_c = accepted_conns.clone();
        let served_c = served_reqs.clone();

        let server = tokio::spawn(async move {
            let body = "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-test\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                let acceptor = acceptor.clone();
                let accepted_c = accepted_c.clone();
                let served_c = served_c.clone();
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(socket).await else {
                        return;
                    };
                    accepted_c.fetch_add(1, Ordering::SeqCst);
                    let io = TokioIo::new(tls);
                    let svc = service_fn(move |_req: Request<hyper::body::Incoming>| {
                        served_c.fetch_add(1, Ordering::SeqCst);
                        async move {
                            Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(200)
                                    .header("content-type", "text/event-stream")
                                    .body(Full::new(Bytes::from_static(body.as_bytes())))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .keep_alive(true)
                        .serve_connection(io, svc)
                        .await;
                });
            }
        });

        let root = format!("https://localhost:{port}");
        let configured = Config::parse(&root, "a".repeat(64), leaf.cert.pem().as_bytes()).unwrap();
        let n = 20usize;
        for _ in 0..n {
            let remote: SharedModel = Arc::new(
                AnthropicModel::new(
                    "claude-test",
                    ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
                )
                .with_base_url(format!("{root}/anthropic/v1"))
                .with_http_client(configured.client.clone())
                .with_header(
                    "x-model-service-authorization",
                    format!("Bearer {}", configured.service),
                ),
            );
            let mut stream = send(
                remote,
                ModelRequest::default(),
                &CancelToken::new(),
                Duration::from_secs(30),
            )
            .await
            .ok()
            .unwrap();
            while let Some(part) = stream.next().await {
                part.unwrap();
            }
        }
        let conns = accepted_conns.load(Ordering::SeqCst);
        let reqs = served_reqs.load(Ordering::SeqCst);
        server.abort();
        assert_eq!(reqs, n);
        assert_eq!(
            conns, 1,
            "pooled client must reuse 1 TLS connection across {n} calls"
        );
    }

    #[tokio::test]
    async fn pooled_client_preserves_connect_vs_post_connect_error_classification() {
        use std::sync::atomic::AtomicUsize;

        // 1) A warm pooled connection that drops before headers on call #2 must classify
        // as Failed(outcome_unknown_error()), NOT Unavailable, even though RecordConnect
        // did not run for the reused connection.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_c = accepted.clone();
        let server = tokio::spawn(async move {
            let body = "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-test\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
            let (mut socket, _) = listener.accept().await.unwrap();
            accepted_c.fetch_add(1, Ordering::SeqCst);
            // Read request #1 and reply with keep-alive.
            let mut buf = vec![0_u8; 8192];
            let _ = socket.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(resp.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
            // Read request #2 on the SAME pooled connection, then drop before headers.
            let _ = socket.read(&mut buf).await.unwrap();
            drop(socket);
        });

        let client = transport(&[]).build().unwrap();
        let make_remote = |base_url: String| -> SharedModel {
            Arc::new(
                AnthropicModel::new(
                    "claude-test",
                    ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
                )
                .with_base_url(base_url)
                .with_http_client(client.clone()),
            )
        };

        let mut stream = send(
            make_remote(format!("http://{addr}/anthropic/v1")),
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
        )
        .await
        .ok()
        .unwrap();
        while let Some(part) = stream.next().await {
            part.unwrap();
        }
        assert_eq!(accepted.load(Ordering::SeqCst), 1);

        // Call #2 reuses the pooled connection; server reads the request and drops before headers.
        let second = send(
            make_remote(format!("http://{addr}/anthropic/v1")),
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
        )
        .await;
        match second {
            Err(Attempt::Failed(err)) => {
                assert_eq!(err.to_string(), outcome_unknown_error().to_string());
            }
            Err(Attempt::Unavailable(err)) => {
                panic!("reused-connection drop after request must not be Unavailable: {err}");
            }
            Err(Attempt::RateLimited { error, .. }) => {
                panic!("unexpected rate limit: {error}");
            }
            Err(Attempt::Brief { error, .. }) => {
                panic!("unexpected brief provider error: {error}");
            }
            Ok(_) => panic!("expected post-connect drop to fail"),
        }
        server.await.unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);

        // 2) Now the server is gone: call #3 on the SAME pooled client cannot connect and
        // must classify as Unavailable.
        let third = send(
            make_remote(format!("http://{addr}/anthropic/v1")),
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
        )
        .await;
        assert!(
            matches!(third, Err(Attempt::Unavailable(_))),
            "connect-refused on pooled client must classify as Unavailable"
        );

        // 3) Connect timeout (reqwest's outer TimeoutLayer drops the RecordConnect future)
        // must also classify as Unavailable, not Failed(outcome_unknown).
        let slow_tls = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_tls.local_addr().unwrap();
        let slow_server = tokio::spawn(async move {
            // Accept TCP but never complete the TLS handshake so connect_timeout fires.
            let (_socket, _) = slow_tls.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let short_timeout_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(100))
            .tls_built_in_root_certs(false)
            .connector_layer(RecordConnect)
            .build()
            .unwrap();
        let timed_out_remote: SharedModel = Arc::new(
            AnthropicModel::new(
                "claude-test",
                ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
            )
            .with_base_url(format!("https://{slow_addr}/anthropic/v1"))
            .with_http_client(short_timeout_client),
        );
        let timed_out = send(
            timed_out_remote,
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
        )
        .await;
        slow_server.abort();
        assert!(
            matches!(timed_out, Err(Attempt::Unavailable(_))),
            "connect timeout must classify as Unavailable"
        );
    }

    /// The broker's proxy closes a kept-alive connection once it has been idle. The next
    /// call must see that close, connect again and succeed, not reuse the dead connection.
    #[tokio::test]
    async fn pooled_client_reconnects_after_the_broker_closes_an_idle_connection() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let body = "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-test\",\"usage\":{\"input_tokens\":2,\"output_tokens\":0}}}\n\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = vec![0_u8; 8192];
                let _ = socket.read(&mut buf).await.unwrap();
                socket.write_all(response.as_bytes()).await.unwrap();
                // Idle close: the connection stays open briefly, then the server ends it.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let client = transport(&[]).build().unwrap();
        for _ in 0..2 {
            let remote: SharedModel = Arc::new(
                AnthropicModel::new(
                    "claude-test",
                    ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
                )
                .with_base_url(format!("http://{addr}/anthropic/v1"))
                .with_http_client(client.clone()),
            );
            let mut stream = send(
                remote,
                ModelRequest::default(),
                &CancelToken::new(),
                Duration::from_secs(30),
            )
            .await
            .ok()
            .expect("a call after an idle close connects again");
            while let Some(part) = stream.next().await {
                part.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        // Two accepts means the second call opened a new connection.
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
    }
}

/// A hosted model call driven through Adam's model step and its retry rule, against a
/// broker that answers with headers and the opening of a stream and then ends it.
#[cfg(test)]
pub(crate) mod stream_fixture {
    use super::*;
    use adam::model::LanguageModel;
    use adam_harness::{
        HarnessError,
        model_call::{ModelCallSettings, run_model_step},
        model_call_error::{ModelCallErrorClass, classify_model_call_error},
    };
    use adam_protocol::ModelMessage;
    use futures::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A local address nothing listens on, so a connection to it is refused. It is fixed
    /// and below the ephemeral range, which no test server bound to port 0 is ever given;
    /// a port freed by dropping a listener could be taken by another test's server.
    pub(crate) const REFUSED: &str = "127.0.0.1:1";

    pub(crate) const OPENING: &str = concat!(
        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-test\",\"content\":[],\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
    );
    /// The rest of a reply that finishes after [`OPENING`].
    pub(crate) const FINISH: &str = concat!(
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );
    /// The provider's own report of a failure, which the broker forwards as written.
    pub(crate) const OVERLOADED: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";

    /// How the broker ends the call.
    #[derive(Clone, Copy)]
    pub(crate) enum Ending {
        /// The connection drops after the whole request was read, before any headers:
        /// the broker may already have sent it upstream.
        DropsBeforeHeaders,
        /// The connection drops mid-body, after headers and [`OPENING`].
        Drops,
        /// The first call ends like [`Ending::Drops`]. Every later call finishes: a
        /// reissue of the step gets its reply.
        DropsOnce,
        /// [`OPENING`], the provider's error event, then a cleanly finished body.
        ProviderError,
    }

    /// Serves each request with response headers and [`OPENING`], then `ending`. Returns
    /// its URL and the number of requests it received.
    pub(crate) async fn broker(ending: Ending) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let received = Arc::new(AtomicUsize::new(0));
        tokio::spawn({
            let received = received.clone();
            async move {
                loop {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let received = received.clone();
                    tokio::spawn(async move {
                        read_request(&mut socket).await;
                        let earlier = received.fetch_add(1, Ordering::SeqCst);
                        if let Ending::DropsBeforeHeaders = ending {
                            let _ = socket.shutdown().await;
                            return;
                        }
                        let chunk = |data: &str| format!("{:x}\r\n{data}\r\n", data.len());
                        let mut response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n{}",
                            chunk(OPENING)
                        );
                        if let Ending::ProviderError = ending {
                            response.push_str(&chunk(OVERLOADED));
                            response.push_str("0\r\n\r\n");
                        }
                        if matches!(ending, Ending::DropsOnce) && earlier > 0 {
                            response.push_str(&chunk(FINISH));
                            response.push_str("0\r\n\r\n");
                        }
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            }
        });
        (url, received)
    }

    /// The URL of a broker that answers each call with `opening` and then drops the
    /// connection in the middle of the body.
    pub(crate) async fn cut(opening: String) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                read_request(&mut socket).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{opening}\r\n",
                    opening.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        url
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) {
        let mut request = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            assert!(read > 0, "the client closed before sending its request");
            request.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&request);
            let Some(end) = text.find("\r\n\r\n") else {
                continue;
            };
            let length = text[..end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return;
            }
        }
    }

    /// The broker-backed model, sent the way `reserve_and_send` sends an admitted call:
    /// all calls share one pooled [`reqwest::Client`] built by [`transport`].
    struct Hosted {
        descriptor: SharedModel,
        remote: fn(&str, reqwest::Client) -> SharedModel,
        client: reqwest::Client,
        url: String,
    }
    impl LanguageModel for Hosted {
        fn provider(&self) -> &str {
            self.descriptor.provider()
        }
        fn model_id(&self) -> &str {
            self.descriptor.model_id()
        }
        fn stream(&self, request: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
            Box::pin(async move {
                send(
                    (self.remote)(&self.url, self.client.clone()),
                    request,
                    &CancelToken::new(),
                    Duration::from_secs(30),
                )
                .await
                .map_err(
                    |(Attempt::Failed(error)
                     | Attempt::Unavailable(error)
                     | Attempt::RateLimited { error, .. }
                     | Attempt::Brief { error, .. })| error,
                )
            })
        }
    }
    /// [`Hosted`] with the agent's own waits: Studio's unavailability and rate limits are
    /// waited out (`wait_out_unavailability`) before a failure reaches the harness.
    struct Waited(Hosted);
    impl LanguageModel for Waited {
        fn provider(&self) -> &str {
            self.0.descriptor.provider()
        }
        fn model_id(&self) -> &str {
            self.0.descriptor.model_id()
        }
        fn stream(&self, request: ModelRequest) -> BoxFuture<'_, ModelResult<ModelStream>> {
            Box::pin(async move {
                let cancel = CancelToken::new();
                wait_out_unavailability(None, || {
                    send(
                        (self.0.remote)(&self.0.url, self.0.client.clone()),
                        request.clone(),
                        &cancel,
                        Duration::from_secs(30),
                    )
                })
                .await
            })
        }
    }
    /// The broker-backed Anthropic model, with the agent's waits.
    pub(crate) fn hosted_waited(url: &str) -> SharedModel {
        let client = transport(&[]).build().unwrap();
        let remote: fn(&str, reqwest::Client) -> SharedModel = |url, client| {
            Arc::new(
                AnthropicModel::new("claude-test", permit())
                    .with_base_url(format!("{url}/anthropic/v1"))
                    .with_http_client(client),
            )
        };
        Arc::new(Waited(Hosted {
            descriptor: remote(url, client.clone()),
            remote,
            client,
            url: url.to_owned(),
        }))
    }
    fn hosted_with(url: &str, remote: fn(&str, reqwest::Client) -> SharedModel) -> SharedModel {
        let client = transport(&[]).build().unwrap();
        Arc::new(Hosted {
            descriptor: remote(url, client.clone()),
            remote,
            client,
            url: url.to_owned(),
        })
    }
    fn permit() -> ModelAuth {
        ModelAuth::Source(Arc::new(PermitSource("p".repeat(64))))
    }

    /// The broker-backed Anthropic model the agent sends an admitted call through.
    pub(crate) fn hosted(url: &str) -> SharedModel {
        hosted_with(url, |url, client| {
            Arc::new(
                AnthropicModel::new("claude-test", permit())
                    .with_base_url(format!("{url}/anthropic/v1"))
                    .with_http_client(client),
            )
        })
    }

    /// The broker-backed Google model the agent sends an admitted call through.
    pub(crate) fn hosted_google(url: &str) -> SharedModel {
        hosted_with(url, |url, client| {
            Arc::new(
                GoogleModel::new("gemini-4-argon", permit())
                    .with_vertex_base_url(format!("{url}/google/v1"))
                    .with_http_client(client),
            )
        })
    }

    /// The broker-backed OpenAI Responses model the agent sends an admitted call through.
    pub(crate) fn hosted_openai(url: &str) -> SharedModel {
        hosted_with(url, |url, client| {
            Arc::new(
                OpenAiResponsesModel::new("gpt-test", permit())
                    .with_base_url(format!("{url}/openai/v1"))
                    .with_http_client(client),
            )
        })
    }

    /// Makes model calls the way Adam's tool loop does: up to its attempt limit, the next
    /// only while the last error classifies as `Retry`. Returns the last error.
    pub(crate) async fn call(url: &str) -> HarnessError {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let settings = ModelCallSettings {
                inline_completion_journal: None,
                usage_observation: None,
                approval_resume_tools: Default::default(),
                approval_resume_contexts: Default::default(),
                model: hosted(url),
                instructions: Vec::new(),
                tools: Default::default(),
                headers: Default::default(),
                reasoning: None,
                provider_options: None,
                max_output_tokens: Some(64),
                abort: CancelToken::new(),
                approvals_enabled: false,
            };
            let (stream, outcome) =
                run_model_step(settings, vec![ModelMessage::user_text("hi")]).into_parts();
            stream.collect::<Vec<_>>().await;
            let error = outcome.wait().await.expect_err("the call failed");
            if attempt == adam_harness::tool_loop_model_call_max_attempts()
                || classify_model_call_error(&error) != ModelCallErrorClass::Retry
            {
                return error;
            }
        }
    }

    /// A harness clock whose pauses end at once.
    pub(crate) struct InstantClock;
    impl adam_harness::HarnessClock for InstantClock {
        fn now_ms(&self) -> u64 {
            1_767_225_600_000
        }
        fn sleep(&self, _ms: u64) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
        fn random_unit(&self) -> f64 {
            0.5
        }
    }

    /// Runs one task turn the way Adam's session runtime does (`turnStep` in
    /// adam-session): Adam's tool loop in task mode, inside a durable workflow step that
    /// runs again while it fails. Returns the step's `Done` result, or the run's failure
    /// once the step retries ran out.
    pub(crate) async fn run_task(model: SharedModel) -> Result<Value, String> {
        use adam::workflow::{
            Engine, EngineConfig, MemoryStore, StartOptions, StepError, WorkflowRegistry,
            workflow_id,
        };
        use adam_harness::{
            CompactionConfig, HarnessEmitFn, HarnessSession, SessionAgent, StepNext,
            ToolLoopHarness, ToolLoopHarnessConfig,
        };
        let mut config = ToolLoopHarnessConfig::new(
            RunMode::Task,
            Default::default(),
            Arc::new(move |_, _| {
                let model = model.clone();
                Box::pin(async move { Ok(model) })
            }),
        );
        let emit: HarnessEmitFn = Arc::new(|_, _| Box::pin(async { Ok(()) }));
        config.handle_event = Some(emit);
        // The pauses between reissues (2 to 32 seconds) are not waited in a test.
        config.clock = Arc::new(InstantClock);
        let harness = Arc::new(ToolLoopHarness::new(config));
        let registry = WorkflowRegistry::new();
        let id = workflow_id("agent", "hostedTask");
        registry.register_fn(id.clone(), move |ctx, _| {
            let harness = harness.clone();
            Box::pin(async move {
                ctx.step("turnStep", Value::Null, move |_, _| {
                    let harness = harness.clone();
                    async move {
                        let mut context = adam::context::ContextContainer::new();
                        context.set(&MODE_KEY, RunMode::Task);
                        let session = HarnessSession {
                            session_id: "task".into(),
                            continuation_token: "task".into(),
                            agent: SessionAgent {
                                model_reference: Some(adam::model::reference_for_id(
                                    "anthropic/claude-test",
                                )),
                                ..Default::default()
                            },
                            compaction: CompactionConfig {
                                threshold: 100_000,
                                recent_window_size: 10,
                                ..Default::default()
                            },
                            ..Default::default()
                        };
                        let input = adam_protocol::StepInput {
                            message: Some(adam_protocol::UserContent::Text("hi".into())),
                            ..Default::default()
                        };
                        let result = adam::context::scoped(
                            adam::context::share(context),
                            harness.run_step(session, Some(input)),
                        )
                        .await
                        // As `turnStep` maps a failed harness step: a retried failure.
                        .map_err(|error| StepError::failed(error.to_string()))?;
                        let StepNext::Done(done) = result.next else {
                            return Err(StepError::fatal("the task step did not finish"));
                        };
                        Ok(json!({"output": done.output, "is_error": done.is_error}))
                    }
                })
                .await
            })
        });
        let engine = Engine::new(
            Arc::new(MemoryStore::new()),
            registry,
            EngineConfig {
                step_retry_delay: Duration::from_millis(1),
                ..Default::default()
            },
        );
        let run = engine
            .start(&id, Value::Null, StartOptions::default())
            .await
            .unwrap();
        engine.drive(run.run_id()).await.unwrap();
        run.return_value().await.map_err(|error| error.to_string())
    }

    /// Asserts how one ended stream is classified and how often the broker saw the call.
    pub(crate) async fn assert_sent(url: &str, received: &AtomicUsize, ending: Ending) {
        let error = call(url).await;
        match ending {
            Ending::DropsBeforeHeaders | Ending::Drops | Ending::DropsOnce => {
                assert_eq!(
                    received.load(Ordering::SeqCst),
                    1,
                    "an interrupted call was sent again: {error}"
                );
                assert_eq!(error.to_string(), outcome_unknown_error().to_string());
            }
            Ending::ProviderError => {
                // The provider reported its own failure, so the outcome is known and
                // Adam's harness retries an overload with a fresh permit.
                assert_eq!(
                    received.load(Ordering::SeqCst),
                    adam_harness::tool_loop_model_call_max_attempts() as usize,
                    "{error}"
                );
                assert_eq!(
                    classify_model_call_error(&error),
                    ModelCallErrorClass::Retry
                );
            }
        }
    }
}
