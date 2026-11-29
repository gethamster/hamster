//! What Settings > People and `read members` show about a person's access: their role (tier)
//! across the organization, where it was set, the account site's role on a hosted instance,
//! per-project roles, and the custom roles granted on top.
use crate::error::{AppError, AppResult};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

/// The longest one statement of a listing may run. A listing that takes longer fails on its
/// own and gives its connection back, so it never holds Studio's database pool.
pub const LISTING_STATEMENT_TIMEOUT: &str = "10s";

/// A read-only transaction for a listing such as Settings > People or `read members`: one
/// snapshot, no row locks, and `LISTING_STATEMENT_TIMEOUT` on each statement. Check access in
/// it with `Authorization::check_read_in_tx`.
pub async fn listing_snapshot(pool: &PgPool) -> AppResult<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "SELECT set_config('statement_timeout',$1,true),set_config('lock_timeout','2s',true)",
    )
    .bind(LISTING_STATEMENT_TIMEOUT)
    .execute(&mut *tx)
    .await?;
    Ok(tx)
}

/// A listing stopped by `LISTING_STATEMENT_TIMEOUT` (or its lock wait) as an answer the reader
/// can act on: try again. Any other failure is returned as it is.
pub fn listing_failure(error: AppError) -> AppError {
    let stopped = matches!(&error, AppError::Database(sqlx::Error::Database(db))
        if matches!(db.code().as_deref(), Some("57014" | "55P03")));
    if stopped {
        tracing::warn!(%error, "A listing hit its time limit");
        return AppError::Unavailable(
            "This list took too long to load, so it was stopped to keep other work running. \
             Try again in a minute."
                .into(),
        );
    }
    error
}

/// The resources of organization `org` that carry a live grant and whose access `reader`
/// manages, checked as one set (`authz_permitted_resources`) rather than once per grant.
pub async fn managed_resources(
    conn: &mut PgConnection,
    org: Uuid,
    reader: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM authz_permitted_resources($1,$2,ARRAY(SELECT DISTINCT resource_id FROM authz_grants WHERE org_id=$1 AND (expires_at IS NULL OR expires_at>now())),'manage_access') id",
    )
    .bind(org)
    .bind(reader)
    .fetch_all(&mut *conn)
    .await?)
}

/// Live grants of organization `$1` on the resources in `$2`, each as `read members` lists it.
const VISIBLE: &str = concat!(
    "WITH visible AS MATERIALIZED (SELECT g.id,g.subject_type,g.subject_id,r.name AS role,",
    "jsonb_build_object('grantId',g.id,'roleId',r.id,'role',r.name,'effect',g.effect,",
    "'expiresAt',g.expires_at,'via',grp.name,'resource',jsonb_build_object(",
    "'id',res.id,'kind',res.kind,",
    "'name',COALESCE(p.name,b.name,o.name,initcap(replace(res.kind,'_',' '))))) AS item ",
    "FROM authz_grants g ",
    "JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id ",
    "JOIN resources res ON res.org_id=g.org_id AND res.id=g.resource_id ",
    "LEFT JOIN projects p ON p.id=res.id ",
    "LEFT JOIN business_units b ON b.id=res.id ",
    "LEFT JOIN organizations o ON o.id=res.id ",
    "LEFT JOIN authz_groups grp ",
    "ON g.subject_type='group' AND grp.org_id=g.org_id AND grp.id=g.subject_id ",
    "WHERE g.org_id=$1 AND g.resource_id=ANY($2) AND (g.expires_at IS NULL OR g.expires_at>now())) "
);

/// Members and groups as `read members` lists them.
pub struct MemberListing {
    /// Each member with `memberId`, `name`, `email`, `kind`, `active`, `access`
    /// (`MEMBER_ACCESS`), `groups`, and `grants`: those reaching them directly or through a
    /// group, on resources whose access the reader manages.
    pub members: Vec<Value>,
    /// Each group with `groupId`, `name` and the visible grants held by the group.
    pub groups: Vec<Value>,
}

/// The organization's members (at most `limit`) and groups, with the grants on resources
/// whose access `reader` manages. Run it in a `listing_snapshot`.
pub async fn member_listing(
    conn: &mut PgConnection,
    org: Uuid,
    reader: Uuid,
    limit: i64,
) -> AppResult<MemberListing> {
    let managed = managed_resources(conn, org, reader).await?;
    // Each member's grants: their own, and their groups', each grant once.
    let members_sql = format!(
        "{VISIBLE}, held AS (SELECT v.subject_id AS user_id,v.* FROM visible v WHERE v.subject_type='user' UNION ALL SELECT gm.user_id,v.* FROM visible v JOIN authz_group_members gm ON gm.org_id=$1 AND gm.group_id=v.subject_id WHERE v.subject_type='group'), \
         member_grants AS (SELECT user_id,jsonb_agg(item ORDER BY role,id) AS grants FROM held GROUP BY user_id) \
         SELECT jsonb_build_object('memberId',u.id,'name',u.name,'email',u.email,'kind',m.kind,'active',m.active AND u.active,'access',{MEMBER_ACCESS},\
         'groups',COALESCE((SELECT jsonb_agg(jsonb_build_object('groupId',g.id,'name',g.name) ORDER BY g.name,g.id) FROM authz_group_members gm JOIN authz_groups g ON g.org_id=gm.org_id AND g.id=gm.group_id WHERE gm.org_id=$1 AND gm.user_id=u.id),'[]'::jsonb),\
         'grants',COALESCE(mg.grants,'[]'::jsonb)) \
         FROM users u JOIN memberships m ON m.user_id=u.id LEFT JOIN member_grants mg ON mg.user_id=u.id WHERE m.org_id=$1 ORDER BY u.name,u.id LIMIT $3"
    );
    let members = sqlx::query_scalar(&members_sql)
        .bind(org)
        .bind(&managed)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;
    let groups_sql = format!(
        "{VISIBLE}, group_grants AS (SELECT subject_id,jsonb_agg(item ORDER BY role,id) AS grants FROM visible WHERE subject_type='group' GROUP BY subject_id) \
         SELECT jsonb_build_object('groupId',ag.id,'name',ag.name,'grants',COALESCE(gg.grants,'[]'::jsonb)) FROM authz_groups ag LEFT JOIN group_grants gg ON gg.subject_id=ag.id WHERE ag.org_id=$1 ORDER BY ag.name,ag.id"
    );
    let groups = sqlx::query_scalar(&groups_sql)
        .bind(org)
        .bind(&managed)
        .fetch_all(&mut *conn)
        .await?;
    Ok(MemberListing { members, groups })
}

/// A JSON object for the member `u.id` in organization `$1`:
/// * `tier`: `{grantId, roleId, name, tier, source}`. A tier set in Studio (`source` `role`) wins over the
///   one Studio gave by itself (bootstrap, owner, invitation, tenant_identity); `null` when
///   the person has no organization tier.
/// * `accountSite`: `admin` or `member` when the hosted account site sets the base role.
/// * `projects`: tiers set on single projects, `{grantId, projectId, projectName, roleId, name, tier}`.
/// * `customRoles`: grants of custom roles, `{grantId, roleId, roleName, resourceId,
///   resourceName, effect}`.
pub const MEMBER_ACCESS: &str = "jsonb_build_object(\
 'tier',(SELECT jsonb_build_object('grantId',g.id,'roleId',r.id,'name',r.name,'tier',r.tier,'source',g.source) FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id \
   WHERE g.org_id=$1 AND g.resource_id=$1 AND g.subject_type='user' AND g.subject_id=u.id AND g.effect='allow' AND r.tier IS NOT NULL \
   AND g.source IN ('role','bootstrap','owner','invitation','tenant_identity') ORDER BY g.source='role' DESC,r.tier DESC,g.id LIMIT 1),\
 'accountSite',(SELECT CASE max(r.tier) WHEN 3 THEN 'admin' WHEN 2 THEN 'member' END FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id \
   WHERE g.org_id=$1 AND g.resource_id=$1 AND g.subject_type='user' AND g.subject_id=u.id AND g.source='tenant_identity' AND g.effect='allow'),\
 'projects',COALESCE((SELECT jsonb_agg(jsonb_build_object('grantId',g.id,'projectId',p.id,'projectName',p.name,'roleId',r.id,'name',r.name,'tier',r.tier) ORDER BY p.name,p.id) FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id JOIN projects p ON p.org_id=g.org_id AND p.id=g.resource_id \
   WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=u.id AND g.source='role' AND r.tier IS NOT NULL),'[]'::jsonb),\
 'customRoles',COALESCE((SELECT jsonb_agg(jsonb_build_object('grantId',g.id,'roleId',r.id,'roleName',r.name,'resourceId',g.resource_id,'resourceName',COALESCE(p.name,b.name,o.name,initcap(replace(res.kind,'_',' '))),'effect',g.effect) ORDER BY r.name,g.id) FROM authz_grants g JOIN authz_roles r ON r.org_id=g.org_id AND r.id=g.role_id JOIN resources res ON res.org_id=g.org_id AND res.id=g.resource_id \
   LEFT JOIN projects p ON p.id=res.id LEFT JOIN business_units b ON b.id=res.id LEFT JOIN organizations o ON o.id=res.id \
   WHERE g.org_id=$1 AND g.subject_type='user' AND g.subject_id=u.id AND r.tier IS NULL AND NOT r.builtin),'[]'::jsonb))";

/// The organization's three tier roles, Admin first: `{id, name, tier, actions}`.
pub async fn tiers(conn: &mut PgConnection, org: Uuid) -> AppResult<Vec<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'name',name,'tier',tier,'actions',actions) FROM authz_roles WHERE org_id=$1 AND tier IS NOT NULL ORDER BY tier DESC",
    )
    .bind(org)
    .fetch_all(&mut *conn)
    .await?)
}
