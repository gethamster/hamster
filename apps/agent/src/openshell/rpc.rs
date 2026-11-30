use super::{
    config::{Config, Context},
    wire,
};
use anyhow::{Result, ensure};
use prost::Message;
use std::{sync::Arc, time::Duration};
use tonic::{
    Request,
    body::Body,
    client::Grpc,
    transport::{Certificate, Channel, ClientTlsConfig, Endpoint},
};
use tonic_prost::ProstCodec;

/// The most characters of a gateway explanation kept in errors and logs.
const MAX_DETAIL: usize = 300;

/// The status code and its bounded, non-secret explanation for logs and errors.
pub(crate) fn describe(status: &tonic::Status) -> String {
    let message: String = status.message().chars().take(MAX_DETAIL).collect();
    if message.is_empty() {
        status.code().to_string()
    } else {
        format!("{}: {message}", status.code())
    }
}

/// Marks an OpenShell call that Access or the gateway declined for its own reasons:
/// an admission, rate or capacity limit, an overloaded Access, or an Access this
/// process could not reach. Such a refusal says nothing about the sandbox.
#[derive(Debug)]
pub(crate) struct CallerRefused;

impl std::fmt::Display for CallerRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("declined by the gateway or Access")
    }
}

impl std::error::Error for CallerRefused {}

/// The gateway's answer when it could not record a request in its own store (on a
/// shared hosted gateway, its SQLite store was locked by other writes). It is about
/// the gateway, never the sandbox, and the same call succeeds once the store frees.
const GATEWAY_STORE_FAILED: &str = "mutation admission storage failed";

/// Whether a status is a caller-side refusal (see [`CallerRefused`]): the gateway's
/// `ResourceExhausted` (its admission, rate and capacity limits), its own store failing
/// to record the request (`GATEWAY_STORE_FAILED`), or an Access refusal surfaced by
/// `surface_http_errors` with HTTP 429 or a 5xx status. The gateway's `Unavailable` is
/// not one: it also means the sandbox's supervisor session is not connected, which is
/// the sandbox's own failure.
pub(crate) fn refused_by_caller(status: &tonic::Status) -> bool {
    match status.code() {
        tonic::Code::ResourceExhausted => true,
        tonic::Code::Internal => {
            status.message() == GATEWAY_STORE_FAILED
                || http_refusal(status).is_some_and(|http| {
                    http == http::StatusCode::TOO_MANY_REQUESTS || http.is_server_error()
                })
        }
        _ => false,
    }
}

/// Whether Access refused the call because the tenant's calls for this minute are
/// spent (429). The refusal spends nothing and ends when the minute does.
/// [`status_error`] keeps the HTTP status only in its explanation.
pub(crate) fn rate_limited(error: &anyhow::Error) -> bool {
    error.downcast_ref::<CallerRefused>().is_some()
        && error
            .chain()
            .any(|cause| cause.to_string().contains("HTTP 429 "))
}

/// Whether Access itself refused the call with a 4xx answer: its rate limit (429),
/// a denied authorization (403), or a request it does not accept. The same call
/// gets the same answer a moment later, and all but the 429 spend the caller's
/// access limit, so such a read is not replayed.
fn refused_by_request(status: &tonic::Status) -> bool {
    status.code() == tonic::Code::PermissionDenied
        || (status.code() == tonic::Code::Internal
            && http_refusal(status).is_some_and(|http| http.is_client_error()))
}

/// Whether Access itself answered that it could not complete the call: a 502 or 503
/// with Access's own error body, as when Studio gives no authorization decision or the
/// gateway does not answer the sandbox identity lookup. Asking again within a second
/// meets the same condition, spends the tenant's access limit and makes Access ask
/// Studio again, so such a read is not replayed. A failure without Access's answer (a
/// reset connection, or a proxy in front of Access) is still replayed.
fn unavailable_at_access(status: &tonic::Status) -> bool {
    status.code() == tonic::Code::Internal
        && http_refusal(status).is_some_and(|http| {
            http == http::StatusCode::BAD_GATEWAY || http == http::StatusCode::SERVICE_UNAVAILABLE
        })
        && status
            .message()
            .split_once(": ")
            .is_some_and(|(_, body)| body.starts_with(r#"{"error":{"code":""#))
}

/// Whether Access answered 401: it, or Studio when Access asked it, did not accept the
/// caller's token. That says nothing about the sandbox, and the caller presents its
/// current token with the next call. The gateway's own `Unauthenticated` is a different
/// answer: it can mean the sandbox's supervisor lost its session.
/// [`status_error`] keeps the HTTP status only in its explanation.
pub(crate) fn identity_not_accepted(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<tonic::Status>()
        .is_some_and(|status| status.code() == tonic::Code::Internal)
        && error
            .chain()
            .any(|cause| cause.to_string().contains("HTTP 401 "))
}

/// A refused call as one error shape: `describe`'s explanation after `context`, marked
/// [`CallerRefused`] when the refusal is the caller side's, over a source status with the
/// same code so callers can still read it. The source drops the message, metadata and
/// details, which the explanation already bounds.
pub(crate) fn status_error(context: &str, status: &tonic::Status) -> anyhow::Error {
    let message = format!("{context} {}", describe(status));
    let source = anyhow::Error::new(tonic::Status::new(status.code(), ""));
    if refused_by_caller(status) {
        source.context(CallerRefused).context(message)
    } else {
        source.context(message)
    }
}

/// Access was not reachable for this call, which is the caller side's condition.
fn unreachable_access() -> anyhow::Error {
    anyhow::Error::new(CallerRefused).context("OpenShell access unavailable")
}

/// The HTTP status of an Access refusal `surface_http_errors` carried in a status.
fn http_refusal(status: &tonic::Status) -> Option<http::StatusCode> {
    let code = status.message().strip_prefix("HTTP ")?.get(..3)?;
    http::StatusCode::from_bytes(code.as_bytes()).ok()
}

type HttpErrorFuture<E> = futures::future::BoxFuture<'static, Result<http::Response<Body>, E>>;
type AccessChannel = tower::util::AndThen<
    Channel,
    fn(http::Response<Body>) -> HttpErrorFuture<tonic::transport::Error>,
>;

/// Access refuses a call with an HTTP error and a JSON body, not a gRPC status. Tonic
/// would decode that body as a frame and report only "invalid compression flag: 123",
/// so the refusal carries its HTTP status and bounded safe explanation. Preserve
/// permission denial as a typed status so lifecycle retries can park it.
fn surface_http_errors<E: Send + 'static>(response: http::Response<Body>) -> HttpErrorFuture<E> {
    Box::pin(async move {
        let grpc = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("application/grpc"));
        if response.status() == http::StatusCode::OK || grpc {
            return Ok(response);
        }
        let (parts, mut body) = response.into_parts();
        if parts.status == http::StatusCode::FORBIDDEN {
            return Ok(tonic::Status::permission_denied("sandbox access denied").into_http());
        }
        let mut detail = Vec::new();
        let mut unreadable = false;
        // A UTF-8 character is at most four bytes, so this many keep `MAX_DETAIL` whole
        // characters of a longer body.
        let limit = MAX_DETAIL * 4;
        while detail.len() < limit {
            match http_body_util::BodyExt::frame(&mut body).await {
                Some(Ok(frame)) => {
                    if let Ok(data) = frame.into_data() {
                        let room = limit - detail.len();
                        detail.extend_from_slice(&data[..data.len().min(room)]);
                    }
                }
                Some(Err(_)) => {
                    unreadable = true;
                    break;
                }
                None => break,
            }
        }
        let detail = match (detail.is_empty(), unreadable) {
            (true, false) => return Ok(http::Response::from_parts(parts, Body::default())),
            (true, true) => "unreadable response body".into(),
            (false, _) => String::from_utf8_lossy(&detail),
        };
        // `http_refusal` reads the status back from this message's `HTTP ` prefix.
        let message = format!("HTTP {}: {detail}", parts.status)
            .chars()
            .take(MAX_DETAIL)
            .collect::<String>();
        Ok(tonic::Status::internal(message).into_http())
    })
}

#[derive(Clone)]
pub struct Rpc {
    pub config: Arc<Config>,
    pub context: Context,
    pub sandbox_id: Option<String>,
    pub runtime: Option<super::runtime::Runtime>,
    endpoint: Endpoint,
    channel: AccessChannel,
    /// The same connection without `surface_http_errors`, for Access's plain HTTP routes.
    plain: Channel,
    identity: system_identity::ServiceClient,
}
impl Rpc {
    pub async fn connect(config: Arc<Config>, context: Context) -> Result<Self> {
        let mut endpoint = Endpoint::from_shared(config.endpoint.clone())?
            .connect_timeout(Duration::from_secs(10));
        if config.endpoint.starts_with("https://") {
            let mut tls = ClientTlsConfig::new().with_webpki_roots();
            if let Some(path) = &config.ca_file {
                tls = tls.ca_certificate(Certificate::from_pem(tokio::fs::read(path).await?));
            }
            endpoint = endpoint.tls_config(tls)?;
        }
        let channel = endpoint
            .connect()
            .await
            .map_err(|_| anyhow::anyhow!("OpenShell access connection failed"))?;
        let plain = channel.clone();
        let channel = tower::ServiceExt::and_then(channel, surface_http_errors as fn(_) -> _);
        let identity = crate::integration_config::load_service_identity(&config.identity_file)?;
        Ok(Self {
            runtime: Some(config.runtime),
            identity,
            config,
            context,
            sandbox_id: None,
            endpoint,
            channel,
            plain,
        })
    }
    pub fn scope(&self) -> Option<wire::Workspace> {
        Some(wire::Workspace {
            workspace: self.config.workspace.clone(),
        })
    }
    async fn request<T>(&self, value: T, operation: &str) -> Result<Request<T>> {
        let token = self.identity.bearer().await?;
        self.request_as(value, operation, &token)
    }
    fn request_as<T>(&self, value: T, operation: &str, token: &str) -> Result<Request<T>> {
        let mut request = Request::new(value);
        if let Some(runtime) = self.runtime {
            request
                .metadata_mut()
                .insert("x-openshell-runtime", runtime.as_str().parse()?);
        }
        for (name, value) in [
            ("authorization", format!("Bearer {token}")),
            ("x-studio-actor-id", self.context.actor_id.clone()),
            (
                "x-studio-organization-id",
                self.context.organization_id.clone(),
            ),
            (
                "x-studio-conversation-id",
                self.context.conversation_id.clone(),
            ),
            ("x-studio-project-id", self.context.project_id.clone()),
            ("x-studio-operation-id", operation.to_owned()),
        ] {
            // The backend routing label is optional; whole-environment placements omit it.
            if value.is_empty() && name == "x-studio-project-id" {
                continue;
            }
            let mut value = value.parse::<tonic::metadata::MetadataValue<_>>()?;
            value.set_sensitive(true);
            request.metadata_mut().insert(name, value);
        }
        if let Some(grant) = &self.context.external_grant_id {
            let mut value = grant.parse::<tonic::metadata::MetadataValue<_>>()?;
            value.set_sensitive(true);
            request
                .metadata_mut()
                .insert("x-studio-external-grant-id", value);
        }
        if let Some(id) = &self.sandbox_id {
            request
                .metadata_mut()
                .insert("x-openshell-sandbox-id", id.parse()?);
        }
        Ok(request)
    }
    pub async fn unary<B, T>(&self, method: &'static str, body: B, operation: &str) -> Result<T>
    where
        B: Message + Default + Clone + Send + Sync + 'static,
        T: Message + Default + Send + Sync + 'static,
    {
        self.unary_status(method, body, operation)
            .await?
            .map_err(|status| status_error("OpenShell access returned", &status))
    }
    pub async fn unary_status<B, T>(
        &self,
        method: &'static str,
        body: B,
        operation: &str,
    ) -> Result<std::result::Result<T, tonic::Status>>
    where
        B: Message + Default + Clone + Send + Sync + 'static,
        T: Message + Default + Send + Sync + 'static,
    {
        Ok(self
            .unary_response(method, body, operation)
            .await?
            .map(|response| response.into_inner()))
    }
    /// A unary call whose response headers the caller reads, such as the start
    /// image access reports on a project-template `CreateSandbox`.
    pub async fn unary_response<B, T>(
        &self,
        method: &'static str,
        body: B,
        operation: &str,
    ) -> Result<std::result::Result<tonic::Response<T>, tonic::Status>>
    where
        B: Message + Default + Clone + Send + Sync + 'static,
        T: Message + Default + Send + Sync + 'static,
    {
        let deadline = tokio::time::Instant::now() + unary_timeout(method);
        for attempt in 0..3 {
            let mut client =
                Grpc::new(self.channel.clone()).max_decoding_message_size(4 * 1024 * 1024);
            client.ready().await.map_err(|_| unreachable_access())?;
            let request = self.request(body.clone(), operation).await?;
            let result = tokio::time::timeout_at(
                deadline,
                client.unary(
                    request,
                    http::uri::PathAndQuery::from_static(method),
                    ProstCodec::<B, T>::default(),
                ),
            )
            .await
            .map_err(|_| anyhow::anyhow!("OpenShell request timed out"))?;
            // A transient proxy failure during readiness must not destroy and recreate
            // an otherwise healthy sandbox. Only side-effect-free reads are replayed.
            let retry = result.as_ref().err().is_some_and(|status| {
                matches!(
                    method,
                    "/openshell.v1.OpenShell/GetSandbox"
                        | "/openshell.v1.OpenShell/GetSandboxPolicyStatus"
                ) && matches!(
                    status.code(),
                    tonic::Code::Unavailable | tonic::Code::Internal | tonic::Code::Unknown
                ) && !refused_by_request(status)
                    && !unavailable_at_access(status)
            });
            if retry && attempt < 2 {
                tokio::time::sleep(Duration::from_millis(100 * (attempt + 1))).await;
                continue;
            }
            return Ok(result);
        }
        unreachable!("bounded read attempts always return")
    }
    pub async fn find(&self, name: &str) -> Result<Option<wire::Sandbox>> {
        let result = self
            .unary_status::<_, wire::SandboxResponse>(
                "/openshell.v1.OpenShell/GetSandbox",
                wire::Get {
                    name: name.into(),
                    workspace_scope: self.scope(),
                },
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        match result {
            Ok(response) => {
                Ok(Some(response.sandbox.ok_or_else(|| {
                    anyhow::anyhow!("OpenShell response omitted sandbox")
                })?))
            }
            Err(status) if status.code() == tonic::Code::NotFound => Ok(None),
            Err(status) => Err(status_error("OpenShell lookup returned", &status)),
        }
    }
    pub async fn exec(
        &self,
        mut request: wire::Exec,
    ) -> Result<(tokio::sync::mpsc::Sender<wire::Input>, ExecEvents)> {
        let operation = request.request_id.clone();
        let (sender, receiver) = tokio::sync::mpsc::channel(8);
        // Interactive OpenShell reads initial input from subsequent stdin frames.
        // Keep it in the stream so large initial input cannot fill the channel
        // before the HTTP request starts or race later interactive writes.
        let initial_stdin = bytes::Bytes::from(std::mem::take(&mut request.stdin));
        let initial = futures::stream::once(async move {
            wire::Input {
                payload: Some(wire::input::Payload::Start(request)),
            }
        });
        let stdin = futures::stream::unfold(initial_stdin, |mut remaining| async move {
            if remaining.is_empty() {
                return None;
            }
            let chunk = remaining.split_to(remaining.len().min(65536));
            Some((
                wire::Input {
                    payload: Some(wire::input::Payload::Stdin(chunk.to_vec())),
                },
                remaining,
            ))
        });
        let interactive = futures::stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|value| (value, receiver))
        });
        use futures::StreamExt;
        let stream = initial.chain(stdin).chain(interactive);
        let request = self.request(stream, &operation).await?;
        // Bulk exports can pause while their destination acknowledges a block.
        // Give each exec its own receive window so those acknowledgements and
        // unrelated transfers remain readable while a source is backpressured.
        let channel = self
            .endpoint
            .connect()
            .await
            .map_err(|_| unreachable_access())?;
        let channel: AccessChannel =
            tower::ServiceExt::and_then(channel, surface_http_errors as fn(_) -> _);
        let mut client = Grpc::new(channel).max_decoding_message_size(4 * 1024 * 1024);
        client.ready().await.map_err(|_| unreachable_access())?;
        let response = tokio::time::timeout(
            Duration::from_secs(30),
            client.streaming(
                request,
                http::uri::PathAndQuery::from_static(
                    "/openshell.v1.OpenShell/ExecSandboxInteractive",
                ),
                ProstCodec::<wire::Input, wire::Event>::default(),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("OpenShell execution start timed out"))?
        .map_err(|status| status_error("OpenShell execution returned", &status))?;
        Ok((sender, ExecEvents(response.into_inner())))
    }
    pub async fn forward(
        &self,
        name: &str,
        port: u16,
        input: adam::BoxStream<'static, bytes::Bytes>,
    ) -> Result<adam::BoxStream<'static, Result<bytes::Bytes, adam::BoxError>>> {
        use futures::{StreamExt, TryStreamExt};
        let initial = wire::ForwardFrame {
            payload: Some(wire::forward::Payload::Init(wire::ForwardInit {
                sandbox: name.into(),
                workspace: self.config.workspace.clone(),
                tcp: Some(wire::TcpTarget {
                    host: "127.0.0.1".into(),
                    port: port.into(),
                }),
            })),
        };
        // Sandbox access rechecks an open stream with the stream's token and ends the
        // stream when that token expires. So a stream opens with a token that has most
        // of its lifetime left, not the cached one a request may use until its last 15
        // seconds, and presents a newer one in time when sandbox access takes renewals.
        let token = self.identity.stream_token().await?;
        let (renew, renewals) = tokio::sync::mpsc::channel(1);
        let frames = futures::stream::once(async move { initial })
            .chain(super::stream_renewal::frames(input, renewals));
        let request = self.request_as(frames, &uuid::Uuid::new_v4().to_string(), token.expose())?;
        let mut client = Grpc::new(self.channel.clone()).max_decoding_message_size(4 * 1024 * 1024);
        client.ready().await.map_err(|_| unreachable_access())?;
        let response = tokio::time::timeout(
            Duration::from_secs(30),
            client.streaming(
                request,
                http::uri::PathAndQuery::from_static("/openshell.v1.OpenShell/ForwardTcp"),
                ProstCodec::<wire::ForwardFrame, wire::ForwardFrame>::default(),
            ),
        )
        .await
        .map_err(|_| anyhow::anyhow!("OpenShell preview connection timed out"))?
        .map_err(|status| status_error("OpenShell preview returned", &status))?;
        // An older sandbox access offers no renewal and would end the stream on the
        // frame. Dropping `renew` there leaves the stream with its opening token, which
        // lasts 240 seconds or more.
        if super::stream_renewal::offered(response.metadata()) {
            tokio::spawn(super::stream_renewal::keep_current(
                self.identity.clone(),
                token,
                renew,
            ));
        }
        Ok(Box::pin(
            response
                .into_inner()
                .map_err(|status| {
                    adam::BoxError::from(status_error("OpenShell preview stream returned", &status))
                })
                .and_then(|frame| async move {
                    match frame.payload {
                        Some(wire::forward::Payload::Data(data)) => Ok(bytes::Bytes::from(data)),
                        _ => Err(adam::BoxError::from("invalid OpenShell preview response")),
                    }
                }),
        ))
    }
    /// Holds `POST /v1/owner/model-calls` open on Access while one hosted model call is
    /// in progress, so a stop of Access waits for the call (`system_sandbox_access::drain`).
    /// Dropping the returned hold closes the request.
    /// - `Ok(None)`: Access gave neither a hold nor a refusal (an Access without the
    ///   route answers 404). The call goes ahead without a hold.
    /// - `Err`: Access is stopping (503), or did not answer in 5 seconds. A response
    ///   could not reach the sandbox through it, so the call must not be sent.
    pub async fn hold_model_call(&self) -> Result<Option<Box<dyn Send>>> {
        let token = self.identity.bearer().await?;
        let mut authorization = http::HeaderValue::try_from(format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        let request = http::Request::post("/v1/owner/model-calls")
            .header(http::header::AUTHORIZATION, authorization)
            .body(Body::empty())?;
        let mut channel = self.plain.clone();
        let response = tokio::time::timeout(Duration::from_secs(5), async {
            tower::ServiceExt::ready(&mut channel).await?;
            tower::Service::call(&mut channel, request).await
        })
        .await
        .map_err(|_| unreachable_access())?
        .map_err(|_| unreachable_access())?;
        match response.status() {
            // The open response body is the hold.
            http::StatusCode::OK => Ok(Some(Box::new(response.into_body()))),
            http::StatusCode::SERVICE_UNAVAILABLE => {
                Err(anyhow::Error::new(CallerRefused).context("OpenShell access is stopping"))
            }
            status => {
                tracing::warn!(%status, "sandbox access gave no hold for a hosted model call");
                Ok(None)
            }
        }
    }
    pub fn verify(
        &self,
        sandbox: &wire::Sandbox,
        name: &str,
        expected_id: Option<&str>,
    ) -> Result<String> {
        let meta = sandbox
            .metadata
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OpenShell metadata missing"))?;
        ensure!(
            meta.name == name
                && meta.workspace == self.config.workspace
                && uuid::Uuid::parse_str(&meta.id).is_ok(),
            "OpenShell sandbox identity mismatch"
        );
        ensure!(
            expected_id.is_none_or(|id| id == meta.id),
            "OpenShell sandbox was replaced"
        );
        ensure!(
            sandbox
                .spec
                .as_ref()
                .and_then(|spec| spec.template.as_ref())
                .is_some_and(|template| template.image == self.config.image),
            "OpenShell guest image differs from approved image"
        );
        ensure!(
            sandbox
                .provenance
                .as_ref()
                .is_some_and(|source| source.name == self.config.workload_template
                    && source.resource_version == self.config.template_version),
            "OpenShell workload template differs from approved template"
        );
        Ok(meta.id.clone())
    }
}

/// The events of one running command.
pub struct ExecEvents(tonic::Streaming<wire::Event>);
impl ExecEvents {
    /// The next event; a mid-stream gateway refusal keeps its explanation and its
    /// [`CallerRefused`] mark.
    pub async fn message(&mut self) -> Result<Option<wire::Event>> {
        self.0
            .message()
            .await
            .map_err(|status| status_error("OpenShell execution stream returned", &status))
    }
}

fn unary_timeout(method: &str) -> Duration {
    match method {
        "/openshell.v1.OpenShell/CreateSandbox"
        | "/openshell.v1.OpenShell/StartSandbox"
        | "/openshell.v1.OpenShell/StopSandbox"
        | "/openshell.v1.OpenShell/DeleteSandbox" => Duration::from_secs(750),
        _ => Duration::from_secs(30),
    }
}
#[cfg(test)]
mod timeout_tests {
    #[test]
    fn only_lifecycle_calls_receive_the_bounded_proxy_margin() {
        for method in [
            "CreateSandbox",
            "StartSandbox",
            "StopSandbox",
            "DeleteSandbox",
        ] {
            assert_eq!(
                super::unary_timeout(&format!("/openshell.v1.OpenShell/{method}")),
                std::time::Duration::from_secs(750)
            );
        }
        for method in [
            "/openshell.v1.OpenShell/GetSandbox",
            "/other/CreateSandbox",
            "unknown",
        ] {
            assert_eq!(
                super::unary_timeout(method),
                std::time::Duration::from_secs(30)
            );
        }
    }
}
#[cfg(test)]
mod http_error_tests {
    use super::*;

    async fn call(status: http::StatusCode, body: &'static [u8]) -> tonic::Status {
        let service = tower::service_fn(move |_: http::Request<Body>| async move {
            let mut response = http::Response::new(Body::new(http_body_util::Full::new(
                bytes::Bytes::from_static(body),
            )));
            *response.status_mut() = status;
            response.headers_mut().insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
            Ok::<_, std::convert::Infallible>(response)
        });
        let service = tower::ServiceExt::and_then(
            service,
            surface_http_errors::<std::convert::Infallible> as fn(_) -> _,
        );
        let mut client = Grpc::new(service);
        client.ready().await.expect("ready");
        client
            .unary(
                Request::new(wire::Workspace::default()),
                http::uri::PathAndQuery::from_static("/openshell.v1.OpenShell/CreateSandbox"),
                ProstCodec::<wire::Workspace, wire::Workspace>::default(),
            )
            .await
            .expect_err("refused")
    }

    #[tokio::test]
    async fn a_read_access_refused_is_not_replayed_but_a_failing_proxy_is() {
        for (http, code) in [
            (http::StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            (http::StatusCode::FORBIDDEN, "authorization_denied"),
            (http::StatusCode::BAD_REQUEST, "invalid_message"),
        ] {
            let body: &'static [u8] = Box::leak(
                format!(r#"{{"error":{{"code":"{code}","message":"{code}"}}}}"#)
                    .into_bytes()
                    .into_boxed_slice(),
            );
            assert!(refused_by_request(&call(http, body).await), "{http}");
        }
        assert!(refused_by_request(&tonic::Status::permission_denied(
            "placement refused"
        )));
        let unavailable = call(
            http::StatusCode::SERVICE_UNAVAILABLE,
            br#"{"error":{"code":"upstream_unavailable","message":"upstream_unavailable"}}"#,
        )
        .await;
        assert!(!refused_by_request(&unavailable));
        assert!(!refused_by_request(&tonic::Status::internal(
            "stream reset"
        )));
        assert!(!refused_by_request(&tonic::Status::unavailable("down")));
    }

    #[tokio::test]
    async fn a_read_access_answered_unavailable_is_not_replayed_but_a_failing_proxy_is() {
        // Access's own 502 and 503: a replay spends the tenant's limit and asks Studio
        // again for the same answer.
        for (http, code) in [
            (
                http::StatusCode::SERVICE_UNAVAILABLE,
                "authorization_unavailable",
            ),
            (http::StatusCode::BAD_GATEWAY, "gateway_unavailable"),
            (
                http::StatusCode::SERVICE_UNAVAILABLE,
                "upstream_unavailable",
            ),
        ] {
            let body: &'static [u8] = Box::leak(
                format!(r#"{{"error":{{"code":"{code}","message":"{code}"}}}}"#)
                    .into_bytes()
                    .into_boxed_slice(),
            );
            let status = call(http, body).await;
            assert!(unavailable_at_access(&status), "{code}");
            assert!(
                refused_by_caller(&status),
                "{code} says nothing about the sandbox"
            );
        }
        // A proxy in front of Access, a timeout and a broken connection carry no answer
        // of Access's own.
        let proxy = call(
            http::StatusCode::BAD_GATEWAY,
            b"<html><h1>502 Bad Gateway</h1></html>",
        )
        .await;
        assert!(!unavailable_at_access(&proxy));
        let timeout = call(
            http::StatusCode::GATEWAY_TIMEOUT,
            br#"{"error":{"code":"upstream_timeout","message":"upstream_timeout"}}"#,
        )
        .await;
        assert!(!unavailable_at_access(&timeout));
        assert!(!unavailable_at_access(&tonic::Status::internal(
            "stream reset"
        )));
        assert!(!unavailable_at_access(&tonic::Status::unavailable("down")));
    }

    #[tokio::test]
    async fn only_a_401_from_access_reads_as_an_identity_that_was_not_accepted() {
        let refused = call(
            http::StatusCode::UNAUTHORIZED,
            br#"{"error":{"code":"invalid_identity","message":"invalid_identity"}}"#,
        )
        .await;
        let error = status_error("OpenShell execution returned", &refused);
        assert!(identity_not_accepted(&error), "{error:#}");
        assert!(error.downcast_ref::<CallerRefused>().is_none());
        // The gateway's own answer can be about the sandbox's supervisor session.
        let gateway = status_error(
            "OpenShell execution returned",
            &tonic::Status::unauthenticated("supervisor token rejected"),
        );
        assert!(!identity_not_accepted(&gateway));
        let denied = status_error(
            "OpenShell execution returned",
            &call(
                http::StatusCode::FORBIDDEN,
                br#"{"error":{"code":"authorization_denied","message":"authorization_denied"}}"#,
            )
            .await,
        );
        assert!(!identity_not_accepted(&denied));
    }

    #[tokio::test]
    async fn an_access_refusal_reports_its_http_status_and_reason() {
        let status = call(
            http::StatusCode::CONFLICT,
            br#"{"error":{"code":"creation_intent_changed","message":"creation_intent_changed"}}"#,
        )
        .await;
        // Same code tonic reported for the undecodable body; only the explanation changes.
        assert_eq!(status.code(), tonic::Code::Internal);
        assert_eq!(
            status.message(),
            r#"HTTP 409 Conflict: {"error":{"code":"creation_intent_changed","message":"creation_intent_changed"}}"#
        );
    }

    #[tokio::test]
    async fn an_oversized_access_refusal_keeps_its_first_characters() {
        // Multi-byte characters pin that the cut lands on a character boundary.
        static BODY: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
            let mut body = String::from(r#"{"error":{"code":"too_large","message":""#);
            body.extend(std::iter::repeat_n('é', 4096));
            body.into_bytes()
        });
        let status = call(http::StatusCode::PAYLOAD_TOO_LARGE, &BODY[..]).await;
        assert_eq!(status.code(), tonic::Code::Internal);
        let expected: String = format!(
            "HTTP 413 Payload Too Large: {}",
            String::from_utf8_lossy(&BODY)
        )
        .chars()
        .take(MAX_DETAIL)
        .collect();
        assert_eq!(status.message(), expected);
        // Logs show the same explanation; `describe` cuts nothing further.
        assert_eq!(describe(&status), format!("Internal error: {expected}"));
    }

    #[tokio::test]
    async fn an_empty_http_error_keeps_the_http_status_mapping() {
        let status = call(http::StatusCode::SERVICE_UNAVAILABLE, b"").await;
        assert_eq!(status.code(), tonic::Code::Unavailable);
    }

    #[tokio::test]
    async fn only_a_spent_minute_is_waited_out() {
        for (http, body, expected) in [
            (
                http::StatusCode::TOO_MANY_REQUESTS,
                &br#"{"error":"rate_limited"}"#[..],
                true,
            ),
            (http::StatusCode::BAD_GATEWAY, &b"upstream"[..], false),
            (
                http::StatusCode::FORBIDDEN,
                &br#"{"error":"authorization_denied"}"#[..],
                false,
            ),
        ] {
            let status = call(http, body).await;
            let error = status_error("OpenShell access returned", &status);
            assert_eq!(rate_limited(&error), expected, "{http}");
        }
        assert!(!rate_limited(&status_error(
            "OpenShell access returned",
            &tonic::Status::resource_exhausted("sandbox limit reached"),
        )));
    }

    #[tokio::test]
    async fn only_limits_and_access_refusals_are_the_caller_sides() {
        let cases: [(http::StatusCode, &'static [u8], bool); 5] = [
            (
                http::StatusCode::TOO_MANY_REQUESTS,
                br#"{"error":"rate_limited"}"#,
                true,
            ),
            (http::StatusCode::BAD_GATEWAY, b"upstream", true),
            // tonic maps an empty 503 to `Unavailable`, which the gateway also uses for a
            // disconnected supervisor, so it stays evidence about the sandbox.
            (http::StatusCode::SERVICE_UNAVAILABLE, b"", false),
            (
                http::StatusCode::CONFLICT,
                br#"{"error":"conflict"}"#,
                false,
            ),
            (
                http::StatusCode::FORBIDDEN,
                br#"{"error":"forbidden"}"#,
                false,
            ),
        ];
        for (status, body, refused) in cases {
            assert_eq!(
                refused_by_caller(&call(status, body).await),
                refused,
                "{status}"
            );
        }
        for (code, refused) in [
            (tonic::Code::ResourceExhausted, true),
            (tonic::Code::Unavailable, false),
            (tonic::Code::FailedPrecondition, false),
            (tonic::Code::Unauthenticated, false),
            (tonic::Code::Internal, false),
        ] {
            let status = tonic::Status::new(code, "");
            assert_eq!(refused_by_caller(&status), refused, "{code:?}");
            let error = status_error("OpenShell execution returned", &status);
            assert_eq!(
                error.downcast_ref::<CallerRefused>().is_some(),
                refused,
                "{code:?}"
            );
            assert!(
                error
                    .to_string()
                    .starts_with("OpenShell execution returned ")
            );
        }
        // The gateway's own store failing (a locked SQLite on a shared hosted gateway)
        // is the gateway's, so a boot that meets it is placed again, not lost.
        let store = tonic::Status::internal(GATEWAY_STORE_FAILED);
        assert!(refused_by_caller(&store));
        assert!(
            status_error("OpenShell execution returned", &store)
                .downcast_ref::<CallerRefused>()
                .is_some()
        );
        assert!(!refused_by_caller(&tonic::Status::internal(
            "sandbox exec failed"
        )));
    }
}

#[cfg(test)]
mod model_call_hold_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Open(Arc<AtomicUsize>);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// An Access that answers the hold route with `status`. A 200 keeps its body open,
    /// as Access does, and `open` counts the holds whose request is still open.
    async fn access(status: http::StatusCode) -> (Rpc, Arc<AtomicUsize>, impl Drop) {
        let open = Arc::new(AtomicUsize::new(0));
        let route = {
            let open = open.clone();
            move |headers: http::HeaderMap| {
                let open = open.clone();
                async move {
                    assert!(headers.contains_key(http::header::AUTHORIZATION));
                    if status != http::StatusCode::OK {
                        return status.into_response();
                    }
                    open.fetch_add(1, Ordering::SeqCst);
                    let held = futures::stream::unfold(Open(open), |open| async move {
                        futures::future::pending::<()>().await;
                        Some((Ok::<_, std::io::Error>(bytes::Bytes::new()), open))
                    });
                    axum::body::Body::from_stream(held).into_response()
                }
            }
        };
        use axum::response::IntoResponse;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new().route("/v1/owner/model-calls", axum::routing::post(route));
        let serve = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let config =
            Config::transport(endpoint, "local".into(), identity.path.clone(), None).unwrap();
        let context = Context {
            actor_id: String::new(),
            organization_id: String::new(),
            conversation_id: String::new(),
            project_id: String::new(),
            external_grant_id: None,
        };
        let rpc = Rpc::connect(Arc::new(config), context).await.unwrap();
        struct Fixture {
            serve: tokio::task::JoinHandle<()>,
            _identity: system_identity::test_util::IdentityFixture,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                self.serve.abort();
            }
        }
        let fixture = Fixture {
            serve,
            _identity: identity,
        };
        (rpc, open, fixture)
    }

    /// The hold is one open request on the owner's own connection to Access. Access
    /// counts the call in progress until the owner drops the hold.
    #[tokio::test]
    async fn a_hold_is_open_at_access_until_it_is_dropped() {
        let (rpc, open, _fixture) = access(http::StatusCode::OK).await;
        let held = rpc.hold_model_call().await.unwrap().expect("a hold");
        assert_eq!(open.load(Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(open.load(Ordering::SeqCst), 1, "held while the call runs");
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), async {
            while open.load(Ordering::SeqCst) != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("dropping the hold closes its request at Access");
    }

    /// A stopping Access (503) could not carry the response, so the call is not sent.
    /// An Access without the route (404) changes nothing: the call goes ahead unheld.
    #[tokio::test]
    async fn a_stopping_access_refuses_and_an_access_without_the_route_is_ignored() {
        let (rpc, _, _fixture) = access(http::StatusCode::SERVICE_UNAVAILABLE).await;
        let refused = rpc.hold_model_call().await.err().expect("refused");
        assert!(
            refused.downcast_ref::<CallerRefused>().is_some(),
            "{refused:#}"
        );
        let (rpc, _, _fixture) = access(http::StatusCode::NOT_FOUND).await;
        assert!(rpc.hold_model_call().await.unwrap().is_none());
    }
}
