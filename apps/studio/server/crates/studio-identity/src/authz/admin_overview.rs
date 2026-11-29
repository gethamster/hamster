use crate::authz::{
    ACTIONS, MEMBER_ACCESS, delegated_actions, listing_failure, listing_snapshot, tier_role_list,
};
use crate::{AppState, auth::CurrentUser, error::AppResult};
use axum::{
    Json,
    extract::{Path, State},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const RESOURCE_NAME: &str = "COALESCE(NULLIF(r.data->>'title',''),wt.title,wd.title,p.name,b.name,o.name,CASE WHEN r.kind='conversation' THEN 'Chief conversation' ELSE initcap(replace(r.kind,'_',' ')) END)";
pub(super) const RESOURCE_JOINS: &str = "LEFT JOIN workspace_threads wt ON wt.id=r.id LEFT JOIN workspace_discussions wd ON wd.id=r.id LEFT JOIN projects p ON p.id=r.id LEFT JOIN business_units b ON b.id=r.id LEFT JOIN organizations o ON o.id=r.id";

pub(super) async fn handler(
    State(s): State<AppState>,
    u: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    overview(&s, &u, org).await.map_err(listing_failure)
}

async fn overview(s: &AppState, u: &CurrentUser, org: Uuid) -> AppResult<Json<Value>> {
    // A read-only snapshot with a time limit, and no lock on the organization row: a slow
    // overview must not hold back sign-in, MCP calls or model admission.
    let mut tx = listing_snapshot(&s.pool).await?;
    s.authz
        .check_read_in_tx(&mut tx, u.user_id, org, org, "manage_org")
        .await?;
    let units = sqlx::query_scalar::<_, Value>(
        "SELECT to_jsonb(b)||jsonb_build_object('version',r.version) FROM business_units b JOIN resources r ON r.id=b.id AND r.org_id=b.org_id WHERE b.org_id=$1 ORDER BY b.name",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    let mut projects = sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('id',p.id,'org_id',p.org_id,'name',p.name,'unit_id',p.unit_id,'version',r.version,'executionConfigured',p.backend_project_id IS NOT NULL,'repositoryId',p.backend_project_id) FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id WHERE p.org_id=$1 ORDER BY p.name").bind(org).fetch_all(&mut *tx).await?;
    let (repositories, repositories_unavailable) =
        match studio_core::project_bindings::repositories(org) {
            Ok(repositories) => (repositories, false),
            Err(_) => {
                tracing::warn!(organization = %org, "Repository connection catalog is unavailable");
                (Vec::new(), true)
            }
        };
    for project in &mut projects {
        let repository = repositories
            .iter()
            .find(|repository| repository["id"] == project["repositoryId"]);
        project["repositoryName"] = repository
            .map(|repository| repository["name"].clone())
            .unwrap_or(Value::Null);
    }
    let groups = sqlx::query_scalar::<_, Value>("SELECT to_jsonb(g)||jsonb_build_object('members',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',u.id,'name',u.name,'email',u.email,'active',m.active AND u.active,'kind',m.kind) ORDER BY u.name) FROM authz_group_members gm JOIN users u ON u.id=gm.user_id JOIN memberships m ON m.user_id=u.id AND m.org_id=gm.org_id WHERE gm.org_id=g.org_id AND gm.group_id=g.id),'[]'::jsonb)) FROM authz_groups g WHERE org_id=$1 ORDER BY name").bind(org).fetch_all(&mut *tx).await?;
    let roles = sqlx::query_scalar::<_, Value>("SELECT to_jsonb(r)-'tier' FROM authz_roles r WHERE org_id=$1 AND tier IS NULL AND name NOT LIKE 'Owner: %' ORDER BY name").bind(org).fetch_all(&mut *tx).await?;
    let members = sqlx::query_scalar::<_,Value>(&format!("SELECT jsonb_build_object('id',u.id,'name',u.name,'email',u.email,'kind',m.kind,'active',m.active AND u.active,'access',{MEMBER_ACCESS}) FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 ORDER BY u.name LIMIT 500")).bind(org).fetch_all(&mut *tx).await?;
    let member_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1",
    )
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    let tiers = tier_role_list(&mut tx, org).await?;
    // The resources the reader may read or manage, checked once as a set for the directory
    // and the audit log, not once per row.
    let shown = shown_resources(&mut tx, org, u.user_id).await?;
    let directory_sql = format!(
        "SELECT jsonb_build_object('id',r.id,'name',{RESOURCE_NAME},'kind',r.kind,'parentId',r.parent_id,'projectId',r.project_id,'context',CASE WHEN parent.id=ANY($2) THEN COALESCE(parent.data->>'title',pt.title,pp.name,pb.name,po.name) END) FROM resources r {RESOURCE_JOINS} LEFT JOIN resources parent ON parent.id=r.parent_id AND parent.org_id=r.org_id LEFT JOIN workspace_threads pt ON pt.id=parent.id LEFT JOIN projects pp ON pp.id=parent.id LEFT JOIN business_units pb ON pb.id=parent.id LEFT JOIN organizations po ON po.id=parent.id WHERE r.org_id=$1 AND r.id=ANY($2) ORDER BY r.kind,{RESOURCE_NAME},r.id LIMIT 500"
    );
    let resources = sqlx::query_scalar::<_, Value>(&directory_sql)
        .bind(org)
        .bind(&shown)
        .fetch_all(&mut *tx)
        .await?;
    let audit_sql = format!(
        "SELECT jsonb_build_object('id',a.id,'action',a.action,'created_at',a.created_at,'actorId',a.actor_id,'actorName',COALESCE(actor.name,'Former member'),'resourceId',CASE WHEN r.id=ANY($2) THEN r.id END,'targetName',CASE WHEN a.resource_id IS NULL THEN NULL WHEN r.id IS NULL THEN 'Removed resource' WHEN r.id=ANY($2) THEN {RESOURCE_NAME} ELSE 'Restricted resource' END) FROM audit_events a LEFT JOIN users actor ON actor.id=a.actor_id LEFT JOIN resources r ON r.id=a.resource_id AND r.org_id=a.org_id {RESOURCE_JOINS} WHERE a.org_id=$1 AND a.action <> 'identity.login' ORDER BY a.id DESC LIMIT 100"
    );
    let audit = sqlx::query_scalar::<_, Value>(&audit_sql)
        .bind(org)
        .bind(&shown)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"actorId":u.user_id,"units":units,"projects":projects,"groups":groups,"roles":roles,"tiers":tiers,"members":members,"memberCount":member_count,"resources":resources,"repositories":repositories,"repositoriesUnavailable":repositories_unavailable,"audit":audit,"actions":ACTIONS}),
    ))
}

/// The organization's resources `reader` may read or whose access they manage, each checked
/// once, as two sets (`authz_permitted_resources`).
pub(in crate::authz) async fn shown_resources(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    reader: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "WITH ids AS MATERIALIZED (SELECT ARRAY(SELECT id FROM resources WHERE org_id=$1) ids) SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'read') id UNION SELECT id FROM ids,authz_permitted_resources($1,$2,ids.ids,'manage_access') id",
    )
    .bind(org)
    .bind(reader)
    .fetch_all(&mut *conn)
    .await?)
}

pub(super) async fn access_options(
    State(s): State<AppState>,
    u: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut tx = s.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await?;
    let scope_actions = s
        .authz
        .access_actions_in_tx(&mut tx, u.user_id, org, project)
        .await?;
    let project_data = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('id',p.id,'name',p.name) FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id AND r.kind='project' WHERE p.org_id=$1 AND p.id=$2",
    )
    .bind(org)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(crate::error::AppError::NotFound)?;
    let members = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('id',u.id,'name',u.name,'active',m.active AND u.active,'kind',m.kind) FROM users u JOIN memberships m ON m.user_id=u.id WHERE m.org_id=$1 AND m.active AND u.active AND m.kind<>'guest' AND authz_member_valid(m.org_id,u.id) ORDER BY u.name",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    let groups = sqlx::query_scalar::<_, Value>(
        "SELECT jsonb_build_object('id',id,'name',name) FROM authz_groups WHERE org_id=$1 ORDER BY name",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    let role_rows = sqlx::query_as::<_, (Value, Vec<String>)>(
        "SELECT jsonb_build_object('id',id,'name',name,'actions',actions,'builtin',builtin),actions FROM authz_roles WHERE org_id=$1 AND tier IS NULL AND name NOT LIKE 'Owner: %' AND NOT ('manage_org'=ANY(actions)) ORDER BY name",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    let mut roles = Vec::with_capacity(role_rows.len());
    for (mut role, actions) in role_rows {
        role["canGrant"] = json!(scope_actions.can_delegate(actions.iter().map(String::as_str)));
        roles.push(role);
    }
    // A project role (tier) overrides the organization one there; manage_org stays at the
    // organization, so granting one asks for the rest of its actions.
    let mut tiers = tier_role_list(&mut tx, org).await?;
    for tier in &mut tiers {
        let actions: Vec<String> = tier["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|action| action.as_str().map(String::from))
            .collect();
        let level = tier["tier"].as_i64().and_then(|t| i16::try_from(t).ok());
        let needed = delegated_actions(actions, level, false);
        tier["canGrant"] = json!(scope_actions.can_delegate(needed.iter().map(String::as_str)));
    }
    tx.commit().await?;
    Ok(Json(
        json!({"project":project_data,"members":members,"groups":groups,"roles":roles,"tiers":tiers}),
    ))
}

#[cfg(test)]
#[path = "admin_access_options_tests.rs"]
mod access_options_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
    async fn postgres_activity_omits_sign_ins_and_names_removed_resources() -> anyhow::Result<()> {
        studio_db::test_util::isolated("activity_targets",|pool| async move {
            let s=crate::auth::identity_tests::state(pool.clone()).await?;
            let admin=Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Activity test')").bind(admin).execute(&pool).await?;
            let org=s.authz.bootstrap_org(admin).await?;
            sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action) VALUES($1,$2,NULL,'identity.login'),($1,$2,NULL,'test.without_resource'),($1,$2,$3,'test.removed_resource')").bind(org).bind(admin).bind(Uuid::new_v4()).execute(&pool).await?;
            let Json(overview)=handler(State(s),CurrentUser{user_id:admin,session_id:Uuid::new_v4()},Path(org)).await?;
            let audit=overview["audit"].as_array().unwrap();
            let target=|action:&str|audit.iter().find(|event|event["action"]==action).map(|event|event["targetName"].clone());
            assert_eq!(target("identity.login"),None,"sign-ins are not organization activity");
            assert_eq!(target("test.without_resource"),Some(Value::Null),"an event without a resource has no target");
            assert_eq!(target("test.removed_resource"),Some(json!("Removed resource")));
            Ok(())
        }).await
    }
}
