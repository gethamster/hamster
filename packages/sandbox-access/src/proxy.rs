//! Authenticated HTTP/2 proxy that validates protobuf targets and revokes live streams.
use crate::{
    ApiError, App,
    identity::{ContextClaims, IdentityContext, bearer},
    policy::{MAX_MESSAGE, Operation, Policy},
    store::Binding,
};
use anyhow::{Context, ensure};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{Request, Response, StatusCode},
};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, StreamBody};
use hyper_rustls::HttpsConnector;
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use rustls::pki_types::pem::PemObject;
use serde_json::json;
use std::{io, time::Duration};
use system_service_lifecycle::wait::{self, Call, Failed, Reach, Wait};

/// Pooled TLS HTTP/2 transport to the fixed private OpenShell gateway.
#[derive(Clone)]
pub struct Upstream {
    pooled: Client<HttpsConnector<HttpConnector>, Body>,
    connector: HttpsConnector<HttpConnector>,
}
impl Upstream {
    /// Trust the pinned private gateway CA; do not disable certificate verification.
    pub fn new(ca: &[u8]) -> anyhow::Result<Self> {
        let mut roots = rustls::RootCertStore::empty();
        for certificate in rustls::pki_types::CertificateDer::pem_slice_iter(ca) {
            roots.add(certificate?)?;
        }
        ensure!(!roots.is_empty(), "gateway CA required");
        let tls = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_only()
            .enable_http2()
            .build();
        Ok(Self {
            pooled: Client::builder(TokioExecutor::new())
                .http2_only(true)
                .build(connector.clone()),
            connector,
        })
    }

    /// Forward an RPC with an independent connection for interactive exec.
    pub async fn request(
        &self,
        request: Request<Body>,
    ) -> Result<Response<hyper::body::Incoming>, hyper_util::client::legacy::Error> {
        // A paused export can consume a connection's receive window. Its
        // destination's acknowledgements must travel on another connection.
        let client = if request.uri().path() == "/openshell.v1.OpenShell/ExecSandboxInteractive" {
            Client::builder(TokioExecutor::new())
                .http2_only(true)
                .build(self.connector.clone())
        } else {
            self.pooled.clone()
        };
        client.request(request).await
    }
}

/// Proxy a whitelisted OpenShell RPC while preserving gRPC response trailers.
pub async fn forward(
    State(app): State<App>,
    Path(method): Path<String>,
    request: Request<Body>,
) -> Result<Response<Body>, ApiError> {
    let headers = request.headers();
    if headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| !v.starts_with("application/grpc"))
    {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "grpc_required",
        ));
    }
    let token = bearer(headers)?.to_owned();
    let presented = app
        .identity
        .authenticate_token(&app.store, &token)
        .await
        .map_err(|refusal| refusal.report(IdentityContext::Forward).error)?;
    let (principal, token_expires) = (presented.principal, presented.expires);
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    let app = app.for_tenant(&binding.tenant_id)?;
    // Serialize starts with the durable stop gate, including in-flight admission.
    let compute_guard =
        if ["CreateSandbox", "StartSandbox", "ResumeSandbox"].contains(&method.as_str()) {
            let guard = app.store.mutation.lock().await;
            if app
                .store
                .compute_suspended(&binding.tenant_id)
                .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
            {
                return Err(ApiError(StatusCode::PAYMENT_REQUIRED, "compute_suspended"));
            }
            Some(guard)
        } else {
            None
        };
    let (window, limit) = crate::limits::budget(&binding.tenant_id, &method, caller);
    let permit = app
        .limits
        .admit_as(&window, limit, &crate::limits::spender(caller, &method))
        .await?;
    let context = ContextClaims::parse(headers)?;
    let expected_id = match headers.get("x-openshell-sandbox-id") {
        Some(value) => {
            crate::identity::ensure_single(headers, "x-openshell-sandbox-id")?;
            Some(
                value
                    .to_str()
                    .ok()
                    .filter(|v| {
                        !v.is_empty()
                            && v.len() <= 128
                            && v.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    })
                    .ok_or(ApiError(
                        StatusCode::BAD_REQUEST,
                        "invalid_sandbox_identity",
                    ))?
                    .to_owned(),
            )
        }
        None => None,
    };
    let requested_runtime = headers
        .get("x-openshell-runtime")
        .map(|value| {
            crate::identity::ensure_single(headers, "x-openshell-runtime")?;
            value
                .to_str()
                .ok()
                .and_then(crate::runtime::Runtime::parse)
                .ok_or(ApiError(StatusCode::BAD_REQUEST, "invalid_runtime"))
        })
        .transpose()?;
    let provider_write = caller == crate::store::Caller::Studio;
    if provider_write && expected_id.is_some() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_sandbox_identity",
        ));
    }
    if !provider_write
        && !["CreateSandbox", "GetSandbox"].contains(&method.as_str())
        && expected_id.is_none()
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "sandbox_identity_required",
        ));
    }
    if requested_runtime == Some(crate::runtime::Runtime::Standard)
        && [
            "ConfigureProviderRefresh",
            "RotateProviderCredential",
            "DeleteProviderRefresh",
        ]
        .contains(&method.as_str())
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "refresh_authority_is_docker_gateway",
        ));
    }
    let initial_runtime = requested_runtime.unwrap_or(if method == "CreateSandbox" {
        app.config.default_runtime()
    } else {
        crate::runtime::Runtime::Docker
    });
    let policy_config = app
        .config
        .for_runtime(initial_runtime)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?;
    let mut owner_rules = crate::policy::OwnerRules::from_config(&policy_config);
    if caller == crate::store::Caller::Owner
        && method == "CreateSandbox"
        && policy_config.deployment_profile == crate::config::DeploymentProfile::Hosted
    {
        owner_rules.own_origin = app
            .store
            .own_issuer_host(&binding.tenant_id, app.identity.policy_principal().issuer())
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?;
    }
    let mut policy = match Policy::for_caller(
        &method,
        &binding.workspace_id,
        caller,
        app.config.network_profile.as_ref(),
        owner_rules,
    ) {
        Ok(policy) => policy,
        Err(error) => return Ok(policy_refusal("method_denied", &error)),
    };
    // Only admitted protocol method names reach span attributes.
    platform_telemetry::attribute("rpc.method", method.as_str());
    let (_, body) = request.into_parts();
    let mut framed = Framed {
        body,
        buffer: BytesMut::new(),
    };
    let first = tokio::time::timeout(Duration::from_secs(10), framed.message())
        .await
        .map_err(|_| ApiError(StatusCode::REQUEST_TIMEOUT, "request_timeout"))?
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_message"))?
        .ok_or(ApiError(StatusCode::BAD_REQUEST, "missing_message"))?;
    let operation = match policy.accept(&first[5..]) {
        Ok(operation) => operation,
        Err(error) => return Ok(policy_refusal("target_denied", &error)),
    };
    if !operation.providers.is_empty()
        && let Err(error) = crate::policy::docker_github_credentials(
            resolve_runtime(&app, &binding, &operation, requested_runtime)?,
            &operation.providers,
        )
    {
        return Ok(policy_refusal("target_denied", &error));
    }
    if operation
        .request_id
        .as_ref()
        .is_some_and(|request| uuid::Uuid::parse_str(request).ok() != Some(context.operation_id))
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "operation_mismatch"));
    }
    if method == "UpdateConfig" && app.config.network_profile.is_none() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "managed_network_not_enabled",
        ));
    }
    let fence = app
        .fences
        .acquire(&binding.tenant_id, &operation.sandbox_ref, &method)
        .await
        .map_err(|error| {
            tracing::error!(%error, "the sandbox fence is unavailable");
            ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable")
        })?;
    // Studio restarts in a release. A new call that found no Studio waits here for it,
    // inside the caller's own request timeout, so every caller of this service is
    // covered by one wait. An open call is asked about again by `recheck`, not here.
    wait::ride_through(Wait::RELAY, Call::Plain, || async {
        authorize(&app, &binding, &context, &operation, &token)
            .await
            .map_err(|error| Failed {
                reach: authorization_reach(&error),
                error,
            })
    })
    .await
    .map_err(|error| {
        let (reason, _) = authorization_diagnostic(&error);
        tracing::event!(
            AUTHORIZATION_REFUSAL_LEVEL,
            site = "authorization_refusal",
            reason,
            tenant = %binding.tenant_id,
            workspace = %binding.workspace_id,
            sandbox = %operation.sandbox_ref,
            operation_id = %context.operation_id,
            upstream_status = error.downcast_ref::<Denied>().map(|denied| denied.0.as_u16()),
            "sandbox_identity_refused"
        );
        authorization_refusal(&error)
    })?;
    release_abandoned_create(&app, &binding, &operation, context.operation_id).await?;
    let runtime = select_runtime(
        &app,
        &binding,
        &operation,
        requested_runtime,
        context.operation_id,
    )?;
    if let Some(expected) = expected_id {
        match verify_sandbox_id(&app, &binding, &operation, &expected, &token, runtime).await {
            Ok(()) => {}
            Err(LookupRefusal::Access(error)) => return Err(error),
            Err(LookupRefusal::Gateway(status)) => {
                platform_telemetry::failure(
                    "platform_error",
                    "gateway_declined_lookup",
                    "sandbox-access",
                    "gateway_declined_lookup",
                );
                return Ok(status.into_http());
            }
        }
    }
    if provider_write
        && method == "GetProviderProfile"
        && context.actor_id == uuid::Uuid::from_u128(0x00000000_0000_4000_8000_000000000001)
    {
        crate::source_credentials::rekey(&app, &binding, runtime, &operation.sandbox_ref).await?;
    }
    // A restart with a new operator image converges the
    // template before its next placement. Existing sandboxes keep their image.
    let mut start_image = None;
    if let Some(template) = &operation.workload_template {
        let mut runtime_app = app.clone();
        runtime_app.config = std::sync::Arc::new(
            app.config
                .for_runtime(runtime)
                .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?,
        );
        // `compute_guard` is held until the upstream answers, so the
        // template the new sandbox is created from is the one decided here.
        if method == "CreateSandbox" {
            start_image = crate::start_image::decide(&runtime_app.config, template);
            // A local install loads a large owner image only when its first sandbox
            // is created: in the background, answering `sandbox_image_preparing`
            // (retried by the owner) until it is in Docker.
            if let (Some(images), Some(placement)) = (
                &runtime_app.config.local_images,
                runtime_app.config.placement(template),
            ) {
                images.ensure(placement.image).await?;
            }
        }
        // CreateSandbox already holds the store mutation lock; locking it again would deadlock.
        match &compute_guard {
            Some(guard) => {
                crate::templates::converge_owner_placement_locked(
                    &runtime_app,
                    &binding,
                    template,
                    guard,
                )
                .await?
            }
            None => {
                crate::templates::converge_owner_placement(&runtime_app, &binding, template).await?
            }
        }
    }
    // Member credential writes need Workspace Admin; Studio never holds that authority.
    let downstream_token = if provider_write {
        app.identity.policy_token().await?
    } else if method == "UpdateConfig" {
        if operation.update_profile.is_none() {
            return Err(ApiError(StatusCode::FORBIDDEN, "network_update_denied"));
        }
        app.identity.policy_token().await?
    } else {
        token.clone()
    };
    let cancellation = tokio_util::sync::CancellationToken::new();
    let lifetime = cancellation.clone().drop_guard();
    // The watchdog presents the stream's current token. A ForwardTcp caller replaces it
    // with a newer one before it expires (`stream_token`); every other call keeps the
    // token that opened it.
    let stream_token = crate::stream_token::Current::new(token.clone(), token_expires);
    let mut renewal = (method == "ForwardTcp").then(|| crate::stream_token::Renewal {
        app: app.clone(),
        binding: binding.clone(),
        context: context.clone(),
        operation: operation.clone(),
        principal,
        current: stream_token.clone(),
        attempted: None,
    });
    let ended = crate::recheck::Ended::default();
    tokio::spawn(
        crate::recheck::Watch {
            app: app.clone(),
            binding: binding.clone(),
            context: context.clone(),
            operation: operation.clone(),
            token: stream_token,
            ended: ended.clone(),
        }
        .run(cancellation.clone()),
    );
    let input_cancel = cancellation.clone();
    let stream = async_stream::try_stream! {
        if input_cancel.is_cancelled(){Err(io::Error::other("authorization revoked"))?;}
        yield first;
        loop {
            let message=tokio::select!{
                _=input_cancel.cancelled()=>Err(io::Error::other("authorization revoked")),
                message=framed.message()=>message,
            }?;
            let Some(message)=message else{break};
            // A renewal frame is for sandbox access alone: it never reaches the gateway.
            if let Some(renewal)=renewal.as_mut() && let Some(offered)=crate::stream_token::offered(&message[5..]){
                let open=tokio::select!{
                    _=input_cancel.cancelled()=>false,
                    open=renewal.offer(offered)=>open,
                };
                // Studio's refusal of the newer token is a revocation: both directions end.
                if !open{input_cancel.cancel();Err(io::Error::other("authorization revoked"))?;}
                continue;
            }
            if let Err(error)=policy.accept(&message[5..]){input_cancel.cancel();Err(io::Error::other(error))?;}
            yield message;
        }
    };
    // The caller's frames are read only once a connection to the gateway exists, so an
    // attempt that found no gateway has consumed none of them and the next one can
    // send the same call.
    let input = std::sync::Arc::new(tokio::sync::Mutex::new(Box::pin(stream)
        as std::pin::Pin<Box<dyn futures::Stream<Item = Result<Bytes, io::Error>> + Send>>));
    let uri: hyper::Uri = format!(
        "{}/openshell.v1.OpenShell/{method}",
        app.config
            .gateway_for(runtime)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?
            .trim_end_matches('/')
    )
    .parse()
    .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "upstream_unavailable"))?;
    let authorization: axum::http::HeaderValue = format!("Bearer {downstream_token}")
        .parse()
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "upstream_unavailable"))?;
    let upstream = || {
        let input = input.clone();
        let mut request = Request::new(Body::from_stream(async_stream::stream! {
            use futures::StreamExt;
            let mut input = input.lock_owned().await;
            while let Some(frame) = input.next().await {
                yield frame;
            }
        }));
        *request.method_mut() = axum::http::Method::POST;
        *request.uri_mut() = uri.clone();
        let headers = request.headers_mut();
        headers.insert(
            "content-type",
            axum::http::HeaderValue::from_static("application/grpc"),
        );
        headers.insert("te", axum::http::HeaderValue::from_static("trailers"));
        headers.insert("authorization", authorization.clone());
        request
    };
    // The gateway is a single instance that a release restarts. A call that found no
    // connection to it waits here, inside the deadline below and inside the caller's
    // own request timeout; a call the gateway may have received is sent once.
    let sent = wait::ride_through(Wait::RELAY, Call::Plain, || async {
        app.upstream
            .request(upstream())
            .await
            .map_err(|error| Failed {
                reach: if error.is_connect() {
                    Reach::Unreached
                } else {
                    Reach::Answered
                },
                error,
            })
    });
    let response = match receive_upstream_headers(&method, &cancellation, sent).await {
        // The watchdog ended the wait for the gateway's answer. Only Studio's refusal
        // is a revocation, which a lifecycle owner does not retry. A call that ended
        // because Studio gave no decision before its token expired is retried.
        Err(ApiError(StatusCode::FORBIDDEN, "authorization_revoked"))
            if ended.without_decision() =>
        {
            return Err(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "authorization_unavailable",
            ));
        }
        response => response?,
    };
    let (mut parts, mut body) = response.into_parts();
    if let Some(value) = start_image.and_then(|start| start.header_value()) {
        parts.headers.insert(crate::start_image::HEADER, value);
    }
    if method == "ForwardTcp" {
        // Tells the caller that this stream takes a renewal frame. A caller that does
        // not read the header sends none, and its stream ends when its token expires.
        parts.headers.insert(
            crate::stream_token::HEADER,
            axum::http::HeaderValue::from_static(crate::stream_token::VERSION),
        );
    }
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        let _lifetime = lifetime;
        let _permit = permit;
        let _fence = fence;
        loop {
            let next = tokio::select! {
                _=cancellation.cancelled()=>{let _=sender.try_send(Err(io::Error::other("authorization revoked")));break},
                _=sender.closed()=>break,
                frame=body.frame()=>frame,
            };
            let Some(frame) = next else { break };
            let failed = frame.is_err();
            let frame = frame.map_err(io::Error::other);
            let sent = tokio::select! {
                _=cancellation.cancelled()=>false,
                sent=sender.send(frame)=>sent.is_ok(),
            };
            if !sent || failed {
                break;
            }
        }
    });
    let stream = futures::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|frame| (frame, receiver))
    });
    Ok(Response::from_parts(
        parts,
        Body::new(StreamBody::new(stream)),
    ))
}

fn policy_refusal(code: &'static str, error: &anyhow::Error) -> Response<Body> {
    // Literal policy diagnostics contain no request values. Never format dynamic
    // parser/configuration errors, which can contain credentials or private data.
    let reason = error
        .downcast_ref::<&'static str>()
        .copied()
        .filter(|reason| reason.len() <= 256)
        .unwrap_or("request does not match the supported protocol");
    tracing::warn!(code, reason, "sandbox policy refused request");
    platform_telemetry::failure("rejected", code, "sandbox-access", code);
    tonic::Status::permission_denied(format!("{code}: {reason}")).into_http()
}

/// A create pinned to an earlier request that never produced a sandbox (the gateway
/// refused it) would otherwise hold the name forever. Under the sandbox fence, a new
/// create may replace that intent once the pinned gateway confirms the sandbox absent;
/// the gateway's unique names still admit at most one sandbox.
async fn release_abandoned_create(
    app: &App,
    binding: &Binding,
    operation: &Operation,
    operation_id: uuid::Uuid,
) -> Result<(), ApiError> {
    use crate::proto::openshell::v1::GetSandboxRequest;
    if operation.method != "CreateSandbox" {
        return Ok(());
    }
    let requested = operation
        .request_id
        .clone()
        .unwrap_or_else(|| operation_id.to_string());
    let Some(existing) = app
        .store
        .route(&binding.tenant_id, &operation.sandbox_ref)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "route_unavailable"))?
    else {
        return Ok(());
    };
    if existing.creation_operation == requested {
        return Ok(());
    }
    let mut client = crate::provision::admin_client_for(app, existing.runtime).await?;
    match client
        .get_sandbox(GetSandboxRequest {
            name: operation.sandbox_ref.clone(),
            workspace_scope: crate::provision::scope(&binding.workspace_id),
        })
        .await
    {
        Err(status) if status.code() == tonic::Code::NotFound => app
            .store
            .release_route(&binding.tenant_id, &operation.sandbox_ref)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "route_unavailable")),
        // A sandbox exists, or its state is unknown: keep the original intent.
        _ => Ok(()),
    }
}

/// The runtime an operation uses, without pinning a new sandbox's route.
fn resolve_runtime(
    app: &App,
    binding: &Binding,
    operation: &Operation,
    requested: Option<crate::runtime::Runtime>,
) -> Result<crate::runtime::Runtime, ApiError> {
    use crate::runtime::Runtime;
    let existing = app
        .store
        .route(&binding.tenant_id, &operation.sandbox_ref)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "route_unavailable"))?;
    let runtime = if let Some(existing) = existing {
        if requested.is_some_and(|value| value != existing.runtime) {
            return Err(ApiError(StatusCode::CONFLICT, "runtime_changed"));
        }
        existing.runtime
    } else if operation.method == "CreateSandbox" {
        requested.unwrap_or(app.config.default_runtime())
    } else {
        // Stored sessions predating routing belong to the original Docker gateway.
        requested.unwrap_or(Runtime::Docker)
    };
    app.config
        .gateway_for(runtime)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "runtime_unavailable"))?;
    Ok(runtime)
}

fn select_runtime(
    app: &App,
    binding: &Binding,
    operation: &Operation,
    requested: Option<crate::runtime::Runtime>,
    operation_id: uuid::Uuid,
) -> Result<crate::runtime::Runtime, ApiError> {
    use crate::runtime::Route;
    let runtime = resolve_runtime(app, binding, operation, requested)?;
    if operation.method == "CreateSandbox" {
        let creation_operation = operation
            .request_id
            .clone()
            .unwrap_or_else(|| operation_id.to_string());
        app.store
            .pin_route(
                &binding.tenant_id,
                &operation.sandbox_ref,
                &Route {
                    runtime,
                    creation_operation,
                },
            )
            .map_err(|_| ApiError(StatusCode::CONFLICT, "creation_intent_changed"))?;
    }
    Ok(runtime)
}

async fn receive_upstream_headers<F, T, E>(
    method: &str,
    cancellation: &tokio_util::sync::CancellationToken,
    response: F,
) -> Result<T, ApiError>
where
    F: std::future::Future<Output = Result<T, E>>,
{
    // A real VM launch can outlast an ordinary RPC. Keep this longer window
    // limited to lifecycle methods; the independent authority watcher still
    // cancels this wait immediately when its bounded recheck fails.
    let deadline = match method {
        "CreateSandbox" | "StartSandbox" | "StopSandbox" | "DeleteSandbox" => {
            Duration::from_secs(720)
        }
        _ => Duration::from_secs(30),
    };
    tokio::select! {
        biased;
        _=cancellation.cancelled()=>Err(ApiError(StatusCode::FORBIDDEN,"authorization_revoked")),
        response=tokio::time::timeout(deadline,response)=>response
            .map_err(|_|ApiError(StatusCode::GATEWAY_TIMEOUT,"upstream_timeout"))?
            .map_err(|_|ApiError(StatusCode::BAD_GATEWAY,"upstream_unavailable")),
    }
}

/// How long a sandbox identity lookup is asked again while the gateway does not decide it.
/// The gateway answers `Unavailable` at once when its identity provider gives it no answer
/// for one call, and the next call is answered. The wait is short: it runs inside the
/// caller's request timeout, after the waits for Studio and for the gateway connection.
const LOOKUP_WAIT: Wait = Wait {
    first: Duration::from_millis(250),
    cap: Duration::from_secs(1),
    budget: Duration::from_secs(3),
};

/// Why one sandbox identity lookup gave no sandbox.
#[derive(Debug)]
enum LookupFailed {
    /// Access could not ask the gateway.
    Access(ApiError),
    /// The gateway's own status for the lookup.
    Gateway(tonic::Status),
}

async fn lookup_sandbox(
    app: &App,
    binding: &Binding,
    operation: &Operation,
    token: &str,
    runtime: crate::runtime::Runtime,
) -> Result<PreflightResponse, Failed<LookupFailed>> {
    use crate::proto::openshell::v1::GetSandboxRequest;
    let access = |error| Failed::answered(LookupFailed::Access(error));
    let mut request = tonic::Request::new(GetSandboxRequest {
        name: operation.sandbox_ref.clone(),
        workspace_scope: crate::provision::scope(&binding.workspace_id),
    });
    request.metadata_mut().insert(
        "authorization",
        format!("Bearer {token}").parse().map_err(|_| {
            access(ApiError(
                StatusCode::SERVICE_UNAVAILABLE,
                "identity_unavailable",
            ))
        })?,
    );
    let mut client = tonic::client::Grpc::new(
        crate::provision::channel_waiting_for(app, runtime)
            .await
            .map_err(access)?,
    )
    .max_decoding_message_size(4 * 1024 * 1024);
    client.ready().await.map_err(|_| {
        // Nothing was sent on a connection that is not ready.
        Failed::unreached(LookupFailed::Access(ApiError(
            StatusCode::BAD_GATEWAY,
            "gateway_unavailable",
        )))
    })?;
    let response: tonic::Response<PreflightResponse> = client
        .unary(
            request,
            http::uri::PathAndQuery::from_static("/openshell.v1.OpenShell/GetSandbox"),
            tonic_prost::ProstCodec::default(),
        )
        .await
        .map_err(|status| Failed {
            reach: lookup_reach(status.code()),
            error: LookupFailed::Gateway(status),
        })?;
    Ok(response.into_inner())
}

async fn verify_sandbox_id(
    app: &App,
    binding: &Binding,
    operation: &Operation,
    expected: &str,
    token: &str,
    runtime: crate::runtime::Runtime,
) -> Result<(), LookupRefusal> {
    let mut attempts = 0_u32;
    // The lookup only reads, so one the gateway did not decide is asked again. A call
    // refused here cannot always be made again by its caller: the thread owner's forward
    // of a model reply into the sandbox has sent part of the reply by then.
    let looked_up = wait::ride_through(LOOKUP_WAIT, Call::Identified, || {
        attempts += 1;
        lookup_sandbox(app, binding, operation, token, runtime)
    })
    .await;
    let response = match looked_up {
        Ok(response) => response,
        Err(LookupFailed::Access(error)) => return Err(error.into()),
        Err(LookupFailed::Gateway(status)) => {
            tracing::warn!(
                site = "gateway_identity_lookup",
                reason = lookup_reason(status.code()),
                tenant = %binding.tenant_id,
                workspace = %binding.workspace_id,
                sandbox = %operation.sandbox_ref,
                request_id = ?operation.request_id,
                upstream_status = status.code() as i32,
                attempts,
                "sandbox_identity_refused"
            );
            return Err(lookup_refusal(&status));
        }
    };
    if attempts > 1 {
        tracing::info!(
            site = "gateway_identity_lookup",
            tenant = %binding.tenant_id,
            workspace = %binding.workspace_id,
            sandbox = %operation.sandbox_ref,
            request_id = ?operation.request_id,
            attempts,
            "sandbox identity lookup answered after the gateway did not decide it"
        );
    }
    let sandbox = response.sandbox.ok_or(ApiError(
        StatusCode::BAD_GATEWAY,
        "invalid_sandbox_identity",
    ))?;
    if sandbox
        .metadata
        .as_ref()
        .is_none_or(|metadata| metadata.id != expected)
    {
        return Err(ApiError(StatusCode::CONFLICT, "sandbox_identity_changed").into());
    }
    if let Some(requested) = &operation.update_profile {
        let baseline = sandbox.spec.and_then(|spec| spec.policy).ok_or(ApiError(
            StatusCode::FORBIDDEN,
            "initial_network_policy_unavailable",
        ))?;
        crate::policy::verify_runtime_network_subset(
            &baseline,
            requested,
            app.config.network_profile.as_ref(),
            runtime,
        )
        .map_err(|_| ApiError(StatusCode::FORBIDDEN, "network_update_denied"))?;
    }
    Ok(())
}

/// Why the sandbox identity lookup before a call did not confirm the sandbox.
#[derive(Debug)]
enum LookupRefusal {
    /// Access's own answer about the sandbox or the request.
    Access(ApiError),
    /// The gateway declined the lookup for its own reasons; the caller gets that
    /// status as it would from the gateway.
    Gateway(tonic::Status),
}

impl From<ApiError> for LookupRefusal {
    fn from(error: ApiError) -> Self {
        Self::Access(error)
    }
}

/// How a failed identity lookup is reported. Access looks the sandbox up at the
/// gateway before every call that names one, so the lookup meets the gateway's rate
/// limit and its restarts like any other call. Those say nothing about the sandbox:
/// the caller must see them as the gateway's refusal (`ResourceExhausted`, which a
/// direct call would get too) or as an unavailable gateway (502), which it retries
/// without holding them against the sandbox. Only an answer about the sandbox itself
/// (absent, or not this caller's) is `sandbox_identity_unavailable`. A lookup the gateway
/// did not decide reaches this report only after [`LOOKUP_WAIT`].
fn lookup_refusal(status: &tonic::Status) -> LookupRefusal {
    use tonic::Code;
    match status.code() {
        Code::ResourceExhausted => LookupRefusal::Gateway(tonic::Status::resource_exhausted(
            "the gateway declined the sandbox identity lookup",
        )),
        code if lookup_undecided(code) => {
            LookupRefusal::Access(ApiError(StatusCode::BAD_GATEWAY, "gateway_unavailable"))
        }
        _ => LookupRefusal::Access(ApiError(
            StatusCode::CONFLICT,
            "sandbox_identity_unavailable",
        )),
    }
}

/// Whether the gateway failed the lookup without deciding it: it was restarting, it lost
/// the call, or its identity provider gave it no answer.
fn lookup_undecided(code: tonic::Code) -> bool {
    use tonic::Code;
    matches!(
        code,
        Code::Unavailable
            | Code::DeadlineExceeded
            | Code::Unknown
            | Code::Internal
            | Code::Cancelled
            | Code::Aborted
    )
}

/// How far a failed lookup got. An undecided one may have been received; the lookup only
/// reads, so [`Call::Identified`] sends it again. The gateway's rate limit and its answers
/// about the sandbox are final.
fn lookup_reach(code: tonic::Code) -> Reach {
    if lookup_undecided(code) {
        Reach::Unknown
    } else {
        Reach::Answered
    }
}

fn lookup_reason(code: tonic::Code) -> &'static str {
    use tonic::Code;
    match code {
        Code::Ok => "gateway_ok",
        Code::Cancelled => "gateway_cancelled",
        Code::Unknown => "gateway_unknown",
        Code::InvalidArgument => "gateway_invalid_argument",
        Code::DeadlineExceeded => "gateway_deadline_exceeded",
        Code::NotFound => "gateway_not_found",
        Code::AlreadyExists => "gateway_already_exists",
        Code::PermissionDenied => "gateway_permission_denied",
        Code::ResourceExhausted => "gateway_resource_exhausted",
        Code::FailedPrecondition => "gateway_failed_precondition",
        Code::Aborted => "gateway_aborted",
        Code::OutOfRange => "gateway_out_of_range",
        Code::Unimplemented => "gateway_unimplemented",
        Code::Internal => "gateway_internal",
        Code::Unavailable => "gateway_unavailable",
        Code::DataLoss => "gateway_data_loss",
        Code::Unauthenticated => "gateway_unauthenticated",
    }
}

// Keep policy bytes intact: generated response types discard unknown protobuf fields.
#[derive(Clone, PartialEq, prost::Message)]
struct PreflightResponse {
    #[prost(message, optional, tag = "1")]
    sandbox: Option<PreflightSandbox>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct PreflightSandbox {
    #[prost(message, optional, tag = "1")]
    metadata: Option<crate::proto::openshell::datamodel::v1::ObjectMeta>,
    #[prost(message, optional, tag = "2")]
    spec: Option<PreflightSpec>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct PreflightSpec {
    #[prost(bytes = "vec", optional, tag = "7")]
    policy: Option<Vec<u8>>,
}

/// The Studio authorization request for one operation.
fn authorize_body(
    _config: &crate::config::Config,
    binding: &Binding,
    context: &ContextClaims,
    operation: &Operation,
) -> anyhow::Result<serde_json::Value> {
    let mut body = context.value();
    let object = body.as_object_mut().context("invalid context")?;
    object.insert("action".into(), json!(operation.action));
    // Studio admits a member who did not start a thread to its sandbox only for a
    // preview's `GetSandbox` and a `ForwardTcp` to a declared port, so it needs the
    // method and the port itself.
    object.insert("method".into(), json!(operation.method));
    if let Some(port) = operation.forward_port {
        object.insert("forward_port".into(), json!(port));
    }
    if let Some(config) = &operation.our_git_profile_config {
        object.insert("our_git_profile_config".into(), config.clone());
    }
    object.insert("sandbox_ref".into(), json!(operation.sandbox_ref));
    if !operation.providers.is_empty() {
        object.insert("providers".into(), json!(operation.providers));
    }
    object.insert("tenant_id".into(), json!(binding.tenant_id));
    Ok(body)
}

/// Re-read enrollment and ask the owning Studio for current authorization.
pub async fn authorize(
    app: &App,
    binding: &Binding,
    context: &ContextClaims,
    operation: &Operation,
    token: &str,
) -> anyhow::Result<()> {
    let current = app
        .store
        .binding(&binding.tenant_id)?
        .context("tenant no longer enrolled")?;
    ensure!(current == *binding, "tenant identity changed");
    let mut body = authorize_body(&app.config, binding, context, operation)?;
    let endpoint = studio_endpoint(&app.config, binding);
    let mut client = reqwest::Client::builder()
        .tls_built_in_root_certs(false)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5));
    match &binding.studio_ca_pem {
        Some(certificate) => {
            for root in crate::studio_trust::certificates(certificate)? {
                client = client.add_root_certificate(root);
            }
        }
        // Enrollment admits a missing pin only for a local loopback Studio.
        None => ensure!(
            app.config.deployment_profile == crate::config::DeploymentProfile::Local
                && endpoint.starts_with("http://"),
            "tenant authorization certificate missing"
        ),
    }
    let client = client.build()?;
    let (mut status, mut bytes) = post_authorization(&client, &endpoint, token, &body).await?;
    // Keep the existing preview-field negotiation for older Studio instances.
    for _ in 0..2 {
        let Some(fields) = rejected_fields(status, &bytes) else {
            break;
        };
        let object = body.as_object_mut().context("invalid context")?;
        for field in fields {
            object.remove(*field);
        }
        (status, bytes) = post_authorization(&client, &endpoint, token, &body).await?;
    }
    if status.is_server_error() {
        return Err(anyhow::Error::new(Denied(status)).context(Unavailable));
    }
    if !status.is_success() {
        return Err(Denied(status).into());
    }
    let result: serde_json::Value = serde_json::from_slice(&bytes)?;
    ensure!(
        result.get("authorized") == Some(&json!(true)),
        "authorization denied"
    );
    Ok(())
}

/// Studio answered an authorization request with an error status. A 401 says Studio no
/// longer accepts the caller's token, which is how an expired one reads.
#[derive(Debug)]
pub struct Denied(pub reqwest::StatusCode);
impl std::fmt::Display for Denied {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "authorization denied ({})", self.0)
    }
}
impl std::error::Error for Denied {}

/// Studio gave no decision on an authorization request: it was not reached, its answer
/// did not arrive, or it failed with a 5xx status. Nothing new is known about the
/// caller. A request for a new call is answered 503 (`authorization_refusal`); an open
/// call is asked about again (`recheck`).
#[derive(Debug)]
pub struct Unavailable;
impl std::fmt::Display for Unavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("authorization unavailable")
    }
}

/// How a failed authorization is reported to the caller of a new call. Only Studio's
/// refusal is a denial (403), which a lifecycle owner does not retry. A Studio that gave
/// no decision (`Unavailable`) decided nothing, so the caller gets 503 and retries. A
/// 401 is Studio not accepting the caller's token, which a caller cures with its next
/// token.
fn authorization_refusal(error: &anyhow::Error) -> ApiError {
    if error.is::<Unavailable>() {
        return ApiError(StatusCode::SERVICE_UNAVAILABLE, "authorization_unavailable");
    }
    match error.downcast_ref::<Denied>() {
        Some(Denied(reqwest::StatusCode::UNAUTHORIZED)) => {
            ApiError(StatusCode::UNAUTHORIZED, "invalid_identity")
        }
        _ => ApiError(StatusCode::FORBIDDEN, "authorization_denied"),
    }
}

/// Studio did not receive an authorization request that found no connection. Its 5xx,
/// a timeout or a broken reply may follow a request it did receive; those are reported
/// at once, as before.
fn authorization_reach(error: &anyhow::Error) -> Reach {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<reqwest::Error>())
        .map_or(Reach::Answered, |error| match wait::reach_of(error) {
            Reach::Unreached => Reach::Unreached,
            _ => Reach::Answered,
        })
}

// Tracing needs a static callsite level, shared with the diagnostic selector.
const AUTHORIZATION_REFUSAL_LEVEL: tracing::Level = tracing::Level::WARN;

fn authorization_diagnostic(error: &anyhow::Error) -> (&'static str, tracing::Level) {
    let reason = if error.is::<Unavailable>() {
        "studio_unavailable"
    } else {
        match error.downcast_ref::<Denied>() {
            Some(Denied(reqwest::StatusCode::UNAUTHORIZED)) => "studio_unauthorized",
            Some(_) => "studio_http_denied",
            None => "authorization_failed",
        }
    };
    (reason, AUTHORIZATION_REFUSAL_LEVEL)
}

/// Send one authorization request and read its bounded response.
async fn post_authorization(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    body: &serde_json::Value,
) -> anyhow::Result<(reqwest::StatusCode, Bytes)> {
    let response = client
        .post(endpoint)
        .bearer_auth(token)
        .json(body)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context(Unavailable)?;
    let status = response.status();
    let bytes = response.bytes().await.context(Unavailable)?;
    ensure!(bytes.len() <= 16384, "invalid authorization response");
    Ok((status, bytes))
}

/// The preview fields an older Studio refused because it does not know them.
fn rejected_fields(status: reqwest::StatusCode, body: &[u8]) -> Option<&'static [&'static str]> {
    if status != reqwest::StatusCode::UNPROCESSABLE_ENTITY {
        return None;
    }
    let text = String::from_utf8_lossy(body);
    let unknown = |field: &str| text.contains(&format!("unknown field `{field}`"));
    if unknown("method") || unknown("forward_port") {
        Some(&["method", "forward_port"])
    } else {
        None
    }
}

struct Framed {
    body: Body,
    buffer: BytesMut,
}
impl Framed {
    async fn message(&mut self) -> io::Result<Option<Bytes>> {
        loop {
            if self.buffer.len() >= 5 {
                if self.buffer[0] != 0 {
                    return Err(io::Error::other("compressed request denied"));
                }
                let length =
                    u32::from_be_bytes(self.buffer[1..5].try_into().map_err(io::Error::other)?)
                        as usize;
                if length > MAX_MESSAGE {
                    return Err(io::Error::other("message too large"));
                }
                if self.buffer.len() >= length + 5 {
                    return Ok(Some(self.buffer.split_to(length + 5).freeze()));
                }
            }
            match self.body.frame().await {
                Some(frame) => {
                    let frame = frame.map_err(io::Error::other)?;
                    if let Ok(data) = frame.into_data() {
                        if self.buffer.len() + data.len() > MAX_MESSAGE * 2 + 10 {
                            return Err(io::Error::other("buffer limit exceeded"));
                        }
                        self.buffer.extend_from_slice(&data);
                    }
                }
                None if self.buffer.is_empty() => return Ok(None),
                None => return Err(io::Error::other("incomplete message")),
            }
        }
    }
}

/// Resolve a fixed tenant authorization destination from registered placement.
pub fn studio_endpoint(config: &crate::config::Config, binding: &Binding) -> String {
    config
        .studio_endpoint_template
        .replace("{tenant}", &binding.tenant_id)
        .replace("{team_namespace}", &binding.team_namespace)
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    #[tokio::test(start_paused = true)]
    async fn slow_lifecycle_response_waits_past_the_ordinary_rpc_deadline() {
        for method in [
            "CreateSandbox",
            "StartSandbox",
            "StopSandbox",
            "DeleteSandbox",
        ] {
            let (sender, receiver) = tokio::sync::oneshot::channel::<u8>();
            let cancellation = CancellationToken::new();
            let waiting = tokio::spawn(async move {
                receive_upstream_headers(method, &cancellation, receiver).await
            });
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(35)).await;
            tokio::task::yield_now().await;
            assert!(
                !waiting.is_finished(),
                "{method} must allow an actual VM boot beyond thirty seconds"
            );
            sender.send(7).expect("lifecycle request remains active");
            assert_eq!(
                waiting
                    .await
                    .expect("lifecycle waiter joins")
                    .expect("lifecycle response"),
                7
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn lifecycle_header_wait_still_has_a_hard_deadline() {
        let (sender, receiver) = tokio::sync::oneshot::channel::<u8>();
        let waiting = tokio::spawn(async move {
            receive_upstream_headers("CreateSandbox", &CancellationToken::new(), receiver).await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(719)).await;
        tokio::task::yield_now().await;
        assert!(
            !waiting.is_finished(),
            "lifecycle deadline must cover bounded driver provisioning"
        );
        tokio::time::advance(Duration::from_secs(2)).await;
        let error = waiting
            .await
            .expect("lifecycle waiter joins")
            .expect_err("hung lifecycle is bounded");
        assert_eq!(error.0, StatusCode::GATEWAY_TIMEOUT);
        assert!(sender.is_closed(), "timed-out upstream future is dropped");
    }

    #[tokio::test(start_paused = true)]
    async fn ordinary_rpc_header_wait_keeps_its_short_deadline() {
        let (sender, receiver) = tokio::sync::oneshot::channel::<u8>();
        let waiting = tokio::spawn(async move {
            receive_upstream_headers("GetSandbox", &CancellationToken::new(), receiver).await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(29)).await;
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(
            waiting
                .await
                .expect("read waiter joins")
                .expect_err("hung read is bounded")
                .0,
            StatusCode::GATEWAY_TIMEOUT
        );
        assert!(sender.is_closed());
    }

    #[tokio::test(start_paused = true)]
    async fn revocation_interrupts_the_long_header_wait_and_drops_the_request() {
        let (sender, receiver) = tokio::sync::oneshot::channel::<u8>();
        let cancellation = CancellationToken::new();
        let watch = cancellation.clone();
        let waiting = tokio::spawn(async move {
            receive_upstream_headers("CreateSandbox", &watch, receiver).await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(35)).await;
        cancellation.cancel();
        assert_eq!(
            waiting
                .await
                .expect("revoked waiter joins")
                .expect_err("revoked lifecycle must close")
                .0,
            StatusCode::FORBIDDEN
        );
        assert!(
            sender.is_closed(),
            "revocation drops pending upstream request"
        );
    }
}

#[cfg(test)]
mod authorize_body_tests {
    use super::*;

    #[tokio::test]
    async fn preview_authorization_names_only_the_forwarded_port() {
        let fixture = crate::test_fixture::fixture().await;
        let config = fixture.app.config.as_ref().clone();
        let binding = Binding::for_tenant("tenant-a").expect("valid test fixture");
        let context = ContextClaims {
            actor_id: uuid::Uuid::new_v4(),
            organization_id: uuid::Uuid::new_v4(),
            conversation_id: uuid::Uuid::new_v4(),
            operation_id: uuid::Uuid::new_v4(),
            project_id: Some("backend-label".into()),
            external_grant_id: None,
        };
        let operation = |action, template: Option<&str>| Operation {
            action,
            sandbox_ref: "tm-0123456789ab".into(),
            method: "CreateSandbox".into(),
            request_id: None,
            update_profile: None,
            our_git_profile_config: None,
            providers: Vec::new(),
            workload_template: template.map(str::to_owned),
            forward_port: None,
        };
        // A forward names the port it opens, so Studio can hold a member who did not
        // start the thread to the ports its agent declared.
        let mut forward = operation("execute", None);
        forward.method = "ForwardTcp".into();
        forward.forward_port = Some(3000);
        let body =
            authorize_body(&config, &binding, &context, &forward).expect("authorization body");
        assert_eq!(body["forward_port"], 3000);
        assert!(
            authorize_body(&config, &binding, &context, &operation("execute", None))
                .expect("authorization body")
                .get("forward_port")
                .is_none()
        );
    }

    #[test]
    fn an_older_studio_is_asked_again_without_the_preview_fields() {
        let refused = |field: &str| {
            rejected_fields(
                reqwest::StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "Failed to deserialize the JSON body: unknown field `{field}`, expected one of"
                )
                .as_bytes(),
            )
        };
        for field in ["method", "forward_port"] {
            assert_eq!(
                refused(field),
                Some(&["method", "forward_port"][..]),
                "{field}"
            );
        }
        assert_eq!(refused("runtime"), None);
        assert_eq!(refused("tenant_id"), None);
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::runtime::{Runtime, StandardRuntime};

    #[tokio::test]
    async fn a_refused_create_does_not_hold_its_sandbox_name() {
        let fixture = crate::test_fixture::fixture().await;
        let app = fixture.app.clone();
        let binding = app.store.prepare("tenant-a").expect("fixture binding");
        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        let create = |id: uuid::Uuid| Operation {
            action: "create",
            sandbox_ref: "tw-0123456789ab-158".into(),
            method: "CreateSandbox".into(),
            request_id: Some(id.to_string()),
            update_profile: None,
            our_git_profile_config: None,
            providers: Vec::new(),
            workload_template: None,
            forward_port: None,
        };
        // The first create pinned its intent and the gateway refused it.
        select_runtime(&app, &binding, &create(first), None, first).expect("first intent");
        assert!(select_runtime(&app, &binding, &create(second), None, second).is_err());
        release_abandoned_create(&app, &binding, &create(second), second)
            .await
            .expect("absent sandbox releases the intent");
        select_runtime(&app, &binding, &create(second), None, second).expect("new intent");
        // Once a sandbox exists under the name, a different create keeps the original intent.
        let third = uuid::Uuid::new_v4();
        fixture.state.sandboxes.lock().await.insert(
            "tenant-a".into(),
            vec![crate::proto::openshell::v1::Sandbox {
                metadata: Some(crate::proto::openshell::datamodel::v1::ObjectMeta {
                    name: "tw-0123456789ab-158".into(),
                    workspace: "tenant-a".into(),
                    ..Default::default()
                }),
                ..Default::default()
            }],
        );
        release_abandoned_create(&app, &binding, &create(third), third)
            .await
            .expect("lookup");
        assert!(select_runtime(&app, &binding, &create(third), None, third).is_err());
        // The pinned request itself always proceeds.
        select_runtime(&app, &binding, &create(second), None, second).expect("same intent");
    }

    #[tokio::test]
    async fn create_pins_default_and_preserves_legacy_sessions() {
        let fixture = crate::test_fixture::fixture().await;
        let mut app = fixture.app.clone();
        let mut config = (*app.config).clone();
        config.standard_runtime = Some(StandardRuntime {
            gateway_endpoint: "https://standard.example".into(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        app.config = std::sync::Arc::new(config);
        let binding = app
            .store
            .prepare("tenant-a")
            .expect("valid runtime test fixture");
        let id = uuid::Uuid::new_v4();
        let mut operation = Operation {
            action: "create",
            sandbox_ref: "sandbox-new".into(),
            method: "CreateSandbox".into(),
            request_id: Some(id.to_string()),
            update_profile: None,
            our_git_profile_config: None,
            providers: Vec::new(),
            workload_template: None,
            forward_port: None,
        };
        assert_eq!(
            select_runtime(&app, &binding, &operation, None, id)
                .expect("valid runtime test fixture"),
            Runtime::Standard
        );
        assert_eq!(
            select_runtime(&app, &binding, &operation, Some(Runtime::Standard), id)
                .expect("valid runtime test fixture"),
            Runtime::Standard
        );
        assert!(select_runtime(&app, &binding, &operation, Some(Runtime::Docker), id).is_err());
        operation.method = "GetSandbox".into();
        operation.action = "read";
        assert_eq!(
            select_runtime(&app, &binding, &operation, None, id)
                .expect("valid runtime test fixture"),
            Runtime::Standard
        );
        operation.sandbox_ref = "legacy-session".into();
        assert_eq!(
            select_runtime(&app, &binding, &operation, None, id)
                .expect("valid runtime test fixture"),
            Runtime::Docker
        );
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    fn lookup(code: tonic::Code) -> LookupRefusal {
        lookup_refusal(&tonic::Status::new(code, "gateway detail"))
    }

    #[test]
    fn a_rate_limited_identity_lookup_is_the_gateways_refusal_not_a_sandbox_conflict() {
        // The gateway has one rate limit for every tenant. When the lookup before a
        // call meets it, the caller must read the gateway's refusal, as a direct call
        // would, and not a verdict about its sandbox.
        match lookup(tonic::Code::ResourceExhausted) {
            LookupRefusal::Gateway(status) => {
                assert_eq!(status.code(), tonic::Code::ResourceExhausted);
                assert!(
                    !status.message().contains("gateway detail"),
                    "no gateway text reaches the caller"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unavailable_gateway_is_not_a_sandbox_conflict() {
        for code in [
            tonic::Code::Unavailable,
            tonic::Code::DeadlineExceeded,
            tonic::Code::Unknown,
            tonic::Code::Internal,
            tonic::Code::Cancelled,
            tonic::Code::Aborted,
        ] {
            match lookup(code) {
                LookupRefusal::Access(ApiError(status, reason)) => {
                    assert_eq!(status, StatusCode::BAD_GATEWAY, "{code:?}");
                    assert_eq!(reason, "gateway_unavailable");
                }
                other => panic!("{code:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_answer_about_the_sandbox_stays_an_identity_conflict() {
        for code in [
            tonic::Code::NotFound,
            tonic::Code::PermissionDenied,
            tonic::Code::Unauthenticated,
            tonic::Code::FailedPrecondition,
        ] {
            match lookup(code) {
                LookupRefusal::Access(ApiError(status, reason)) => {
                    assert_eq!(status, StatusCode::CONFLICT, "{code:?}");
                    assert_eq!(reason, "sandbox_identity_unavailable");
                }
                other => panic!("{code:?}: {other:?}"),
            }
        }
    }

    #[test]
    fn only_a_decision_by_studio_is_an_authorization_denial() {
        let refusal = |error: anyhow::Error| {
            let ApiError(status, reason) = authorization_refusal(&error);
            (status.as_u16(), reason)
        };
        // Studio was not reached or failed with a 5xx status, as while it restarts for a
        // release (`authorize` marks both).
        assert_eq!(
            refusal(anyhow::anyhow!("connection refused").context(Unavailable)),
            (503, "authorization_unavailable")
        );
        // Studio did not accept the caller's token.
        assert_eq!(
            refusal(Denied(reqwest::StatusCode::UNAUTHORIZED).into()),
            (401, "invalid_identity")
        );
        // Studio decided, or the tenant's enrollment no longer matches.
        for status in [403, 404, 429] {
            let studio = reqwest::StatusCode::from_u16(status).expect("an HTTP status");
            assert_eq!(
                refusal(Denied(studio).into()),
                (403, "authorization_denied"),
                "Studio answered {status}"
            );
        }
        assert_eq!(
            refusal(anyhow::anyhow!("authorization denied")),
            (403, "authorization_denied")
        );
        assert_eq!(
            refusal(anyhow::anyhow!("tenant no longer enrolled")),
            (403, "authorization_denied")
        );
    }
}

#[cfg(test)]
mod refusal_reason_tests {
    use super::*;
    use axum::response::IntoResponse;

    #[tokio::test]
    async fn gateway_lookup_causes_keep_their_original_public_response_bytes() {
        use tonic::Code;
        for (code, reason, status, public_code) in [
            (Code::Ok, "gateway_ok", 409, "sandbox_identity_unavailable"),
            (
                Code::Cancelled,
                "gateway_cancelled",
                502,
                "gateway_unavailable",
            ),
            (Code::Unknown, "gateway_unknown", 502, "gateway_unavailable"),
            (
                Code::InvalidArgument,
                "gateway_invalid_argument",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::DeadlineExceeded,
                "gateway_deadline_exceeded",
                502,
                "gateway_unavailable",
            ),
            (
                Code::NotFound,
                "gateway_not_found",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::AlreadyExists,
                "gateway_already_exists",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::PermissionDenied,
                "gateway_permission_denied",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::FailedPrecondition,
                "gateway_failed_precondition",
                409,
                "sandbox_identity_unavailable",
            ),
            (Code::Aborted, "gateway_aborted", 502, "gateway_unavailable"),
            (
                Code::OutOfRange,
                "gateway_out_of_range",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::Unimplemented,
                "gateway_unimplemented",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::Internal,
                "gateway_internal",
                502,
                "gateway_unavailable",
            ),
            (
                Code::Unavailable,
                "gateway_unavailable",
                502,
                "gateway_unavailable",
            ),
            (
                Code::DataLoss,
                "gateway_data_loss",
                409,
                "sandbox_identity_unavailable",
            ),
            (
                Code::Unauthenticated,
                "gateway_unauthenticated",
                409,
                "sandbox_identity_unavailable",
            ),
        ] {
            assert_eq!(lookup_reason(code), reason);
            let LookupRefusal::Access(error) =
                lookup_refusal(&tonic::Status::new(code, "private gateway detail"))
            else {
                panic!("expected access response for {code:?}");
            };
            let response = error.into_response();
            assert_eq!(response.status().as_u16(), status, "{code:?}");
            let expected =
                format!(r#"{{"error":{{"code":"{public_code}","message":"{public_code}"}}}}"#);
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body")
                    .as_ref(),
                expected.as_bytes(),
                "{code:?}",
            );
        }
        assert_eq!(
            lookup_reason(Code::ResourceExhausted),
            "gateway_resource_exhausted"
        );
        let LookupRefusal::Gateway(status) =
            lookup_refusal(&tonic::Status::resource_exhausted("private gateway detail"))
        else {
            panic!("rate limit must remain a gateway response");
        };
        let response = status.into_http::<Body>();
        let expected =
            tonic::Status::resource_exhausted("the gateway declined the sandbox identity lookup")
                .into_http::<Body>();
        assert_eq!(response.status(), expected.status());
        assert_eq!(response.headers(), expected.headers());
        assert_eq!(
            axum::body::to_bytes(response.into_body(), 1024)
                .await
                .expect("body"),
            axum::body::to_bytes(expected.into_body(), 1024)
                .await
                .expect("body"),
        );
    }

    #[tokio::test]
    async fn studio_authorization_refusals_are_warn_and_keep_their_public_response_bytes() {
        for (error, reason, status, public_code) in [
            (
                anyhow::anyhow!("private transport detail").context(Unavailable),
                "studio_unavailable",
                503,
                "authorization_unavailable",
            ),
            (
                anyhow::Error::new(Denied(reqwest::StatusCode::SERVICE_UNAVAILABLE))
                    .context(Unavailable),
                "studio_unavailable",
                503,
                "authorization_unavailable",
            ),
            (
                Denied(reqwest::StatusCode::UNAUTHORIZED).into(),
                "studio_unauthorized",
                401,
                "invalid_identity",
            ),
            (
                Denied(reqwest::StatusCode::FORBIDDEN).into(),
                "studio_http_denied",
                403,
                "authorization_denied",
            ),
            (
                anyhow::anyhow!("private enrollment detail"),
                "authorization_failed",
                403,
                "authorization_denied",
            ),
        ] {
            assert_eq!(
                authorization_diagnostic(&error),
                (reason, tracing::Level::WARN),
            );
            let response = authorization_refusal(&error).into_response();
            assert_eq!(response.status().as_u16(), status);
            assert_eq!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body")
                    .as_ref(),
                format!(r#"{{"error":{{"code":"{public_code}","message":"{public_code}"}}}}"#)
                    .as_bytes(),
            );
        }
    }
}
