//! A member's Git connections: personal, expiring Git credentials that Studio issues and
//! checks itself (decision c54d5743). A token carries no rights of its own. Each Git
//! request runs the member's live project rights, and the connection's ceiling can only
//! lower them. Tokens are `hog_` and 43 base62 characters, stored only as a SHA-256 hash.
use super::*;
use crate::auth::CurrentUser;
use axum::{
    extract::{Path, Query},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// Every Git token starts with this, so secret scanners and log redaction can find it.
pub const TOKEN_PREFIX: &str = "hog_";
const TOKEN_BODY: usize = 43;
/// A browser sign-in lasts this long; a Settings token chooses 7 or 30 days.
pub(super) const BROWSER_LIFE_DAYS: i64 = 30;
/// Most active Git connections one member holds, and most issued in one hour.
const ACTIVE_MAX: i64 = 20;
const ISSUED_PER_HOUR_MAX: i64 = 10;
/// `last_used_at` and the use audit are written at most once a minute per connection.
const USE_RECORD_INTERVAL: &str = "1 minute";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ceiling {
    Read,
    Write,
}
impl Ceiling {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
    pub(super) fn parse(value: &str) -> Option<Self> {
        match value {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }
    /// The OAuth scope that asks for this ceiling.
    pub(super) fn from_scope(scope: Option<&str>) -> Option<Self> {
        let scopes: Vec<_> = scope.unwrap_or("").split_whitespace().collect();
        if scopes.contains(&"git:write") {
            Some(Self::Write)
        } else if scopes.contains(&"git:read") {
            Some(Self::Read)
        } else if scopes.is_empty() {
            Some(Self::Write)
        } else {
            None
        }
    }
    pub(super) fn scope(self) -> &'static str {
        match self {
            Self::Read => "git:read",
            Self::Write => "git:write",
        }
    }
}

/// A member's live Git connection, as a Git request presents it.
#[derive(Clone, Debug)]
pub struct GitMember {
    pub connection: Uuid,
    pub user: Uuid,
    pub ceiling: Ceiling,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GitConnection {
    id: Uuid,
    label: String,
    ceiling: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    last_used_address: Option<String>,
    status: String,
    issued_by: String,
}
const PROJECTION: &str = "SELECT id,label,ceiling,created_at,expires_at,last_used_at,last_used_address,CASE WHEN revoked_at IS NOT NULL THEN 'revoked' WHEN expires_at<=now() THEN 'expired' ELSE 'connected' END AS status,issued_by FROM git_connections";

/// Whether a presented secret has the shape of a Git token. Anything else is never looked up.
pub fn is_git_token(value: &str) -> bool {
    has_token_shape(value, TOKEN_PREFIX)
}

pub(super) fn has_token_shape(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|body| {
        body.len() == TOKEN_BODY && body.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

pub(crate) fn new_token() -> AppResult<String> {
    token_with(TOKEN_PREFIX)
}

/// A new random token that starts with `prefix`.
pub(super) fn token_with(prefix: &str) -> AppResult<String> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut bytes = [0u8; TOKEN_BODY];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("Git access is unavailable. Try again.".into()))?;
    // 62 does not divide 256: draw again for the top values so each character is uniform.
    let mut body = String::with_capacity(TOKEN_BODY);
    let mut pool = bytes.to_vec();
    while body.len() < TOKEN_BODY {
        if pool.is_empty() {
            let mut more = [0u8; TOKEN_BODY];
            getrandom::fill(&mut more).map_err(|_| {
                AppError::Unavailable("Git access is unavailable. Try again.".into())
            })?;
            pool.extend_from_slice(&more);
        }
        let byte = pool.remove(0);
        if byte < 248 {
            body.push(ALPHABET[usize::from(byte % 62)] as char);
        }
    }
    Ok(format!("{prefix}{body}"))
}

fn valid_label(label: &str) -> AppResult<String> {
    let label = label.trim();
    if label.is_empty() || label.chars().count() > 120 || label.chars().any(char::is_control) {
        return Err(AppError::Invalid(
            "Give the Git credential a name of 1 to 120 characters.".into(),
        ));
    }
    Ok(label.to_owned())
}

/// The organizations whose audit trail records this member's Git credential events.
async fn member_orgs(conn: &mut sqlx::PgConnection, user: Uuid) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT org_id FROM memberships WHERE user_id=$1 AND active ORDER BY org_id",
    )
    .bind(user)
    .fetch_all(&mut *conn)
    .await?)
}

pub(super) async fn audit_git(
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    owner: Uuid,
    action: &str,
    data: Value,
) -> AppResult<()> {
    for org in member_orgs(conn, owner).await? {
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,$2,$3,$4,$5)")
            .bind(org).bind(actor).bind(owner).bind(action).bind(&data)
            .execute(&mut *conn).await?;
    }
    Ok(())
}

/// What a new connection is: its owner, label, ceiling, life and how it was asked for.
pub(super) struct Issue<'a> {
    pub user: Uuid,
    pub label: &'a str,
    pub ceiling: Ceiling,
    pub days: i64,
    pub issued_by: &'a str,
    pub client_id: Option<&'a str>,
}

/// Adds a connection. With `token` it is usable at once (Settings); without one the browser
/// sign-in sets it when the client exchanges its code. A member needs Read Git on a project.
pub(super) async fn insert(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    issue: &Issue<'_>,
    token: Option<&str>,
) -> AppResult<Uuid> {
    let label = valid_label(issue.label)?;
    // The member row serializes admission, so two requests cannot both pass the limits.
    sqlx::query("SELECT id FROM users WHERE id=$1 AND active FOR UPDATE")
        .bind(issue.user)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::Unauthorized)?;
    let readable = state
        .authz
        .accessible_projects(issue.user)
        .await?
        .iter()
        .any(|project| project["canReadGit"] == true && project["archived"] != true);
    if !readable {
        return Err(AppError::Forbidden);
    }
    let (active, recent): (i64, i64) = sqlx::query_as("SELECT count(*) FILTER (WHERE revoked_at IS NULL AND expires_at>now()),count(*) FILTER (WHERE created_at>now()-interval '1 hour') FROM git_connections WHERE actor_id=$1")
        .bind(issue.user).fetch_one(&mut *conn).await?;
    if active >= ACTIVE_MAX {
        return Err(AppError::Invalid(format!(
            "You have {ACTIVE_MAX} active Git credentials. Revoke one in Settings > Agents, then try again."
        )));
    }
    if recent >= ISSUED_PER_HOUR_MAX {
        return Err(AppError::Invalid(
            "Too many Git credentials were made in the last hour. Try again later.".into(),
        ));
    }
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO git_connections(id,actor_id,label,ceiling,issued_by,client_id,token_hash,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+make_interval(days=>$8::int))")
        .bind(id).bind(issue.user).bind(&label).bind(issue.ceiling.as_str()).bind(issue.issued_by)
        .bind(issue.client_id).bind(token.map(hash)).bind(issue.days as i32)
        .execute(&mut *conn).await?;
    audit_git(
        conn,
        issue.user,
        issue.user,
        "git.credential.issued",
        json!({"connectionId":id,"ceiling":issue.ceiling.as_str(),"label":label,"issuedBy":issue.issued_by,"clientId":issue.client_id}),
    )
    .await?;
    Ok(id)
}

async fn projection(state: &AppState, id: Uuid, actor: Uuid) -> AppResult<GitConnection> {
    sqlx::query_as(&format!("{PROJECTION} WHERE id=$1 AND actor_id=$2"))
        .bind(id)
        .bind(actor)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)
}

/// The Git address of this instance; each repository is `<gitUrl>/<owner>/<name>.git`.
fn git_url(state: &AppState) -> String {
    format!("{}/git", state.config.origin())
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    // A browser sign-in never finished has no token and nothing to list.
    let rows: Vec<GitConnection> = sqlx::query_as(&format!(
        "{PROJECTION} WHERE actor_id=$1 AND (token_hash IS NOT NULL OR revoked_at IS NOT NULL) ORDER BY created_at DESC LIMIT 200"
    ))
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(json!({"connections":rows,"gitUrl":git_url(&state)})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    label: String,
    #[serde(default = "write")]
    ceiling: String,
    #[serde(default = "thirty")]
    expires_in_days: i64,
}
fn write() -> String {
    "write".into()
}
fn thirty() -> i64 {
    BROWSER_LIFE_DAYS
}

pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Create>,
) -> AppResult<(StatusCode, Json<Value>)> {
    let ceiling = Ceiling::parse(&input.ceiling)
        .ok_or_else(|| AppError::Invalid("Choose read or write access.".into()))?;
    if ![7, 30].contains(&input.expires_in_days) {
        return Err(AppError::Invalid("Choose a life of 7 or 30 days.".into()));
    }
    let token = new_token()?;
    let mut tx = state.pool.begin().await?;
    let id = insert(
        &state,
        &mut tx,
        &Issue {
            user: user.user_id,
            label: &input.label,
            ceiling,
            days: input.expires_in_days,
            issued_by: "settings",
            client_id: None,
        },
        Some(&token),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(
            json!({"connection":projection(&state,id,user.user_id).await?,"token":token,"gitUrl":git_url(&state)}),
        ),
    ))
}

pub(super) async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    let revoked: Option<Uuid> = sqlx::query_scalar("UPDATE git_connections SET revoked_at=COALESCE(revoked_at,now()),token_hash=NULL WHERE id=$1 AND actor_id=$2 RETURNING id")
        .bind(id).bind(user.user_id).fetch_optional(&mut *tx).await?;
    revoked.ok_or(AppError::NotFound)?;
    audit_git(
        &mut tx,
        user.user_id,
        user.user_id,
        "git.credential.revoked",
        json!({"connectionId":id,"by":"member"}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Member {
    member_id: Uuid,
}

/// An admin of one of the member's organizations revokes all of that member's Git
/// connections at once.
pub(super) async fn revoke_member(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(input): Query<Member>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    let mut admin = false;
    for org in member_orgs(&mut tx, input.member_id).await? {
        match state
            .authz
            .check_in_tx(&mut tx, user.user_id, org, org, "manage_access")
            .await
        {
            Ok(()) => {
                admin = true;
                break;
            }
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if !admin {
        return Err(AppError::Forbidden);
    }
    let revoked: Vec<Uuid> = sqlx::query_scalar("UPDATE git_connections SET revoked_at=now(),token_hash=NULL WHERE actor_id=$1 AND revoked_at IS NULL RETURNING id")
        .bind(input.member_id).fetch_all(&mut *tx).await?;
    if !revoked.is_empty() {
        audit_git(
            &mut tx,
            user.user_id,
            input.member_id,
            "git.credential.revoked",
            json!({"connectionIds":revoked,"by":"admin"}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"revoked":revoked.len()})))
}

/// Revokes the connection a presented token belongs to (`/oauth/revoke`, RFC 7009). An
/// unknown, expired or already revoked token changes nothing.
pub(super) async fn revoke_token(state: &AppState, token: &str) -> AppResult<()> {
    if !is_git_token(token) {
        return Ok(());
    }
    let mut tx = state.pool.begin().await?;
    let revoked: Option<(Uuid, Uuid)> = sqlx::query_as("UPDATE git_connections SET revoked_at=now(),token_hash=NULL WHERE token_hash=$1 AND revoked_at IS NULL RETURNING id,actor_id")
        .bind(hash(token)).fetch_optional(&mut *tx).await?;
    if let Some((id, owner)) = revoked {
        audit_git(
            &mut tx,
            owner,
            owner,
            "git.credential.revoked",
            json!({"connectionId":id,"by":"client"}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The live connection of a presented Git token: not revoked, not expired, its member
/// active. Records the use (time, address, access) at most once a minute. `None` when the
/// token names no live connection. The member's rights are not checked here.
pub async fn authenticate_git_token(
    state: &AppState,
    token: &str,
    address: Option<&str>,
    access: &str,
) -> AppResult<Option<GitMember>> {
    if !is_git_token(token) {
        return Ok(None);
    }
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as("SELECT c.id,c.actor_id,c.ceiling FROM git_connections c JOIN users u ON u.id=c.actor_id WHERE c.token_hash=$1 AND c.revoked_at IS NULL AND c.expires_at>now() AND u.active")
        .bind(hash(token)).fetch_optional(&state.pool).await?;
    let Some((connection, user, ceiling)) = row else {
        return Ok(None);
    };
    let ceiling = Ceiling::parse(&ceiling).ok_or(AppError::Unauthorized)?;
    let recorded: Option<Uuid> = sqlx::query_scalar(&format!("UPDATE git_connections SET last_used_at=now(),last_used_address=$2 WHERE id=$1 AND (last_used_at IS NULL OR last_used_at<now()-interval '{USE_RECORD_INTERVAL}' OR last_used_address IS DISTINCT FROM $2) RETURNING id"))
        .bind(connection).bind(address).fetch_optional(&state.pool).await?;
    if recorded.is_some() {
        let mut conn = state.pool.acquire().await?;
        audit_git(
            &mut conn,
            user,
            user,
            "git.credential.used",
            json!({"connectionId":connection,"address":address,"access":access}),
        )
        .await?;
    }
    Ok(Some(GitMember {
        connection,
        user,
        ceiling,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_have_the_prefix_and_a_fixed_base62_body() {
        let token = new_token().expect("random");
        assert!(token.starts_with("hog_"));
        assert_eq!(token.len(), 4 + 43);
        assert!(is_git_token(&token));
        assert_ne!(token, new_token().expect("random"));
        assert!(!is_git_token("hog_short"));
        assert!(!is_git_token(&format!("hog_{}", "-".repeat(43))));
        assert!(!is_git_token(&"a".repeat(43)));
    }

    #[test]
    fn scopes_choose_the_ceiling() {
        assert_eq!(Ceiling::from_scope(None), Some(Ceiling::Write));
        assert_eq!(Ceiling::from_scope(Some("git:read")), Some(Ceiling::Read));
        assert_eq!(
            Ceiling::from_scope(Some("git:read git:write")),
            Some(Ceiling::Write)
        );
        assert_eq!(Ceiling::from_scope(Some("system:access")), None);
    }

    #[test]
    fn labels_are_bounded() {
        assert!(valid_label("  Git on laptop ").is_ok_and(|l| l == "Git on laptop"));
        assert!(valid_label("").is_err());
        assert!(valid_label(&"x".repeat(121)).is_err());
        assert!(valid_label("a\nb").is_err());
    }
}
