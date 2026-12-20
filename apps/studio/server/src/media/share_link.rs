//! Opt-in external share links for Chief HTML prototypes (accepted decision ba50ac49,
//! amending 622a0587 §5.2).
//!
//! Default Chief prototypes remain private and workspace-authenticated. Only when the
//! prototype's creator explicitly requests an external share link (and the organization's
//! admin kill-switch allows it) does Studio mint `/m/share/{id}/{expires}/{sig}` with a
//! bounded 1–30 day lifetime (default 7 days).
//!
//! Every unauthenticated fetch verifies:
//! 1. Valid HMAC-SHA256 signature over `(id, media_id, expires, key_version)` and `now < expires_at`,
//! 2. Share link row exists and `revoked_at IS NULL`,
//! 3. Organization's `external_prototype_sharing_enabled` toggle is `true`,
//! 4. Target `media` row is `ready`, `kind = 'html'`, and still has a live `source = 'chief'` attachment,
//! 5. Creator is still active and still holds read access on the prototype (and if `grant_id`
//!    is non-null, that agent connection grant is still live).
//!
//! Every failure returns a uniform `404 Not Found` with `Cache-Control: no-store` to avoid
//! existence oracles. Successful responses reuse Studio's isolated HTML shell and CSP
//! (`super::html`), carry `Cache-Control: no-store`, and expose zero org/member metadata.

use super::{Item, Kind, Rendition, State, member_link::key, read};
use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State as Extract},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeZone, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

/// Default lifetime for an external prototype share link: 7 days.
pub(crate) const DEFAULT_TTL_DAYS: i64 = 7;
/// Shortest allowed lifetime for an external prototype share link: 1 day.
pub(crate) const MIN_TTL_DAYS: i64 = 1;
/// Longest allowed lifetime for an external prototype share link: 30 days.
pub(crate) const MAX_TTL_DAYS: i64 = 30;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/m/share/{id}/{expires}/{signature}", get(fetch))
        .route(
            "/api/v1/media/{id}/share-links",
            get(list_http).post(create_http),
        )
        .route(
            "/api/v1/media/{id}/share-links/{link_id}",
            delete(revoke_http),
        )
        .route(
            "/api/v1/media/{id}/share-links/{link_id}/revoke",
            post(revoke_http),
        )
        .route(
            "/api/v1/admin/organizations/{org}/media/external-sharing",
            get(org_setting_get).put(org_setting_put),
        )
}

/// Public representation of one external share link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShareLink {
    pub(crate) id: Uuid,
    pub(crate) media_id: Uuid,
    pub(crate) url: String,
    pub(crate) created_by: Uuid,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) revoked_at: Option<DateTime<Utc>>,
    pub(crate) revoked_by: Option<Uuid>,
    pub(crate) active: bool,
}

/// What a share link's HMAC-SHA256 signature covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Claims {
    pub(crate) id: Uuid,
    pub(crate) media: Uuid,
    pub(crate) expires: i64,
    pub(crate) version: i64,
}

impl Claims {
    fn message(&self) -> String {
        format!(
            "studio media share link\n{}\n{}\n{}\n{}",
            self.version, self.id, self.media, self.expires
        )
    }

    fn mac(&self, key: &[u8; 32]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
        mac.update(self.message().as_bytes());
        mac
    }

    /// URL-safe base64 signature (43 characters).
    pub(crate) fn sign(&self, key: &[u8; 32]) -> String {
        URL_SAFE_NO_PAD.encode(self.mac(key).finalize().into_bytes())
    }

    /// Constant-time verification of `signature`.
    pub(crate) fn verify(&self, key: &[u8; 32], signature: &str) -> bool {
        URL_SAFE_NO_PAD
            .decode(signature)
            .is_ok_and(|bytes| self.mac(key).verify_slice(&bytes).is_ok())
    }
}

/// Validates and defaults `ttl_days` to `1..=30` (default 7).
pub(crate) fn validate_ttl_days(ttl_days: Option<i64>) -> AppResult<i64> {
    let days = ttl_days.unwrap_or(DEFAULT_TTL_DAYS);
    if !(MIN_TTL_DAYS..=MAX_TTL_DAYS).contains(&days) {
        return Err(AppError::Invalid(format!(
            "External share link lifetime must be between {MIN_TTL_DAYS} and {MAX_TTL_DAYS} days."
        )));
    }
    Ok(days)
}

/// Whether external prototype share links are enabled for `org_id`.
///
/// Defaults to `true` as an organization admin kill-switch for newly created and untouched
/// organizations, while preserving explicit disables recorded before
/// `external_prototype_sharing_override` was introduced.
///
/// Uses `external_prototype_sharing_override IS NOT NULL` purely as a post-migration sentinel
/// and reads `external_prototype_sharing_enabled` as the authoritative value so an older pod
/// toggling the kill-switch off during a rolling deploy or rollback (updating only
/// `external_prototype_sharing_enabled = false`) always fails closed on newer pods too.
pub(crate) async fn org_sharing_enabled(pool: &sqlx::PgPool, org_id: Uuid) -> AppResult<bool> {
    let enabled: Option<bool> = sqlx::query_scalar(
        "SELECT CASE
             WHEN o.external_prototype_sharing_override IS NOT NULL THEN o.external_prototype_sharing_enabled
             ELSE o.external_prototype_sharing_enabled
                  OR NOT EXISTS (
                      SELECT 1
                      FROM audit_events a
                      WHERE a.org_id = o.id
                        AND a.action = 'organization.external_prototype_sharing_updated'
                        AND a.data->>'enabled' = 'false'
                  )
         END
         FROM organizations o
         WHERE o.id = $1",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await?;
    Ok(enabled.unwrap_or(false))
}

/// Updates the organization's external prototype sharing kill-switch and records an audit event.
pub(crate) async fn set_org_sharing_enabled(
    state: &AppState,
    actor_id: Uuid,
    org_id: Uuid,
    enabled: bool,
) -> AppResult<bool> {
    state
        .authz
        .check(actor_id, org_id, org_id, "manage_org")
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM organizations WHERE id = $1)")
            .bind(org_id)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    let previous = org_sharing_enabled(&state.pool, org_id).await?;
    sqlx::query(
        "UPDATE organizations \
         SET external_prototype_sharing_enabled = $2, external_prototype_sharing_override = $2 \
         WHERE id = $1",
    )
    .bind(org_id)
    .bind(enabled)
    .execute(&state.pool)
    .await?;
    sqlx::query(
        "INSERT INTO audit_events(org_id, actor_id, resource_id, action, data) VALUES ($1, $2, $3, 'organization.external_prototype_sharing_updated', $4)",
    )
    .bind(org_id)
    .bind(actor_id)
    .bind(org_id)
    .bind(serde_json::json!({
        "orgId": org_id,
        "enabled": enabled,
        "previousEnabled": previous,
    }))
    .execute(&state.pool)
    .await?;
    Ok(enabled)
}

/// Whether `media_id` has at least one live attachment created by Chief (`source = 'chief'`).
pub(crate) async fn is_chief_prototype(pool: &sqlx::PgPool, media_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_attachments WHERE media_id = $1 AND source = 'chief' AND removed_at IS NULL)",
    )
    .bind(media_id)
    .fetch_one(pool)
    .await?)
}

fn external_sharing_disabled_message(origin: &str) -> String {
    let settings_url = format!(
        "{}/#settings/organization-agents",
        origin.trim_end_matches('/')
    );
    format!(
        "External prototype share links are disabled for this organization. Ask an organization admin to enable them in Settings -> Organization -> Agents ({settings_url})."
    )
}

fn format_url(state: &AppState, claims: &Claims) -> AppResult<String> {
    let sig = claims.sign(&key::derive_share(claims.version)?);
    let origin = state.config.origin().trim_end_matches('/');
    Ok(format!(
        "{origin}/m/share/{}/{}/{sig}",
        claims.id, claims.expires
    ))
}

#[derive(sqlx::FromRow)]
struct Record {
    id: Uuid,
    org_id: Uuid,
    project_id: Uuid,
    media_id: Uuid,
    created_by: Uuid,
    grant_id: Option<Uuid>,
    key_version: i64,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    revoked_at: Option<DateTime<Utc>>,
    revoked_by: Option<Uuid>,
}

impl Record {
    fn to_share_link(
        &self,
        state: &AppState,
        org_enabled: bool,
        now: DateTime<Utc>,
    ) -> AppResult<ShareLink> {
        let claims = Claims {
            id: self.id,
            media: self.media_id,
            expires: self.expires_at.timestamp(),
            version: self.key_version,
        };
        let url = format_url(state, &claims)?;
        let active = org_enabled && self.revoked_at.is_none() && self.expires_at > now;
        Ok(ShareLink {
            id: self.id,
            media_id: self.media_id,
            url,
            created_by: self.created_by,
            created_at: self.created_at,
            expires_at: self.expires_at,
            revoked_at: self.revoked_at,
            revoked_by: self.revoked_by,
            active,
        })
    }
}

/// Mints a new opt-in external share link for a Chief HTML prototype.
///
/// Enforces creator-only minting, `kind = 'html'`, `state = 'ready'`, live `source = 'chief'`
/// attachment, 1–30 day TTL bounds (default 7), optional live `grant_id` check, and the
/// organization's admin kill-switch. Records an `audit_events` row on success.
pub(crate) async fn mint(
    state: &AppState,
    actor_id: Uuid,
    media_id: Uuid,
    ttl_days: Option<i64>,
    grant_id: Option<Uuid>,
) -> AppResult<ShareLink> {
    let ttl_days = validate_ttl_days(ttl_days)?;
    let item = super::readable(state, actor_id, media_id).await?;
    if item.kind != Kind::Html || !is_chief_prototype(&state.pool, item.id).await? {
        return Err(AppError::Invalid(
            "Only HTML prototypes created by Chief can be shared with external links.".into(),
        ));
    }
    if item.uploader != actor_id {
        return Err(AppError::Forbidden);
    }
    if let Some(grant_id) = grant_id {
        let grant = agent_access::active_grant(state, grant_id, item.project).await?;
        if grant.actor_id != actor_id
            || grant.org_id != item.org
            || grant.project_id != item.project
        {
            return Err(AppError::Forbidden);
        }
    }
    if !org_sharing_enabled(&state.pool, item.org).await? {
        return Err(AppError::Invalid(external_sharing_disabled_message(
            state.config.origin(),
        )));
    }

    let version = key::current()?;
    // Whole seconds so the stored expires_at matches the URL timestamp exactly and satisfies
    // the 1..=30 day CHECK constraint cleanly.
    let now_secs = Utc::now().timestamp();
    let created_at = Utc
        .timestamp_opt(now_secs, 0)
        .single()
        .ok_or_else(|| anyhow::anyhow!("share link creation time out of range"))?;
    let expires_at = created_at + chrono::Duration::days(ttl_days);
    let id = Uuid::new_v4();
    let claims = Claims {
        id,
        media: item.id,
        expires: expires_at.timestamp(),
        version,
    };
    let url = format_url(state, &claims)?;

    sqlx::query(
        "INSERT INTO media_share_links(id, org_id, project_id, media_id, created_by, grant_id, key_version, created_at, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(id)
    .bind(item.org)
    .bind(item.project)
    .bind(item.id)
    .bind(actor_id)
    .bind(grant_id)
    .bind(version)
    .bind(created_at)
    .bind(expires_at)
    .execute(&state.pool)
    .await?;

    sqlx::query(
        "INSERT INTO audit_events(org_id, actor_id, resource_id, action, data) \
         VALUES ($1, $2, $3, 'media.share_link_created', $4)",
    )
    .bind(item.org)
    .bind(actor_id)
    .bind(item.project)
    .bind(serde_json::json!({
        "linkId": id,
        "mediaId": item.id,
        "orgId": item.org,
        "createdBy": actor_id,
        "grantId": grant_id,
        "ttlDays": ttl_days,
        "expiresAt": expires_at,
    }))
    .execute(&state.pool)
    .await?;

    Ok(ShareLink {
        id,
        media_id: item.id,
        url,
        created_by: actor_id,
        created_at,
        expires_at,
        revoked_at: None,
        revoked_by: None,
        active: true,
    })
}

/// Immediately revokes an external share link. Callable by the prototype creator or an
/// organization admin (`manage_org`). Records an `audit_events` row when revoked.
pub(crate) async fn revoke(
    state: &AppState,
    actor_id: Uuid,
    media_id: Uuid,
    link_id: Uuid,
) -> AppResult<ShareLink> {
    let record: Option<Record> = sqlx::query_as(
        "SELECT id, org_id, project_id, media_id, created_by, grant_id, key_version, created_at, expires_at, revoked_at, revoked_by \
         FROM media_share_links WHERE id = $1 AND media_id = $2",
    )
    .bind(link_id)
    .bind(media_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(mut record) = record else {
        return Err(AppError::NotFound);
    };

    let is_creator = record.created_by == actor_id;
    let is_org_admin = state
        .authz
        .check(actor_id, record.org_id, record.org_id, "manage_org")
        .await
        .is_ok();
    if !is_creator && !is_org_admin {
        return Err(AppError::Forbidden);
    }

    if record.revoked_at.is_none() {
        let updated: Option<(DateTime<Utc>, Uuid)> = sqlx::query_as(
            "UPDATE media_share_links SET revoked_at = now(), revoked_by = $2 \
             WHERE id = $1 AND revoked_at IS NULL \
             RETURNING revoked_at, revoked_by",
        )
        .bind(record.id)
        .bind(actor_id)
        .fetch_optional(&state.pool)
        .await?;
        if let Some((revoked_at, revoked_by)) = updated {
            record.revoked_at = Some(revoked_at);
            record.revoked_by = Some(revoked_by);
            sqlx::query(
                "INSERT INTO audit_events(org_id, actor_id, resource_id, action, data) \
                 VALUES ($1, $2, $3, 'media.share_link_revoked', $4)",
            )
            .bind(record.org_id)
            .bind(actor_id)
            .bind(record.project_id)
            .bind(serde_json::json!({
                "linkId": record.id,
                "mediaId": record.media_id,
                "orgId": record.org_id,
                "createdBy": record.created_by,
                "revokedBy": actor_id,
            }))
            .execute(&state.pool)
            .await?;
        }
    }

    let org_enabled = org_sharing_enabled(&state.pool, record.org_id).await?;
    record.to_share_link(state, org_enabled, Utc::now())
}

/// Lists external share links for `media_id` for its creator or an org admin.
pub(crate) async fn list_for_media(
    state: &AppState,
    actor_id: Uuid,
    media_id: Uuid,
) -> AppResult<(bool, bool, bool, Vec<ShareLink>)> {
    let item = super::item(state, media_id).await?;
    let is_org_admin = state
        .authz
        .check(actor_id, item.org, item.org, "manage_org")
        .await
        .is_ok();
    let is_creator =
        item.uploader == actor_id && super::readable(state, actor_id, media_id).await.is_ok();
    if !is_creator && !is_org_admin {
        return Err(AppError::NotFound);
    }
    let is_chief_html = item.state == State::Ready
        && item.kind == Kind::Html
        && is_chief_prototype(&state.pool, item.id).await?;
    let org_enabled = org_sharing_enabled(&state.pool, item.org).await?;
    let rows: Vec<Record> = sqlx::query_as(
        "SELECT id, org_id, project_id, media_id, created_by, grant_id, key_version, created_at, expires_at, revoked_at, revoked_by \
         FROM media_share_links WHERE media_id = $1 ORDER BY created_at DESC LIMIT 50",
    )
    .bind(media_id)
    .fetch_all(&state.pool)
    .await?;
    let now = Utc::now();
    let mut links = Vec::with_capacity(rows.len());
    for row in rows {
        if key::accepted(row.key_version)? {
            links.push(row.to_share_link(state, org_enabled, now)?);
        }
    }
    let can_create = org_enabled && is_creator && is_chief_html;
    let can_revoke = is_creator || is_org_admin;
    Ok((org_enabled, can_create, can_revoke, links))
}

/// Why an external fetch was refused, for the audit log only. Clients always receive 404.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Expired,
    Revoked,
    OrgDisabled,
    MediaUnavailable,
    Grant,
    Access,
}

impl Refusal {
    fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Revoked => "revoked",
            Self::OrgDisabled => "org_disabled",
            Self::MediaUnavailable => "media_unavailable",
            Self::Grant => "connection",
            Self::Access => "access",
        }
    }
}

#[derive(Deserialize)]
struct ThemeQuery {
    theme: Option<String>,
}

/// What a person sees when a refused link was opened in a browser tab: one page for every
/// reason (expired, revoked, sharing turned off, deleted, a bad signature, an unknown link), so it
/// says nothing about whether the item exists. It names no item and links nowhere, because the
/// reader may have no account.
const REFUSED_PAGE: &str = concat!(
    r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="robots" content="noindex"><title>This link doesn’t open anymore</title><style>:root{color-scheme:light dark;font-family:system-ui,-apple-system,"Segoe UI",sans-serif}body{margin:0;min-height:100vh;display:grid;place-items:center;background:Canvas;color:CanvasText}main{max-width:28rem;padding:2rem 1.5rem}h1{font-size:1.25rem;margin:0 0 .75rem}p{line-height:1.5;margin:0 0 .75rem;opacity:.85}footer{margin-top:2rem;font-size:.875rem;opacity:.6}</style></head><body><main><h1>This link doesn’t open anymore</h1><p>Links like this one stop working after a set time, or when their owner turns them off.</p><p>Ask the person who sent it for a new link.</p><footer>"#,
    studio_core::product_name!(),
    "</footer></main></body></html>"
);

/// Whether a request is a browser tab opening the link, not an image, frame or tool fetch: those
/// keep the empty 404.
fn document_navigation(request: &HeaderMap) -> bool {
    let text = |name| {
        request
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    match text("sec-fetch-dest") {
        Some(dest) => dest.eq_ignore_ascii_case("document"),
        None => text(header::ACCEPT.as_str()).is_some_and(|accept| accept.contains("text/html")),
    }
}

/// [`uniform_not_found`], with [`REFUSED_PAGE`] as its body when a browser tab opened the link.
/// Only the request decides the body, never the reason for the refusal.
pub(crate) fn refused(request: &HeaderMap) -> Response {
    let mut response = uniform_not_found();
    if document_navigation(request) {
        *response.body_mut() = axum::body::Body::from(REFUSED_PAGE);
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
        );
    }
    response
}

/// Uniform 404 response for any external share link failure (no existence oracle, no caching).
pub(crate) fn uniform_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        [
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
        ],
    )
        .into_response()
}

async fn fetch(
    Extract(state): Extract<AppState>,
    Path((id, expires, signature)): Path<(String, String, String)>,
    Query(query): Query<ThemeQuery>,
    request: HeaderMap,
) -> Response {
    match serve(
        &state,
        &id,
        &expires,
        &signature,
        query.theme.as_deref(),
        &request,
    )
    .await
    {
        Ok(response) => response,
        Err(AppError::NotFound) => refused(&request),
        Err(error) => {
            tracing::warn!(%error, "An external prototype share link could not be served");
            refused(&request)
        }
    }
}

async fn serve(
    state: &AppState,
    id: &str,
    expires: &str,
    signature: &str,
    theme: Option<&str>,
    request: &HeaderMap,
) -> AppResult<Response> {
    let (Ok(id), Ok(expires)) = (id.parse::<Uuid>(), expires.parse::<i64>()) else {
        return Err(AppError::NotFound);
    };
    if signature.len() != 43 {
        return Err(AppError::NotFound);
    }
    let record: Option<Record> = sqlx::query_as(
        "SELECT id, org_id, project_id, media_id, created_by, grant_id, key_version, created_at, expires_at, revoked_at, revoked_by \
         FROM media_share_links WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?;
    let Some(record) = record else {
        return Err(AppError::NotFound);
    };

    let claims = Claims {
        id: record.id,
        media: record.media_id,
        expires,
        version: record.key_version,
    };
    let matches = record.expires_at.timestamp() == expires
        && key::accepted(record.key_version)?
        && claims.verify(&key::derive_share(record.key_version)?, signature);
    if !matches {
        return Err(AppError::NotFound);
    }

    let now = Utc::now();
    let item = match check_live(state, &record, now).await? {
        Ok(item) => item,
        Err(refusal) => {
            audit_fetch(state, &record, Some(refusal)).await?;
            return Err(AppError::NotFound);
        }
    };

    let served = read::bytes(state, &item, Rendition::Original).await?;
    audit_fetch(state, &record, None).await?;
    let parsed_theme = theme.and_then(super::html::Theme::parse);
    let mut response = read::respond_themed(served, request, parsed_theme)?;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(response)
}

async fn check_live(
    state: &AppState,
    record: &Record,
    now: DateTime<Utc>,
) -> AppResult<Result<Item, Refusal>> {
    if now >= record.expires_at {
        return Ok(Err(Refusal::Expired));
    }
    if record.revoked_at.is_some() {
        return Ok(Err(Refusal::Revoked));
    }
    if !org_sharing_enabled(&state.pool, record.org_id).await? {
        return Ok(Err(Refusal::OrgDisabled));
    }
    let item = match super::item(state, record.media_id).await {
        Ok(item) => item,
        Err(AppError::NotFound) => return Ok(Err(Refusal::MediaUnavailable)),
        Err(error) => return Err(error),
    };
    if item.state != State::Ready
        || item.kind != Kind::Html
        || item.org != record.org_id
        || item.project != record.project_id
        || !is_chief_prototype(&state.pool, item.id).await?
    {
        return Ok(Err(Refusal::MediaUnavailable));
    }
    let creator_active: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = $1 AND active)")
            .bind(record.created_by)
            .fetch_one(&state.pool)
            .await?;
    if !creator_active {
        return Ok(Err(Refusal::Access));
    }
    if let Some(grant_id) = record.grant_id {
        let grant_live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id = c.actor_id \
             WHERE c.id = $1 AND c.actor_id = $2 AND c.revoked_at IS NULL AND c.expires_at > now() \
             AND c.token_hash IS NOT NULL AND u.active AND agent_connection_covers(c.id, $3))",
        )
        .bind(grant_id)
        .bind(record.created_by)
        .bind(record.project_id)
        .fetch_one(&state.pool)
        .await?;
        if !grant_live {
            return Ok(Err(Refusal::Grant));
        }
    }
    match super::readable(state, record.created_by, item.id).await {
        Ok(_) => Ok(Ok(item)),
        Err(AppError::NotFound) => Ok(Err(Refusal::Access)),
        Err(error) => Err(error),
    }
}

async fn audit_fetch(state: &AppState, record: &Record, refusal: Option<Refusal>) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO audit_events(org_id, actor_id, resource_id, action, data) \
         VALUES ($1, $2, $3, 'media.share_link_fetch', $4)",
    )
    .bind(record.org_id)
    .bind(record.created_by)
    .bind(record.project_id)
    .bind(serde_json::json!({
        "linkId": record.id,
        "mediaId": record.media_id,
        "orgId": record.org_id,
        "createdBy": record.created_by,
        "grantId": record.grant_id,
        "served": refusal.is_none(),
        "outcome": refusal.map_or("served", Refusal::as_str),
        "refusal": refusal.map(Refusal::as_str),
    }))
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Deletes expired or revoked share link records 90 days after expiry.
pub(super) async fn sweep(state: &AppState, batch: i64) -> AppResult<u64> {
    Ok(sqlx::query(
        "DELETE FROM media_share_links WHERE id IN (\
             SELECT id FROM media_share_links \
             WHERE expires_at < now() - interval '90 days' \
             ORDER BY expires_at LIMIT $1\
         )",
    )
    .bind(batch)
    .execute(&state.pool)
    .await?
    .rows_affected())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateShareLinkBody {
    #[serde(default)]
    ttl_days: Option<i64>,
}

async fn list_http(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let (org_enabled, can_create, can_revoke, links) =
        list_for_media(&state, user.user_id, id).await?;
    Ok(Json(serde_json::json!({
        "mediaId": id,
        "orgEnabled": org_enabled,
        "canCreate": can_create,
        "canRevoke": can_revoke,
        "defaultTtlDays": DEFAULT_TTL_DAYS,
        "minTtlDays": MIN_TTL_DAYS,
        "maxTtlDays": MAX_TTL_DAYS,
        "links": links,
    })))
}

async fn create_http(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    body: Option<Json<CreateShareLinkBody>>,
) -> AppResult<(StatusCode, Json<ShareLink>)> {
    let ttl_days = body.and_then(|Json(b)| b.ttl_days);
    let link = mint(&state, user.user_id, id, ttl_days, None).await?;
    Ok((StatusCode::CREATED, Json(link)))
}

async fn revoke_http(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path((id, link_id)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<ShareLink>> {
    let link = revoke(&state, user.user_id, id, link_id).await?;
    Ok(Json(link))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OrgSettingBody {
    enabled: bool,
}

async fn org_setting_get(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<serde_json::Value>> {
    let can_manage = state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await
        .is_ok();
    if !can_manage {
        // Require at least org read membership so non-members cannot probe org settings.
        state.authz.check(user.user_id, org, org, "read").await?;
    }
    let enabled = org_sharing_enabled(&state.pool, org).await?;
    Ok(Json(serde_json::json!({
        "orgId": org,
        "enabled": enabled,
        "canManage": can_manage,
    })))
}

async fn org_setting_put(
    Extract(state): Extract<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(body): Json<OrgSettingBody>,
) -> AppResult<Json<serde_json::Value>> {
    let enabled = set_org_sharing_enabled(&state, user.user_id, org, body.enabled).await?;
    Ok(Json(serde_json::json!({
        "orgId": org,
        "enabled": enabled,
        "canManage": true,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_claims() -> Claims {
        Claims {
            id: Uuid::from_u128(10),
            media: Uuid::from_u128(20),
            expires: 1_900_000_000,
            version: 1,
        }
    }

    #[test]
    fn signature_binds_every_claim_and_is_domain_separated() {
        let secret = "s".repeat(32);
        let share_key = key::derive_share_with(&secret, 1);
        let member_key = key::derive_with(&secret, 1);
        assert_ne!(share_key, member_key);

        let claims = sample_claims();
        let sig = claims.sign(&share_key);
        assert_eq!(sig.len(), 43);
        assert!(claims.verify(&share_key, &sig));
        assert!(!claims.verify(&member_key, &sig));

        let tampered = [
            Claims {
                id: Uuid::from_u128(99),
                ..claims
            },
            Claims {
                media: Uuid::from_u128(99),
                ..claims
            },
            Claims {
                expires: claims.expires + 1,
                ..claims
            },
            Claims {
                version: 2,
                ..claims
            },
        ];
        for other in tampered {
            assert!(!other.verify(&share_key, &sig));
        }
        assert!(!claims.verify(&key::derive_share_with(&secret, 2), &sig));
        assert!(!claims.verify(&share_key, "not-a-valid-signature"));
    }

    #[test]
    fn ttl_days_defaults_to_7_and_enforces_1_to_30_bounds() {
        assert_eq!(validate_ttl_days(None).unwrap(), 7);
        assert_eq!(validate_ttl_days(Some(1)).unwrap(), 1);
        assert_eq!(validate_ttl_days(Some(7)).unwrap(), 7);
        assert_eq!(validate_ttl_days(Some(30)).unwrap(), 30);
        assert!(validate_ttl_days(Some(0)).is_err());
        assert!(validate_ttl_days(Some(-5)).is_err());
        assert!(validate_ttl_days(Some(31)).is_err());
    }

    #[test]
    fn uniform_not_found_carries_no_store_and_no_referrer() {
        let response = uniform_not_found();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL).unwrap(),
            "no-store"
        );
        assert_eq!(
            response.headers().get(header::REFERRER_POLICY).unwrap(),
            "no-referrer"
        );
    }

    /// A browser tab gets the friendly page; an image or tool fetch gets the empty 404. Both keep
    /// the 404, no-store and no-referrer, and the page names no item.
    #[test]
    fn a_refused_link_shows_one_page_only_to_a_browser_tab() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut map = HeaderMap::new();
            for (name, value) in pairs {
                map.insert(*name, HeaderValue::from_static(value));
            }
            map
        };
        let body = |response: Response| async move {
            axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
        };
        let tab = headers(&[("sec-fetch-dest", "document"), ("accept", "text/html")]);
        let old_browser = headers(&[("accept", "text/html,application/xhtml+xml")]);
        let image = headers(&[("sec-fetch-dest", "image"), ("accept", "text/html,image/*")]);
        let tool = headers(&[("accept", "*/*")]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for (request, page) in [
            (&tab, true),
            (&old_browser, true),
            (&image, false),
            (&tool, false),
        ] {
            let response = refused(request);
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let headers = response.headers().clone();
            assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
            assert_eq!(headers.get(header::REFERRER_POLICY).unwrap(), "no-referrer");
            let bytes = runtime.block_on(body(response));
            if page {
                assert_eq!(&bytes[..], REFUSED_PAGE.as_bytes());
                assert!(
                    headers
                        .get(header::CONTENT_TYPE)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .starts_with("text/html")
                );
                assert!(
                    headers
                        .get(header::CONTENT_SECURITY_POLICY)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .starts_with("default-src 'none'")
                );
            } else {
                assert!(bytes.is_empty());
            }
        }
        assert!(REFUSED_PAGE.contains("Ask the person who sent it for a new link."));
        assert!(!REFUSED_PAGE.contains("Chief") && !REFUSED_PAGE.contains("href"));
    }

    #[test]
    fn external_sharing_disabled_message_includes_direct_settings_url() {
        let expected = "External prototype share links are disabled for this organization. Ask an organization admin to enable them in Settings -> Organization -> Agents (https://studio.example/#settings/organization-agents).";
        assert_eq!(
            external_sharing_disabled_message("https://studio.example"),
            expected
        );
        assert_eq!(
            external_sharing_disabled_message("https://studio.example/"),
            expected
        );
    }
}
