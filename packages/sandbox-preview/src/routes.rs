//! Separate trusted control and isolated guest-origin HTTP surfaces.
use crate::{
    App, Error, Result,
    backend::{Resolved, Target, User},
    config::Tenant,
    policy,
    state::{Grant, LEASE, STREAM_WAIT},
    transport::{Tunnel, bridge},
};
use axum::{
    Form, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, Method, Request, Response, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use serde_json::json;
use std::{num::NonZeroU16, sync::Arc, time::Duration};
use uuid::Uuid;

/// Tenant-origin control API. Expose only behind the owning tenant's TLS proxy.
pub fn control(app: App) -> Router {
    Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/readyz", get(ready))
        .route("/sandbox-previews", get(index))
        .route("/sandbox-previews/", get(index))
        .route("/sandbox-previews/assets/{name}", get(asset))
        .route("/sandbox-previews/open/{thread}/{port}", get(open))
        .route("/sandbox-previews/session", get(session))
        .route("/sandbox-previews/conversations", get(conversations))
        .route("/sandbox-previews/resolve", post(resolve))
        .route("/sandbox-previews/launch", post(launch))
        .route("/sandbox-previews/revoke", post(revoke))
        .layer(DefaultBodyLimit::max(16_384))
        .layer(axum::middleware::from_fn(platform_telemetry::observe_http))
        .with_state(app)
}

/// Public isolated-origin API. No tenant administration or provisioning route is mounted.
pub fn public(app: App) -> Router {
    Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/__preview/launch", post(consume))
        .fallback(guest)
        .layer(DefaultBodyLimit::max(4096))
        .layer(axum::middleware::from_fn(platform_telemetry::observe_http))
        .with_state(app)
}

fn host(headers: &HeaderMap) -> Result<&str> {
    policy::bounded_headers(headers).map_err(|_| Error::bad_request())?;
    policy::single(headers, "host").map_err(|_| Error::bad_request())
}

fn tenant(app: &App, headers: &HeaderMap) -> Result<Arc<Tenant>> {
    app.config.tenant(host(headers)?).ok_or_else(Error::denied)
}

async fn ready(State(app): State<App>) -> StatusCode {
    if app.config.tenants.is_empty() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    }
}

/// Which per-tenant window a control call spends.
#[derive(Clone, Copy)]
enum Window {
    Control,
    /// The open link's sign-in check and the page's 5 second wake polls, so
    /// members waiting for an app cannot use up the window launches need.
    Open,
}

async fn authenticated(
    app: &App,
    headers: &HeaderMap,
    window: Window,
) -> Result<(Arc<Tenant>, String, User, tokio::sync::OwnedSemaphorePermit)> {
    let tenant = tenant(app, headers)?;
    let key = match window {
        Window::Control => tenant.id.clone(),
        Window::Open => format!("{}:open", tenant.id),
    };
    // A request without a well-formed session cookie spends no window. A well-formed
    // one spends it before Studio validates the session.
    let cookie = policy::session_cookie(headers, &tenant.origin).map_err(|_| Error::denied())?;
    let permit = app.limits.admit(&key).await.map_err(|_| Error::limited())?;
    let user = tokio::time::timeout(
        Duration::from_secs(5),
        app.backend.session(&tenant, &cookie),
    )
    .await
    .map_err(|_| Error::unavailable())??;
    Ok((tenant, cookie, user, permit))
}

async fn session(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let (_, _, user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    Ok(private_json(
        &app,
        json!({"user":{"id":user.id,"name":user.name},"csrfToken":user.csrf,"organizations":user.organizations,"previewHostPrefix":app.config.preview_host_prefix,"previewDomain":app.config.preview_domain,"wakeWithinMs":system_identity::PREVIEW_WAKE_WITHIN.as_millis()}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Conversations {
    org_id: Uuid,
}
async fn conversations(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<Conversations>,
) -> Result<impl IntoResponse> {
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    if !user.organizations.iter().any(|org| org.id == query.org_id) {
        return Err(Error::denied());
    }
    Ok(private_json(
        &app,
        app.backend
            .conversations(&tenant, &cookie, query.org_id)
            .await?,
    ))
}

/// A thread preview's stable link. Without a Studio session the member signs in
/// and returns here; otherwise the page wakes the app and opens it in this tab.
async fn open(
    State(app): State<App>,
    headers: HeaderMap,
    Path((thread, port)): Path<(String, String)>,
) -> Result<Response<Body>> {
    // Studio's sign-in returns only to this canonical form.
    if !Uuid::try_parse(&thread).is_ok_and(|id| id.to_string() == thread)
        || !port
            .parse::<NonZeroU16>()
            .is_ok_and(|value| value.to_string() == port)
    {
        return Err(Error::not_found());
    }
    match authenticated(&app, &headers, Window::Open).await {
        Ok(_) => static_file(&app, "index.html").await,
        Err(Error(StatusCode::FORBIDDEN, ..)) => {
            let mut response = StatusCode::SEE_OTHER.into_response();
            response.headers_mut().insert(
                header::LOCATION,
                format!("/auth/login?next=/sandbox-previews/open/{thread}/{port}")
                    .parse()
                    .map_err(|_| Error::bad_request())?,
            );
            secure_headers(&app, response.headers_mut());
            Ok(response)
        }
        Err(error) => Err(error),
    }
}

async fn thread_preview(
    app: &App,
    tenant: &Tenant,
    user: &User,
    thread: Uuid,
    port: u16,
) -> Result<Resolved> {
    if thread.is_nil() || port == 0 {
        return Err(Error::bad_request());
    }
    if !tenant.runs_threads() {
        return Err(Error::threads_unavailable());
    }
    let resolved = tokio::time::timeout(
        Duration::from_secs(5),
        app.backend.resolve(tenant, user.id, thread, port),
    )
    .await
    .map_err(|_| Error::unavailable())??;
    if !user
        .organizations
        .iter()
        .any(|org| org.id == resolved.organization)
    {
        return Err(Error::denied());
    }
    Ok(resolved)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolve {
    thread_id: Uuid,
    port: u16,
}
/// One poll of the open page: Studio wakes a suspended sandbox and answers whether it is ready.
async fn resolve(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Resolve>,
) -> Result<impl IntoResponse> {
    let (tenant, _, user, _permit) = authenticated(&app, &headers, Window::Open).await?;
    policy::csrf(&headers, &tenant.origin, &user.csrf).map_err(|_| Error::denied())?;
    let resolved = thread_preview(&app, &tenant, &user, input.thread_id, input.port).await?;
    Ok(private_json(&app, json!({"ready":resolved.ready})))
}

/// The control page names a conversation's sandbox (the release smoke drives it);
/// the open page names a thread and its declared port.
#[derive(Deserialize)]
#[serde(untagged)]
enum Create {
    Conversation(ConversationLaunch),
    Thread(ThreadLaunch),
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConversationLaunch {
    conversation_id: Uuid,
    sandbox_name: String,
    port: u16,
    operation_id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadLaunch {
    thread_id: Uuid,
    port: u16,
    operation_id: Uuid,
}
async fn launch(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Result<impl IntoResponse> {
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    policy::csrf(&headers, &tenant.origin, &user.csrf).map_err(|_| Error::denied())?;
    let (mut target, operation) = match input {
        Create::Conversation(input) => {
            if input.conversation_id.is_nil()
                || input.operation_id.is_nil()
                || !policy::sandbox_name(&input.sandbox_name)
                || input.port == 0
            {
                return Err(Error::bad_request());
            }
            let org = app
                .backend
                .conversation(&tenant, &cookie, input.conversation_id)
                .await?;
            if !user.organizations.iter().any(|v| v.id == org) {
                return Err(Error::denied());
            }
            let target = Target {
                actor: user.id,
                organization: org,
                conversation: input.conversation_id,
                sandbox: input.sandbox_name,
                port: input.port,
                thread: None,
                owner_binding: None,
            };
            (target, input.operation_id)
        }
        Create::Thread(input) => {
            if input.operation_id.is_nil() {
                return Err(Error::bad_request());
            }
            let resolved =
                thread_preview(&app, &tenant, &user, input.thread_id, input.port).await?;
            if !resolved.ready {
                return Err(Error::unavailable());
            }
            let target = Target {
                actor: user.id,
                organization: resolved.organization,
                conversation: resolved.conversation,
                sandbox: resolved.sandbox,
                port: input.port,
                thread: Some(input.thread_id),
                owner_binding: None,
            };
            (target, input.operation_id)
        }
    };
    target.owner_binding = app.backend.authorize(&tenant, &target).await?;
    if target.thread.is_some() && target.owner_binding.is_none() {
        return Err(Error::denied());
    }
    let id = app.backend.inspect(&tenant, &target).await?;
    Ok(private_json(
        &app,
        serde_json::to_value(app.store.issue(
            tenant,
            cookie,
            target,
            id,
            operation,
            &app.config,
        )?)
        .map_err(|_| Error::unavailable())?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    preview_host: String,
}
async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Revoke>,
) -> Result<StatusCode> {
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    policy::csrf(&headers, &tenant.origin, &user.csrf).map_err(|_| Error::denied())?;
    app.store
        .revoke(&input.preview_host, &tenant.id, user.id, &cookie)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sent with the preview cookie. The navigation to the app starts on the preview
/// host itself, so the browser sends the `SameSite=Strict` cookie even when the
/// tenant origin that posted the ticket is another site.
const OPENING: &str = r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta http-equiv="refresh" content="0;url=/"><title>Opening the app</title></head><body><a href="/">Open the app</a></body></html>"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    ticket: String,
}
async fn consume(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<Ticket>,
) -> Result<Response<Body>> {
    let host = host(&headers)?;
    if !policy::preview_host(
        host,
        &app.config.preview_domain,
        &app.config.preview_host_prefix,
    ) {
        return Err(Error::not_found());
    }
    let origin = policy::single(&headers, "origin").map_err(|_| Error::denied())?;
    let pending = app.store.pending(host, origin, &form.ticket)?;
    let _permit = app
        .limits
        .admit(&pending.tenant.id)
        .await
        .map_err(|_| Error::limited())?;
    let (grant, cookie) = app.store.consume(host, origin, &form.ticket)?;
    if let Err(error) = check(&app, &grant).await {
        grant.cancel.cancel();
        return Err(error);
    }
    watch(app.clone(), grant);
    let mut response = Body::from(OPENING).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/html; charset=utf-8".parse().expect("fixed header"),
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!("__Host-preview={cookie}; Path=/; Secure; HttpOnly; SameSite=Strict")
            .parse()
            .map_err(|_| Error::unavailable())?,
    );
    secure_headers(&app, response.headers_mut());
    Ok(response)
}

/// Ask Studio again for the member's session and the target's access. Success
/// renews the session for another lifetime.
pub(crate) async fn check(app: &App, grant: &Grant) -> Result<()> {
    if grant.expired() {
        return Err(Error::denied());
    }
    let validation = async {
        let user = app.backend.session(&grant.tenant, &grant.cookie).await?;
        if user.id != grant.target.actor
            || !user
                .organizations
                .iter()
                .any(|org| org.id == grant.target.organization)
        {
            return Err(Error::denied());
        }
        let owner = app.backend.authorize(&grant.tenant, &grant.target).await?;
        if owner != grant.target.owner_binding {
            return Err(Error::denied());
        }
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), validation)
        .await
        .map_err(|_| Error::unavailable())??;
    if grant.expired() {
        return Err(Error::denied());
    }
    grant.renew();
    Ok(())
}

/// Check access when the last check is a lease old. One check runs at a time per
/// preview, so a burst of requests after an idle gap asks Studio once.
async fn lease(app: &App, grant: &Grant) -> Result<()> {
    let _turn = grant.lease.lock().await;
    if grant.lease_due() {
        check(app, grant).await?;
    }
    Ok(())
}

/// The lease: while the preview is in use, check access once the last check is 20
/// seconds old, and close
/// every stream when it fails. Use is a request since the last lease or an open
/// stream, so a tab holding a live-reload socket counts as looking. An idle
/// session is not checked; its next request checks first.
fn watch(app: App, grant: Arc<Grant>) {
    tokio::spawn(async move {
        // A check renews when it finishes, so a fixed 20 s grid would skip every
        // other tick; a finer grid re-checks as soon as the lease is due.
        let mut interval = tokio::time::interval(LEASE / 4);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=grant.cancel.cancelled()=>break,
                _=tokio::time::sleep_until(grant.expires())=>if grant.expired() {grant.cancel.cancel();break;},
                _=interval.tick()=>if grant.lease_due() && grant.take_activity() && lease(&app,&grant).await.is_err() {grant.cancel.cancel();break;}
            }
        }
        app.reap();
    });
}

/// Sent to a navigation on a preview host that has no session: it ended, or this
/// process never issued it. Nothing here records the thread, so it points to Studio.
fn reopen(app: &App) -> Response<Body> {
    let link = app
        .config
        .preview_tenant()
        .map(|tenant| format!(r#"<a href="{}/">Back to System</a>"#, tenant.origin))
        .unwrap_or_default();
    let mut response = (
        StatusCode::FORBIDDEN,
        format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><title>This preview went to sleep</title></head><body><p>This preview went to sleep. Reopen it from its thread.</p>{link}</body></html>"#
        ),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/html; charset=utf-8".parse().expect("fixed header"),
    );
    secure_headers(app, response.headers_mut());
    response
}

async fn guest(State(app): State<App>, request: Request<Body>) -> Result<Response<Body>> {
    let host = host(request.headers())?.to_owned();
    let navigation = request.method() == Method::GET && policy::navigation(request.headers());
    match proxy(&app, &host, request).await {
        Err(Error(StatusCode::FORBIDDEN, ..))
            if navigation && matches!(app.store.holds(&host), Ok(false)) =>
        {
            Ok(reopen(&app))
        }
        result => result,
    }
}

async fn proxy(app: &App, host: &str, mut request: Request<Body>) -> Result<Response<Body>> {
    if !policy::preview_host(
        host,
        &app.config.preview_domain,
        &app.config.preview_host_prefix,
    ) || request.uri().path().starts_with(policy::PREFIX)
        || request.uri().path().starts_with("/__preview/")
    {
        return Err(Error::not_found());
    }
    if !policy::method_allowed(request.method()) {
        return Err(Error::bad_request());
    }
    let websocket = policy::websocket(request.headers(), request.method(), host).map_err(
        |error| match error {
            "authorization_denied" => Error::denied(),
            _ => Error::bad_request(),
        },
    )?;
    if websocket {
        request.headers_mut().remove(header::UPGRADE);
        request.headers_mut().remove(header::CONNECTION);
        request.extensions_mut().insert(policy::WebSocket);
    }
    policy::guest_headers(request.headers()).map_err(|_| Error::bad_request())?;
    policy::guest_origin(request.headers(), request.method(), host).map_err(|_| Error::denied())?;
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .is_some_and(|v| {
            v.to_str()
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .is_none_or(|n| n > policy::MAX_REQUEST)
        })
    {
        return Err(Error::bad_request());
    }
    let cookie = policy::preview_cookie(request.headers()).map_err(|_| Error::denied())?;
    let grant = app.store.lookup(host, &cookie)?;
    // Requests past the preview's streams wait for one rather than fail, because a
    // browser on HTTP/2 sends every module of a dev server page at once.
    let slot = tokio::select! {
        biased;
        _=grant.cancel.cancelled()=>return Err(Error::denied()),
        slot=tokio::time::timeout(STREAM_WAIT,grant.streams.clone().acquire_owned())=>
            slot.map_err(|_| Error::limited())?.map_err(|_| Error::unavailable())?,
    };
    let permit = app.limits.stream()?;
    grant.touch();
    if let Err(error) = lease(app, &grant).await {
        grant.cancel.cancel();
        return Err(error);
    }
    let browser = websocket.then(|| hyper::upgrade::on(&mut request));
    let cancel = grant.cancel.child_token();
    let result = tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(Error::denied()),
        result=app.backend.forward(&grant.tenant,&grant.target,grant.sandbox_id,request,cancel.clone())=>result,
    };
    let mut response = match result {
        Ok(response) => response,
        Err(error) => {
            cancel.cancel();
            return Err(error);
        }
    };
    if let Some(browser) = browser
        && response.status() == StatusCode::SWITCHING_PROTOCOLS
    {
        let accepted = policy::websocket_response(response.headers())
            .ok()
            .zip(response.extensions().get::<Tunnel>().and_then(Tunnel::take));
        let Some((headers, tunnel)) = accepted else {
            cancel.cancel();
            return Err(Error::unavailable());
        };
        tokio::spawn(async move {
            let _held = (permit, slot);
            let _ended = cancel.clone().drop_guard();
            if let (Ok(browser), Ok(guest)) = (browser.await, tunnel.await) {
                bridge(TokioIo::new(browser), guest, cancel).await;
            }
        });
        let mut accepted = Response::new(Body::empty());
        *accepted.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        *accepted.headers_mut() = headers;
        return Ok(accepted);
    }
    // Apply the response fence here as well as inside the production HTTP transport.
    *response.headers_mut() =
        policy::response_headers(response.headers()).map_err(|_| Error::unavailable())?;
    let (parts, body) = response.into_parts();
    Ok(Response::from_parts(
        parts,
        crate::transport::cancelled_body(body, cancel, vec![permit, slot]),
    ))
}

fn private_json(app: &App, value: serde_json::Value) -> Response<Body> {
    let mut response = Json(value).into_response();
    secure_headers(app, response.headers_mut());
    response
}
fn secure_headers(app: &App, headers: &mut HeaderMap) {
    for (key, value) in [
        ("cache-control", "no-store".to_owned()),
        ("referrer-policy", "strict-origin".to_owned()),
        ("x-content-type-options", "nosniff".to_owned()),
        (
            "content-security-policy",
            format!(
                "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; form-action https://*.{}; base-uri 'none'; frame-ancestors 'none'",
                app.config.preview_domain
            ),
        ),
    ] {
        headers.insert(key, value.parse().expect("validated header"));
    }
}

async fn index(State(app): State<App>, headers: HeaderMap) -> Result<Response<Body>> {
    let (_tenant, _cookie, _user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    static_file(&app, "index.html").await
}
async fn asset(
    State(app): State<App>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Result<Response<Body>> {
    let (_tenant, _cookie, _user, _permit) = authenticated(&app, &headers, Window::Control).await?;
    if name.is_empty()
        || name.len() > 128
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || ![".js", ".css", ".woff2"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
    {
        return Err(Error::bad_request());
    }
    static_file(&app, &format!("assets/{name}")).await
}
async fn static_file(app: &App, name: &str) -> Result<Response<Body>> {
    let path = app.web.join(name);
    let metadata = tokio::fs::symlink_metadata(&path)
        .await
        .map_err(|_| Error::unavailable())?;
    if !metadata.is_file() || metadata.len() > 4_194_304 {
        return Err(Error::unavailable());
    }
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| Error::unavailable())?;
    let mut response = Body::from(bytes).into_response();
    let content = if name.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if name.ends_with(".js") {
        "text/javascript; charset=utf-8"
    } else if name.ends_with(".css") {
        "text/css; charset=utf-8"
    } else {
        "font/woff2"
    };
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content.parse().expect("fixed header"));
    secure_headers(app, response.headers_mut());
    Ok(response)
}
