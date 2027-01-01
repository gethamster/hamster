//! Where a chat link ends. The chat code ends links here, and so does suspending a member, in the
//! same transaction.
use crate::error::AppResult;
use uuid::Uuid;

/// A link ends this long after it was made, however much it is used.
pub const LINK_MAX_AGE_DAYS: i32 = 180;

/// Invalidate once per organization affected by this batch, in the writer's transaction.
pub async fn audience_changed(tx: &mut sqlx::PgConnection, installs: &[Uuid]) -> AppResult<()> {
    if !installs.is_empty() {
        sqlx::query("WITH changed AS (
            UPDATE organizations SET auth_revision=auth_revision+1
            WHERE id IN (SELECT org_id FROM chat_installs WHERE id=ANY($1))
            RETURNING id,auth_revision
        ) INSERT INTO authz_invalidation_outbox(org_id,revision) SELECT id,auth_revision FROM changed")
            .bind(installs).execute(tx).await?;
    }
    Ok(())
}

/// Why a link ended, when something other than its own state ended it ([`end`]).
pub const REPLACED: &str = "replaced";
pub const APP_DISCONNECTED: &str = "app_disconnected";
pub const DISCONNECTED_BY_MEMBER: &str = "disconnected_by_member";
const SUSPENDED: &str = "suspended";

/// A link [`end`] ended.
#[derive(sqlx::FromRow)]
pub struct Ended {
    pub id: Uuid,
    pub install_id: Uuid,
    pub external_user_id: String,
    pub actor_id: Uuid,
    pub org_id: Uuid,
    pub reason: String,
}

/// The one place a link ends. It ends the connection too, so work started from the chat stops
/// with it, and records why. With no `reason` the link's own state is the reason, and a link
/// that is still good is left alone: one a use has just extended, for example.
pub async fn end(
    tx: &mut sqlx::PgConnection,
    links: &[Uuid],
    reason: Option<&str>,
) -> AppResult<Vec<Ended>> {
    if links.is_empty() {
        return Ok(Vec::new());
    }
    // The link before its connection, as an extension and `/hamster project` lock them.
    sqlx::query(
        "SELECT 1 FROM chat_links WHERE id=ANY($1) AND revoked_at IS NULL ORDER BY id FOR UPDATE",
    )
    .bind(links)
    .execute(&mut *tx)
    .await?;
    let ended: Vec<Ended> = sqlx::query_as(
        "WITH due AS (
            SELECT l.id,l.connection_id,l.install_id,l.external_user_id,l.actor_id,i.org_id,c.created_at,
                COALESCE($2,CASE
                    WHEN NOT authz_member_valid(i.org_id,l.actor_id) THEN 'suspended'
                    WHEN c.revoked_at IS NOT NULL OR c.token_hash IS NULL THEN 'connection_revoked'
                    WHEN c.expires_at<=now() AND c.expires_at>=c.created_at+make_interval(days=>$3) THEN 'max_age'
                    WHEN c.expires_at<=now() THEN 'expired'
                    WHEN p.archived_at IS NOT NULL THEN 'project_archived' END) AS reason
            FROM chat_links l JOIN chat_installs i ON i.id=l.install_id
            JOIN agent_connections c ON c.id=l.connection_id JOIN projects p ON p.id=c.project_id
            WHERE l.id=ANY($1) AND l.revoked_at IS NULL
        ), ended AS (
            UPDATE chat_links l SET revoked_at=now() FROM due
            WHERE l.id=due.id AND l.revoked_at IS NULL AND due.reason IS NOT NULL RETURNING due.*
        ), closed AS (
            UPDATE agent_connections c SET revoked_at=COALESCE(c.revoked_at,now()),token_hash=NULL
            FROM ended WHERE c.id=ended.connection_id
        ), recorded AS (
            INSERT INTO audit_events(org_id,actor_id,action,data)
            SELECT org_id,CASE WHEN reason=$4 THEN actor_id END,'chat_link.ended',
                jsonb_build_object('link',id,'member',actor_id,'install',install_id,'reason',reason,
                    'ageDays',floor(extract(epoch FROM now()-created_at)/86400)) FROM ended
        ) SELECT id,install_id,external_user_id,actor_id,org_id,reason FROM ended",
    )
    .bind(links)
    .bind(reason)
    .bind(LINK_MAX_AGE_DAYS)
    .bind(DISCONNECTED_BY_MEMBER)
    .fetch_all(&mut *tx)
    .await?;
    let installs: Vec<Uuid> = ended.iter().map(|link| link.install_id).collect();
    audience_changed(tx, &installs).await?;
    for link in &ended {
        tracing::info!(link = %link.id, install = %link.install_id, reason = %link.reason, "chat link ended");
    }
    Ok(ended)
}

/// Takes the links of a member who is about to be suspended, before the organization is locked:
/// ending a link locks the link first and the organization last, and the other order deadlocks.
pub(crate) async fn lock_member(
    tx: &mut sqlx::PgConnection,
    org: Uuid,
    member: Uuid,
) -> AppResult<()> {
    sqlx::query(
        "SELECT 1 FROM chat_links WHERE actor_id=$2 AND revoked_at IS NULL
         AND install_id IN (SELECT id FROM chat_installs WHERE org_id=$1) ORDER BY id FOR UPDATE",
    )
    .bind(org)
    .bind(member)
    .execute(tx)
    .await?;
    Ok(())
}

/// Ends the links of a member this transaction suspended, so restoring the member does not bring
/// them back.
pub(crate) async fn end_suspended(
    tx: &mut sqlx::PgConnection,
    org: Uuid,
    member: Uuid,
) -> AppResult<()> {
    let links: Vec<Uuid> = sqlx::query_scalar(
        "SELECT l.id FROM chat_links l JOIN chat_installs i ON i.id=l.install_id
         WHERE i.org_id=$1 AND l.actor_id=$2 AND l.revoked_at IS NULL",
    )
    .bind(org)
    .bind(member)
    .fetch_all(&mut *tx)
    .await?;
    end(tx, &links, Some(SUSPENDED)).await?;
    Ok(())
}
