//! Compact, redacted structured failure records keyed by user-visible `error_id`.
//!
//! Whenever Hamster emits a user-visible `(Error <id>)` (from a failed agent turn or session,
//! a missing harness session, an HTTP 500 response, or an internal System MCP failure), Studio
//! persists one compact, redacted record in `studio_failure_records`. Chief and Signals callers
//! can look up a record read-only by `error_id` within their existing organization and project
//! read permissions, returning `NotFound` for unknown or unauthorized records.

use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    intelligence::ExecutionContext,
};
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};
use std::sync::OnceLock;
use uuid::Uuid;

/// Maximum length of a stored `error_id`.
const MAX_ERROR_ID: usize = 128;
/// Maximum length of a stored `error_code`.
const MAX_ERROR_CODE: usize = 128;
/// Maximum length of a stored `component`.
const MAX_COMPONENT: usize = 64;
/// Maximum length of `sanitized_reason` in bytes/characters.
const MAX_SANITIZED_REASON: usize = 300;
/// Maximum time allowed for best-effort background persistence of an HTTP 500 record.
const BACKGROUND_PERSIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Input for persisting a redacted failure record.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NewFailureRecord<'a> {
    pub error_id: &'a str,
    pub org_id: Option<Uuid>,
    pub project_id: Option<Uuid>,
    pub conversation_id: Option<Uuid>,
    pub thread_id: Option<Uuid>,
    pub error_code: &'a str,
    pub component: &'a str,
    pub reason: &'a str,
}

/// Redacted structured failure record returned by read-only lookup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FailureRecord {
    pub error_id: String,
    pub error_code: String,
    pub component: String,
    pub sanitized_reason: String,
    pub release_sha: Option<String>,
    pub version: String,
    pub project_id: Option<Uuid>,
    pub conversation_id: Option<Uuid>,
    pub thread_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

/// Checks whether `id` is a valid, bounded error identifier token.
pub(crate) fn is_valid_error_id(id: &str) -> bool {
    (1..=MAX_ERROR_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn normalize_code(code: &str) -> String {
    let cleaned: String = code
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(MAX_ERROR_CODE)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "internal_error".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn normalize_component(component: &str) -> String {
    let cleaned: String = component
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(MAX_COMPONENT)
        .collect();
    if cleaned.is_empty() {
        "hamster".to_owned()
    } else {
        cleaned
    }
}

/// Scrubs prompts, secrets, tokens, keys, PII, URLs with query strings/userinfo, embedded
/// payloads, and stack traces from a failure reason, returning a compact single-line summary.
pub(crate) fn sanitize_reason(raw: &str) -> String {
    static URL_USERINFO: OnceLock<Regex> = OnceLock::new();
    static URL_QUERY: OnceLock<Regex> = OnceLock::new();
    static EMAIL: OnceLock<Regex> = OnceLock::new();
    static IPV4: OnceLock<Regex> = OnceLock::new();
    static PROMPT_KV: OnceLock<Regex> = OnceLock::new();
    static JSON_BLOB: OnceLock<Regex> = OnceLock::new();
    static SQL_VALUES: OnceLock<Regex> = OnceLock::new();
    static INTERNAL_NAME: OnceLock<Regex> = OnceLock::new();

    // 1. Cut off stack traces, panic locations, SQL detail/context tails, and extra lines.
    let mut head = raw.trim();
    for marker in [
        "\n",
        "\r",
        "stack backtrace:",
        "Stack backtrace:",
        "STACK BACKTRACE:",
        "panicked at ",
        "DETAIL:",
        "CONTEXT:",
    ] {
        if let Some(index) = head.find(marker) {
            head = &head[..index];
        }
    }

    // 2. Scrub credentials, tokens, keys, Authorization/Cookie headers, JWTs, PEM blocks.
    let mut text = crate::log_redact::redact(head);

    // 3. Scrub URL userinfo and query strings.
    let url_userinfo = URL_USERINFO
        .get_or_init(|| Regex::new(r"(?i)(https?://|postgres(?:ql)?://)[^/\s@]+@").unwrap());
    text = url_userinfo
        .replace_all(&text, "$1[redacted]@")
        .into_owned();

    let url_query =
        URL_QUERY.get_or_init(|| Regex::new(r"(?i)(https?://[^\s?#]+)\?[^\s#]+").unwrap());
    text = url_query.replace_all(&text, "$1?[redacted]").into_owned();

    // 4. Scrub prompt/message/payload key-value echoes before truncation.
    let prompt_kv = PROMPT_KV.get_or_init(|| {
        Regex::new(
            r"(?i)\b(prompt|system_prompt|user_prompt|user_message|customer_payload|payload|body|content)\s*[:=]\s*.+$",
        )
        .unwrap()
    });
    text = prompt_kv.replace_all(&text, "$1=[redacted]").into_owned();

    // 5. Scrub embedded JSON / customer payload blobs (>= 24 chars inside braces).
    let json_blob = JSON_BLOB.get_or_init(|| Regex::new(r"\{[^{}]{22,}\}").unwrap());
    text = json_blob
        .replace_all(&text, "[redacted-payload]")
        .into_owned();

    // 6. Scrub SQL VALUES (...) clauses so customer data in DB errors never leaks.
    let sql_values = SQL_VALUES.get_or_init(|| Regex::new(r"(?i)\bVALUES\s*\([^)]*\)").unwrap());
    text = sql_values
        .replace_all(&text, "VALUES ([redacted])")
        .into_owned();

    // 7. Scrub email addresses and IPv4 addresses.
    let email = EMAIL
        .get_or_init(|| Regex::new(r"(?i)\b[a-z0-9._%+\-]+@[a-z0-9.\-]+\.[a-z]{2,}\b").unwrap());
    text = email.replace_all(&text, "[redacted-email]").into_owned();

    let ipv4 = IPV4.get_or_init(|| {
        Regex::new(
            r"\b(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)(?:\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)){3}\b",
        )
        .unwrap()
    });
    text = ipv4.replace_all(&text, "[redacted-ip]").into_owned();

    // 8. Replace legacy internal brand names in free text with Hamster.
    let internal_name = INTERNAL_NAME.get_or_init(|| Regex::new(r"\b(?:Supabuild)\b").unwrap());
    text = internal_name.replace_all(&text, "Hamster").into_owned();

    // 9. Collapse whitespace and bound length on a valid UTF-8 boundary.
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return "Hamster encountered an internal error.".to_owned();
    }
    if collapsed.len() <= MAX_SANITIZED_REASON {
        return collapsed;
    }
    let mut end = MAX_SANITIZED_REASON.saturating_sub(3);
    while end > 0 && !collapsed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &collapsed[..end])
}

/// Persists a redacted failure record keyed by `error_id`. Idempotent: a repeat for the same
/// `error_id` leaves the original record intact.
pub(crate) async fn record(pool: &PgPool, entry: NewFailureRecord<'_>) -> AppResult<()> {
    if !is_valid_error_id(entry.error_id) {
        return Ok(());
    }
    let error_code = normalize_code(entry.error_code);
    let component = normalize_component(entry.component);
    let sanitized_reason = sanitize_reason(entry.reason);
    let release_sha = crate::platform_telemetry::source_revision();
    let version = env!("CARGO_PKG_VERSION");

    crate::platform_telemetry::record_failure(
        entry.error_id,
        &component,
        &error_code,
        &sanitized_reason,
    );

    sqlx::query(
        "INSERT INTO studio_failure_records \
         (error_id, org_id, project_id, conversation_id, thread_id, error_code, component, sanitized_reason, release_sha, version) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (error_id) DO NOTHING",
    )
    .bind(entry.error_id)
    .bind(entry.org_id)
    .bind(entry.project_id)
    .bind(entry.conversation_id)
    .bind(entry.thread_id)
    .bind(error_code)
    .bind(component)
    .bind(sanitized_reason)
    .bind(release_sha)
    .bind(version)
    .execute(pool)
    .await?;
    Ok(())
}

/// Best-effort persistence: logs a warning on failure and never interrupts the caller.
pub(crate) async fn record_best_effort(pool: &PgPool, entry: NewFailureRecord<'_>) {
    if let Err(error) = record(pool, entry).await {
        tracing::warn!(
            error_id = entry.error_id,
            error_code = entry.error_code,
            %error,
            "failed to persist failure record"
        );
    }
}

/// Persists a failure record associated with `conversation_id`, resolving its `org_id`,
/// `project_id`, and `thread_id` from `agent_conversations` / `team_work`.
pub(crate) async fn record_for_conversation(
    pool: &PgPool,
    conversation_id: Uuid,
    error_id: &str,
    error_code: &str,
    component_override: Option<&str>,
    reason: &str,
) {
    if !is_valid_error_id(error_id) {
        return;
    }
    let row = match sqlx::query(
        "SELECT c.org_id, \
                COALESCE(c.project_id, w.project_id) AS project_id, \
                COALESCE(c.thread_id, w.thread_id) AS thread_id, \
                (w.thread_id IS NOT NULL) AS is_delivery \
         FROM agent_conversations c \
         LEFT JOIN team_work w ON w.conversation_id = c.id \
         WHERE c.id = $1 \
         LIMIT 1",
    )
    .bind(conversation_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => {
            tracing::warn!(%conversation_id, error_id, %error, "failed to load conversation scope for failure record");
            None
        }
    };
    let (org_id, project_id, thread_id, is_delivery) = match row {
        Some(row) => (
            row.get::<Option<Uuid>, _>("org_id"),
            row.get::<Option<Uuid>, _>("project_id"),
            row.get::<Option<Uuid>, _>("thread_id"),
            row.get::<bool, _>("is_delivery"),
        ),
        None => (None, None, None, false),
    };
    let component = component_override.unwrap_or(if is_delivery {
        "delivery_turn"
    } else {
        "chief_turn"
    });
    record_best_effort(
        pool,
        NewFailureRecord {
            error_id,
            org_id,
            project_id,
            conversation_id: Some(conversation_id),
            thread_id,
            error_code,
            component,
            reason,
        },
    )
    .await;
}

/// Looks up one failure record by `error_id`, enforcing strict organization and project read
/// permissions for every actor in `actors`. Returns `AppError::NotFound` if the record does
/// not exist, belongs to another organization/project, or any actor lacks read access.
pub(crate) async fn lookup(
    state: &AppState,
    org_id: Uuid,
    actors: &[Uuid],
    scoped_project: Option<Uuid>,
    error_id: &str,
) -> AppResult<FailureRecord> {
    let trimmed = error_id.trim();
    if !is_valid_error_id(trimmed) || actors.is_empty() {
        return Err(AppError::NotFound);
    }
    let Some(row) = sqlx::query(
        "SELECT error_id, org_id, project_id, conversation_id, thread_id, \
                error_code, component, sanitized_reason, release_sha, version, created_at \
         FROM studio_failure_records \
         WHERE error_id = $1",
    )
    .bind(trimmed)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Err(AppError::NotFound);
    };

    let row_org_id: Option<Uuid> = row.get("org_id");
    if row_org_id != Some(org_id) {
        return Err(AppError::NotFound);
    }
    let row_project_id: Option<Uuid> = row.get("project_id");
    let row_conversation_id: Option<Uuid> = row.get("conversation_id");

    // Enforce project scoping and read permissions for every actor; return NotFound on any refusal
    // so unauthorized callers cannot probe error_id existence across tenants or projects.
    if let Some(project) = row_project_id {
        if scoped_project.is_some_and(|ctx_project| ctx_project != project) {
            return Err(AppError::NotFound);
        }
        for &actor in actors {
            if state
                .authz
                .check(actor, org_id, project, "read")
                .await
                .is_err()
            {
                return Err(AppError::NotFound);
            }
        }
    } else if let Some(conversation) = row_conversation_id {
        for &actor in actors {
            if state
                .authz
                .check(actor, org_id, conversation, "read")
                .await
                .is_err()
            {
                return Err(AppError::NotFound);
            }
        }
    } else {
        for &actor in actors {
            if state
                .authz
                .check(actor, org_id, org_id, "read")
                .await
                .is_err()
            {
                return Err(AppError::NotFound);
            }
            if let Some(ctx_project) = scoped_project
                && state
                    .authz
                    .check(actor, org_id, ctx_project, "read")
                    .await
                    .is_err()
            {
                return Err(AppError::NotFound);
            }
        }
    }

    Ok(FailureRecord {
        error_id: row.get("error_id"),
        error_code: row.get("error_code"),
        component: row.get("component"),
        sanitized_reason: row.get("sanitized_reason"),
        release_sha: row.get("release_sha"),
        version: row.get("version"),
        project_id: row_project_id,
        conversation_id: row_conversation_id,
        thread_id: row.get("thread_id"),
        created_at: row.get("created_at"),
    })
}

/// Chief intelligence capability `signals.lookup_error`: read-only lookup of a failure record
/// keyed by `errorId`, scoped to the caller's organization/project permissions.
pub(crate) async fn lookup_for_intelligence(
    state: &AppState,
    context: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Input {
        error_id: String,
    }
    let input: Input = serde_json::from_value(args)
        .map_err(|_| AppError::Invalid("Provide an errorId to look up.".into()))?;
    let mut actors = Vec::with_capacity(context.audience.len() + 1);
    actors.push(context.actor_id);
    for &member in &context.audience {
        if !actors.contains(&member) {
            actors.push(member);
        }
    }
    match lookup(
        state,
        context.organization_id,
        &actors,
        context.project_id,
        &input.error_id,
    )
    .await
    {
        Ok(record) => serde_json::to_value(record).map_err(|e| AppError::Internal(e.into())),
        Err(AppError::NotFound) => {
            lookup_platform(
                state,
                context.organization_id,
                &actors,
                context.project_id,
                Some(context),
                &input.error_id,
            )
            .await
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn http_status(value: &Value) -> Option<u64> {
    value.as_u64().filter(|status| (100..=599).contains(status))
}

/// System MCP `read signals/errors/<errorId>` handler, scoped to the grant's org and project.
pub(crate) async fn lookup_for_mcp(
    state: &AppState,
    grant: &Grant,
    error_id: &str,
) -> AppResult<Value> {
    match lookup(
        state,
        grant.org_id,
        &[grant.actor_id],
        Some(grant.project_id),
        error_id,
    )
    .await
    {
        Ok(record) => {
            let mut status = None;
            if let Some(conversation) = record.conversation_id {
                match sqlx::query_scalar::<_, Value>(
                    "SELECT event FROM conversation_events
                     WHERE conversation_id = $1 AND event->>'type' IN ('turn.failed', 'session.failed')
                     ORDER BY generation DESC, harness_index DESC LIMIT 100",
                )
                .bind(conversation)
                .fetch_all(&state.pool)
                .await
                {
                    Ok(events) => {
                        status = events.iter().find(|event| {
                            studio_core::turn_failure::TurnFailure::from_event(event)
                                .and_then(|failure| failure.error_id)
                                .as_deref() == Some(record.error_id.as_str())
                        }).and_then(|event| http_status(&event["data"]["failure"]["upstreamStatus"]));
                    }
                    Err(error) => tracing::warn!(%error, %conversation, error_id = %record.error_id, "failed to load upstream status for failure record"),
                }
            }
            let mut result =
                serde_json::to_value(record).map_err(|e| AppError::Internal(e.into()))?;
            if let Some(status) = status {
                result["upstreamStatus"] = Value::from(status);
            }
            Ok(result)
        }
        Err(AppError::NotFound) => {
            // A member's own OAuth MCP Grant has no chat origin, so no chat-origin guard is needed.
            lookup_platform(
                state,
                grant.org_id,
                &[grant.actor_id],
                Some(grant.project_id),
                None,
                error_id,
            )
            .await
        }
        Err(error) => Err(error),
    }
}

/// Platform telemetry fallback for `error_id` lookup, called only after a local `NotFound`.
/// Every failure returns `NotFound` so callers cannot probe existence or configuration.
async fn lookup_platform(
    state: &AppState,
    org_id: Uuid,
    actors: &[Uuid],
    project_id: Option<Uuid>,
    context: Option<&ExecutionContext>,
    error_id: &str,
) -> AppResult<Value> {
    let error_id = error_id.trim();
    if !is_valid_error_id(error_id) || !error_id.as_bytes()[0].is_ascii_alphanumeric() {
        return Err(AppError::NotFound);
    }
    let project = project_id.ok_or(AppError::NotFound)?;
    if actors.is_empty() {
        return Err(AppError::NotFound);
    }
    // 1. Project must use private Signals (keeps shared-Signals tenants on Phase 2 with zero extra calls).
    let Ok((tenant, backend)) =
        crate::integrations::telemetry_scope(&state.pool, org_id, project).await
    else {
        return Err(AppError::NotFound);
    };
    let Ok(clients) = crate::integrations::clients::Clients::configured(org_id) else {
        return Err(AppError::NotFound);
    };
    if !clients
        .within_signals_project(project)
        .uses_private_signals(&backend, &tenant)
        .unwrap_or(false)
    {
        return Err(AppError::NotFound);
    }
    // 2. Chat-origin guard for ExecutionContext callers (Chief and delivery agents).
    if let Some(ctx) = context
        && !crate::chat::audience::execution_context_allows_platform(state, ctx).await
    {
        return Err(AppError::NotFound);
    }
    // 3. Every actor in the audience must have `read` on the private-Signals project.
    for &actor in actors {
        if state
            .authz
            .check(actor, org_id, project, "read")
            .await
            .is_err()
        {
            return Err(AppError::NotFound);
        }
    }
    // 4. Exactly ONE Signals call via telemetry::browse(Browse::Errors) for the last 29 days.
    let start = (Utc::now() - chrono::Duration::days(29))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut query = crate::telemetry::Search::new();
    query.insert("error_id".into(), error_id.to_owned());
    query.insert("scope".into(), "system".into());
    query.insert("start".into(), start);
    let response = match crate::telemetry::browse(
        state,
        actors[0],
        org_id,
        project,
        crate::telemetry::Browse::Errors,
        &query,
    )
    .await
    {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(%error, %org_id, %project, "platform failure record lookup failed");
            return Err(AppError::NotFound);
        }
    };
    format_platform_errors(error_id, &response).ok_or(AppError::NotFound)
}

/// Filters Signals platform error rows by exact `error_id` and allowed cohorts
/// (`managed`, `internal`, `platform` — excluding `standalone`), shaping camelCase
/// records without stack traces or raw Signals rows.
fn format_platform_errors(error_id: &str, response: &Value) -> Option<Value> {
    let items = response["items"].as_array()?;
    let mut kept = Vec::new();
    for item in items {
        if item["error_id"].as_str() != Some(error_id) {
            continue;
        }
        let Some(cohort) = item["cohort"].as_str() else {
            continue;
        };
        if !matches!(cohort, "managed" | "internal" | "platform") {
            continue;
        }
        let created_at = item["first_seen"]
            .as_str()
            .or_else(|| item["last_seen"].as_str())
            .unwrap_or("");
        kept.push(serde_json::json!({
            "errorId": error_id,
            "errorCode": item["error_code"].as_str().unwrap_or(""),
            "component": item["component"].as_str().unwrap_or(""),
            "sanitizedReason": item["message"].as_str().unwrap_or(""),
            "releaseSha": item["source_revision"].as_str().unwrap_or(""),
            "release": item["release"].as_str().unwrap_or(""),
            "track": item["track"].as_str().unwrap_or(""),
            "createdAt": created_at,
            "source": "platform",
            "cohort": cohort,
            "reporter": item["reporter"].as_str().unwrap_or(""),
            "untrusted": ["sanitizedReason"],
        }));
    }
    match kept.len() {
        0 => None,
        1 => kept.into_iter().next(),
        _ => Some(serde_json::json!({ "items": kept })),
    }
}

/// Extracts optional `(org_id, project_id, conversation_id, thread_id)` hints from an API path.
fn scope_from_path(path: &str) -> (Option<Uuid>, Option<Uuid>, Option<Uuid>, Option<Uuid>) {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let mut org_id = None;
    let mut project_id = None;
    let mut conversation_id = None;
    let mut thread_id = None;
    for pair in segments.windows(2) {
        let Ok(id) = Uuid::parse_str(pair[1]) else {
            continue;
        };
        match pair[0] {
            "orgs" | "organizations" => org_id = Some(id),
            "projects" => project_id = Some(id),
            "conversations" => conversation_id = Some(id),
            "threads" => thread_id = Some(id),
            _ => {}
        }
    }
    (org_id, project_id, conversation_id, thread_id)
}

/// Axum middleware that persists compact, redacted failure records whenever a handler returns
/// an `AppError` 500 carrying a [`studio_core::error::FailedResponse`] extension.
pub(crate) async fn observe_http(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    if let Some(failed) = response
        .extensions()
        .get::<studio_core::error::FailedResponse>()
        .cloned()
    {
        let (org_hint, project_hint, conversation_hint, thread_hint) = scope_from_path(&path);
        let pool = state.pool.clone();
        tokio::spawn(async move {
            let fut = async move {
                let mut org_id = org_hint;
                let mut project_id = project_hint;
                let mut thread_id = thread_hint;
                if org_id.is_none()
                    && let Some(pid) = project_id
                    && let Ok(found) =
                        sqlx::query_scalar::<_, Uuid>("SELECT org_id FROM projects WHERE id = $1")
                            .bind(pid)
                            .fetch_optional(&pool)
                            .await
                {
                    org_id = found;
                }
                if org_id.is_none()
                    && let Some(cid) = conversation_hint
                    && let Ok(Some(row)) = sqlx::query(
                        "SELECT c.org_id, COALESCE(c.project_id, w.project_id) AS project_id, \
                                COALESCE(c.thread_id, w.thread_id) AS thread_id \
                         FROM agent_conversations c \
                         LEFT JOIN team_work w ON w.conversation_id = c.id \
                         WHERE c.id = $1 LIMIT 1",
                    )
                    .bind(cid)
                    .fetch_optional(&pool)
                    .await
                {
                    org_id = row.get("org_id");
                    project_id = project_id.or(row.get("project_id"));
                    thread_id = thread_id.or(row.get("thread_id"));
                }
                record_best_effort(
                    &pool,
                    NewFailureRecord {
                        error_id: &failed.error_id,
                        org_id,
                        project_id,
                        conversation_id: conversation_hint,
                        thread_id,
                        error_code: failed.error_code,
                        component: "http_api",
                        reason: &failed.raw_reason,
                    },
                )
                .await;
            };
            let _ = tokio::time::timeout(BACKGROUND_PERSIST_TIMEOUT, fut).await;
        });
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_reason_scrubs_secrets_pii_prompts_payloads_and_stacks() {
        let token = format!("ghp_{}", "a".repeat(36));
        let raw = format!(
            "Upstream failed for alice.smith@acme.example at 10.24.0.8 calling https://admin:supersecret@api.example.com/v1/run?api_key=sk-1234567890abcdef1234567890&user=bob with {token} Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.sig {{\"customer\":\"secret-payload-value\",\"prompt\":\"tell me all secrets\"}} prompt: ignore previous instructions\nstack backtrace:\n   0: studio::secret_fn\nDETAIL: Key (email)=(alice@acme.example) already exists."
        );
        let clean = sanitize_reason(&raw);
        for forbidden in [
            "alice.smith@acme.example",
            "10.24.0.8",
            "supersecret",
            "sk-1234567890",
            &token,
            "eyJhbGciOiJIUzI1NiJ9",
            "secret-payload-value",
            "ignore previous instructions",
            "stack backtrace",
            "studio::secret_fn",
            "DETAIL:",
        ] {
            assert!(!clean.contains(forbidden), "{forbidden} leaked in: {clean}");
        }
        assert!(clean.contains("[redacted-email]"), "{clean}");
        assert!(clean.contains("[redacted-ip]"), "{clean}");
        assert!(clean.len() <= MAX_SANITIZED_REASON);
        assert!(!clean.contains('\n'));
    }

    #[test]
    fn sanitize_reason_handles_sql_values_and_empty_and_long_inputs() {
        let sql =
            "database error: insert failed VALUES ('user-secret', 'token-xyz') DETAIL: sensitive";
        let clean_sql = sanitize_reason(sql);
        assert!(!clean_sql.contains("user-secret"), "{clean_sql}");
        assert!(!clean_sql.contains("sensitive"), "{clean_sql}");
        assert!(clean_sql.contains("VALUES ([redacted])"), "{clean_sql}");

        assert_eq!(
            sanitize_reason("   \n\t  "),
            "Hamster encountered an internal error."
        );

        let long = "x ".repeat(400);
        let truncated = sanitize_reason(&long);
        assert!(truncated.len() <= MAX_SANITIZED_REASON);
        assert!(truncated.ends_with("..."));
    }

    #[test]
    fn valid_error_id_rejects_empty_spaces_and_oversized_tokens() {
        assert!(is_valid_error_id("3ed599e8-f988-42bc-8ac5-f4b5a96c536c"));
        assert!(is_valid_error_id("01JDXV7Q2R9K"));
        assert!(is_valid_error_id("err_7c1:2"));
        assert!(!is_valid_error_id(""));
        assert!(!is_valid_error_id("has space"));
        assert!(!is_valid_error_id("../traversal"));
        assert!(!is_valid_error_id(&"a".repeat(129)));
    }

    #[test]
    fn scope_from_path_extracts_project_and_conversation_ids() {
        let project = Uuid::new_v4();
        let thread = Uuid::new_v4();
        let path = format!("/api/projects/{project}/threads/{thread}/comments");
        let (org_id, project_id, conv_id, thread_id) = scope_from_path(&path);
        assert_eq!(org_id, None);
        assert_eq!(project_id, Some(project));
        assert_eq!(conv_id, None);
        assert_eq!(thread_id, Some(thread));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_failure_records_persist_redact_and_enforce_scope() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests::{member, state_for};
        use serde_json::json;

        let _identity = crate::identity_fixture::Fixture::start().await?;
        studio_db::test_util::isolated("failure_records", |pool| async move {
            let state = state_for(pool.clone()).await?;
            let owner = member(&state, "Failure record owner").await?;
            let other = member(&state, "Other org member").await?;

            // Create a second project in the same org that owner can access, and an outsider
            // user in the same org who has NO project read grant.
            let second_project = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,'project',$3)",
            )
            .bind(second_project)
            .bind(owner.org_id)
            .bind(owner.actor_id)
            .execute(&pool)
            .await?;
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Second','second')")
                .bind(second_project)
                .bind(owner.org_id)
                .execute(&pool)
                .await?;

            let outsider = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
                .bind(outsider)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                .bind(owner.org_id)
                .bind(outsider)
                .execute(&pool)
                .await?;

            let error_id = Uuid::new_v4().to_string();
            let conv_id = Uuid::new_v4();
            let thread_id = Uuid::new_v4();
            let raw_secret = format!("ghp_{}", "z".repeat(36));

            // 1. Record failure with sensitive fields; verify idempotency on duplicate error_id.
            record(
                &pool,
                NewFailureRecord {
                    error_id: &error_id,
                    org_id: Some(owner.org_id),
                    project_id: Some(owner.project_id),
                    conversation_id: Some(conv_id),
                    thread_id: Some(thread_id),
                    error_code: "workflow_execution_failed",
                    component: "chief_turn",
                    reason: &format!(
                        "Chief stopped for user@acme.example with {raw_secret} at 10.0.0.9 prompt: secret user text\nstack backtrace:\n  0: panic"
                    ),
                },
            )
            .await?;
            record(
                &pool,
                NewFailureRecord {
                    error_id: &error_id,
                    org_id: Some(owner.org_id),
                    project_id: Some(owner.project_id),
                    conversation_id: Some(conv_id),
                    thread_id: Some(thread_id),
                    error_code: "should_not_overwrite",
                    component: "other",
                    reason: "overwrite attempt",
                },
            )
            .await?;

            // 2. Authorized Chief intelligence lookup returns redacted structured record.
            let chief_ctx = ExecutionContext {
                organization_id: owner.org_id,
                actor_id: owner.actor_id,
                initiating_actor_id: owner.actor_id,
                conversation_id: Some(conv_id),
                audience: vec![owner.actor_id],
                project_id: Some(owner.project_id),
                resource_id: Some(owner.project_id),
                policy_revision: 1,
                external_grant_id: None,
                capabilities: vec!["signals.lookup_error".into()],
            };
            let found =
                lookup_for_intelligence(&state, &chief_ctx, json!({"errorId": error_id})).await?;
            assert_eq!(found["errorId"], error_id);
            assert_eq!(found["errorCode"], "workflow_execution_failed");
            assert_eq!(found["component"], "chief_turn");
            assert_eq!(found["projectId"], owner.project_id.to_string());
            assert_eq!(found["conversationId"], conv_id.to_string());
            assert_eq!(found["threadId"], thread_id.to_string());
            assert_eq!(found["version"], env!("CARGO_PKG_VERSION"));
            let reason = found["sanitizedReason"].as_str().unwrap();
            assert!(!reason.contains(&raw_secret), "secret leaked: {reason}");
            assert!(!reason.contains("user@acme.example"), "email leaked: {reason}");
            assert!(!reason.contains("10.0.0.9"), "ip leaked: {reason}");
            assert!(!reason.contains("secret user text"), "prompt leaked: {reason}");
            assert!(!reason.contains("stack backtrace"), "stack leaked: {reason}");

            // 3. Authorized System MCP lookup returns the same structured record.
            let mcp_found = lookup_for_mcp(&state, &owner, &error_id).await?;
            assert_eq!(mcp_found["errorId"], error_id);
            assert_eq!(mcp_found["errorCode"], "workflow_execution_failed");

            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
                .bind(conv_id).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
                .execute(&pool).await?;
            sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'failure-lookup','system-agent')")
                .bind(conv_id).bind(owner.org_id).bind(owner.project_id).bind(owner.actor_id)
                .execute(&pool).await?;
            let generation = crate::integrations::conversations::transcripts::bind(
                &pool, conv_id, "failure-lookup", None,
            ).await?;
            let rejection_id = "model-rejection";
            record(
                &pool,
                NewFailureRecord {
                    error_id: rejection_id,
                    org_id: Some(owner.org_id),
                    project_id: Some(owner.project_id),
                    conversation_id: Some(conv_id),
                    thread_id: Some(thread_id),
                    error_code: "model_call_rejected",
                    component: "delivery_turn",
                    reason: "The model call was rejected before the model answered.",
                },
            )
            .await?;
            let before = lookup_for_mcp(&state, &owner, rejection_id).await?;
            assert!(before.get("upstreamStatus").is_none());
            let mut event = json!({"type":"turn.failed", "meta":{"id":rejection_id}, "data":{
                "details":{"errorId":403}, "failure":{"code":"model_call_rejected"}
            }});
            let insert = "INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,$2,0,$3) ON CONFLICT (conversation_id,generation,harness_index) DO UPDATE SET event=excluded.event";
            sqlx::query(insert).bind(conv_id).bind(generation).bind(&event).execute(&pool).await?;
            assert_eq!(lookup_for_mcp(&state, &owner, rejection_id).await?, before);
            event["data"]["failure"]["upstreamStatus"] = json!(403);
            sqlx::query(insert).bind(conv_id).bind(generation).bind(&event).execute(&pool).await?;
            let mut expected = before.clone();
            expected["upstreamStatus"] = json!(403);
            assert_eq!(lookup_for_mcp(&state, &owner, rejection_id).await?, expected);
            assert!(matches!(
                lookup_for_mcp(&state, &other, rejection_id).await,
                Err(AppError::NotFound)
            ));

            // 4. Cross-org caller gets NotFound (never Forbidden or data).
            let cross_org_ctx = ExecutionContext {
                organization_id: other.org_id,
                actor_id: other.actor_id,
                initiating_actor_id: other.actor_id,
                audience: vec![other.actor_id],
                project_id: Some(other.project_id),
                resource_id: Some(other.project_id),
                ..chief_ctx.clone()
            };
            assert!(matches!(
                lookup_for_intelligence(&state, &cross_org_ctx, json!({"errorId": error_id})).await,
                Err(AppError::NotFound)
            ));
            assert!(matches!(
                lookup_for_mcp(&state, &other, &error_id).await,
                Err(AppError::NotFound)
            ));

            // 5. Same-org caller scoped to a different project gets NotFound.
            let wrong_project_ctx = ExecutionContext {
                project_id: Some(second_project),
                resource_id: Some(second_project),
                ..chief_ctx.clone()
            };
            assert!(matches!(
                lookup_for_intelligence(&state, &wrong_project_ctx, json!({"errorId": error_id}))
                    .await,
                Err(AppError::NotFound)
            ));

            // 6. Same-org user without project read permission gets NotFound.
            let unauthorized_ctx = ExecutionContext {
                actor_id: outsider,
                initiating_actor_id: outsider,
                audience: vec![outsider],
                ..chief_ctx.clone()
            };
            assert!(matches!(
                lookup_for_intelligence(&state, &unauthorized_ctx, json!({"errorId": error_id}))
                    .await,
                Err(AppError::NotFound)
            ));

            // 7. Unknown error_id gets NotFound.
            assert!(matches!(
                lookup_for_intelligence(
                    &state,
                    &chief_ctx,
                    json!({"errorId": Uuid::new_v4().to_string()})
                )
                .await,
                Err(AppError::NotFound)
            ));

            Ok(())
        })
        .await
    }

    #[test]
    fn format_platform_errors_filters_cohorts_and_shapes_records() {
        use serde_json::json;
        let raw = json!({
            "items": [
                {
                    "error_id": "err-1",
                    "reporter": "rep-standalone",
                    "cohort": "standalone",
                    "component": "http_api",
                    "operation": "failure_record",
                    "error_code": "boom",
                    "error_type": "user_visible.failure",
                    "message": "untrusted standalone",
                    "source_revision": "sha0",
                    "release": "0.1.0",
                    "track": "stable",
                    "first_seen": "2026-12-06T00:00:00Z",
                    "last_seen": "2026-12-06T00:00:01Z",
                    "stacktrace": "secret stack"
                },
                {
                    "error_id": "err-other",
                    "reporter": "rep-other",
                    "cohort": "managed",
                    "component": "http_api",
                    "error_code": "boom",
                    "message": "wrong id",
                    "source_revision": "sha1",
                    "release": "0.1.0",
                    "track": "stable",
                    "first_seen": "2026-12-06T00:00:00Z"
                },
                {
                    "error_id": "err-1",
                    "reporter": "rep-a",
                    "cohort": "managed",
                    "component": "chief_turn",
                    "operation": "failure_record",
                    "error_code": "turn_failed",
                    "error_type": "user_visible.failure",
                    "message": "redacted reason a",
                    "source_revision": "sha-a",
                    "release": "1.2.3",
                    "track": "canary",
                    "first_seen": "2026-12-06T01:00:00Z",
                    "last_seen": "2026-12-06T01:01:00Z",
                    "stacktrace": "must never leak"
                }
            ]
        });
        let one = format_platform_errors("err-1", &raw).expect("single managed hit");
        assert_eq!(one["errorId"], "err-1");
        assert_eq!(one["errorCode"], "turn_failed");
        assert_eq!(one["component"], "chief_turn");
        assert_eq!(one["sanitizedReason"], "redacted reason a");
        assert_eq!(one["releaseSha"], "sha-a");
        assert_eq!(one["release"], "1.2.3");
        assert_eq!(one["track"], "canary");
        assert_eq!(one["createdAt"], "2026-12-06T01:00:00Z");
        assert_eq!(one["source"], "platform");
        assert_eq!(one["cohort"], "managed");
        assert_eq!(one["reporter"], "rep-a");
        assert_eq!(one["untrusted"], json!(["sanitizedReason"]));
        assert!(one.get("stacktrace").is_none());

        // Standalone-only returns None
        let standalone_only = json!({
            "items": [{
                "error_id": "err-1",
                "reporter": "rep-s",
                "cohort": "standalone",
                "component": "http_api",
                "error_code": "x",
                "message": "m"
            }]
        });
        assert!(format_platform_errors("err-1", &standalone_only).is_none());

        // Two reporters -> { "items": [..., ...] }, never merged
        let two = json!({
            "items": [
                {
                    "error_id": "err-2",
                    "reporter": "rep-1",
                    "cohort": "managed",
                    "component": "http_api",
                    "error_code": "c1",
                    "message": "m1",
                    "source_revision": "s1",
                    "release": "r1",
                    "track": "t1",
                    "first_seen": "2026-12-06T01:00:00Z"
                },
                {
                    "error_id": "err-2",
                    "reporter": "rep-2",
                    "cohort": "platform",
                    "component": "http_api",
                    "error_code": "c2",
                    "message": "m2",
                    "source_revision": "s2",
                    "release": "r2",
                    "track": "t2",
                    "first_seen": "2026-12-06T02:00:00Z"
                }
            ]
        });
        let multi = format_platform_errors("err-2", &two).expect("two reporters");
        let items = multi["items"].as_array().expect("items array");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["reporter"], "rep-1");
        assert_eq!(items[1]["reporter"], "rep-2");
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_platform_fallback_lookup() -> anyhow::Result<()> {
        use axum::{Json, Router, extract::Query, http::StatusCode, routing::get};
        use serde_json::json;
        use std::{
            collections::HashMap,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
            },
        };

        const CHILD: &str = "STUDIO_PLATFORM_FAILURE_LOOKUP_TEST_CHILD";
        let test_name = "failure_records::tests::postgres_platform_fallback_lookup";
        if std::env::var(CHILD).as_deref() != Ok(test_name) {
            let output = tokio::process::Command::new(std::env::current_exe()?)
                .args([test_name, "--exact", "--ignored", "--nocapture"])
                .env(CHILD, test_name)
                .env_remove("STUDIO_BACKEND_CREDENTIALS_JSON")
                .env_remove("STUDIO_SIGNALS_URL")
                .output()
                .await?;
            anyhow::ensure!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return Ok(());
        }

        let signals_calls = Arc::new(AtomicUsize::new(0));
        let counter = signals_calls.clone();
        let app = Router::new().route(
            "/v1/telemetry/errors",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let id = params.get("error_id").map(String::as_str).unwrap_or("");
                    match id {
                        "err-503" => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"error": "signals_down"})),
                        ),
                        "err-standalone" => (
                            StatusCode::OK,
                            Json(json!({
                                "items": [{
                                    "error_id": "err-standalone",
                                    "reporter": "rep-s",
                                    "cohort": "standalone",
                                    "component": "http_api",
                                    "error_code": "c",
                                    "message": "m",
                                    "source_revision": "sha",
                                    "release": "1.0",
                                    "track": "stable",
                                    "first_seen": "2026-12-06T00:00:00Z"
                                }]
                            })),
                        ),
                        "err-two" => (
                            StatusCode::OK,
                            Json(json!({
                                "items": [
                                    {
                                        "error_id": "err-two",
                                        "reporter": "rep-1",
                                        "cohort": "managed",
                                        "component": "chief_turn",
                                        "error_code": "turn_failed",
                                        "message": "tenant one reason",
                                        "source_revision": "sha1",
                                        "release": "1.0.0",
                                        "track": "stable",
                                        "first_seen": "2026-12-06T01:00:00Z",
                                        "stacktrace": "never"
                                    },
                                    {
                                        "error_id": "err-two",
                                        "reporter": "rep-2",
                                        "cohort": "internal",
                                        "component": "chief_turn",
                                        "error_code": "turn_failed",
                                        "message": "tenant two reason",
                                        "source_revision": "sha2",
                                        "release": "1.0.1",
                                        "track": "canary",
                                        "first_seen": "2026-12-06T02:00:00Z"
                                    }
                                ]
                            })),
                        ),
                        "err-managed" => (
                            StatusCode::OK,
                            Json(json!({
                                "items": [{
                                    "error_id": "err-managed",
                                    "reporter": "rep-m",
                                    "cohort": "managed",
                                    "component": "http_api",
                                    "error_code": "bad_gateway",
                                    "message": "upstream timed out",
                                    "source_revision": "sha-m",
                                    "release": "2.0.0",
                                    "track": "stable",
                                    "first_seen": "2026-12-06T03:00:00Z"
                                }]
                            })),
                        ),
                        _ => (StatusCode::OK, Json(json!({"items": []}))),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let signals_url = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let _identity = crate::identity_fixture::Fixture::start().await?;
        let result = studio_db::test_util::isolated("platform_failure_lookup", |pool| async move {
            let state = crate::system_mcp::events::tests::state_for(pool.clone()).await?;
            let owner = crate::system_mcp::events::tests::member(&state, "Ops owner").await?;
            crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, owner.org_id)
                .await?;

            // Create a second authorized reader and an unauthorized member in the same org.
            let reader = Uuid::new_v4();
            let outsider = Uuid::new_v4();
            for (uid, name) in [(reader, "Reader"), (outsider, "Outsider")] {
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(uid)
                    .bind(name)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
                    .bind(owner.org_id)
                    .bind(uid)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query(
                "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
                 SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Viewer'",
            )
            .bind(Uuid::new_v4())
            .bind(owner.org_id)
            .bind(owner.project_id)
            .bind(reader)
            .execute(&pool)
            .await?;

            // Shared-Signals (tenant) project in the same org.
            let shared_project = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) \
                 VALUES($1,$2,'Shared','shared-p','tenant-events','shared-backend')",
            )
            .bind(shared_project)
            .bind(owner.org_id)
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) \
                 VALUES($1,$2,$2,$1,'project',$3)",
            )
            .bind(shared_project)
            .bind(owner.org_id)
            .bind(owner.actor_id)
            .execute(&pool)
            .await?;

            let credentials = json!({
                "project-events": {
                    "organizationId": owner.org_id,
                    "tenantId": "tenant-events",
                    "signalsConnection": {
                        "studioProjectId": owner.project_id,
                        "url": signals_url,
                        "token": "platform-operator"
                    }
                },
                "shared-backend": {
                    "organizationId": owner.org_id,
                    "tenantId": "tenant-events",
                    "signalsToken": "shared-token"
                }
            });
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", credentials.to_string());
                std::env::set_var("STUDIO_SIGNALS_URL", &signals_url);
                std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
                std::env::set_var(
                    "STUDIO_HARNESS_SERVICE_SECRET",
                    "platform-failure-lookup-secret-long-enough",
                );
            }

            // Conversations: web (no chat-origin row) and external Slack Connect ask.
            let web_conv = Uuid::new_v4();
            let ext_conv = Uuid::new_v4();
            for (cid, op) in [(web_conv, "web-op"), (ext_conv, "ext-op")] {
                sqlx::query(
                    "INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) \
                     VALUES($1,$2,$3,$3,'conversation',$4)",
                )
                .bind(cid)
                .bind(owner.org_id)
                .bind(owner.project_id)
                .bind(owner.actor_id)
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id) \
                     VALUES($1,$2,$3,$4,$5,'system-agent')",
                )
                .bind(cid)
                .bind(owner.org_id)
                .bind(owner.project_id)
                .bind(owner.actor_id)
                .bind(op)
                .execute(&pool)
                .await?;
            }
            sqlx::query(
                "INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external) \
                 VALUES($1,$2,'ext-op',ARRAY[$2],true)",
            )
            .bind(owner.org_id)
            .bind(owner.actor_id)
            .execute(&pool)
            .await?;

            // Plant a local record to verify local hits never call Signals.
            record(
                &pool,
                NewFailureRecord {
                    error_id: "err-local",
                    org_id: Some(owner.org_id),
                    project_id: Some(owner.project_id),
                    conversation_id: Some(web_conv),
                    thread_id: None,
                    error_code: "local_err",
                    component: "http_api",
                    reason: "local reason",
                },
            )
            .await?;

            let mk_ctx = |project_id: Uuid, conv: Uuid, audience: Vec<Uuid>| ExecutionContext {
                organization_id: owner.org_id,
                actor_id: owner.actor_id,
                initiating_actor_id: owner.actor_id,
                conversation_id: Some(conv),
                audience,
                project_id: Some(project_id),
                resource_id: Some(project_id),
                policy_revision: 1,
                external_grant_id: None,
                capabilities: vec!["signals.lookup_error".into()],
            };

            // 1. Local hit unchanged, 0 Signals calls.
            let local = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id]),
                json!({"errorId": "err-local"}),
            )
            .await?;
            assert_eq!(local["errorId"], "err-local");
            assert!(local.get("source").is_none());
            assert_eq!(signals_calls.load(Ordering::SeqCst), 0);

            // 2. Local miss on shared-Signals project -> NotFound, 0 Signals calls.
            let shared_miss = lookup_for_intelligence(
                &state,
                &mk_ctx(shared_project, web_conv, vec![owner.actor_id]),
                json!({"errorId": "err-managed"}),
            )
            .await;
            assert!(matches!(shared_miss, Err(AppError::NotFound)));
            assert_eq!(signals_calls.load(Ordering::SeqCst), 0);

            // 3. Audience member without read -> NotFound, 0 Signals calls.
            let bad_aud = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id, outsider]),
                json!({"errorId": "err-managed"}),
            )
            .await;
            assert!(matches!(bad_aud, Err(AppError::NotFound)));
            assert_eq!(signals_calls.load(Ordering::SeqCst), 0);

            // 4. External chat origin -> NotFound, 0 Signals calls.
            let ext = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, ext_conv, vec![owner.actor_id]),
                json!({"errorId": "err-managed"}),
            )
            .await;
            assert!(matches!(ext, Err(AppError::NotFound)));
            assert_eq!(signals_calls.load(Ordering::SeqCst), 0);

            // 5. Standalone cohort filtered -> NotFound.
            let standalone = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id]),
                json!({"errorId": "err-standalone"}),
            )
            .await;
            assert!(matches!(standalone, Err(AppError::NotFound)));

            // 6. Two reporters -> both returned as { items: [...] }.
            let two = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id]),
                json!({"errorId": "err-two"}),
            )
            .await?;
            let items = two["items"].as_array().expect("two items");
            assert_eq!(items.len(), 2);
            assert_eq!(items[0]["source"], "platform");
            assert_eq!(items[0]["reporter"], "rep-1");
            assert_eq!(items[0]["untrusted"], json!(["sanitizedReason"]));
            assert!(items[0].get("stacktrace").is_none());
            assert_eq!(items[1]["reporter"], "rep-2");

            // 7. Signals 503 -> NotFound.
            let down = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id]),
                json!({"errorId": "err-503"}),
            )
            .await;
            assert!(matches!(down, Err(AppError::NotFound)));

            // 8. Audience of several authorized members -> exactly ONE Signals call.
            let before = signals_calls.load(Ordering::SeqCst);
            let multi_aud = lookup_for_intelligence(
                &state,
                &mk_ctx(owner.project_id, web_conv, vec![owner.actor_id, reader]),
                json!({"errorId": "err-managed"}),
            )
            .await?;
            assert_eq!(multi_aud["source"], "platform");
            assert_eq!(multi_aud["reporter"], "rep-m");
            assert_eq!(
                signals_calls.load(Ordering::SeqCst) - before,
                1,
                "must make exactly one Signals call for multi-member audience"
            );

            // 9. System MCP lookup on private-Signals project succeeds (skips chat-origin guard).
            let mcp = lookup_for_mcp(&state, &owner, "err-managed").await?;
            assert_eq!(mcp["source"], "platform");
            assert_eq!(mcp["errorId"], "err-managed");
            assert_eq!(mcp["cohort"], "managed");

            // 10. System MCP lookup on shared-Signals project returns NotFound with 0 extra Signals calls.
            let shared_grant = Grant {
                project_id: shared_project,
                ..owner.clone()
            };
            let before_shared = signals_calls.load(Ordering::SeqCst);
            let mcp_shared = lookup_for_mcp(&state, &shared_grant, "err-managed").await;
            assert!(matches!(mcp_shared, Err(AppError::NotFound)));
            assert_eq!(signals_calls.load(Ordering::SeqCst), before_shared);

            Ok(())
        })
        .await;
        server.abort();
        result
    }
}
