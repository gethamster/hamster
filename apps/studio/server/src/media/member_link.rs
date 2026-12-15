//! Member-scoped links (decision 622a0587, section 5.2): how a client without a Studio
//! session, such as a chat bot or an agent, fetches one media file.
//!
//! A link is `/m/<mediaId>/<rendition>/<expires>/<signature>` on the Studio origin. It is
//! issued to one member through one connection grant ([`issue`]), lasts at most 24 hours,
//! and acts only as that member. The signature is an HMAC-SHA256 over the item, rendition,
//! expiry, member, grant and key version ([`key`]). The link does not carry the member or
//! the grant; a `media_links` record named by the signature's SHA-256 keeps them.
//!
//! Every fetch checks again that the link has not expired, that the grant is live and still
//! covers the item's project, that the member can still read a thread, change or release
//! the item is attached to, and that the item is not deleted. Any other answer is 404, with
//! nothing that says why. Each fetch of a known link, expired or not, is written to the
//! audit log under the member and the connection, served or not, with why it was refused.
//!
//! A forwarded link reaches that one file only, as the member, while the member keeps
//! access and until the link expires. Nothing else is exposed: no caption, thread, project,
//! other item or session.
use super::{Item, Rendition, read};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Router,
    extract::{Path, State as Extract},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeZone, Utc};
use futures::{StreamExt, TryStreamExt, stream};
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use tokio::sync::Semaphore;
use uuid::Uuid;

/// The longest a link lasts.
pub(crate) const LIFE: chrono::Duration = chrono::Duration::hours(24);

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/m/{media}/{rendition}/{expires}/{signature}", get(fetch))
}

/// Links to one item, issued to the member behind a connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemberLinks {
    pub(crate) media_id: Uuid,
    /// The uploaded file.
    pub(crate) url: String,
    /// The JPEG preview of an image, or a video's poster; absent when a video has none.
    pub(crate) preview_url: Option<String>,
    pub(crate) expires_at: DateTime<Utc>,
}

/// Links for each of `media` that the member behind connection `grant` can read now, issued
/// to that member and connection for [`LIFE`]. Items the member cannot read, deleted items
/// and items in a project the connection does not cover are left out. MCP read results call
/// this with the connection that made the read.
pub(crate) async fn issue(
    state: &AppState,
    grant: Uuid,
    media: &[Uuid],
) -> AppResult<Vec<MemberLinks>> {
    issue_for(state, grant, media, LIFE).await
}

/// [`issue`] with a shorter life; `life` is capped at [`LIFE`].
pub(crate) async fn issue_for(
    state: &AppState,
    grant: Uuid,
    media: &[Uuid],
    life: chrono::Duration,
) -> AppResult<Vec<MemberLinks>> {
    if life <= chrono::Duration::zero() {
        return Err(AppError::Invalid("A link must last some time.".into()));
    }
    let version = key::current()?;
    let now = Utc::now();
    // Whole seconds, as the link writes them. A link of an hour or more ends on a whole
    // minute, so reads repeated within a minute hand out the same link and record.
    let end = (now + life.min(LIFE)).timestamp();
    let end = if life >= chrono::Duration::hours(1) {
        end - end.rem_euclid(60)
    } else {
        end
    };
    let expires = Utc
        .timestamp_opt(end, 0)
        .single()
        .ok_or_else(|| anyhow::anyhow!("a link expiry is out of range"))?;
    // Items are checked and recorded a few at a time, in order: a thread with many images is
    // not one database round trip per check after another. The futures are built first so the
    // stream holds no closure over their borrows.
    let lookups: Vec<_> = media
        .iter()
        .map(|&id| issuing(viewable(state, id)))
        .collect();
    let items: Vec<Option<Item>> = stream::iter(lookups)
        .buffered(ISSUING_AT_ONCE)
        .try_collect()
        .await?;
    let mut grants: Vec<(Uuid, Option<crate::agent_access::Grant>)> = Vec::new();
    let mut covered = Vec::with_capacity(items.len());
    for item in items.into_iter().flatten() {
        let live = match grants.iter().find(|(project, _)| *project == item.project) {
            Some((_, live)) => live.clone(),
            None => {
                let live = issuing(live_grant(state, grant, item.project)).await?;
                grants.push((item.project, live.clone()));
                live
            }
        };
        if let Some(live) = live {
            covered.push((item, live));
        }
    }
    let issuing: Vec<_> = covered
        .iter()
        .map(|(item, live)| issuing(links(state, item, live, version, now, expires)))
        .collect();
    let issued: Vec<Option<MemberLinks>> = stream::iter(issuing)
        .buffered(ISSUING_AT_ONCE)
        .try_collect()
        .await?;
    Ok(issued.into_iter().flatten().collect())
}

/// The links to `item` for the member behind `live`, when they may read it now.
async fn links(
    state: &AppState,
    item: &Item,
    live: &crate::agent_access::Grant,
    version: i64,
    now: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> AppResult<Option<MemberLinks>> {
    if !may_read(state, live.actor_id, item).await? {
        return Ok(None);
    }
    let url = record(
        state,
        item,
        Rendition::Original,
        live,
        version,
        now,
        expires,
    )
    .await?;
    let preview_url = match has_preview(state, item).await? {
        true => Some(record(state, item, Rendition::Preview, live, version, now, expires).await?),
        false => None,
    };
    Ok(Some(MemberLinks {
        media_id: item.id,
        url,
        preview_url,
        expires_at: expires,
    }))
}

/// How many items [`issue_for`] checks and records at once, in one read and across every
/// read in this process together: each item's database work runs under one of [`ISSUING`]'s
/// permits and uses one connection at a time. So link issuing holds at most a third of
/// Studio's pool ([`crate::db_watch::MAX_CONNECTIONS`], 12), however many reads run at once.
pub(super) const ISSUING_AT_ONCE: usize = 4;
static ISSUING: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(ISSUING_AT_ONCE));

/// Runs one item's database work under a permit of [`ISSUING`].
async fn issuing<T>(work: impl Future<Output = T>) -> T {
    let _permit = ISSUING.acquire().await.expect("ISSUING is never closed");
    work.await
}

/// Stores the record for one link and returns its absolute URL. The same link issued twice
/// is one record.
async fn record(
    state: &AppState,
    item: &Item,
    rendition: Rendition,
    grant: &crate::agent_access::Grant,
    version: i64,
    now: DateTime<Utc>,
    expires: DateTime<Utc>,
) -> AppResult<String> {
    let claims = Claims {
        media: item.id,
        rendition,
        expires: expires.timestamp(),
        member: grant.actor_id,
        grant: grant.id,
        version,
    };
    let signature = claims.sign(&key::derive(version)?);
    sqlx::query("INSERT INTO media_links(id,signature_sha256,media_id,rendition,member_id,grant_id,key_version,expires_at,created_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT (signature_sha256) DO NOTHING")
        .bind(Uuid::new_v4())
        .bind(fingerprint(&signature))
        .bind(item.id)
        .bind(rendition_name(rendition))
        .bind(grant.actor_id)
        .bind(grant.id)
        .bind(version)
        .bind(expires)
        .bind(now)
        .execute(&state.pool)
        .await?;
    Ok(format!(
        "{}/m/{}/{}/{}/{signature}",
        state.config.origin(),
        item.id,
        rendition_name(rendition),
        claims.expires
    ))
}

/// What a signature covers.
struct Claims {
    media: Uuid,
    rendition: Rendition,
    expires: i64,
    member: Uuid,
    grant: Uuid,
    version: i64,
}

impl Claims {
    fn message(&self) -> String {
        format!(
            "studio media link\n{}\n{}\n{}\n{}\n{}\n{}",
            self.version,
            self.media,
            rendition_name(self.rendition),
            self.expires,
            self.member,
            self.grant
        )
    }

    fn mac(&self, key: &[u8; 32]) -> Hmac<Sha256> {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
        mac.update(self.message().as_bytes());
        mac
    }

    /// The URL-safe signature: 43 characters.
    fn sign(&self, key: &[u8; 32]) -> String {
        URL_SAFE_NO_PAD.encode(self.mac(key).finalize().into_bytes())
    }

    /// Whether `signature` is this link's, compared in constant time.
    fn verify(&self, key: &[u8; 32], signature: &str) -> bool {
        URL_SAFE_NO_PAD
            .decode(signature)
            .is_ok_and(|bytes| self.mac(key).verify_slice(&bytes).is_ok())
    }
}

/// The SHA-256 a record is found by, so the table alone yields no working link.
fn fingerprint(signature: &str) -> String {
    hex::encode(Sha256::digest(signature.as_bytes()))
}

fn rendition_name(rendition: Rendition) -> &'static str {
    match rendition {
        Rendition::Original => "original",
        Rendition::Preview => "preview",
    }
}

fn parse_rendition(name: &str) -> Option<Rendition> {
    match name {
        "original" => Some(Rendition::Original),
        "preview" => Some(Rendition::Preview),
        _ => None,
    }
}

/// The item when it is ready and attached somewhere: a link needs a thread, change or
/// release to view it through, so an unattached upload gets none.
async fn viewable(state: &AppState, id: Uuid) -> AppResult<Option<Item>> {
    let item = match super::item(state, id).await {
        Ok(item) => item,
        Err(AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if item.state != super::State::Ready {
        return Ok(None);
    }
    let attached: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_attachments WHERE media_id=$1 AND removed_at IS NULL)",
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await?;
    Ok(attached.then_some(item))
}

/// Whether the member can read a target the item is attached to.
async fn may_read(state: &AppState, member: Uuid, item: &Item) -> AppResult<bool> {
    match super::readable(state, member, item.id).await {
        Ok(_) => Ok(true),
        Err(AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether the item has a preview to link to: an image always, a video when its poster is
/// ready.
async fn has_preview(state: &AppState, item: &Item) -> AppResult<bool> {
    if item.preview_object.is_some() {
        return Ok(true);
    }
    let Some(poster) = item.poster else {
        return Ok(false);
    };
    Ok(match super::item(state, poster).await {
        Ok(poster) => poster.state == super::State::Ready && poster.preview_object.is_some(),
        Err(AppError::NotFound) => false,
        Err(error) => return Err(error),
    })
}

/// The connection when it is live, its member active and allowed to read `project`, and it
/// covers `project`. None when any of that no longer holds.
async fn live_grant(
    state: &AppState,
    grant: Uuid,
    project: Uuid,
) -> AppResult<Option<crate::agent_access::Grant>> {
    match crate::agent_access::active_grant(state, grant, project).await {
        Ok(grant) => Ok(Some(grant)),
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// A link's record.
#[derive(sqlx::FromRow)]
struct Record {
    id: Uuid,
    media: Uuid,
    rendition: String,
    member: Uuid,
    grant: Uuid,
    version: i64,
    expires: DateTime<Utc>,
}

/// Why a fetch was not served, for the audit log only. The client always sees 404.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Expired,
    Grant,
    Access,
}

impl Refusal {
    fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Grant => "connection",
            Self::Access => "access",
        }
    }
}

async fn fetch(
    Extract(state): Extract<AppState>,
    Path((media, rendition, expires, signature)): Path<(String, String, String, String)>,
    request: HeaderMap,
) -> Response {
    match serve(&state, &media, &rendition, &expires, &signature, &request).await {
        Ok(response) => response,
        Err(AppError::NotFound) => not_found(),
        Err(error) => {
            tracing::warn!(%error, "A media link could not be served");
            let mut response = error.into_response();
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
    }
}

/// The one refusal a link fetch gives, whatever failed.
fn not_found() -> Response {
    (StatusCode::NOT_FOUND, [(header::CACHE_CONTROL, "no-store")]).into_response()
}

async fn serve(
    state: &AppState,
    media: &str,
    rendition: &str,
    expires: &str,
    signature: &str,
    request: &HeaderMap,
) -> AppResult<Response> {
    let (Ok(media), Some(rendition), Ok(expires)) = (
        media.parse::<Uuid>(),
        parse_rendition(rendition),
        expires.parse::<i64>(),
    ) else {
        return Err(AppError::NotFound);
    };
    if signature.len() != 43 {
        return Err(AppError::NotFound);
    }
    let now = Utc::now().timestamp();
    let Some(record) = find(state, signature).await? else {
        return Err(AppError::NotFound);
    };
    let claims = Claims {
        media,
        rendition,
        expires,
        member: record.member,
        grant: record.grant,
        version: record.version,
    };
    let matches = record.media == media
        && record.rendition == rendition_name(rendition)
        && record.expires.timestamp() == expires
        && key::accepted(record.version)?
        && claims.verify(&key::derive(record.version)?, signature);
    if !matches {
        return Err(AppError::NotFound);
    }
    let checked = check(state, &record, now).await?;
    let item = match checked {
        Ok(item) => item,
        Err((refusal, project)) => {
            audit(state, &record, project, rendition, Some(refusal)).await?;
            if refusal == Refusal::Expired
                && rendition == Rendition::Original
                && read::is_document_navigation(request)
            {
                return Ok((
                    StatusCode::SEE_OTHER,
                    [
                        (
                            header::LOCATION,
                            HeaderValue::from_str(&format!("/api/v1/media/{media}"))
                                .map_err(anyhow::Error::from)?,
                        ),
                        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                        (
                            header::REFERRER_POLICY,
                            HeaderValue::from_static("no-referrer"),
                        ),
                    ],
                )
                    .into_response());
            }
            return Err(AppError::NotFound);
        }
    };
    let served = read::bytes(state, &item, rendition).await?;
    audit(state, &record, Some(item.project), rendition, None).await?;
    let mut response = read::respond(served, request)?;
    let remaining = (expires - now).max(0);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_str(&format!("private, max-age={remaining}"))
            .map_err(anyhow::Error::from)?,
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(response)
}

/// The record a signature names.
async fn find(state: &AppState, signature: &str) -> AppResult<Option<Record>> {
    Ok(sqlx::query_as(
        "SELECT id,media_id AS media,rendition,member_id AS member,grant_id AS grant,key_version AS version,expires_at AS expires FROM media_links WHERE signature_sha256=$1",
    )
    .bind(fingerprint(signature))
    .fetch_optional(&state.pool)
    .await?)
}

/// The checks every fetch makes, after the signature: the record's expiry, the grant, the
/// item's state and the member's access. The refusal carries the item's project when known.
async fn check(
    state: &AppState,
    record: &Record,
    now: i64,
) -> AppResult<Result<Item, (Refusal, Option<Uuid>)>> {
    let item = match super::item(state, record.media).await {
        Ok(item) => item,
        Err(AppError::NotFound) => return Ok(Err((Refusal::Access, None))),
        Err(error) => return Err(error),
    };
    if record.expires.timestamp() <= now {
        return Ok(Err((Refusal::Expired, Some(item.project))));
    }
    if !connected(state, record, item.project).await? {
        return Ok(Err((Refusal::Grant, Some(item.project))));
    }
    let member = live_grant(state, record.grant, item.project)
        .await?
        .is_some_and(|grant| grant.actor_id == record.member);
    if !member
        || viewable(state, item.id).await?.is_none()
        || !may_read(state, record.member, &item).await?
    {
        return Ok(Err((Refusal::Access, Some(item.project))));
    }
    Ok(Ok(item))
}

/// Whether the record's connection is still live for its member and still covers
/// `project`: not revoked, not expired, its member active. The member's access is checked
/// apart from this.
async fn connected(state: &AppState, record: &Record, project: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.id=$1 AND c.actor_id=$2 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND u.active AND agent_connection_covers(c.id,$3))")
        .bind(record.grant)
        .bind(record.member)
        .bind(project)
        .fetch_one(&state.pool)
        .await?)
}

/// One audit row per fetch of a known link, under the member and the connection.
async fn audit(
    state: &AppState,
    record: &Record,
    project: Option<Uuid>,
    rendition: Rendition,
    refusal: Option<Refusal>,
) -> AppResult<()> {
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT m.org_id,$2,$3,'media.link_fetch',$4 FROM media m WHERE m.id=$1")
        .bind(record.media)
        .bind(record.member)
        .bind(project)
        .bind(serde_json::json!({
            "mediaId": record.media,
            "rendition": rendition_name(rendition),
            "linkId": record.id,
            "connectionId": record.grant,
            "served": refusal.is_none(),
            "refusal": refusal.map(Refusal::as_str),
        }))
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// Deletes link records 90 days after they expired. Returns how many went.
pub(super) async fn sweep(state: &AppState, batch: i64) -> AppResult<u64> {
    Ok(sqlx::query("DELETE FROM media_links WHERE id IN (SELECT id FROM media_links WHERE expires_at<now()-interval '90 days' ORDER BY expires_at LIMIT $1)")
        .bind(batch)
        .execute(&state.pool)
        .await?
        .rows_affected())
}

/// The link signing key: one instance secret, with versions.
///
/// Each version's key is derived from the Studio service secret every installation already
/// holds (`STUDIO_HARNESS_SERVICE_SECRET`) with HMAC-SHA256 and its own context, so no key
/// reveals the secret or another version. New links use the current version,
/// `STUDIO_MEDIA_LINK_KEY_VERSION` (1 when unset). Links signed with the version before it
/// keep working until they expire, so raising the version by one rotates the key without
/// breaking links already handed out; raising it by two ends every older link at once.
/// Changing the service secret also ends every link.
pub(super) mod key {
    use crate::error::{AppError, AppResult};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    fn secret() -> AppResult<String> {
        studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
            .ok()
            .filter(|secret| secret.len() >= 32)
            .ok_or_else(|| {
                AppError::NotConfigured(
                    "Media links are not available: Studio has no service secret. Set STUDIO_HARNESS_SERVICE_SECRET.".into(),
                )
            })
    }

    /// The version new links are signed with.
    pub(crate) fn current() -> AppResult<i64> {
        parse(
            studio_core::env::var("STUDIO_MEDIA_LINK_KEY_VERSION")
                .ok()
                .as_deref(),
        )
    }

    fn parse(value: Option<&str>) -> AppResult<i64> {
        match value.map(str::trim) {
            None | Some("") => Ok(1),
            Some(value) => value
                .parse::<i64>()
                .ok()
                .filter(|version| *version >= 1)
                .ok_or_else(|| {
                    AppError::NotConfigured(
                        "Media links are not available: STUDIO_MEDIA_LINK_KEY_VERSION must be a whole number of 1 or more.".into(),
                    )
                }),
        }
    }

    /// Whether a link signed with `version` is still accepted: the current version or the
    /// one before it.
    pub(crate) fn accepted(version: i64) -> AppResult<bool> {
        let current = current()?;
        Ok(version == current || version == current - 1)
    }

    /// The key for `version`.
    pub(crate) fn derive(version: i64) -> AppResult<[u8; 32]> {
        Ok(derive_with(&secret()?, version))
    }

    pub(crate) fn derive_with(secret: &str, version: i64) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
            .expect("HMAC takes a key of any length");
        mac.update(format!("studio media member-link key v{version}").as_bytes());
        mac.finalize().into_bytes().into()
    }

    /// The key for external share links at `version`, domain-separated from member links.
    pub(crate) fn derive_share(version: i64) -> AppResult<[u8; 32]> {
        Ok(derive_share_with(&secret()?, version))
    }

    pub(crate) fn derive_share_with(secret: &str, version: i64) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
            .expect("HMAC takes a key of any length");
        mac.update(format!("studio media share-link key v{version}").as_bytes());
        mac.finalize().into_bytes().into()
    }

    #[cfg(test)]
    mod tests {
        use super::{derive_with, parse};

        #[test]
        fn versions_derive_distinct_keys_and_parse_strictly() {
            let secret = "s".repeat(32);
            assert_ne!(derive_with(&secret, 1), derive_with(&secret, 2));
            assert_ne!(derive_with(&secret, 1), derive_with(&"t".repeat(32), 1));
            assert_eq!(derive_with(&secret, 1), derive_with(&secret, 1));
            assert_eq!(parse(None).unwrap(), 1);
            assert_eq!(parse(Some(" 3 ")).unwrap(), 3);
            assert!(parse(Some("0")).is_err());
            assert!(parse(Some("two")).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Claims, Rendition, key};
    use uuid::Uuid;

    fn claims() -> Claims {
        Claims {
            media: Uuid::from_u128(1),
            rendition: Rendition::Original,
            expires: 1_800_000_000,
            member: Uuid::from_u128(2),
            grant: Uuid::from_u128(3),
            version: 1,
        }
    }

    #[test]
    fn a_signature_binds_every_claim() {
        let key = key::derive_with(&"s".repeat(32), 1);
        let signature = claims().sign(&key);
        assert_eq!(signature.len(), 43);
        assert!(claims().verify(&key, &signature));
        let changed = [
            Claims {
                media: Uuid::from_u128(9),
                ..claims()
            },
            Claims {
                rendition: Rendition::Preview,
                ..claims()
            },
            Claims {
                expires: 1_800_000_001,
                ..claims()
            },
            Claims {
                member: Uuid::from_u128(9),
                ..claims()
            },
            Claims {
                grant: Uuid::from_u128(9),
                ..claims()
            },
            Claims {
                version: 2,
                ..claims()
            },
        ];
        for other in changed {
            assert!(!other.verify(&key, &signature), "{}", other.message());
        }
        assert!(!claims().verify(&key::derive_with(&"s".repeat(32), 2), &signature));
        assert!(!claims().verify(&key, "not-a-signature"));
    }
}
