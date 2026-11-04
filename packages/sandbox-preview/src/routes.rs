//! Separate trusted control and isolated guest-origin HTTP surfaces.
use crate::{App, Error, Result, backend::Target, policy, state::Grant};
use axum::{
    Form, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, Request, Response, StatusCode, header},
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

/// Tenant-origin control API. Expose only behind the owning tenant's TLS proxy.
pub fn control(app: App) -> Router {
    Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/readyz", get(ready))
        .route("/sandbox-previews", get(index))
        .route("/sandbox-previews/", get(index))
        .route("/sandbox-previews/assets/{name}", get(asset))
        .route("/sandbox-previews/session", get(session))
        .route("/sandbox-previews/conversations", get(conversations))
        .route("/sandbox-previews/launch", post(launch))
        .route("/sandbox-previews/revoke", post(revoke))
        .layer(DefaultBodyLimit::max(16_384))
        .with_state(app)
}

/// Public isolated-origin API. No tenant administration or provisioning route is mounted.
pub fn public(app: App) -> Router {
    Router::new()
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/__preview/launch", post(consume))
        .fallback(guest)
        .layer(DefaultBodyLimit::max(4096))
        .with_state(app)
}

fn host(headers: &HeaderMap) -> Result<&str> {
    policy::bounded_headers(headers).map_err(|_| Error::bad_request())?;
    policy::single(headers, "host").map_err(|_| Error::bad_request())
}

fn tenant(app: &App, headers: &HeaderMap) -> Result<Arc<crate::config::Tenant>> {
    app.config.tenant(host(headers)?).ok_or_else(Error::denied)
}

async fn ready(State(app): State<App>) -> StatusCode {
    if app.config.tenants.is_empty() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    }
}

async fn authenticated(
    app: &App,
    headers: &HeaderMap,
) -> Result<(
    Arc<crate::config::Tenant>,
    String,
    crate::backend::User,
    tokio::sync::OwnedSemaphorePermit,
)> {
    let tenant = tenant(app, headers)?;
    let permit = app
        .limits
        .admit(&tenant.id)
        .await
        .map_err(|_| Error::limited())?;
    let cookie = policy::session_cookie(headers, &tenant.origin).map_err(|_| Error::denied())?;
    let user = tokio::time::timeout(
        Duration::from_secs(5),
        app.backend.session(&tenant, &cookie),
    )
    .await
    .map_err(|_| Error::unavailable())??;
    Ok((tenant, cookie, user, permit))
}

async fn session(State(app): State<App>, headers: HeaderMap) -> Result<impl IntoResponse> {
    let (_, _, user, _permit) = authenticated(&app, &headers).await?;
    Ok(private_json(
        json!({"user":{"id":user.id,"name":user.name},"csrfToken":user.csrf,"organizations":user.organizations,"previewHostPrefix":app.config.preview_host_prefix,"previewDomain":app.config.domain}),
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
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers).await?;
    if !user.organizations.iter().any(|org| org.id == query.org_id) {
        return Err(Error::denied());
    }
    Ok(private_json(
        app.backend
            .conversations(&tenant, &cookie, query.org_id)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    conversation_id: Uuid,
    sandbox_name: String,
    port: u16,
    operation_id: Uuid,
}
async fn launch(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<Create>,
) -> Result<impl IntoResponse> {
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers).await?;
    policy::csrf(&headers, &tenant.origin, &user.csrf).map_err(|_| Error::denied())?;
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
    let mut target = Target {
        actor: user.id,
        organization: org,
        conversation: input.conversation_id,
        sandbox: input.sandbox_name,
        port: input.port,
        owner_binding: None,
    };
    target.owner_binding = app.backend.authorize(&tenant, &target).await?;
    let id = app.backend.inspect(&tenant, &target).await?;
    Ok(private_json(
        serde_json::to_value(app.store.issue(
            tenant,
            cookie,
            target,
            id,
            input.operation_id,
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
    let (tenant, cookie, user, _permit) = authenticated(&app, &headers).await?;
    policy::csrf(&headers, &tenant.origin, &user.csrf).map_err(|_| Error::denied())?;
    app.store
        .revoke(&input.preview_host, &tenant.id, user.id, &cookie)?;
    Ok(StatusCode::NO_CONTENT)
}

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
    if !policy::preview_host(host, &app.config.domain, &app.config.preview_host_prefix) {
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
    watch(app, grant.clone());
    let mut response = StatusCode::SEE_OTHER.into_response();
    response
        .headers_mut()
        .insert(header::LOCATION, "/".parse().expect("fixed header"));
    let max_age = crate::state::SESSION_LIFETIME
        .saturating_sub(grant.issued.elapsed())
        .as_secs();
    response.headers_mut().insert(
        header::SET_COOKIE,
        format!(
            "__Host-preview={cookie}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={max_age}"
        )
        .parse()
        .map_err(|_| Error::unavailable())?,
    );
    secure_headers(response.headers_mut());
    Ok(response)
}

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
    Ok(())
}

fn watch(app: App, grant: Arc<Grant>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(20));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                _=grant.cancel.cancelled()=>break,
                _=tokio::time::sleep_until(grant.issued+crate::state::SESSION_LIFETIME)=>{grant.cancel.cancel();break;},
                _=interval.tick()=>if check(&app,&grant).await.is_err() {grant.cancel.cancel();break;}
            }
        }
        app.reap();
    });
}

async fn guest(State(app): State<App>, request: Request<Body>) -> Result<Response<Body>> {
    let host = host(request.headers())?.to_owned();
    if !policy::preview_host(&host, &app.config.domain, &app.config.preview_host_prefix)
        || request.uri().path().starts_with(policy::PREFIX)
        || request.uri().path().starts_with("/__preview/")
    {
        return Err(Error::not_found());
    }
    if !policy::method_allowed(request.method()) {
        return Err(Error::bad_request());
    }
    policy::guest_headers(request.headers()).map_err(|_| Error::bad_request())?;
    policy::guest_origin(request.headers(), request.method(), &host)
        .map_err(|_| Error::denied())?;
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
    let grant = app.store.lookup(&host, &cookie)?;
    let permit = app
        .limits
        .admit(&host)
        .await
        .map_err(|_| Error::limited())?;
    let slot = grant
        .streams
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::limited())?;
    if let Err(error) = check(&app, &grant).await {
        grant.cancel.cancel();
        return Err(error);
    }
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
    // Apply the response fence here as well as inside the production HTTP transport.
    *response.headers_mut() =
        policy::response_headers(response.headers()).map_err(|_| Error::unavailable())?;
    let (parts, body) = response.into_parts();
    Ok(Response::from_parts(
        parts,
        crate::transport::cancelled_body(body, cancel, vec![permit, slot]),
    ))
}

fn private_json(value: serde_json::Value) -> Response<Body> {
    let mut response = Json(value).into_response();
    secure_headers(response.headers_mut());
    response
}
fn secure_headers(headers: &mut HeaderMap) {
    for (key, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "strict-origin"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; connect-src 'self'; form-action https://*.tryhamster.dev; base-uri 'none'; frame-ancestors 'none'",
        ),
    ] {
        headers.insert(key, value.parse().expect("fixed header"));
    }
}

async fn index(State(app): State<App>, headers: HeaderMap) -> Result<Response<Body>> {
    let (_tenant, _cookie, _user, _permit) = authenticated(&app, &headers).await?;
    static_file(&app, "index.html").await
}
async fn asset(
    State(app): State<App>,
    headers: HeaderMap,
    axum::extract::Path(name): axum::extract::Path<String>,
) -> Result<Response<Body>> {
    let (_tenant, _cookie, _user, _permit) = authenticated(&app, &headers).await?;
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
    secure_headers(response.headers_mut());
    Ok(response)
}
