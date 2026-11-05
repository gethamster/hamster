//! Thread previews: the app a Delivery thread runs in its sandbox, opened by a member.
//!
//! The thread's agent declares a port with `team.preview` (`preview_open`). Studio
//! keeps one `thread.preview` audit event per sandbox generation and port, like
//! `thread.start_image`, and lists them on the thread. A member who can read the
//! thread opens `/api/v1/threads/{id}/previews/{port}/…`; Studio relays that GET over
//! the thread's existing agent route, signed for that member, and the agent inside
//! the sandbox fetches `127.0.0.1:<port>`. A new generation (stop, suspend, replace)
//! ends every earlier preview. The app's response runs in an opaque-origin CSP
//! sandbox so it cannot use the member's Studio session.
use super::*;
use crate::{auth::CurrentUser, integrations::clients::Clients};
use axum::{
    Router,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures::StreamExt;

const ACTION: &str = "thread.preview";
const MAX_PREVIEWS: i64 = 4;
/// Ports the thread agent itself serves inside the sandbox.
const RESERVED: [i64; 2] = [18785, 18786];
const TARGET_HEADER: &str = "x-system-preview-target";
const MAX_TARGET: usize = 4096;
/// Request headers the app may receive; never Cookie or Authorization.
const REQUEST_HEADERS: [&str; 7] = [
    "accept",
    "accept-language",
    "if-match",
    "if-modified-since",
    "if-none-match",
    "range",
    "user-agent",
];
/// Response headers Studio passes on; Studio sets cookie, CORS and security policy.
const RESPONSE_HEADERS: [&str; 9] = [
    "accept-ranges",
    "cache-control",
    "content-language",
    "content-length",
    "content-range",
    "content-type",
    "etag",
    "last-modified",
    "vary",
];
/// An opaque origin: scripts run, but never with Studio's cookies, storage or APIs.
const SANDBOX_POLICY: &str =
    "sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads";

/// The Studio path that opens one preview.
pub(crate) fn path(thread: Uuid, port: i64) -> String {
    format!("/api/v1/threads/{thread}/previews/{port}/")
}

fn valid_port(port: i64) -> bool {
    (1024..=65535).contains(&port) && !RESERVED.contains(&port)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validated `team.preview` arguments: `(port, name, operationId)`.
fn arguments(args: &Value) -> AppResult<(i64, &str, &str)> {
    let port = args["port"]
        .as_i64()
        .filter(|port| valid_port(*port))
        .ok_or_else(|| AppError::Invalid("Provide an app port from 1024 to 65535.".into()))?;
    let name = args["name"]
        .as_str()
        .filter(|name| valid_name(name))
        .ok_or_else(|| {
            AppError::Invalid(
                "Provide a preview name of lowercase letters, digits or hyphens.".into(),
            )
        })?;
    let operation = text(args, "operationId", 128)?;
    Ok((port, name, operation))
}

/// `team.preview`: records the port the current generation's agent declared.
pub(super) async fn open(
    state: &AppState,
    context: &ExecutionContext,
    binding: &minion::Binding,
    args: &Value,
) -> AppResult<Value> {
    let (port, name, operation) = arguments(args)?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            context.actor_id,
            context.organization_id,
            binding.thread,
            "execute",
        )
        .await?;
    sqlx::query("SELECT state FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(binding.thread)
        .fetch_one(&mut *tx)
        .await?;
    let existing: Option<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND (data->>'port')::bigint=$5 ORDER BY id LIMIT 1",
    )
    .bind(binding.org)
    .bind(binding.thread)
    .bind(ACTION)
    .bind(binding.generation)
    .bind(port)
    .fetch_optional(&mut *tx)
    .await?;
    let (data, at) = match existing {
        Some(found) => found,
        None => {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(binding.generation)
            .fetch_one(&mut *tx)
            .await?;
            if count >= MAX_PREVIEWS {
                return Err(AppError::Conflict(format!(
                    "This thread already has {MAX_PREVIEWS} previews."
                )));
            }
            let data = json!({"port":port,"name":name,"operationId":operation,
                "sandboxId":binding.sandbox_name,"generation":binding.generation});
            let at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,$3,$4) RETURNING created_at",
            )
            .bind(binding.org)
            .bind(binding.thread)
            .bind(ACTION)
            .bind(&data)
            .fetch_one(&mut *tx)
            .await?;
            (data, at)
        }
    };
    tx.commit().await?;
    Ok(json!({"preview": item(binding.thread, data, at, Some(binding.generation))}))
}

fn item(
    thread: Uuid,
    mut data: Value,
    at: chrono::DateTime<chrono::Utc>,
    current: Option<i64>,
) -> Value {
    let port = data["port"].as_i64().unwrap_or_default();
    data["at"] = json!(at);
    data["active"] = json!(current.is_some() && data["generation"].as_i64() == current);
    data["path"] = json!(path(thread, port));
    data
}

/// The generation whose agent can serve previews now, if any.
async fn current_generation(state: &AppState, thread: Uuid) -> AppResult<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT e.generation FROM team_delivery_environments e JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.state='active' WHERE e.thread_id=$1 AND e.phase IN ('starting','active','suspend_requested','quiesced')",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?)
}

/// The thread's previews, oldest first; only the current generation's are active.
pub(super) async fn list(state: &AppState, org: Uuid, thread: Uuid) -> AppResult<Vec<Value>> {
    let rows: Vec<(Value, chrono::DateTime<chrono::Utc>)> = sqlx::query_as(
        "SELECT data,created_at FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 ORDER BY id",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .fetch_all(&state.pool)
    .await?;
    let current = current_generation(state, thread).await?;
    Ok(rows
        .into_iter()
        .map(|(data, at)| item(thread, data, at, current))
        .collect())
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/threads/{id}/previews/{port}", get(redirect))
        .route("/api/v1/threads/{id}/previews/{port}/", get(root))
        .route("/api/v1/threads/{id}/previews/{port}/{*path}", get(nested))
}

/// A short HTML notice for the browser tab; nothing from the app or the request.
fn notice(status: StatusCode, text: &str) -> Response {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Preview</title><p style=\"font:16px system-ui;margin:3rem auto;max-width:32rem\">{text}</p>"
    );
    let mut response = (status, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    secure(headers);
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    response
}

fn secure(headers: &mut HeaderMap) {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SANDBOX_POLICY),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
}

fn stopped() -> Response {
    notice(
        StatusCode::NOT_FOUND,
        "This preview has stopped, or this thread has no preview on that port. Return to the thread in Studio.",
    )
}

async fn redirect(Path((id, port)): Path<(Uuid, i64)>) -> Response {
    let mut response = StatusCode::TEMPORARY_REDIRECT.into_response();
    if let Ok(location) = HeaderValue::from_str(&path(id, port)) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    response
}

async fn root(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, port)): Path<(Uuid, i64)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    relay(&state, &user, id, port, "", query, &headers).await
}

async fn nested(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, port, _)): Path<(Uuid, i64, String)>,
    uri: Uri,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    relay(
        &state,
        &user,
        id,
        port,
        raw_rest(uri.path()),
        query,
        &headers,
    )
    .await
}

/// The app part of a preview path as the browser sent it, still percent-encoded.
/// The decoded route parameter would turn `%20` into a refused space and `%3F`
/// into a query, so the app would not get the path it asked for.
fn raw_rest(path: &str) -> &str {
    // "", api, v1, threads, {id}, previews, {port}, rest
    path.splitn(8, '/').nth(7).unwrap_or_default()
}

/// The app path the agent fetches: a path and query, never an authority.
pub(crate) fn target(rest: &str, query: Option<&str>) -> Option<String> {
    let mut target = format!("/{rest}");
    if let Some(query) = query.filter(|query| !query.is_empty()) {
        target.push('?');
        target.push_str(query);
    }
    (!target.starts_with("//")
        && target.len() <= MAX_TARGET
        && !target.contains('\\')
        && target.bytes().all(|b| b.is_ascii_graphic()))
    .then_some(target)
}

/// Keeps an app redirect inside its preview; any other redirect target is dropped.
/// The result is resolved the way a browser resolves it, so `..` or `%2e%2e`
/// segments cannot climb out of the preview path into the rest of Studio.
pub(crate) fn location(thread: Uuid, port: i64, value: &str) -> Option<String> {
    if !value.starts_with('/') || value.starts_with("//") || value.contains('\\') {
        return None;
    }
    let preview = path(thread, port);
    let base = url::Url::parse("http://studio.invalid/").ok()?;
    let resolved = base
        .join(&format!("{}{value}", preview.trim_end_matches('/')))
        .ok()?;
    let inside = resolved.host_str() == Some("studio.invalid")
        && (resolved.path().starts_with(&preview)
            || resolved.path() == preview.trim_end_matches('/'));
    inside.then(|| resolved[url::Position::BeforePath..].to_string())
}

/// Who may open which preview. Errors read as "stopped" so a non-member learns nothing.
pub(super) async fn authorized(
    state: &AppState,
    user: &CurrentUser,
    thread: Uuid,
    port: i64,
) -> AppResult<conversations::Conversation> {
    if !valid_port(port) {
        return Err(AppError::NotFound);
    }
    let org = crate::workspace::resource_org(state, thread).await?;
    state
        .authz
        .check(user.user_id, org, thread, "read")
        .await
        .map_err(|_| AppError::NotFound)?;
    let (conversation, starter): (Uuid, Uuid) = sqlx::query_as(
        "SELECT conversation_id,actor_id FROM team_work WHERE thread_id=$1 AND org_id=$2",
    )
    .bind(thread)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let generation = current_generation(state, thread)
        .await?
        .ok_or(AppError::NotFound)?;
    let declared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action=$3 AND (data->>'generation')::bigint=$4 AND (data->>'port')::bigint=$5)",
    )
    .bind(org)
    .bind(thread)
    .bind(ACTION)
    .bind(generation)
    .bind(port)
    .fetch_one(&state.pool)
    .await?;
    if !declared {
        return Err(AppError::NotFound);
    }
    // The thread's transcript stays its starter's. The route to the thread's agent is
    // loaded with the starter's still-current authority; the relayed request is signed
    // for the member who opens the preview.
    let conversation = conversations::load(state, starter, conversation, "read").await?;
    if conversation.minion.is_none() {
        return Err(AppError::NotFound);
    }
    Ok(conversation)
}

async fn relay(
    state: &AppState,
    user: &CurrentUser,
    thread: Uuid,
    port: i64,
    rest: &str,
    query: Option<String>,
    headers: &HeaderMap,
) -> Response {
    let Some(target) = target(rest, query.as_deref()) else {
        return notice(
            StatusCode::BAD_REQUEST,
            "This preview address is not valid.",
        );
    };
    let conversation = match authorized(state, user, thread, port).await {
        Ok(conversation) => conversation,
        Err(AppError::NotFound | AppError::Forbidden) => return stopped(),
        Err(error) => {
            tracing::warn!(%thread, port, error = %error, "thread preview authorization failed");
            return notice(
                StatusCode::SERVICE_UNAVAILABLE,
                "This preview is not available now. Try again shortly.",
            );
        }
    };
    let port_segment = port.to_string();
    let request = Clients::configured(conversation.org).and_then(|clients| {
        clients.conversation_request(
            reqwest::Method::GET,
            &["system", "v1", "preview", &port_segment],
            &conversation,
            user.user_id,
            state.authz.external_grant_id(),
        )
    });
    let Ok(mut request) = request else {
        return notice(
            StatusCode::SERVICE_UNAVAILABLE,
            "This preview is not available now. Try again shortly.",
        );
    };
    request = request.header(TARGET_HEADER, &target);
    for name in REQUEST_HEADERS {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    let Ok(response) = request.send().await else {
        return notice(
            StatusCode::BAD_GATEWAY,
            "The thread's sandbox did not answer. Try again shortly.",
        );
    };
    match response.status().as_u16() {
        401 | 403 | 404 if response.headers().get(header::CONTENT_TYPE).is_none() => {
            return stopped();
        }
        502 => {
            return notice(
                StatusCode::BAD_GATEWAY,
                "The app in the thread's sandbox did not answer. Ask the thread to start it again.",
            );
        }
        _ => {}
    }
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut reply = Response::builder().status(status);
    if let Some(headers) = reply.headers_mut() {
        for name in RESPONSE_HEADERS {
            for value in response.headers().get_all(name) {
                headers.append(name, value.clone());
            }
        }
        if let Some(value) = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| location(thread, port, value))
            .and_then(|value| HeaderValue::from_str(&value).ok())
        {
            headers.insert(header::LOCATION, value);
        }
        secure(headers);
    }
    let body = Body::from_stream(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(std::io::Error::other)),
    );
    reply.body(body).unwrap_or_else(|_| {
        notice(
            StatusCode::BAD_GATEWAY,
            "The app's response could not be read.",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_preview_accepts_only_a_named_app_port() {
        let ok = json!({"operationId":"p-1","port":3000,"name":"web"});
        assert_eq!(arguments(&ok).unwrap(), (3000, "web", "p-1"));
        for bad in [
            json!({"operationId":"p","port":80,"name":"web"}),
            json!({"operationId":"p","port":65536,"name":"web"}),
            json!({"operationId":"p","port":18785,"name":"web"}),
            json!({"operationId":"p","port":"3000","name":"web"}),
            json!({"operationId":"p","port":3000,"name":"Web"}),
            json!({"operationId":"p","port":3000,"name":"a".repeat(33)}),
            json!({"port":3000,"name":"web"}),
        ] {
            assert!(arguments(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn relay_target_is_a_path_and_redirects_stay_inside() {
        assert_eq!(target("", None).as_deref(), Some("/"));
        assert_eq!(target("a/b", Some("x=1")).as_deref(), Some("/a/b?x=1"));
        assert_eq!(target("/evil.example/x", None), None);
        assert_eq!(target("a b", None), None);
        assert_eq!(target("a\\b", None), None);
        let thread = Uuid::nil();
        assert_eq!(
            location(thread, 3000, "/login?next=1").as_deref(),
            Some("/api/v1/threads/00000000-0000-0000-0000-000000000000/previews/3000/login?next=1")
        );
        assert_eq!(location(thread, 3000, "https://evil.example/"), None);
        assert_eq!(location(thread, 3000, "//evil.example/"), None);
        for climb in [
            "/../../../../../../settings",
            "/..",
            "/%2e%2e/%2e%2e/4000/",
            "/a/../../3001/",
        ] {
            assert_eq!(location(thread, 3000, climb), None, "{climb}");
        }
        assert_eq!(
            location(thread, 3000, "/a/../b").as_deref(),
            Some("/api/v1/threads/00000000-0000-0000-0000-000000000000/previews/3000/b")
        );
        let prefix = "/api/v1/threads/00000000-0000-0000-0000-000000000000/previews/3000/";
        assert_eq!(raw_rest(prefix), "");
        assert_eq!(raw_rest(&format!("{prefix}my%20file.png")), "my%20file.png");
        assert_eq!(raw_rest(&format!("{prefix}a%3Fb/%2F%2Fc")), "a%3Fb/%2F%2Fc");
        assert_eq!(
            target(raw_rest(&format!("{prefix}caf%C3%A9")), None).as_deref(),
            Some("/caf%C3%A9")
        );
    }

    #[test]
    fn previews_of_an_old_generation_are_not_active() {
        let at = chrono::Utc::now();
        let data = json!({"port":3000,"name":"web","generation":2});
        assert_eq!(item(Uuid::nil(), data.clone(), at, Some(2))["active"], true);
        assert_eq!(
            item(Uuid::nil(), data.clone(), at, Some(3))["active"],
            false
        );
        assert_eq!(item(Uuid::nil(), data, at, None)["active"], false);
    }

    #[test]
    fn app_content_runs_without_studio_authority() {
        let mut headers = HeaderMap::new();
        headers.insert(header::SET_COOKIE, HeaderValue::from_static("a=1"));
        secure(&mut headers);
        assert_eq!(headers[header::CONTENT_SECURITY_POLICY], SANDBOX_POLICY);
        assert!(!SANDBOX_POLICY.contains("allow-same-origin"));
        assert!(!RESPONSE_HEADERS.iter().any(|name| matches!(
            *name,
            "set-cookie" | "access-control-allow-origin" | "content-security-policy"
        )));
        assert!(
            !REQUEST_HEADERS
                .iter()
                .any(|name| matches!(*name, "cookie" | "authorization"))
        );
    }
}
