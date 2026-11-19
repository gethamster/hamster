//! What Settings > People and `read members` show about a person's access: their role (tier)
//! across the organization, where it was set, the account site's role on a hosted instance,
//! per-project roles, and the custom roles granted on top.
use crate::error::AppResult;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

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
