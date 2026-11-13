//! Request-scoped hosted inference. Provider and cloud credentials remain in the trusted broker.
#![allow(clippy::result_large_err)]
use crate::budgets;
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
use adam_harness::{
    HarnessError,
    error::ErrorShape,
    model_call_error::{ModelCallErrorClass, classify_model_call_error},
};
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
    pub(crate) client: reqwest::Client,
    /// The broker's TLS roots, so each call can build its own [`call_client`].
    roots: Vec<reqwest::Certificate>,
}

/// The broker transport: no proxy, no redirects, and only the given TLS roots.
fn transport(roots: &[reqwest::Certificate]) -> reqwest::ClientBuilder {
    roots.iter().fold(
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .tls_built_in_root_certs(false),
        |builder, root| builder.add_root_certificate(root.clone()),
    )
}

/// A client for one hosted call that sets `connected` once its connection to the broker
/// (or the sandbox relay) is made. Before that nothing was written, so a failure is a
/// call never sent; after it the broker may have the call. The relay owner draws the
/// same line with `is_connect` (`minion_owner::model_relay`). Adam reports both as one
/// network error, so the call needs its own client to tell them apart.
fn call_client(
    roots: &[reqwest::Certificate],
    connected: Arc<AtomicBool>,
) -> reqwest::Result<reqwest::Client> {
    transport(roots)
        .connector_layer(RecordConnect(connected))
        .build()
}

#[derive(Clone)]
struct RecordConnect(Arc<AtomicBool>);
impl<S> tower::Layer<S> for RecordConnect {
    type Service = RecordedConnect<S>;
    fn layer(&self, inner: S) -> Self::Service {
        RecordedConnect {
            inner,
            connected: self.0.clone(),
        }
    }
}
#[derive(Clone)]
struct RecordedConnect<S> {
    inner: S,
    connected: Arc<AtomicBool>,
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
        self.inner.poll_ready(cx)
    }
    fn call(&mut self, request: R) -> Self::Future {
        let connected = self.connected.clone();
        let connecting = self.inner.call(request);
        Box::pin(async move {
            let connection = connecting.await;
            if connection.is_ok() {
                connected.store(true, Ordering::SeqCst);
            }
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
            roots: Vec::new(),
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
            roots,
        })
    }
    /// A plain-HTTP configuration for a test server.
    #[cfg(test)]
    pub(crate) fn plain(url: String, service: String) -> Self {
        Self {
            url,
            service,
            client: reqwest::Client::new(),
            roots: Vec::new(),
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
        return Err(budgets::error("Invalid hosted model reservation."));
    }
    Ok(())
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
    Failed(ModelError),
}

/// Studio being down is worth waiting out. Any other answer fails the call as the person
/// reads it ([`budgets::studio_error`]): a refusal Studio typed for the person keeps its
/// reason, an earlier Studio's uncoded sentence passes on as written, and every other answer
/// reads as the agent's own sentence, Studio's text staying in the log. Nothing was sent, so
/// a retry never repeats a provider call.
fn reservation_error(error: anyhow::Error) -> Attempt {
    if studio_unavailable(&error) {
        tracing::warn!(error = %format!("{error:#}"), "hosted model reservation failed");
        return Attempt::Unavailable(budgets::error(RESERVATION_UNAVAILABLE));
    }
    Attempt::Failed(budgets::studio_error(error))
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
/// (`minion_owner::relay`), and the guest relay answers 504 after 40 seconds with no reply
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
/// the broker may have received the request. Neither Adam nor the broker sends such a call
/// again; [`resumable`] does, as a new reservation, while no part of its answer arrived.
pub(crate) use system_model_federation::OUTCOME_UNKNOWN;

/// A 503 means nothing reached the provider: the broker answers it only when Studio could
/// not admit the call, and the owner's relay only when it could not reach Studio or the
/// broker. So does a network error before the connection was made (`connected` false).
/// Like an unavailable reservation, these fail without a status once the wait runs out.
/// No other failure is waited out. A 502 marked [`OUTCOME_UNKNOWN`], or a network error
/// after the connection was made, becomes [`outcome_unknown_error`]: the broker may have
/// the call. That is without a status in a conversation, so Adam's harness, which retries
/// a 5xx or a network error, does not send it again, and with 425 in a task run, so
/// Adam's durable step retry does not either; [`open_again`] sends it again a bounded number
/// of times. Any other status passes through as the broker gave it: a 502 for a provider
/// error (a 429, an overload) stays retryable.
fn broker_error(error: ModelError, mode: RunMode, connected: bool) -> Attempt {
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
        Attempt::Failed(outcome_unknown_error(mode))
    } else {
        Attempt::Failed(error)
    }
}

/// A hosted call that must not be sent again, failed with `message`. Final in the call:
/// Adam neither retries it there nor names it a missing key (see [`budgets::error`]), and
/// a conversation parks the turn for the user to send again. A task run has nobody to
/// ask: Adam hands a `Recoverable` model error, as `Other` is, to its durable workflow,
/// which runs the step again and sends the call again. A `Retry` error would be resent by
/// the tool loop, so only `Terminal` fails the task without a second send. In a task the
/// error therefore carries a 4xx status, which Adam classifies `Terminal`, and the task
/// fails with this message. 425 (Too Early) is the status for a request a server will not
/// risk replaying.
fn not_sent_again(message: &str, mode: RunMode) -> ModelError {
    match mode {
        RunMode::Conversation => budgets::error(message),
        RunMode::Task => ModelError::ApiCall {
            provider: "hosted model broker".into(),
            status: 425,
            message: message.into(),
            body: String::new(),
            data: None,
            retryable: Some(false),
        },
    }
}

const INTERRUPTED: &str = "A model call was interrupted before it finished and was not repeated, so this turn stopped. The work done before it stands. Send a message to continue.";

fn outcome_unknown_error(mode: RunMode) -> ModelError {
    not_sent_again(INTERRUPTED, mode)
}

/// An [`outcome_unknown_error`], in either run mode.
fn interrupted(error: &ModelError) -> bool {
    match error {
        ModelError::Other(message)
        | ModelError::ApiCall {
            message,
            status: 425,
            ..
        } => message == INTERRUPTED,
        _ => false,
    }
}

/// Google ended the call with `CONTINUATION` (long decode): the provider finished and
/// billed this part, and the broker settled it. Adam then sends a second request with the
/// continuation token in the same stream, on the same, already spent permit. The broker's
/// Google policy admits no `continuationToken`, so it refuses that request with 400
/// before any claim, and Adam reports it as an error part. The call is final: sending it
/// again would pay for the first part twice.
fn continuation_error(mode: RunMode) -> ModelError {
    not_sent_again(
        "Hosted Google model output needs a continuation, which a hosted call cannot send, so it was not sent again.",
        mode,
    )
}

/// The mode of the run making this call, as Adam's harness reads it from the step context.
fn run_mode() -> RunMode {
    use adam::context::ContextReaderExt;
    adam::context::load_context()
        .ok()
        .and_then(|context| context.lock().get(&MODE_KEY).copied())
        .unwrap_or(RunMode::Conversation)
}

/// Retries an attempt while it reports Studio unavailable, with the pauses and the total
/// budget of [`UNAVAILABLE`].
async fn wait_out_unavailability<T, F, Fut>(
    abort: Option<&CancelToken>,
    mut attempt: F,
) -> ModelResult<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Attempt>>,
{
    let mut backoff = Backoff::start(UNAVAILABLE);
    loop {
        let error = match attempt().await {
            Ok(value) => return Ok(value),
            Err(Attempt::Failed(error)) => return Err(error),
            Err(Attempt::Unavailable(error)) => error,
        };
        let Some(delay) = backoff.next_delay() else {
            return Err(error);
        };
        tracing::warn!(%error, retry_in_ms = delay.as_millis() as u64, "hosted model call waiting for Studio");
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
    if !matches!(
        model.provider(),
        "openai.responses"
            | "anthropic.messages"
            | "google.vertex.chat"
            | "openrouter.chat"
            | "tuara.chat"
    ) || !request.headers.is_empty()
    {
        return Err(budgets::error(
            "Hosted inference requires supported stateless transport and host-owned headers.",
        ));
    }
    let config = CONFIG
        .get()
        .and_then(Option::as_ref)
        .ok_or_else(broker_unavailable)?;
    let context = adam::context::load_context().ok();
    let abort = request.abort.clone();
    let request = Arc::new(request);
    let (scope, bytes) = (Arc::new(scope), Arc::new(bytes));
    let open: Open = Arc::new(move || {
        let (model, request, scope, bytes) =
            (model.clone(), request.clone(), scope.clone(), bytes.clone());
        let context = context.clone();
        Box::pin(async move {
            let opening = wait_out_unavailability(request.abort.as_ref(), || {
                reserve_and_send(config, &model, &request, &scope, &bytes)
            });
            // A reservation from a sandbox reads its session scope from the step's
            // context, and a stream may be read, and so sent again, outside the step.
            match context {
                Some(context) => adam::context::scoped(context, opening).await,
                None => opening.await,
            }
        })
    });
    let mut retries = INTERRUPTED_RETRIES.iter();
    let first = open_again(&open, abort.as_ref(), &mut retries).await?;
    Ok(resumable(open, abort, first, retries))
}

/// The pause before each send again of a call interrupted before its answer started. Each
/// send is a new reservation: a fresh call ID and permit, so the broker's single admission
/// and Studio's accounting hold, and the interrupted call settles on its own.
const INTERRUPTED_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

/// One reservation and send of a call, waited out while Studio or the broker is unavailable.
type Open = Arc<dyn Fn() -> BoxFuture<'static, ModelResult<ModelStream>> + Send + Sync>;
type Retries = std::slice::Iter<'static, Duration>;

/// Opens the call, and opens it again after the next of `retries` while it is
/// [`interrupted`] before headers.
async fn open_again(
    open: &Open,
    abort: Option<&CancelToken>,
    retries: &mut Retries,
) -> ModelResult<ModelStream> {
    loop {
        match open().await {
            Err(error) if interrupted(&error) => pause(abort, retries, error).await?,
            opened => return opened,
        }
    }
}

/// Waits before an interrupted call is sent again, or gives back `error` when no retry is
/// left or the call was aborted.
async fn pause(
    abort: Option<&CancelToken>,
    retries: &mut Retries,
    error: ModelError,
) -> ModelResult<()> {
    let Some(delay) = retries.next() else {
        return Err(error);
    };
    tracing::warn!(
        retry_in_ms = delay.as_millis() as u64,
        "hosted model call interrupted before its answer started; sending it again"
    );
    match abort {
        Some(abort) => tokio::select! {
            biased;
            _ = abort.cancelled() => Err(ModelError::Aborted),
            _ = tokio::time::sleep(*delay) => Ok(()),
        },
        None => {
            tokio::time::sleep(*delay).await;
            Ok(())
        }
    }
}

/// Parts that carry nothing of the answer. They are held back until the answer starts.
fn before_answer(part: &ModelStreamPart) -> bool {
    matches!(
        part,
        ModelStreamPart::StreamStart { .. }
            | ModelStreamPart::ResponseMetadata(_)
            | ModelStreamPart::Custom { .. }
    )
}

/// The call's stream, sent again when it is [`interrupted`] before any part of the answer
/// reached the caller. Nothing then ran on the call's output and nothing was shown, so a
/// second send repeats no effect; only the provider may bill the broken call. Once the
/// answer started, an interruption stays final: the caller already has part of it.
fn resumable(
    open: Open,
    abort: Option<CancelToken>,
    first: ModelStream,
    retries: Retries,
) -> ModelStream {
    use futures::StreamExt;
    struct State {
        open: Open,
        abort: Option<CancelToken>,
        current: ModelStream,
        retries: Retries,
        held: Vec<ModelStreamPart>,
        ready: std::collections::VecDeque<ModelResult<ModelStreamPart>>,
        answered: bool,
        ended: bool,
    }
    let state = State {
        open,
        abort,
        current: first,
        retries,
        held: Vec::new(),
        ready: Default::default(),
        answered: false,
        ended: false,
    };
    Box::pin(futures::stream::unfold(state, |mut s| async move {
        loop {
            if let Some(item) = s.ready.pop_front() {
                return Some((item, s));
            }
            if s.ended {
                return None;
            }
            match s.current.next().await {
                Some(Ok(part)) if !s.answered && before_answer(&part) => s.held.push(part),
                Some(Err(error)) if !s.answered && interrupted(&error) => {
                    let reopened = match pause(s.abort.as_ref(), &mut s.retries, error).await {
                        Ok(()) => open_again(&s.open, s.abort.as_ref(), &mut s.retries).await,
                        Err(error) => Err(error),
                    };
                    match reopened {
                        Ok(stream) => {
                            s.held.clear();
                            s.current = stream;
                        }
                        Err(error) => {
                            s.ready.extend(s.held.drain(..).map(Ok));
                            s.ready.push_back(Err(error));
                            s.ended = true;
                        }
                    }
                }
                Some(item) => {
                    s.answered = true;
                    s.ready.extend(s.held.drain(..).map(Ok));
                    s.ready.push_back(item);
                }
                None => {
                    s.ready.extend(s.held.drain(..).map(Ok));
                    s.ended = true;
                }
            }
        }
    }))
}

async fn reserve_and_send(
    config: &Config,
    model: &SharedModel,
    request: &ModelRequest,
    scope: &Value,
    bytes: &[u8],
) -> Result<ModelStream, Attempt> {
    let mut observation =
        crate::telemetry::inference::Observation::new(model.provider(), model.model_id(), scope);
    let call = uuid::Uuid::new_v4().to_string();
    let args = json!({"scope":scope,"hostedBroker":true,"callId":call,"requestHash":format!("{:x}",Sha256::digest(bytes)),"provider":model.provider(),"modelId":model.model_id(),"inputBytes":bytes.len(),"inputTokens":null,"requestedOutputTokens":request.max_output_tokens.unwrap_or(4096).min(64_000)});
    // Built before reserving, so a client that cannot be built spends no permit.
    let connected = Arc::new(AtomicBool::new(false));
    let client = call_client(&config.roots, connected.clone())
        .map_err(|_| Attempt::Failed(broker_unavailable()))?;
    let reserved = budgets::execute("budget.reserve", args)
        .await
        .map_err(reservation_error)?;
    let receipt: Receipt = serde_json::from_value(reserved)
        .map_err(|_| Attempt::Failed(budgets::error("Invalid hosted model reservation.")))?;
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
    let remote: SharedModel = match model.provider() {
        "openrouter.chat" | "tuara.chat" => {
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
        "openai.responses" => {
            let mut remote = OpenAiResponsesModel::new(model.model_id(), auth)
                .with_base_url(format!("{}/openai/v1", config.url))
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
        "anthropic.messages" => {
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
        "google.vertex.chat" => {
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
        _ => unreachable!("provider validated before reservation"),
    };
    let deadline = Duration::from_millis(receipt.policy.deadline_unix_ms.saturating_sub(now_ms()));
    let stream = send(remote, request, &abort, deadline, &connected).await?;
    observation.headers();
    Ok(observation.stream(stream))
}

/// Sends one admitted call. No replay of its permit: the broker owns single admission
/// and wire accounting.
///
/// Once response headers arrive the broker has the call, so a body that breaks off (the
/// connection drops, or the broker interrupts it: an unknown upstream outcome, a
/// revocation, the deadline, an output overrun) leaves its outcome unknown here. Adam
/// reads a broken body as a retryable network error; the stream makes it final, like
/// the marked 502 in [`broker_error`], so the harness does not send the call again (only
/// [`resumable`] does, before the answer starts). A failure the provider reported itself arrives as its own event (the broker forwards
/// it and ends the body cleanly) and keeps the provider's classification. A Google
/// continuation Adam could not send is final too ([`continuation_error`]), and so, in a
/// task run, is any other failure after headers that Adam would retry as a durable step
/// ([`final_in_task`]). `connected` comes from the call's [`call_client`]. The run mode
/// is read here, inside the step's context, because the stream may be read outside it.
async fn send(
    remote: SharedModel,
    request: ModelRequest,
    abort: &CancelToken,
    deadline: Duration,
    connected: &AtomicBool,
) -> Result<ModelStream, Attempt> {
    use futures::StreamExt;
    let mode = run_mode();
    let stream = tokio::select! {biased;_=abort.cancelled()=>Err(ModelError::Aborted),_=tokio::time::sleep(deadline)=>{abort.cancel();Err(ModelError::Aborted)},result=remote.stream(request)=>result,}
        .map_err(|error| broker_error(error, mode, connected.load(Ordering::SeqCst)))?;
    Ok(Box::pin(stream.map(move |part| match part {
        Err(error @ ModelError::Network { .. }) => {
            tracing::warn!(%error, "hosted model stream interrupted");
            Err(outcome_unknown_error(mode))
        }
        Ok(ModelStreamPart::Error {
            error_type: Some(kind),
            message,
        }) if kind.starts_with("CONTINUATION_") => {
            tracing::warn!(%kind, %message, "hosted Google continuation not sent");
            Err(continuation_error(mode))
        }
        Ok(ModelStreamPart::Error {
            message,
            error_type,
        }) => {
            let shape = HarnessError::Shape(ErrorShape {
                message: message.clone(),
                error_type: error_type.clone(),
                ..Default::default()
            });
            match final_in_task(shape, mode) {
                Some(error) => Err(error),
                None => Ok(ModelStreamPart::Error {
                    message,
                    error_type,
                }),
            }
        }
        Err(error) => {
            let error = Arc::new(error);
            match final_in_task(HarnessError::Model(error.clone()), mode) {
                Some(error) => Err(error),
                None => Err(Arc::into_inner(error).expect("the probe was dropped")),
            }
        }
        part => part,
    })))
}

/// In a task run Adam sends the whole call again, as a durable step retry, for a model
/// error it classifies `Recoverable`. After headers the broker had the call, and the
/// provider may already have billed it, whether the failure is one the provider reported
/// (OpenAI's `error` or `response.failed`, a Google `error`) or one Adam's client raised
/// itself (a malformed event). So, like an unknown outcome, such an error fails the task
/// ([`not_sent_again`]) with its own message. Adam classifies the same error the same
/// way here (`classify_model_call_error`). A conversation keeps the error and parks the
/// turn; a `Retry` error stays retryable, as the contract allows for a known failure.
fn final_in_task(error: HarnessError, mode: RunMode) -> Option<ModelError> {
    (mode == RunMode::Task && classify_model_call_error(&error) == ModelCallErrorClass::Recoverable)
        .then(|| {
            tracing::warn!(%error, "hosted model call failed after headers in a task run");
            not_sent_again(&error.error_message(), mode)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budgets::RESERVATION_FAILED;
    use wiremock::{Mock, MockServer, Respond, ResponseTemplate, matchers::path};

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
            message: "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.".into(),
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
        assert!(matches!(error, ModelError::Other(_)), "{error:?}");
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
        assert!(matches!(uncoded, ModelError::Other(_)), "{uncoded:?}");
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
        assert!(
            matches!(unreachable, ModelError::Other(_)),
            "{unreachable:?}"
        );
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
        assert!(matches!(absent, ModelError::Other(_)), "{absent:?}");
        let call = |provider: &str| {
            let model: SharedModel =
                Arc::new(adam::model::MockModel::default().with_provider(provider));
            stream(model, ModelRequest::default(), json!({}), Vec::new())
        };
        let Err(absent) = call("anthropic.messages").await else {
            panic!("an unconfigured broker streamed");
        };
        assert!(matches!(absent, ModelError::Other(_)), "{absent:?}");
        assert_eq!(absent.to_string(), "Model broker is unavailable.");
        let Err(unsupported) = call("mock").await else {
            panic!("an unsupported transport streamed");
        };
        assert!(
            matches!(unsupported, ModelError::Other(_)),
            "{unsupported:?}"
        );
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
        // The host relay answers 503 when its upstream fails (`minion_owner::relay`).
        for status in [502, 503, 504] {
            assert!(studio_unavailable(&refused(status)), "{status}");
            let Attempt::Unavailable(error) = reservation_error(refused(status)) else {
                panic!("relay {status} was not waited out");
            };
            assert_eq!(error.to_string(), RESERVATION_UNAVAILABLE);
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
        use adam_harness::model_call_error::{ModelCallErrorClass, classify_model_call_error};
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
                    RunMode::Conversation,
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
        assert!(started.elapsed() <= UNAVAILABLE.budget);
    }
    #[tokio::test(start_paused = true)]
    async fn a_call_the_broker_may_have_received_or_a_refused_binding_is_not_sent_again() {
        use adam_harness::model_call_error::{ModelCallErrorClass, classify_model_call_error};
        // The owner's relay answers 502 marked `OUTCOME_UNKNOWN` once the broker may have
        // the request, and 403 for a revoked or stale binding (`minion_owner::model_relay`).
        let unknown =
            json!({"error":{"message":"Model request outcome unknown","type":OUTCOME_UNKNOWN}});
        for mode in [RunMode::Conversation, RunMode::Task] {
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
                            mode,
                            true,
                        ))
                    }
                })
                .await;
                assert_eq!(attempts.get(), 1, "{status} was reserved again");
                assert_eq!(started.elapsed(), Duration::ZERO, "{status} waited");
                // Nor does Adam's tool loop retry it with a fresh reservation, nor, in a
                // task, Adam's durable step retry (it re-runs a `Recoverable` step).
                let error = adam_harness::HarnessError::from(result.unwrap_err());
                let class = classify_model_call_error(&error);
                assert_ne!(class, ModelCallErrorClass::Retry, "{status}: {error}");
                if mode == RunMode::Task {
                    assert_eq!(class, ModelCallErrorClass::Terminal, "{status}: {error}");
                }
            }
        }
    }
    /// On the direct transport the broker's own bodies reach Adam's provider client. Only
    /// its unknown upstream outcome stops a retry; a provider error stays retryable.
    #[tokio::test]
    async fn a_direct_broker_call_with_an_unknown_outcome_is_not_sent_again() {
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
            let Attempt::Failed(error) = broker_error(error, RunMode::Conversation, true) else {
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
    /// A task run has no user to ask, and Adam's durable workflow runs a task step again
    /// when its model error is `Recoverable`. A body that broke after headers must
    /// still be sent exactly once: the task fails with the outcome-unknown message.
    #[tokio::test]
    async fn a_task_call_interrupted_after_headers_is_not_sent_again_by_a_step_retry() {
        use super::stream_fixture::{Ending, broker, hosted, run_task};
        use std::sync::atomic::Ordering;
        let (url, received) = broker(Ending::Drops).await;
        let done = run_task(hosted(&url)).await;
        assert_eq!(
            received.load(Ordering::SeqCst),
            1,
            "a durable step retry sent the call again: {done:?}"
        );
        let done = done.unwrap();
        assert_eq!(done["is_error"], true, "{done}");
        assert_eq!(
            done["output"],
            "A model call was interrupted before it finished and was not repeated, so this turn stopped. The work done before it stands. Send a message to continue."
        );
    }
    /// A provider failure reported in its own event after output started: the broker
    /// relays it and ends the body cleanly. Adam classifies OpenAI's `error` and
    /// `response.failed` (as `Other`) and a Google `error` (an error part) `Recoverable`,
    /// so a task run's durable step retry sent the whole call again, four times in all.
    /// The task now fails with the provider's message after one send.
    #[tokio::test]
    async fn a_provider_failure_after_output_fails_the_task_without_sending_the_call_again() {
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
        for (hosted, generate, case, body, message) in cases {
            let broker = MockServer::builder().start().await;
            Mock::given(path(generate))
                .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
                .mount(&broker)
                .await;
            let done = run_task(hosted(&broker.uri())).await;
            let sent = broker.received_requests().await.unwrap().len();
            assert_eq!(sent, 1, "{case}: sent {sent} times: {done:?}");
            let done = done.unwrap();
            assert_eq!(done["is_error"], true, "{case}: {done}");
            assert_eq!(done["output"], message, "{case}");
        }
    }

    /// A call whose connection to the broker was never made reached nobody: like the
    /// relay owner's 503 for a connect failure, it is waited out with a fresh permit.
    /// Once connected, a failure before headers may have reached the broker, so it is
    /// final (`Ending::DropsBeforeHeaders` above).
    #[tokio::test]
    async fn a_direct_call_that_never_connected_is_waited_out() {
        let connected = Arc::new(AtomicBool::new(false));
        let remote: SharedModel = Arc::new(
            AnthropicModel::new(
                "claude-test",
                ModelAuth::Source(Arc::new(PermitSource("p".repeat(64)))),
            )
            .with_base_url(format!(
                "http://{}/anthropic/v1",
                super::stream_fixture::REFUSED
            ))
            .with_http_client(call_client(&[], connected.clone()).unwrap()),
        );
        let attempt = send(
            remote,
            ModelRequest::default(),
            &CancelToken::new(),
            Duration::from_secs(30),
            &connected,
        )
        .await;
        assert!(matches!(attempt, Err(Attempt::Unavailable(_))));
        assert!(!connected.load(Ordering::SeqCst));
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
            "a durable step retry sent the call again: {done:?}"
        );
        let done = done.unwrap();
        assert_eq!(done["is_error"], true, "{done}");
        assert_eq!(
            done["output"],
            "Hosted Google model output needs a continuation, which a hosted call cannot send, so it was not sent again."
        );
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
mod resumable_tests {
    use super::*;
    use futures::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Parts = Vec<ModelResult<ModelStreamPart>>;

    fn start() -> ModelResult<ModelStreamPart> {
        Ok(ModelStreamPart::StreamStart {
            warnings: Vec::new(),
        })
    }
    fn text(delta: &str) -> ModelResult<ModelStreamPart> {
        Ok(ModelStreamPart::TextDelta {
            id: "t".into(),
            delta: delta.into(),
        })
    }
    fn broke(mode: RunMode) -> ModelResult<ModelStreamPart> {
        Err(outcome_unknown_error(mode))
    }

    /// An `Open` whose `n`th attempt is `attempt(n)`, and the number of attempts it made.
    fn opener(
        attempt: impl Fn(usize) -> ModelResult<Parts> + Send + Sync + 'static,
    ) -> (Open, Arc<AtomicUsize>) {
        let opened = Arc::new(AtomicUsize::new(0));
        let open: Open = Arc::new({
            let opened = opened.clone();
            move || {
                let stream = attempt(opened.fetch_add(1, Ordering::SeqCst))
                    .map(|parts| Box::pin(futures::stream::iter(parts)) as ModelStream);
                Box::pin(async move { stream })
            }
        });
        (open, opened)
    }

    /// What the caller reads from the call, as the text of each part.
    async fn read(open: &Open, abort: Option<CancelToken>) -> Vec<String> {
        let mut retries = INTERRUPTED_RETRIES.iter();
        let first = match open_again(open, abort.as_ref(), &mut retries).await {
            Ok(first) => first,
            Err(error) => return vec![format!("error: {error}")],
        };
        resumable(open.clone(), abort, first, retries)
            .map(|part| match part {
                Ok(ModelStreamPart::StreamStart { .. }) => "start".to_owned(),
                Ok(ModelStreamPart::TextDelta { delta, .. }) => delta,
                Ok(part) => format!("{part:?}"),
                Err(error) => format!("error: {error}"),
            })
            .collect()
            .await
    }

    /// A body that broke off before any part of the answer leaves nothing the caller saw
    /// or acted on, so the call is reserved and sent again, in both run modes, and the
    /// caller reads one whole answer.
    #[tokio::test(start_paused = true)]
    async fn a_call_interrupted_before_its_answer_is_sent_again() {
        for mode in [RunMode::Conversation, RunMode::Task] {
            let (open, opened) = opener(move |n| {
                Ok(match n {
                    0 => vec![start(), broke(mode)],
                    _ => vec![start(), text("whole answer")],
                })
            });
            let started = tokio::time::Instant::now();
            assert_eq!(
                read(&open, None).await,
                ["start", "whole answer"],
                "{mode:?}"
            );
            assert_eq!(opened.load(Ordering::SeqCst), 2, "{mode:?}");
            assert_eq!(started.elapsed(), INTERRUPTED_RETRIES[0], "{mode:?}");
        }
    }

    /// The owner's relay or the broker answering an unknown outcome before headers is
    /// sent again the same way, at most twice, and then fails as before.
    #[tokio::test(start_paused = true)]
    async fn a_call_interrupted_before_headers_is_sent_again_at_most_twice() {
        let (open, opened) = opener(|n| match n {
            0 | 1 => Err(outcome_unknown_error(RunMode::Conversation)),
            _ => Ok(vec![text("answer")]),
        });
        assert_eq!(read(&open, None).await, ["answer"]);
        assert_eq!(opened.load(Ordering::SeqCst), 3);

        let (open, opened) = opener(|_| Ok(vec![start(), broke(RunMode::Conversation)]));
        let started = tokio::time::Instant::now();
        assert_eq!(
            read(&open, None).await,
            ["start", &format!("error: {INTERRUPTED}")]
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1 + INTERRUPTED_RETRIES.len());
        assert_eq!(
            started.elapsed(),
            INTERRUPTED_RETRIES.iter().sum::<Duration>()
        );
    }

    /// Once part of the answer reached the caller it may have been shown or acted on, so
    /// an interruption then stays final and the call is sent once.
    #[tokio::test(start_paused = true)]
    async fn a_call_interrupted_after_its_answer_started_is_not_sent_again() {
        let (open, opened) = opener(|_| Ok(vec![start(), text("partial"), broke(RunMode::Task)]));
        assert_eq!(
            read(&open, None).await,
            [
                "start".to_owned(),
                "partial".to_owned(),
                format!("error: {}", outcome_unknown_error(RunMode::Task))
            ]
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }

    /// Any other failure keeps its own handling: Adam classifies and retries it as before.
    #[tokio::test(start_paused = true)]
    async fn other_failures_are_not_sent_again_here() {
        let (open, opened) = opener(|_| Ok(vec![start(), Err(budgets::error("Overloaded"))]));
        assert_eq!(read(&open, None).await, ["start", "error: Overloaded"]);
        assert_eq!(opened.load(Ordering::SeqCst), 1);
        let (open, opened) = opener(|_| Err(budgets::error(RESERVATION_UNAVAILABLE)));
        assert_eq!(
            read(&open, None).await,
            [format!("error: {RESERVATION_UNAVAILABLE}")]
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1);
    }

    /// A call the caller aborts while it waits to be sent again ends at once.
    #[tokio::test(start_paused = true)]
    async fn an_abort_ends_the_wait_before_a_call_is_sent_again() {
        let (open, opened) = opener(|_| Ok(vec![broke(RunMode::Conversation)]));
        let abort = CancelToken::new();
        let reading = tokio::spawn({
            let (open, abort) = (open.clone(), abort.clone());
            async move { read(&open, Some(abort)).await }
        });
        tokio::time::sleep(INTERRUPTED_RETRIES[0] / 2).await;
        abort.cancel();
        assert_eq!(
            reading.await.unwrap(),
            [format!("error: {}", ModelError::Aborted)]
        );
        assert_eq!(opened.load(Ordering::SeqCst), 1);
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
                selected.definition("Selected", false).model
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
                        received.fetch_add(1, Ordering::SeqCst);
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
                        let _ = socket.write_all(response.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            }
        });
        (url, received)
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
    /// each call builds its own remote on its own [`call_client`].
    struct Hosted {
        descriptor: SharedModel,
        remote: fn(&str, reqwest::Client) -> SharedModel,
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
                let connected = Arc::new(AtomicBool::new(false));
                let client = call_client(&[], connected.clone()).unwrap();
                send(
                    (self.remote)(&self.url, client),
                    request,
                    &CancelToken::new(),
                    Duration::from_secs(30),
                    &connected,
                )
                .await
                .map_err(|(Attempt::Failed(error) | Attempt::Unavailable(error))| error)
            })
        }
    }
    fn hosted_with(url: &str, remote: fn(&str, reqwest::Client) -> SharedModel) -> SharedModel {
        Arc::new(Hosted {
            descriptor: remote(url, reqwest::Client::new()),
            remote,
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
            Ending::DropsBeforeHeaders | Ending::Drops => {
                assert_eq!(
                    received.load(Ordering::SeqCst),
                    1,
                    "an interrupted call was sent again: {error}"
                );
                assert_eq!(
                    error.to_string(),
                    outcome_unknown_error(RunMode::Conversation).to_string()
                );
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
