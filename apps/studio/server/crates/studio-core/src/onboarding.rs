//! End-to-end onboarding correlation (`hamster_osid` / `onboarding_session_id`),
//! request/trace IDs, and shared Cloud Logging constants for `studio::onboarding`.

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, header},
    middleware::Next,
    response::Response,
};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Mutex, OnceLock},
};
use tracing::Instrument;
use uuid::Uuid;

/// Shared cross-repo cookie carrying the onboarding session UUID across
/// `tryhamster.dev` (dashboard -> tenant Studio).
pub const COOKIE_NAME: &str = "hamster_osid";

/// Cross-service header accepted as an explicit override for `onboarding_session_id`.
pub const HEADER_NAME: &str = "x-onboarding-session-id";

/// Tracing target for all structured onboarding churn events.
pub const LOG_TARGET: &str = "studio::onboarding";

/// Cookie max-age: 30 days (matches `oss-dashboard`).
const COOKIE_MAX_AGE_SECONDS: u32 = 2_592_000;

/// Per-request correlation identifiers propagated across handlers, tracing spans,
/// and outbound calls to Zitadel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub onboarding_session_id: String,
    pub request_id: String,
    pub trace_id: String,
    pub traceparent: String,
    /// Studio made `traceparent` because the request sent none. The trace ID is real; the
    /// span it names as the parent does not exist.
    pub made_traceparent: bool,
}

tokio::task_local! {
    static CURRENT: Context;
}

/// Whether the active request's `traceparent` names a parent span that does not exist,
/// because [`middleware`] made the header itself.
pub fn made_traceparent() -> bool {
    CURRENT
        .try_with(|context| context.made_traceparent)
        .unwrap_or(false)
}

/// Returns the active request's correlation context, if running inside [`scope`]
/// or [`middleware`].
pub fn current() -> Option<Context> {
    CURRENT.try_with(Clone::clone).ok()
}

/// Returns the active request's `onboarding_session_id`, if any.
pub fn current_session_id() -> Option<String> {
    CURRENT
        .try_with(|ctx| ctx.onboarding_session_id.clone())
        .ok()
}

/// Returns the active request's trace, if any.
pub fn current_trace() -> Option<std::sync::Arc<str>> {
    CURRENT.try_with(|ctx| ctx.trace_id.as_str().into()).ok()
}

/// Runs `future` with `context` bound to the task-local correlation slot.
pub async fn scope<T>(context: Context, future: impl Future<Output = T>) -> T {
    CURRENT.scope(context, future).await
}

/// Records the resolved actor (`user_id`) and organization (`org_id`) on the
/// current tracing span so subsequent logs in the request carry them.
pub fn record_actor(user_id: Option<Uuid>, org_id: Option<Uuid>) {
    let span = tracing::Span::current();
    if let Some(user_id) = user_id {
        span.record("user_id", tracing::field::display(user_id));
    }
    if let Some(org_id) = org_id {
        span.record("org_id", tracing::field::display(org_id));
    }
}

/// Classifies an [`crate::error::AppError`] into `(outcome, error_code)` for
/// uniform `studio::onboarding` structured logs.
pub fn classify_error(error: &crate::error::AppError) -> (&'static str, &'static str) {
    use crate::error::AppError;
    match error {
        AppError::Unauthorized => ("rejected", "unauthorized"),
        AppError::LoginExpired => ("rejected", "expired_auth_request"),
        AppError::ReauthenticationRequired => ("rejected", "reauthentication_required"),
        AppError::Forbidden
        | AppError::ForbiddenBecause(_)
        | AppError::ThreadMessagePermission { .. } => ("rejected", "forbidden"),
        AppError::NotFound | AppError::NotFoundWithRecovery { .. } => ("rejected", "not_found"),
        AppError::Invalid(_) | AppError::InvalidCode { .. } => ("rejected", "invalid_input"),
        AppError::PasswordPolicy(_) => ("rejected", "password_policy"),
        AppError::AuthenticatorCode => ("rejected", "invalid_credentials"),
        AppError::SourceGitHubReach(_) | AppError::MustLinkGitHub => {
            ("rejected", "github_unlinked")
        }
        AppError::Conflict(_) | AppError::ConflictWithRecovery { .. } => ("rejected", "conflict"),
        AppError::ExistingAccount => ("rejected", "existing_account"),
        AppError::ResetCodeDead => ("rejected", "expired_reset_code"),
        AppError::InvitationLinkDead => ("rejected", "invitation_link_dead"),
        AppError::InvitationOtherAccount => ("rejected", "invitation_other_account"),
        AppError::ModelRefusal(_) => ("rejected", "model_refusal"),
        AppError::SpeakerUnsupported => ("rejected", "starter_only_until_chief_updates"),
        AppError::BinderWaiting(_) => ("rejected", "binder_waiting"),
        AppError::AgentSessionEnded | AppError::AnswerSessionEnded => ("rejected", "session_ended"),
        AppError::TooMany(_) => ("rejected", "rate_limited"),
        AppError::NotConfigured(_) => ("error", "not_configured"),
        AppError::KnowledgeReviewUnsupported => ("error", "workspace_agent_outdated"),
        AppError::AgentSessionStarting => ("error", "agent_session_starting"),
        AppError::AgentUnreachable => ("error", "agent_unreachable"),
        AppError::IdentityUnanswered => ("error", "identity_unavailable"),
        AppError::QuestionResponderUnavailable
        | AppError::Unavailable(_)
        | AppError::SlackRateLimited { .. }
        | AppError::WorkspaceStartFailed(_) => ("error", "unavailable"),
        AppError::Database(_) | AppError::Internal(_) => ("error", "internal_error"),
    }
}

/// Bounded in-memory association between OAuth grants/clients and the browser's
/// `onboarding_session_id` + `client_name`, so `POST /oauth/token` and
/// subsequent `POST /mcp` calls carry the exact browser `onboarding_session_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantLink {
    pub onboarding_session_id: String,
    pub client_name: String,
}

struct GrantSessionStore {
    by_grant: HashMap<Uuid, GrantLink>,
    order: VecDeque<Uuid>,
}

const MAX_GRANT_LINKS: usize = 4096;

fn grant_store() -> &'static Mutex<GrantSessionStore> {
    static STORE: OnceLock<Mutex<GrantSessionStore>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(GrantSessionStore {
            by_grant: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// Associates an OAuth grant with the browser's `onboarding_session_id` and
/// `client_name`, keyed strictly by `grant_id` so static OAuth clients never
/// bleed session IDs across users. Evicts oldest entries FIFO once full.
pub fn link_oauth_grant(grant_id: Uuid, client_name: &str, onboarding_session_id: &str) {
    let Ok(mut store) = grant_store().lock() else {
        return;
    };
    let link = GrantLink {
        onboarding_session_id: onboarding_session_id.to_owned(),
        client_name: client_name.to_owned(),
    };
    if store.by_grant.insert(grant_id, link).is_none() {
        store.order.push_back(grant_id);
        while store.by_grant.len() > MAX_GRANT_LINKS {
            if let Some(oldest) = store.order.pop_front() {
                store.by_grant.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// Looks up the `onboarding_session_id` and `client_name` linked to an OAuth
/// grant by its unique `grant_id`.
pub fn lookup_oauth_grant(grant_id: Uuid) -> Option<GrantLink> {
    let store = grant_store().lock().ok()?;
    store.by_grant.get(&grant_id).cloned()
}

/// Validates a UUID string and returns its canonical lowercase hyphenated form.
pub fn parse_valid_uuid(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    Uuid::parse_str(trimmed).ok().map(|u| u.to_string())
}

/// Extracts a valid `hamster_osid` UUID from `Cookie` headers.
pub fn extract_cookie(headers: &HeaderMap) -> Option<String> {
    for value in headers.get_all(header::COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((name, val)) = pair.trim().split_once('=') else {
                continue;
            };
            if name.trim() == COOKIE_NAME
                && let Some(valid) = parse_valid_uuid(val)
            {
                return Some(valid);
            }
        }
    }
    None
}

/// Extracts a valid UUID from the `x-onboarding-session-id` header.
pub fn extract_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(HEADER_NAME)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_valid_uuid)
}

/// Extracts a sanitized `x-request-id` header if present.
fn extract_request_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-request-id")?.to_str().ok()?.trim();
    if !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Parses a single valid W3C `traceparent` header (`00-<32hex>-<16hex>-<2hex>`).
/// Duplicate or malformed headers return `None`.
fn extract_traceparent(headers: &HeaderMap) -> Option<(String, String)> {
    let mut values = headers.get_all("traceparent").iter();
    let header = values.next().and_then(|v| v.to_str().ok())?;
    if values.next().is_some() {
        return None;
    }
    let fields: Vec<&str> = header.split('-').collect();
    if fields.len() == 4
        && fields[0] == "00"
        && fields[1].len() == 32
        && fields[2].len() == 16
        && fields[3].len() == 2
        && fields[3].bytes().all(|b| b.is_ascii_hexdigit())
        && fields[1..3]
            .iter()
            .all(|s| s.bytes().all(|b| b.is_ascii_hexdigit()) && s.bytes().any(|b| b != b'0'))
    {
        let trace_id = fields[1].to_ascii_lowercase();
        let span_id = fields[2].to_ascii_lowercase();
        let flags = fields[3].to_ascii_lowercase();
        Some((trace_id.clone(), format!("00-{trace_id}-{span_id}-{flags}")))
    } else {
        None
    }
}

fn is_https_request(headers: &HeaderMap, scheme: Option<&str>) -> bool {
    if headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .next()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
        })
    {
        return true;
    }
    if scheme.is_some_and(|s| s.eq_ignore_ascii_case("https")) {
        return true;
    }
    std::env::var("STUDIO_PUBLIC_ORIGIN")
        .ok()
        .is_some_and(|origin| origin.starts_with("https://"))
}

fn request_host(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())?
        .split(',')
        .next()?
        .trim();
    if raw.is_empty() {
        return None;
    }
    // Strip optional :port (handling bracketed IPv6 gracefully).
    let host = if raw.starts_with('[') {
        raw.split(']').next().unwrap_or(raw)
    } else {
        raw.split(':').next().unwrap_or(raw)
    };
    Some(host.to_ascii_lowercase())
}

/// Formats the `Set-Cookie` header value for `hamster_osid`, matching `oss-dashboard`.
pub fn build_set_cookie(session_id: &str, host: Option<&str>, is_https: bool) -> String {
    let mut cookie = format!(
        "{COOKIE_NAME}={session_id}; HttpOnly; Path=/; SameSite=Lax; Max-Age={COOKIE_MAX_AGE_SECONDS}"
    );
    if is_https {
        cookie.push_str("; Secure");
    }
    if let Some(host) = host {
        let normalized = host.trim().to_ascii_lowercase();
        let bare = normalized.split(':').next().unwrap_or(&normalized);
        if bare == "tryhamster.dev" || bare.ends_with(".tryhamster.dev") {
            cookie.push_str("; Domain=.tryhamster.dev");
        }
    }
    cookie
}

/// Paths that should not receive `Set-Cookie` headers (probes, internal calls,
/// anonymous media links, OTLP ingest).
fn skip_cookie_path(path: &str) -> bool {
    matches!(path, "/health" | "/healthz" | "/readyz" | "/version")
        || path.starts_with("/internal/")
        || path.starts_with("/m/")
        || path.starts_with("/otlp/")
}

/// Axum middleware that reads/sets `hamster_osid`, resolves `request_id` and
/// `trace_id`/`traceparent`, binds [`Context`] to the task-local and request
/// extensions, and instruments the request with a tracing span carrying those fields.
pub async fn middleware(mut request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().as_str().to_owned();
    let cookie_osid = extract_cookie(request.headers());
    let header_osid = extract_header(request.headers());
    let onboarding_session_id = header_osid
        .or_else(|| cookie_osid.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let should_set_cookie =
        !skip_cookie_path(&path) && cookie_osid.as_deref() != Some(onboarding_session_id.as_str());

    let request_id =
        extract_request_id(request.headers()).unwrap_or_else(|| Uuid::new_v4().to_string());
    let had_traceparent_header = request.headers().contains_key("traceparent");
    let (trace_id, traceparent) = extract_traceparent(request.headers()).unwrap_or_else(|| {
        let trace_id = Uuid::new_v4().simple().to_string();
        let span_id = Uuid::new_v4().simple().to_string();
        let traceparent = format!("00-{trace_id}-{}-01", &span_id[..16]);
        (trace_id, traceparent)
    });
    if !had_traceparent_header && let Ok(value) = HeaderValue::from_str(&traceparent) {
        request
            .headers_mut()
            .insert(HeaderName::from_static("traceparent"), value);
    }

    let is_https = is_https_request(request.headers(), request.uri().scheme_str());
    let host = request_host(request.headers());
    let ctx = Context {
        onboarding_session_id: onboarding_session_id.clone(),
        request_id: request_id.clone(),
        trace_id: trace_id.clone(),
        traceparent,
        made_traceparent: !had_traceparent_header,
    };
    request.extensions_mut().insert(ctx.clone());

    let span = tracing::info_span!(
        target: "studio::http",
        "http",
        method = %method,
        path = %path,
        onboarding_session_id = %ctx.onboarding_session_id,
        request_id = %ctx.request_id,
        trace_id = %ctx.trace_id,
        user_id = tracing::field::Empty,
        org_id = tracing::field::Empty,
    );
    let part = crate::db_pool::request_part(method.as_str(), &path);
    let work = crate::db_pool::part(part, next.run(request).instrument(span));
    let mut response = scope(ctx, work).await;

    if should_set_cookie {
        let cookie_value = build_set_cookie(&onboarding_session_id, host.as_deref(), is_https);
        if let Ok(header_value) = HeaderValue::from_str(&cookie_value) {
            response
                .headers_mut()
                .append(header::SET_COOKIE, header_value);
        }
    }
    if !response.headers().contains_key("x-request-id")
        && let Ok(header_value) = HeaderValue::from_str(&request_id)
    {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-request-id"), header_value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, routing::get};
    use tower::ServiceExt;

    #[test]
    fn cookie_formatting_matches_cross_repo_contract() {
        let id = "11111111-2222-4333-8444-555555555555";
        assert_eq!(
            build_set_cookie(id, Some("team-b.tryhamster.dev"), true),
            format!(
                "hamster_osid={id}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000; Secure; Domain=.tryhamster.dev"
            )
        );
        assert_eq!(
            build_set_cookie(id, Some("tryhamster.dev"), true),
            format!(
                "hamster_osid={id}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000; Secure; Domain=.tryhamster.dev"
            )
        );
        assert_eq!(
            build_set_cookie(id, Some("localhost:18760"), false),
            format!("hamster_osid={id}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000")
        );
        assert_eq!(
            build_set_cookie(id, Some("studio.custom-domain.com"), true),
            format!("hamster_osid={id}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000; Secure")
        );
    }

    #[tokio::test]
    async fn middleware_sets_and_propagates_onboarding_session_id() {
        let app = Router::new()
            .route(
                "/api/test",
                get(|| async {
                    let ctx = current().expect("context in task-local");
                    axum::Json(serde_json::json!({
                        "onboarding_session_id": ctx.onboarding_session_id,
                        "request_id": ctx.request_id,
                        "trace_id": ctx.trace_id,
                    }))
                }),
            )
            .layer(axum::middleware::from_fn(middleware));

        // 1. Fresh request with no cookie -> generates UUIDv4 and sets hamster_osid cookie
        let resp = app
            .clone()
            .oneshot(
                Request::get("/api/test")
                    .header("host", "demo.tryhamster.dev")
                    .header("x-forwarded-proto", "https")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let set_cookie = resp.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .to_owned();
        assert!(set_cookie.contains("hamster_osid="));
        assert!(set_cookie.contains("Domain=.tryhamster.dev"));
        assert!(set_cookie.contains("Secure"));
        let body: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 4096).await.unwrap())
                .unwrap();
        let generated = body["onboarding_session_id"].as_str().unwrap();
        assert!(Uuid::parse_str(generated).is_ok());
        assert!(set_cookie.starts_with(&format!("hamster_osid={generated};")));

        // 2. Request with valid hamster_osid cookie -> reuses it, does not re-set Set-Cookie
        let existing = Uuid::new_v4().to_string();
        let resp2 = app
            .clone()
            .oneshot(
                Request::get("/api/test")
                    .header(header::COOKIE, format!("foo=bar; hamster_osid={existing}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!resp2.headers().contains_key(header::SET_COOKIE));
        let body2: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(resp2.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(body2["onboarding_session_id"], existing);

        // 3. x-onboarding-session-id header takes precedence over cookie
        let from_header = Uuid::new_v4().to_string();
        let resp3 = app
            .oneshot(
                Request::get("/api/test")
                    .header(header::COOKIE, format!("hamster_osid={existing}"))
                    .header(HEADER_NAME, &from_header)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body3: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(resp3.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(body3["onboarding_session_id"], from_header);
    }

    #[tokio::test]
    async fn middleware_does_not_set_cookie_on_probes() {
        let app = Router::new()
            .route("/readyz", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(middleware));
        let resp = app
            .oneshot(Request::get("/readyz").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
    }

    #[test]
    fn oauth_grant_links_are_isolated_by_grant_id() {
        let grant_a = Uuid::new_v4();
        let grant_b = Uuid::new_v4();
        let grant_unknown = Uuid::new_v4();
        link_oauth_grant(grant_a, "Claude", "osid-user-a");
        link_oauth_grant(grant_b, "Claude", "osid-user-b");
        assert_eq!(
            lookup_oauth_grant(grant_a).map(|l| l.onboarding_session_id),
            Some("osid-user-a".into())
        );
        assert_eq!(
            lookup_oauth_grant(grant_b).map(|l| l.onboarding_session_id),
            Some("osid-user-b".into())
        );
        assert!(lookup_oauth_grant(grant_unknown).is_none());
    }
}
